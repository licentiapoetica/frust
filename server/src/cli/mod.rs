//! Command-line tools of the `f0ckm` binary (`f0ckm <command> ...`), replacing the Node scripts in
//! `scripts/*.mjs` and `debug/*.mjs`. They reuse the server modules (media queue, settings, …) and
//! read `config.yaml` and the environment (`DB_HOST`, `STORAGE_DIR`, …) exactly like the server.

pub mod build_css;
mod import;
pub mod import_f0ck_rs;
mod maintenance;
mod previews;
mod regen;
mod setup;
mod sizes;
mod users;

#[cfg(test)]
pub(crate) use setup::{OPTIONS as SETUP_OPTIONS, run_with as setup_for_test};
#[cfg(test)]
pub(crate) use users::admin_passkey_reset;
pub use users::seed;

use crate::config::Config;
use crate::state::AppState;
use anyhow::{Result, bail};
use std::path::Path;
use std::sync::Arc;

const HELP: &str = "\
f0ckm — run without a command (or with `serve`) to start the web server.

Setup:
  seed                                      Default site settings and the rating tags (sfw, nsfw, nsfp, nsfl)
  create-admin <user> [<password>]          Create an admin (the first one gets id 1) or reset an existing one
  setup                                     Ask for the site's frontend and, for the imageboard (chan), the
                                            captcha and a first board. Without questions:
        --frontend <name> [--captcha puzzles|letters|off]
        [--board <address> [--board-name <name>] [--board-access everyone|accounts|members|staff]
                           [--board-rating sfw|nsfw]]
  users list                                List accounts
  users create <user> [<password>] [--admin] [--mod]
  users passwd <user> [<password>]          Set a new password
  users unban-inactive [--dry-run]          Lift the bans of the inactivity ban (Site settings → Registration)
  admin-passkey-reset <user> [--yes]        An admin lost their passkeys: remove them all and end the
                                            account's sessions (new ones are added with the password)
  hash-password [<password>]                Print an Argon2id hash

Media:
  import [options]                          Bulk import files from f0ckm-data/import (`import --help`)
  import-f0ck-rs [--check] [--files <dir>]  Turn a loaded f0ck-rs database dump into f0ckm's and copy its files
                                            (`import-f0ck-rs --help`; ./install.sh --import-db does it)
  regen <ids...> | --all | --audio | --pdf | --youtube
        [--blur] [--missing] [--from <id>] [--resume]
                                            Regenerate thumbnails, cover art and blurred thumbnails
  rehash [--phash] [--dry-run]              Recompute checksums/sizes (--phash: fill missing perceptual hashes)
  sizes [--all] [--limit <n>] [--dry-run]   Fill in missing widths/heights of images and videos from their
                                            files; of mirrored items only the beginning is fetched
                                            (--all: also read the files here again that have a size)
  previews [--mirrored] [--limit <n>] [--dry-run]
                                            Make the missing small previews (whole picture, sharp and
                                            blurred) of images and videos. --mirrored: also of items
                                            whose file has to be fetched from the remote (all pictures!)
  find-duplicates                           List visual duplicates by perceptual hash
  autotag <from_id> [<to_id>] [--dry-run]   Rate untagged images sfw/nsfw via the configured NSFW APIs
  clean [--dry-run] [--yes]                 Find missing media and delete unreferenced files
  clean-trash [--dry-run] [--yes]           Files of deleted items that are still public (albums deleted
                                            before 2026-12): move them to the trash, delete purged items'
                                            Also files in comments whose comment is gone

Remote source (config.yaml `remote:`, a f0ck-rs site seen through your account there):
  remote-sync [--full] [--limit <n>] [--thumbs]
                                            Mirror its items, tags, uploaders and favs (no media:
                                            streamed when viewed, or kept with remote.store_media;
                                            --thumbs: with store_media, fetch thumbnails now;
                                            --full: refresh every mirrored item, not only new ones).
                                            Items deleted there go to the trash here
  remote-sync --watch [--every <seconds>]   Sync, then keep watching for new remote items and mirror
                                            them as they come (every remote.watch seconds, else 30;
                                            Ctrl-C stops); also hides what is deleted
                                            there and brings tags up to date
  remote-sync --purge [--yes]               Start over: delete every mirrored item, its files and the
                                            accounts made for remote users
  remote-sync --prune [--yes]               Delete mirrored items of kinds no longer in remote.types

