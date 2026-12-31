//! `f0ckm import-f0ck-rs`: turn a f0ck-rs database (Postgres) into f0ckm's, and copy its files.
//!
//! The database the command runs on holds a loaded dump of f0ck-rs. In one transaction its tables
//! move into a schema of their own, f0ckm's schema is built, the data copied over
//! (import_f0ck_rs.sql), compared, and the old tables dropped: a failure changes nothing.
//! `./install.sh --import-db` runs it on the separate database it loads a dump into, so the
//! running site isn't touched before everything is there.
//!
//! The files (`public/b`, `t`, `ca` and `deleted/…` of the f0ck-rs folder) are copied, only those of
//! imported items and only what isn't here yet, so a second run after a trial just brings the new
//! ones. The f0ck-rs folder is only read.

use super::{Args, confirm};
use crate::db::RowExt;
use crate::sql;
use crate::state::AppState;
use anyhow::{Context, Result, bail};
use sqlx::{ConnectOptions, Connection, PgConnection};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const HELP: &str = "\
Turns a f0ck-rs database into f0ckm's. The database f0ckm is set to (DB_NAME) has to hold a loaded
pg_dump of the f0ck-rs site, never its live database: the old tables are replaced.
./install.sh --import-db <dump> --import-files <f0ck-rs folder> does all of it.

  f0ckm import-f0ck-rs [--check] [--files <f0ck-rs folder>] [--yes]

  --check          Only show what would come over (with --files: also which files are missing);
                   nothing is changed
  --files <dir>    Also copy the files from the f0ck-rs folder (the one with public/ and deleted/).
                   Works again later on the converted database, for files that were missing
  --keep-names-from <database>
                   Take the names of the thumbnails from this f0ckm database (an earlier import)
  --yes            Don't ask";

/// What the database looks like.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Layout {
    /// No tables of either.
    Empty,
    F0ckm,
    F0ckRs,
    /// The first f0ck (Node), or f0ck-rs before `f0ckctl db migrate`.
    Old,
}

pub async fn layout(db: &sqlx::PgPool) -> Result<Layout> {
    let (items, comments, mode_tag): (bool, bool, bool) = sqlx::query_as(
        "SELECT to_regclass('public.items') IS NOT NULL, to_regclass('public.comments') IS NOT NULL,
            EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'public' AND table_name = 'items' AND column_name = 'mode_tag')",
    )
    .fetch_one(db)
    .await?;
    Ok(match (items, comments, mode_tag) {
        (false, _, _) => Layout::Empty,
        (_, true, _) => Layout::F0ckm,
        (_, _, true) => Layout::F0ckRs,
        _ => Layout::Old,
    })
}

/// The server doesn't start on another f0ck's database: its upgrade would stop halfway.
pub async fn refuse_other_f0ck(db: &sqlx::PgPool) -> Result<()> {
    match layout(db).await? {
        Layout::F0ckRs => bail!(
            "this is a f0ck-rs database. f0ckm takes over a copy of it: ./install.sh --import-db <pg_dump> --import-files <f0ck-rs folder> (or `f0ckm import-f0ck-rs` on a loaded dump)"
        ),
        Layout::Old => bail!("{OLD}"),
        _ => Ok(()),
    }
}

const OLD: &str = "this is the database of an old f0ck, not of f0ckm. Let f0ck-rs bring it up to date first (f0ckctl db migrate), then import a pg_dump of it";

