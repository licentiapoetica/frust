//! `f0ckm sizes`: fill in the missing widths and heights of images and videos (`items`, `album_items`).
//! They are read from the files; for mirrored items whose file isn't kept here, from the beginning of the remote's file.

use super::{Args, maintenance::locate};
use crate::db::RowExt;
use crate::media::queue;
use crate::sql;
use crate::state::AppState;
use anyhow::Result;
use futures::StreamExt;

/// Files read at once (crate::proc has the last word on how many tools run)
const AT_ONCE: usize = 12;
/// The remote is somebody's site: a few requests at a time
const AT_ONCE_REMOTE: usize = 6;
/// Failures in a row after which the remote is left alone
const GIVE_UP: usize = 20;

struct Mirrored {
    id: i32,
    base: String,
    name: String,
    mime: String,
}

pub async fn run(st: &AppState, args: &Args) -> Result<i32> {
    let (dry, all) = (args.flag(&["--dry-run"]), args.flag(&["--all"]));
    if dry {
        println!("Dry run: nothing is written.");
    }
    let limit = match args.value(&["--limit"]) {
        Some(v) => v.parse::<usize>().map_err(|_| anyhow::anyhow!("--limit needs a number"))?,
        None => usize::MAX,
    };
    let mut mirrored: Vec<Mirrored> = vec![];
    let (mut done, mut missing, mut unreadable, mut failed) = (0usize, 0usize, 0usize, 0usize);

    for table in ["items", "album_items"] {
        let mut q = sql!("SELECT t.id::bigint AS id, t.dest, t.mime, t.width, t.height");
        q.push(if table == "items" {
            ", r.source, r.remote_dest FROM items t LEFT JOIN remote_items r ON r.item_id = t.id AND r.gone_at IS NULL"
        } else {
            " FROM album_items t"
        });
        q.push(" WHERE (t.mime LIKE 'image/%' OR (t.mime LIKE 'video/%' AND t.mime <> 'video/youtube'))");
        if !all {
            q.push(" AND (coalesce(t.width, 0) <= 0 OR coalesce(t.height, 0) <= 0)");
        }
        q.push(" ORDER BY t.id DESC");
        let mut rows = q.fetch_all(&st.db).await?;
        rows.truncate(limit);

        let mut files = vec![];
        for r in &rows {
            let Some(id) = r.i64("id").and_then(|i| i32::try_from(i).ok()) else { continue };
            let old = (r.i64("width").unwrap_or(0) as i32, r.i64("height").unwrap_or(0) as i32);
            if let Some(path) = locate(st, &r.string("dest")) {
                files.push((id, path, r.string("mime"), old));
            } else if !r.string("source").is_empty() {
                // --all: a size that is there already isn't worth asking the remote
                if old.0 <= 0 || old.1 <= 0 {
                    mirrored.push(Mirrored { id, base: r.string("source"), name: r.string("remote_dest"), mime: r.string("mime") });
                }
            } else {
                missing += 1;
            }
        }
        println!("{table}: {} to look at, {} of them with the file here", rows.len(), files.len());

        let total = files.len();
        let mut sizes = futures::stream::iter(files)
            .map(|(id, path, mime, old)| async move { (id, path.display().to_string(), old, queue::dimensions(&path, &mime).await) })
            .buffer_unordered(AT_ONCE);
        let (mut read, mut batch) = (0usize, vec![]);
        while let Some((id, path, old, size)) = sizes.next().await {
            read += 1;
            match size {
                Some(s) if s != old => batch.push((id, s.0, s.1)),
                Some(_) => {}
                None => {
                    eprintln!("[UNREADABLE] {table} {id}: {path}");
                    unreadable += 1;
                }
            }
            if batch.len() >= 200 || read == total {
                done += store(st, table, std::mem::take(&mut batch), dry).await?;
            }
            if read.is_multiple_of(1000) {
                println!("  {read}/{total} files read");
            }
        }
    }

    if !mirrored.is_empty() && crate::remote::settings(&st.cfg()).is_none() {
        println!("{} mirrored item(s) without their file here: remote.enabled is off in config.yaml, skipped", mirrored.len());
        missing += mirrored.len();
        mirrored.clear();
    }
    if !mirrored.is_empty() {
        let total = mirrored.len();
        println!("{total} mirrored item(s) without their file here: reading the beginning of each from the remote, newest first");
        println!("(Ctrl-C stops; run it again to go on)");
        let started = std::time::Instant::now();
        let mut sizes = futures::stream::iter(mirrored)
            .map(|m| async move { (m.id, m.name.clone(), crate::remote::size_of_file(st, &m.base, &m.name, &m.mime).await) })
            .buffer_unordered(AT_ONCE_REMOTE);
        let (mut asked, mut in_a_row, mut batch) = (0usize, 0usize, vec![]);
        while let Some((id, name, size)) = sizes.next().await {
            asked += 1;
            match size {
                Ok(Some((w, h))) => {
                    in_a_row = 0;
                    batch.push((id, w, h));
                }
                Ok(None) => {
                    in_a_row = 0;
                    eprintln!("[UNREADABLE] items {id}: {name}");
                    unreadable += 1;
                }
                Err(e) => {
                    in_a_row += 1;
                    failed += 1;
                    eprintln!("[FAILED] items {id}: {e:#}");
                }
            }
            let stopped = in_a_row >= GIVE_UP;
            if batch.len() >= 100 || asked == total || stopped {
                done += store(st, "items", std::mem::take(&mut batch), dry).await?;
            }
            if stopped {
                eprintln!("error: {GIVE_UP} failures in a row, stopping");
                break;
            }
            if asked.is_multiple_of(500) {
                let left = started.elapsed().as_secs_f64() / asked as f64 * (total - asked) as f64 / 60.0;
                println!("  {asked}/{total}, about {} min left", left.ceil());
            }
        }
    }

    println!("\n{} {done} size(s). File missing: {missing}, unreadable: {unreadable}, failed: {failed}.", if dry { "Would store" } else { "Stored" });
    if failed > 0 {
        println!("Run it again to go on with what is still missing.");
    }
    Ok(if failed > 0 { 1 } else { 0 })
}

/// Write `(id, width, height)`s; how many.
async fn store(st: &AppState, table: &str, sizes: Vec<(i32, i32, i32)>, dry: bool) -> Result<usize> {
    if dry || sizes.is_empty() {
        return Ok(sizes.len());
    }
    let (ids, (w, h)): (Vec<i32>, (Vec<i32>, Vec<i32>)) = sizes.into_iter().map(|(id, w, h)| (id, (w, h))).unzip();
    let mut q = sql!("UPDATE ");
    q.push(table).push(" t SET width = n.w, height = n.h FROM unnest(").bind(ids).push("::int[], ").bind(w).push("::int[], ").bind(h);
    q.push("::int[]) AS n(id, w, h) WHERE t.id = n.id");
    Ok(q.execute(&st.db).await? as usize)
}