Config:
  config-update [--from <file>|-] [--dry-run]
                                            Add settings missing from config.yaml, with their comments,
                                            from config_example.yaml (or <file>, - = stdin)

Build / development:
  build-css [--check]                       Build public/s/css/bundle.css (also done at server start)
  check-templates                           Compile every template in views/
  check-frontends                           Check the alternative frontends against views/frontends/README.md

Passwords left out on the command line are read from stdin. Environment: STORAGE_DIR, DB_HOST,
DB_PORT, DB_USER, DB_PASS, DB_NAME, F0CKM_BASE (project root, default: current directory).";

#[cfg(test)]
pub(crate) async fn sizes_for_test(st: &AppState, args: &[&str]) -> i32 {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    sizes::run(st, &Args::parse(&args, &["--all", "--dry-run"], &["--limit"]).unwrap()).await.unwrap()
}

#[cfg(test)]
pub(crate) async fn clean_trash_for_test(st: &AppState, args: &[&str]) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    maintenance::clean_trash(st, &Args::parse(&args, &["--dry-run", "--yes"], &[]).unwrap()).await.unwrap();
}

/// Runs a command; returns the process exit code.
pub async fn run(base: &Path, args: &[String]) -> i32 {
    let (cmd, rest) = (args[0].as_str(), &args[1..]);
    match dispatch(base, cmd, rest).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}

async fn dispatch(base: &Path, cmd: &str, args: &[String]) -> Result<i32> {
    match cmd {
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            return Ok(0);
        }
        "build-css" => return build_css::run(base, &Args::parse(args, &["--check"], &[])?),
        "config-update" => return config_update(base, &Args::parse(args, &["--dry-run"], &["--from"])?),
        "hash-password" => return users::hash_password(&Args::parse(args, &[], &[])?).await,
        "check-templates" => {
            let i18n = Arc::new(crate::i18n::I18n::new(crate::locales_dir(base)));
            let tpl = crate::tpl::Templates::new(base.join("views"), i18n);
            let errors = tpl.check_all(&base.join("views"));
            for (f, e) in &errors {
                println!("{f}: {e}");
            }
            println!("{} template(s) with errors", errors.len());
            return Ok(if errors.is_empty() { 0 } else { 1 });
        }
        "check-frontends" => {
            let problems = crate::tpl::check_frontends(&base.join("views"), &base.join("public"));
            for p in &problems {
                println!("{p}");
            }
            println!("{} problem(s); shared pages: {}", problems.len(), crate::tpl::shared_views(&base.join("views")).len());
            return Ok(if problems.is_empty() { 0 } else { 1 });
        }
        _ => {}
    }

    // Everything else needs the config and the database.
    let known = [
        "seed",
        "create-admin",
        "setup",
        "admin-passkey-reset",
        "users",
        "import",
        "import-f0ck-rs",
        "regen",
        "rehash",
        "sizes",
        "previews",
        "find-duplicates",
        "autotag",
        "clean",
        "clean-trash",
        "remote-sync",
    ];
    if !known.contains(&cmd) {
        eprintln!("Unknown command: {cmd}\n\n{HELP}");
        return Ok(2);
    }
    let st = state(base).await?;
    // Say which database this runs against, so a missing DB_NAME doesn't go unnoticed
    if let Ok(Some(row)) = crate::sql!("select current_database() as db").fetch_optional(&st.db).await {
        use crate::db::RowExt;
        eprintln!("[database: {}]", row.string("db"));
    }
    if cmd == "import-f0ck-rs" {
        // The database isn't f0ckm's yet: nothing below works on it
        let a = Args::parse(args, &["--check", "--yes", "-y", "--help", "-h"], &["--files", "--keep-names-from"])?;
        let code = import_f0ck_rs::run(&st, &a).await?;
        return if code == 0 && !a.flag(&["--check", "--help", "-h"]) { users::seed(&st).await } else { Ok(code) };
    }
    if matches!(cmd, "seed" | "create-admin" | "setup") {
        // Fresh setups: create the schema on an empty database first, like the server does at boot
        crate::prepare_db(&st).await?;
    }
    crate::settings::load_from_db(&st).await;
    crate::thumbs::init(&st).await?;
    match cmd {
        "seed" => users::seed(&st).await,
        "create-admin" => users::create_admin(&st, &Args::parse(args, &[], &[])?).await,
        "setup" => setup::run(&st, &Args::parse(args, &[], &setup::OPTIONS)?).await,
        "admin-passkey-reset" => users::admin_passkey_reset(&st, &Args::parse(args, &["--yes", "-y"], &[])?).await,
        "users" => users::users(&st, args).await,
        "import" => import::run(&st, args).await,
        "regen" => regen::run(&st, &Args::parse(args, &["--all", "--audio", "--pdf", "--youtube", "--blur", "--missing", "--resume"], &["--from"])?).await,
        "rehash" => maintenance::rehash(&st, &Args::parse(args, &["--phash", "--dry-run"], &[])?).await,
        "previews" => previews::run(&st, &Args::parse(args, &["--mirrored", "--dry-run"], &["--limit"])?).await,
        "sizes" => sizes::run(&st, &Args::parse(args, &["--all", "--dry-run"], &["--limit"])?).await,
        "find-duplicates" => maintenance::find_duplicates(&st).await,
        "autotag" => maintenance::autotag(&st, &Args::parse(args, &["--dry-run"], &[])?).await,
        "clean" => maintenance::clean(&st, &Args::parse(args, &["--dry-run", "--yes", "-y"], &[])?).await,
        "clean-trash" => maintenance::clean_trash(&st, &Args::parse(args, &["--dry-run", "--yes", "-y"], &[])?).await,
        "remote-sync" => {
            remote_sync(&st, &Args::parse(args, &["--full", "--thumbs", "--purge", "--prune", "--yes", "-y", "--watch"], &["--limit", "--every"])?).await
        }
        _ => unreachable!(),
    }
}