pub async fn run(st: &AppState, args: &Args) -> Result<i32> {
    if args.flag(&["--help", "-h"]) {
        println!("{HELP}");
        return Ok(0);
    }
    let check = args.flag(&["--check"]);
    let files = args.value(&["--files"]).map(PathBuf::from);
    if let Some(d) = &files {
        if !d.join("public/b").is_dir() {
            bail!("{} is no f0ck-rs folder (it has no public/b)", d.display());
        }
    }
    let mut old_names = HashMap::new();
    match layout(&st.db).await? {
        Layout::F0ckRs => {
            if !check && !args.flag(&["--yes", "-y"]) && !confirm("Turn this f0ck-rs database into f0ckm's? Its old tables are replaced; use a copy.") {
                return Ok(1);
            }
            let items = convert(st, check).await?;
            if check {
                if let Some(dir) = files {
                    tokio::task::spawn_blocking(move || check_files(&dir, &items)).await?;
                }
                println!("Nothing was changed (--check).");
                return Ok(0);
            }
            old_names = items.into_iter().filter(|i| i.old != i.dest).map(|i| (i.id, i.old)).collect();
            crate::migrations::mark_all_applied(&st.db, &st.cfg().base).await?;
            // Before the site starts, or its pages mix numbers and slugs until all have one
            crate::backfill_slugs(st).await;
        }
        Layout::F0ckm if files.is_some() && !check => println!("The database is f0ckm's already; only copying files."),
        Layout::F0ckm => bail!("the database is f0ckm's already"),
        Layout::Old => bail!("{OLD}"),
        Layout::Empty => bail!("the database is empty; load a pg_dump of the f0ck-rs site into it first"),
    }
    if let Some(from) = args.value(&["--keep-names-from"]) {
        keep_thumb_names(st, from).await?;
    }
    if let Some(dir) = files {
        crate::thumbs::init(st).await?;
        copy_files(st, &dir, &old_names).await?;
    }
    Ok(0)
}