/// `config-update`: add the settings config.yaml is missing from the example config.
fn config_update(base: &Path, args: &Args) -> Result<i32> {
    use anyhow::Context;
    let from = args.value(&["--from"]).map(str::to_string).unwrap_or_else(|| base.join("config_example.yaml").to_string_lossy().into_owned());
    let link = base.join("config.yaml");
    let path = std::fs::canonicalize(&link).unwrap_or(link);
    let text = std::fs::read_to_string(&path).with_context(|| format!("Cannot read {}", path.display()))?;
    // Exit code 2: the server can't load this file either (install.sh stops on it)
    if let Err(e) = crate::config_write::parse_yaml(&text) {
        eprintln!("error: config.yaml is not valid YAML: {e}");
        if text.contains('\t') {
            eprintln!("       YAML indentation must use spaces; tabs are on line(s): {}", tab_lines(&text));
        }
        return Ok(2);
    }
    let example = if from == "-" {
        std::io::read_to_string(std::io::stdin()).context("Cannot read the example config from stdin")?
    } else {
        std::fs::read_to_string(&from).with_context(|| format!("Cannot read {from}"))?
    };
    let (out, added) = crate::config_write::add_missing(&text, &example)?;
    if added.is_empty() {
        println!("config.yaml has every setting of the example config");
        return Ok(0);
    }
    if !args.flag(&["--dry-run"]) {
        crate::config_write::replace_file(&path, &out)?;
    }
    println!("{} {} setting(s) to config.yaml:", if args.flag(&["--dry-run"]) { "Would add" } else { "Added" }, added.len());
    for k in &added {
        println!("  {k}");
    }
    Ok(0)
}