/// Rows of the old tables next to those of the new ones.
const COUNTS: [(&str, &str, &str); 6] = [
    ("accounts", r#"f0ck_rs."user""#, r#"public."user" WHERE id IN (SELECT id FROM m_user)"#),
    ("items", "f0ck_rs.items", "public.items"),
    ("  of them deleted", "f0ck_rs.items WHERE NOT pg_temp.is_on(active::text)", "public.items WHERE is_deleted"),
    ("tags", "f0ck_rs.tags t WHERE slugify(t.tag) NOT IN ('sfw', 'nsfw', 'nsfp', 'nsfl')", "public.tags WHERE id > 4"),
    (
        "tags on items",
        "f0ck_rs.tags_assign a JOIN f0ck_rs.tags t ON t.id = a.tag_id JOIN f0ck_rs.items i ON i.id = a.item_id WHERE slugify(t.tag) NOT IN ('sfw', 'nsfw', 'nsfp', 'nsfl')",
        "public.tags_assign WHERE tag_id > 4",
    ),
    (
        "favorites",
        r#"(SELECT DISTINCT user_id, item_id FROM f0ck_rs.favorites) f JOIN f0ck_rs."user" u ON u.id = f.user_id JOIN f0ck_rs.items i ON i.id = f.item_id"#,
        "public.favorites",
    ),
];

async fn run_script(db: &mut PgConnection, text: String) -> Result<()> {
    // Scripts of this repository, no input in them
    sqlx::raw_sql(sqlx::AssertSqlSafe(text)).execute(db).await?;
    Ok(())
}

async fn count(db: &mut PgConnection, from: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {from}"))).fetch_one(db).await?)
}

/// Converts the database (or, with `check`, tries it and takes it back). Returns the names the
/// files of some items had, where they couldn't be kept.
async fn convert(st: &AppState, check: bool) -> Result<Vec<Item>> {
    let cfg = st.cfg();
    let schema = cfg.base.join("migrations/f0ckm_schema.sql");
    let schema = std::fs::read_to_string(&schema).with_context(|| format!("Cannot read {}", schema.display()))?;
    // A connection of its own: the log of slow statements would print whole scripts
    let mut conn = (*st.db.connect_options()).clone().disable_statement_logging().connect().await?;
    let mut tx = conn.begin().await?;

    // The old tables aside, extensions back: f0ckm's functions look for them in public
    run_script(
        &mut tx,
        r#"SET LOCAL client_min_messages = warning;
        DROP SCHEMA IF EXISTS f0ck_rs CASCADE;
        ALTER SCHEMA public RENAME TO f0ck_rs;
        CREATE SCHEMA public;
        DO $$ DECLARE e name; BEGIN
            FOR e IN SELECT extname FROM pg_extension x JOIN pg_namespace n ON n.oid = x.extnamespace WHERE n.nspname = 'f0ck_rs' LOOP
                EXECUTE format('ALTER EXTENSION %I SET SCHEMA public', e);
            END LOOP;
        END $$;
        -- tables of f0ck-rs that a database may not have (yet)
        CREATE TABLE IF NOT EXISTS f0ck_rs.user_alias (userid integer NOT NULL, alias varchar(70) NOT NULL);
        CREATE TABLE IF NOT EXISTS f0ck_rs.tags_nsfp (id integer NOT NULL);
        CREATE TABLE IF NOT EXISTS f0ck_rs.user_options (user_id integer NOT NULL, mode integer NOT NULL, theme varchar NOT NULL, fullscreen smallint NOT NULL, avatar integer NOT NULL);"#
            .into(),
    )
    .await
    .context("moving the f0ck-rs tables aside")?;
    run_script(&mut tx, schema).await.context("migrations/f0ckm_schema.sql")?;
    if count(&mut tx, r#"f0ck_rs."user""#).await? == 0 {
        bail!("the f0ck-rs database has no accounts");
    }
    // Site with nsfl: a tag of that name is the rating (see the script)
    let script = include_str!("import_f0ck_rs.sql").replace("/*nsfl*/false", if cfg.enable_nsfl() { "true" } else { "false" });
    run_script(&mut tx, script).await.context("copying the data")?;
    copy_options(st, &mut tx).await.context("copying the settings of the accounts")?;

    println!("{:<20}{:>10}{:>10}", "", "f0ck-rs", "f0ckm");
    let mut differ = Vec::new();
    for (what, old, new) in COUNTS {
        let (a, b) = (count(&mut tx, old).await?, count(&mut tx, new).await?);
        println!("{what:<20}{a:>10}{b:>10}");
        if a != b {
            differ.push(what.trim());
        }
    }
    let rated = [("sfw", 1), ("nsfw", 2), ("nsfl", 4)];
    for (what, id) in rated {
        let n = count(&mut tx, &format!("public.tags_assign WHERE tag_id = {id}")).await?;
        if n > 0 {
            println!("{:<30}{n:>10}", format!("rated {what}"));
        }
    }
    println!(
        "{:<30}{:>10}",
        "without a rating",
        count(&mut tx, "public.items i WHERE NOT EXISTS (SELECT 1 FROM tags_assign a WHERE a.item_id = i.id AND a.tag_id IN (1, 2, 4))").await?
    );

    let notes = sql!("SELECT what, item FROM f0ck_rs_note ORDER BY nr").fetch_all(&mut *tx).await?;
    if !notes.is_empty() {
        println!("\nNot the same as before:");
        for n in &notes {
            println!("  {}", n.string("what"));
        }
    }
    println!("\nEverybody has to log in again, with the password they have.");
    if !differ.is_empty() {
        bail!("not everything came over ({}); nothing was changed", differ.join(", "));
    }
    let items = sql!("SELECT id, live, old_dest, dest FROM m_item ORDER BY id").fetch_all(&mut *tx).await?;
    if check {
        tx.rollback().await?;
    } else {
        run_script(&mut tx, "DROP SCHEMA f0ck_rs CASCADE;".into()).await?;
        tx.commit().await?;
    }
    Ok(items.iter().map(|r| Item { id: r.i64("id").unwrap_or(0), live: r.bool("live"), old: r.string("old_dest"), dest: r.string("dest") }).collect())
}

/// An item's file in f0ck-rs and here.
struct Item {
    id: i64,
    live: bool,
    old: String,
    dest: String,
}

/// A name with a folder in it isn't followed out of the f0ck-rs folder.
fn plain(name: &str) -> bool {
    !name.is_empty() && name != ".." && !name.contains(['/', '\\'])
}

/// What of the items' files is in the f0ck-rs folder, and what isn't.
fn check_files(dir: &Path, items: &[Item]) -> Copied {
    let (mut files, mut thumbs) = (Copied::default(), 0);
    for i in items {
        let from = dir.join(if i.live { "public" } else { "deleted" });
        match std::fs::metadata(from.join("b").join(&i.old)) {
            Ok(m) if m.is_file() && plain(&i.old) => {
                files.there += 1;
                files.bytes += m.len();
            }
            _ => files.missing.push(i.id),
        }
        thumbs += usize::from(!from.join("t").join(format!("{}.webp", i.id)).is_file());
    }
    println!("\nFiles in the f0ck-rs folder: {} of {} items ({} MB)", files.there, items.len(), files.bytes / 1_048_576);
    print_missing(&files.missing);
    if thumbs > 0 {
        println!("  {thumbs} without a thumbnail (after the import: f0ckm regen --all --missing)");
    }
    files
}

fn print_missing(missing: &[i64]) {
    if !missing.is_empty() {
        let ids: Vec<String> = missing.iter().take(20).map(|i| i.to_string()).collect();
        println!("  missing in the f0ck-rs folder: {} item(s): {}{}", missing.len(), ids.join(", "), if missing.len() > 20 { ", ..." } else { "" });
    }
}

/// Themes of f0ck-rs, all of them here too.
const THEMES: [&str; 10] = ["f0ck", "p1nk", "orange", "atmos", "amoled", "paper", "term", "iced", "f0ck95", "f0ck95d"];

/// A row in user_options for everybody (what a new account gets, with the theme, mode and avatar from
/// f0ck-rs), and the tags that hide an item from guests.
async fn copy_options(st: &AppState, tx: &mut PgConnection) -> Result<()> {
    let cfg = st.cfg();
    let themes: Vec<String> = THEMES.iter().map(|t| t.to_string()).collect();
    sql!(
        r#"INSERT INTO public.user_options (user_id, mode, theme, fullscreen, avatar, avatar_file, use_new_layout, disable_autoplay, disable_swiping, use_alternative_infobox)
        SELECT u.id, CASE WHEN o.mode BETWEEN 0 AND 3 THEN o.mode ELSE 0 END, CASE WHEN o.theme = ANY("#,
        themes,
        ") THEN o.theme ELSE ",
        cfg.str_or("websrv.theme", "amoled").to_string(),
        " END, CASE WHEN pg_temp.is_on(o.fullscreen::text) THEN 1 ELSE 0 END, i.id, 'default.png', ",
        st.settings.default_layout() == "modern",
        ", ",
        cfg.is_false("websrv.enable_autoplay"),
        ", ",
        cfg.is_false("websrv.enable_swiping"),
        ", ",
        cfg.enabled("websrv.user_alternative_infobox"),
        r#" FROM public."user" u
        LEFT JOIN (SELECT DISTINCT ON (user_id) * FROM f0ck_rs.user_options ORDER BY user_id) o ON o.user_id = u.id
        LEFT JOIN public.items i ON i.id = o.avatar AND i.active"#
    )
    .execute(&mut *tx)
    .await?;

    let mut nsfp: Vec<i64> = cfg.nsfp();
    let ids: Vec<i32> =
        sql!("SELECT DISTINCT m.id FROM f0ck_rs.tags_nsfp n JOIN m_tag m ON m.old_id = n.id WHERE m.id <> 1 ORDER BY 1").fetch_scalar_list(&mut *tx).await?;
    nsfp.extend(ids.into_iter().map(i64::from));
    nsfp.sort_unstable();
    nsfp.dedup();
    sql!(
        "INSERT INTO public.site_settings (key, value) VALUES ('nsfp', ",
        serde_json::to_string(&nsfp)?,
        ") ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value"
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The thumbnails' names are made with a secret in the database (thumbs.rs). A repeated import takes
/// that of the database it replaces, so the files copied before keep their names.
async fn keep_thumb_names(st: &AppState, from: &str) -> Result<()> {
    let (host, port, user, password, _) = st.cfg().database_url_parts();
    let opts = sqlx::postgres::PgConnectOptions::new().host(&host).port(port).username(&user).password(&password).database(from);
    let other = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect_with(opts).await.with_context(|| format!("database {from}"))?;
    let has: bool = sqlx::query_scalar("SELECT to_regclass('public.site_settings') IS NOT NULL").fetch_one(&other).await?;
    let key: Option<String> = if has { sql!("SELECT value FROM site_settings WHERE key = ", crate::thumbs::SETTING).fetch_scalar(&other).await? } else { None };
    other.close().await;
    if let Some(key) = key {
        crate::settings::save(st, crate::thumbs::SETTING, &key).await?;
    }
    Ok(())
}

#[derive(Default)]
struct Copied {
    new: usize,
    there: usize,
    bytes: u64,
    missing: Vec<i64>,
    failed: usize,
}

/// Copies `from` to `to` unless a file of that size is there. Over a temporary name, so an
/// interrupted copy never looks like a whole file. What `to` has and `from` doesn't was moved here.
fn copy_one(from: &Path, to: &Path) -> std::io::Result<Option<u64>> {
    let size = match std::fs::metadata(from) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && to.is_file() => return Ok(None),
        Err(e) => return Err(e),
    };
    if std::fs::metadata(to).is_ok_and(|m| m.len() == size) {
        return Ok(None);
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let tmp = to.with_file_name(format!(".{name}.{}.tmp", crate::util::random_hex(4)));
    let done = std::fs::copy(from, &tmp).and_then(|_| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
        }
        std::fs::rename(&tmp, to)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map(|()| Some(size))
}

async fn copy_files(st: &AppState, dir: &Path, old_names: &HashMap<i64, String>) -> Result<()> {
    let rows = sql!("SELECT id, dest, mime, is_deleted FROM items WHERE is_purged IS NOT TRUE ORDER BY id").fetch_all(&st.db).await?;
    println!("\nBringing the files of {} items from {} (what is here already isn't copied)", rows.len(), dir.display());
    let items: Vec<(i64, String, String, bool, bool)> = rows
        .iter()
        .map(|r| {
            let (id, dest) = (r.i64("id").unwrap_or(0), r.string("dest"));
            let old = old_names.get(&id).cloned().unwrap_or_else(|| dest.clone());
            (id, dest, old, r.string("mime").starts_with("audio/"), r.bool("is_deleted"))
        })
        .collect();
    let (dir, paths) = (dir.to_path_buf(), st.cfg().paths.clone());
    let (files, thumbs, covers) = tokio::task::spawn_blocking(move || -> Result<_> {
        let trash = &paths.deleted;
        for d in [&paths.b, &paths.t, &paths.ca, &trash.join("b"), &trash.join("t"), &trash.join("ca")] {
            std::fs::create_dir_all(d).with_context(|| format!("Cannot create {}", d.display()))?;
        }
        let (mut files, mut thumbs, mut covers) = (Copied::default(), Copied::default(), Vec::new());
        let total = items.len();
        for (n, (id, dest, old, audio, deleted)) in items.into_iter().enumerate() {
            let (from, b, t, ca) = if deleted {
                (dir.join("deleted"), trash.join("b"), trash.join("t"), trash.join("ca"))
            } else {
                (dir.join("public"), paths.b.clone(), paths.t.clone(), paths.ca.clone())
            };
            let webp = format!("{id}.webp");
            let one = |c: &mut Copied, src: PathBuf, to: PathBuf| match copy_one(&src, &to) {
                Ok(Some(bytes)) => {
                    c.new += 1;
                    c.bytes += bytes;
                    true
                }
                Ok(None) => {
                    c.there += 1;
                    true
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    c.missing.push(id);
                    false
                }
                Err(e) => {
                    c.failed += 1;
                    if c.failed <= 5 {
                        eprintln!("  {}: {e}", src.display());
                    }
                    false
                }
            };
            if plain(&old) {
                // Moved here by hand or by install.sh, it still has the old name
                let (src, moved, to) = (from.join("b").join(&old), b.join(&old), b.join(&dest));
                if old != dest && !src.exists() && !to.exists() && moved.is_file() {
                    std::fs::rename(&moved, &to).with_context(|| format!("Cannot rename {}", moved.display()))?;
                }
                one(&mut files, src, to);
            } else {
                files.missing.push(id);
            }
            one(&mut thumbs, from.join("t").join(&webp), t.join(crate::thumbs::file(id)));
            // No cover is normal: the song has none
            if audio && one(&mut Copied::default(), from.join("ca").join(&webp), ca.join(crate::thumbs::file(id))) {
                covers.push(id as i32);
            }
            if (n + 1) % 5000 == 0 {
                println!("  {} of {total}", n + 1);
            }
        }
        Ok((files, thumbs, covers))
    })
    .await??;
    sql!("UPDATE items SET has_coverart = true WHERE id = ANY(", covers, ")").execute(&st.db).await?;

    for (what, c) in [("files", &files), ("thumbnails", &thumbs)] {
        println!("{what}: {} copied ({} MB), {} already here, {} missing, {} failed", c.new, c.bytes / 1_048_576, c.there, c.missing.len(), c.failed);
        print_missing(&c.missing);
    }
    if files.failed + thumbs.failed > 0 {
        bail!("{} file(s) couldn't be copied (disk full, or not readable?); run it again, what is here stays", files.failed + thumbs.failed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    /// Tables as f0ck-rs makes them (its entities on Postgres), with what real data has: tags on the
    /// rating ids, names twice, copies, deleted items, leftovers of deleted accounts and items.
    const F0CK_RS: &str = include_str!("../../tests/data/f0ck_rs.sql");

    async fn load(db: &PgPool) {
        sqlx::raw_sql(F0CK_RS).execute(db).await.unwrap();
        // "secret" as f0ck-rs hashes it
        let salt = "0123456789abcdef0123456789abcdef";
        let mut key = [0u8; 64];
        scrypt::scrypt(b"secret", salt.as_bytes(), &scrypt::Params::new(14, 8, 1).unwrap(), &mut key).unwrap();
        sqlx::query(r#"UPDATE "user" SET password = $1 WHERE id = 1"#).bind(format!("$f0ck${salt}:{}", hex::encode(key))).execute(db).await.unwrap();
    }

    async fn list(db: &PgPool, q: &'static str) -> Vec<String> {
        sqlx::query_scalar(q).fetch_all(db).await.unwrap()
    }

    fn args(a: &[&str]) -> Args {
        let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        Args::parse(&a, &["--check", "--yes"], &["--files", "--keep-names-from"]).unwrap()
    }

    #[tokio::test]
    async fn a_f0ck_rs_site_comes_over() {
        let Some(b) = crate::testdb::blank().await else { return };
        load(&b.db).await;
        sqlx::raw_sql("UPDATE items SET mode_tag = 1 WHERE id = 4").execute(&b.db).await.unwrap();
        let st = crate::testdb::state_for(&b.db);
        let root = std::env::temp_dir().join(format!("f0ckm-f0ckrs-{}", crate::util::random_hex(6)));
        let (old, here) = (root.join("old"), root.join("here"));
        for (f, text) in [
            ("public/b/one.png", "one"),
            ("public/b/song.mp3", "song"),
            ("public/b/not in the database.png", "x"),
            ("public/t/1.webp", "t1"),
            ("public/t/3.webp", "t3"),
            ("public/ca/3.webp", "ca3"),
            ("deleted/b/gone.png", "gone"),
            ("deleted/t/2.webp", "t2"),
        ] {
            std::fs::create_dir_all(old.join(f).parent().unwrap()).unwrap();
            std::fs::write(old.join(f), text).unwrap();
        }
        let mut cfg = (*st.cfg()).clone();
        for (d, name) in [(&mut cfg.paths.b, "b"), (&mut cfg.paths.t, "t"), (&mut cfg.paths.ca, "ca"), (&mut cfg.paths.deleted, "deleted")] {
            *d = here.join(name);
        }
        st.cfg.store(std::sync::Arc::new(cfg));

        let item = |id, live, old: &str| Item { id, live, old: old.into(), dest: old.into() };
        let seen = check_files(&old, &[item(1, true, "one.png"), item(2, false, "gone.png"), item(4, true, "../four.png"), item(9, true, "nine.webm")]);
        assert_eq!((seen.there, seen.missing), (2, vec![4, 9]));

        // The server doesn't start on it, and a check changes nothing
        assert_eq!(layout(&b.db).await.unwrap(), Layout::F0ckRs);
        assert!(crate::prepare_db(&st).await.is_err());
        assert_eq!(run(&st, &args(&["--check", "--files", &old.to_string_lossy()])).await.unwrap(), 0);
        assert_eq!(layout(&b.db).await.unwrap(), Layout::F0ckRs);

        let dir = old.to_string_lossy().into_owned();
        assert_eq!(run(&st, &args(&["--yes", "--files", &dir])).await.unwrap(), 0);
        assert_eq!(layout(&b.db).await.unwrap(), Layout::F0ckm);
        crate::prepare_db(&st).await.unwrap();
        crate::cli::seed(&st).await.unwrap();

        assert_eq!(
            list(
                &b.db,
                r#"SELECT concat_ws(' ', id, login, "user", admin, to_char(created_at, 'YYYY-MM-DD')) FROM "user" WHERE login <> 'deleted_user' ORDER BY id"#
            )
            .await,
            ["1 alice Alice t 2020-09-13", "2 bob Bob f 2020-09-13", "5 bob_5 bob_5 f 2020-09-13"]
        );
        let hash: String = sqlx::query_scalar(r#"SELECT password FROM "user" WHERE id = 1"#).fetch_one(&b.db).await.unwrap();
        assert!(crate::util::verify_password("secret".into(), hash).await);
        assert_eq!(
            list(&b.db, "SELECT concat_ws(' ', id, dest, checksum, username, active, is_deleted, has_coverart) FROM items ORDER BY id").await,
            [
                "1 one.png c1 Alice t f f",
                "2 gone.png c1_bypass_2 Bob f t f",
                "3 song.mp3 c3 Alice t f t",
                "4 f0ck_4.png c4 nobody t f f",
                "9 nine.webm c9 Bob t f f"
            ]
        );
        // The ratings, and "music" (id 1 there) and "cat" (id 2) under new ids. What a gone account tagged
        // and the rating of an upload without an account are the system account's (6), not some user's
        assert_eq!(
            list(&b.db, "SELECT a.item_id || ' ' || t.tag || ' ' || a.user_id FROM tags_assign a JOIN tags t ON t.id = a.tag_id ORDER BY a.item_id, t.tag")
                .await,
            ["1 cat 2", "1 music 1", "1 sfw 1", "2 nsfw 2", "3 music 6", "3 sfw 1", "4 sfw 6", "9 gore 2", "9 nsfw 2"]
        );
        let ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM tags ORDER BY id").fetch_all(&b.db).await.unwrap();
        assert_eq!(ids, [1, 2, 3, 4, 7, 9, 10]);
        assert_eq!(list(&b.db, "SELECT value FROM site_settings WHERE key = 'nsfp'").await, ["[2,3,4,7]"]);
        assert_eq!(list(&b.db, "SELECT user_id || ' ' || item_id FROM favorites ORDER BY 1").await, ["1 3", "2 1"]);
        assert_eq!(
            list(&b.db, "SELECT concat_ws(' ', user_id, mode, theme, coalesce(avatar::text, '-')) FROM user_options ORDER BY user_id").await,
            ["1 3 p1nk 1", "2 0 amoled -", "5 0 amoled -", "6 0 amoled -"]
        );
        assert_eq!(list(&b.db, "SELECT userid || ' ' || type || ' ' || alias FROM user_alias").await, ["1 telegram 12345"]);
        assert_eq!(list(&b.db, "SELECT nspname::text FROM pg_namespace WHERE nspname = 'f0ck_rs'").await, [""; 0]);
        let slugs: Vec<i64> = sqlx::query_scalar("SELECT count(DISTINCT slug) FROM items WHERE length(slug) = 11").fetch_all(&b.db).await.unwrap();
        assert_eq!(slugs, [5], "every item has its slug before the site starts");
        // The next upload and tag don't run into an old id
        let next: Vec<i64> =
            sqlx::query_scalar("SELECT nextval('items_id_seq') UNION ALL SELECT nextval('tags_id_seq') UNION ALL SELECT nextval('user_id_seq')")
                .fetch_all(&b.db)
                .await
                .unwrap();
        assert_eq!(next, [10, 11, 7]);

        let read = |p: String| std::fs::read_to_string(here.join(p)).unwrap_or_default();
        let name = crate::thumbs::file;
        assert_eq!([read("b/one.png".into()), read("b/song.mp3".into()), read("deleted/b/gone.png".into())], ["one", "song", "gone"]);
        assert_eq!([read(format!("t/{}", name(1))), read(format!("deleted/t/{}", name(2))), read(format!("ca/{}", name(3)))], ["t1", "t2", "ca3"]);
        assert_eq!(std::fs::read_dir(here.join("b")).unwrap().count(), 2, "only files of items");

        // Again: brings what was missing
        std::fs::write(old.join("public/b/nine.webm"), "nine").unwrap();
        assert_eq!(run(&st, &args(&["--files", &dir])).await.unwrap(), 0);
        assert_eq!(read("b/nine.webm".into()), "nine");
        assert!(run(&st, &args(&["--yes"])).await.is_err(), "not twice");
        std::fs::remove_dir_all(&root).unwrap();
        b.finish().await;
    }

    /// Files moved into f0ckm's folders before the import are found there, also one whose name changes.
    #[tokio::test]
    async fn moved_files_are_found() {
        let Some(b) = crate::testdb::blank().await else { return };
        load(&b.db).await;
        sqlx::raw_sql("UPDATE items SET dest = 'bad name.webm' WHERE id = 9").execute(&b.db).await.unwrap();
        let st = crate::testdb::state_for(&b.db);
        let root = std::env::temp_dir().join(format!("f0ckm-f0ckrs-{}", crate::util::random_hex(6)));
        let (old, here) = (root.join("old"), root.join("here"));
        for d in [old.join("public/b"), here.join("b"), here.join("deleted/b")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in ["b/one.png", "b/bad name.webm", "deleted/b/gone.png"] {
            std::fs::write(here.join(f), f).unwrap();
        }
        let mut cfg = (*st.cfg()).clone();
        for (d, name) in [(&mut cfg.paths.b, "b"), (&mut cfg.paths.t, "t"), (&mut cfg.paths.ca, "ca"), (&mut cfg.paths.deleted, "deleted")] {
            *d = here.join(name);
        }
        st.cfg.store(std::sync::Arc::new(cfg));

        assert_eq!(run(&st, &args(&["--yes", "--files", &old.to_string_lossy()])).await.unwrap(), 0);
        let read = |p: &str| std::fs::read_to_string(here.join(p)).unwrap_or_default();
        assert_eq!([read("b/one.png"), read("b/f0ck_9.webm"), read("deleted/b/gone.png")], ["b/one.png", "b/bad name.webm", "deleted/b/gone.png"]);
        assert!(!here.join("b/bad name.webm").exists());
        std::fs::remove_dir_all(&root).unwrap();
        b.finish().await;
    }

    /// Before `f0ckctl db migrate` there is no rating column: refused, and left alone.
    #[tokio::test]
    async fn an_older_f0ck_is_refused() {
        let Some(b) = crate::testdb::blank().await else { return };
        load(&b.db).await;
        sqlx::raw_sql("ALTER TABLE items DROP COLUMN mode_tag").execute(&b.db).await.unwrap();
        let st = crate::testdb::state_for(&b.db);
        assert_eq!(layout(&b.db).await.unwrap(), Layout::Old);
        assert!(run(&st, &args(&["--yes"])).await.is_err() && crate::prepare_db(&st).await.is_err());
        assert_eq!(layout(&b.db).await.unwrap(), Layout::Old);
        b.finish().await;
    }
}