/// `f0ckm remote-sync`: mirror the remote f0ck of config.yaml `remote:` (see crate::remote).
async fn remote_sync(st: &crate::state::AppState, a: &Args) -> Result<i32> {
    let Some(rc) = crate::remote::settings(&st.cfg()) else {
        eprintln!("No remote source: set remote.enabled, remote.url and remote.token (or remote.username and remote.password) in config.yaml");
        return Ok(1);
    };
    // Make sure remote_items exists (the server adds it at boot)
    crate::prepare_db(st).await?;
    if a.flag(&["--purge"]) {
        let items = crate::remote::mirrored_count(st, &rc.base).await?;
        let accounts = crate::remote::purge_accounts(st, &rc.base).await?;
        let names: Vec<&str> = accounts.iter().map(|(_, n)| n.as_str()).collect();
        println!("Mirrored from {}: {items} item(s); accounts made for remote users: {}", rc.base, accounts.len());
        if !names.is_empty() {
            println!("  {}", names.join(", "));
        }
        if !a.flag(&["--yes", "-y"]) && !confirm("Delete these items, their files and these accounts?") {
            return Ok(1);
        }
        let (n, u) = crate::remote::purge(st, &rc.base).await?;
        println!("Deleted {n} mirrored item(s) and {u} account(s). `f0ckm remote-sync` starts from scratch now.");
        return Ok(0);
    }
    if a.flag(&["--prune"]) {
        if rc.types.is_empty() {
            println!("remote.types is empty (every kind is synced): nothing to prune.");
            return Ok(0);
        }
        let n = crate::remote::prune_count(st, &rc).await?;
        println!("Mirrored items that aren't {}: {n}", rc.types.join(" / "));
        if n == 0 || (!a.flag(&["--yes", "-y"]) && !confirm("Delete them and their files?")) {
            return Ok(if n == 0 { 0 } else { 1 });
        }
        let (items, accounts) = crate::remote::prune(st, &rc).await?;
        println!("Deleted {items} item(s) and {accounts} account(s) left without anything.");
        return Ok(0);
    }
    let limit = match a.value(&["--limit"]) {
        Some(v) => Some(v.parse::<usize>().map_err(|_| anyhow::anyhow!("--limit needs a number"))?),
        None => None,
    };
    let (user, total) = crate::remote::whoami(&rc).await?;
    println!("Logged in to {} as {user}: {total} item(s) visible (mode {}).", rc.base, rc.mode);
    println!(
        "Syncing: {}{}",
        if rc.types.is_empty() { "every kind".to_string() } else { rc.types.join(", ") },
        if rc.redact_src { ", without source URLs" } else { "" }
    );
    let opts = crate::remote::SyncOpts { full: a.flag(&["--full"]), limit, thumbs: a.flag(&["--thumbs"]), announce: false, verbose: true };
    let r = crate::remote::sync(st, &rc, &opts).await?;
    println!("Done: {} new, {} updated, {} failed (remote total {}).", r.added, r.updated, r.failed, r.remote_total);
    if r.gone + r.back > 0 {
        println!("Deleted there, now in the trash here: {}. Restored there, shown here again: {}.", r.gone, r.back);
    }
    if a.flag(&["--watch"]) {
        return remote_watch(st, &rc, a).await;
    }
    Ok(if r.failed > 0 { 1 } else { 0 })
}

/// `f0ckm remote-sync --watch`: check the remote for new items until stopped. New items are
/// announced live, so a running server shows them like uploads.
async fn remote_watch(st: &crate::state::AppState, rc: &crate::remote::RemoteCfg, a: &Args) -> Result<i32> {
    let every = match a.value(&["--every"]) {
        Some(v) => v.parse::<u64>().map_err(|_| anyhow::anyhow!("--every needs a number of seconds"))?,
        None => Some(rc.watch).filter(|w| *w > 0).unwrap_or(30),
    }
    .max(crate::remote::WATCH_MIN_SECS);
    println!("Watching for new items every {every}s (Ctrl-C stops).");
    let mut watcher = crate::remote::Watcher::default();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(every)).await;
        match watcher.check(st, rc, true).await {
            Ok(0) => {}
            Ok(n) => println!("[REMOTE] {n} new"),
            Err(e) => eprintln!("[REMOTE] check failed: {e:#}"),
        }
        match watcher.check_gone(st, rc).await {
            Ok(g) if g != crate::remote::Gone::default() => {
                println!("[REMOTE] {} deleted there, {} restored there, {} tagged there", g.hidden, g.restored, g.retagged)
            }
            Ok(_) => {}
            Err(e) => eprintln!("[REMOTE] looking for changes failed: {e:#}"),
        }
    }
}

/// Line numbers (1-based) that contain a tab, e.g. "12, 117".
fn tab_lines(text: &str) -> String {
    text.lines().enumerate().filter(|(_, l)| l.contains('\t')).map(|(i, _)| (i + 1).to_string()).collect::<Vec<_>>().join(", ")
}

async fn state(base: &Path) -> Result<AppState> {
    let cfg = Config::load(base)?;
    let _ = std::fs::create_dir_all(&cfg.paths.tmp);
    crate::proc::install_magick_policy(&cfg.paths.tmp);
    let pool = crate::db::connect(&cfg).await?;
    let i18n = Arc::new(crate::i18n::I18n::new(crate::locales_dir(base)));
    let tpl = crate::tpl::Templates::new(base.join("views"), i18n.clone());
    crate::new_state(cfg, pool, i18n, tpl)
}

/// Minimal argument parser: positionals, boolean flags and `--opt value` / `--opt=value`.
#[derive(Debug, Default)]
pub struct Args {
    pub pos: Vec<String>,
    flags: Vec<String>,
    values: Vec<(String, String)>,
}

impl Args {
    /// `flags`: options without a value, `valued`: options that take one. Anything else starting
    /// with `-` is an error (so typos don't silently run a different operation).
    pub fn parse(raw: &[String], flags: &[&str], valued: &[&str]) -> Result<Args> {
        let mut a = Args::default();
        let mut it = raw.iter();
        while let Some(arg) = it.next() {
            if arg == "--" {
                a.pos.extend(it.by_ref().cloned());
                break;
            }
            if !arg.starts_with('-') || arg == "-" || arg.parse::<f64>().is_ok() {
                a.pos.push(arg.clone());
                continue;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (arg.as_str(), None),
            };
            if valued.contains(&name) {
                let v = match inline {
                    Some(v) => v,
                    None => it.next().cloned().ok_or_else(|| anyhow::anyhow!("{name} needs a value"))?,
                };
                a.values.push((name.to_string(), v));
            } else if flags.contains(&name) && inline.is_none() {
                a.flags.push(name.to_string());
            } else {
                bail!("unknown option {arg}");
            }
        }
        Ok(a)
    }

    pub fn flag(&self, names: &[&str]) -> bool {
        self.flags.iter().any(|f| names.contains(&f.as_str()))
    }

    pub fn value(&self, names: &[&str]) -> Option<&str> {
        self.values.iter().rev().find(|(n, _)| names.contains(&n.as_str())).map(|(_, v)| v.as_str())
    }
}

/// One line from stdin (passwords left out on the command line), prompting on stderr.
pub fn read_line(prompt: &str) -> Result<String> {
    use std::io::{BufRead, Write};
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// `[y/N]` question; anything but `y`/`yes` (or a closed stdin) is a no.
pub fn confirm(question: &str) -> bool {
    read_line(&format!("{question} [y/N] ")).map(|a| matches!(a.trim().to_lowercase().as_str(), "y" | "yes")).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_flags_values_and_positionals() {
        let a = Args::parse(&v(&["1", "--from", "5", "--blur", "2", "--x=y"]), &["--blur"], &["--from", "--x"]).unwrap();
        assert_eq!(a.pos, v(&["1", "2"]));
        assert!(a.flag(&["--blur"]));
        assert_eq!(a.value(&["--from"]), Some("5"));
        assert_eq!(a.value(&["--x"]), Some("y"));
        assert!(Args::parse(&v(&["--nope"]), &[], &[]).is_err());
        assert!(Args::parse(&v(&["--from"]), &[], &["--from"]).is_err());
        // negative numbers and `--` are positionals
        let a = Args::parse(&v(&["-5", "--", "--blur"]), &["--blur"], &[]).unwrap();
        assert_eq!(a.pos, v(&["-5", "--blur"]));
        assert!(!a.flag(&["--blur"]));
    }
}
