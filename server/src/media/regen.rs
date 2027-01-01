//! New thumbnails for many items: a run started at /admin/thumbnails (routes/admin/thumbnails.rs),
//! done here in the background, newest item first.
//!
//! A run is a row in `thumb_runs`. Its place (`last_id`) and counts are saved after every step (as
//! many items as are done at once), so after a restart it goes on with the next item; a step that was
//! cut off is done again, which does no harm. One server works on it at a time (advisory lock).
//!
//! Nothing gets worse by a run: an item whose picture can't be made keeps the one it has
//! ([`one`], also used by `f0ckm regen`).
//!
//! Left out: Flash (the pictures are taken in the browser or uploaded), and items whose file isn't
//! here (mirrored ones that are streamed).

use super::{is_plain_name, mime, queue};
use crate::db::{Row, RowExt, Sql};
use crate::sql;
use crate::state::AppState;
use anyhow::Result;
use std::path::Path;
use std::time::{Duration, Instant};

/// What a run can be about: key, label.
pub const KINDS: [(&str, &str); 6] =
    [("all", "Everything"), ("image", "Pictures"), ("video", "Videos"), ("audio", "Audio (cover art)"), ("pdf", "PDFs"), ("youtube", "YouTube")];
/// How many items at once can be picked.
pub const AT_ONCE: [i16; 4] = [1, 2, 4, 8];
/// Items looked at per step, most of them quickly passed over when only missing pictures are wanted.
const LOOK: i64 = 200;
/// Failed items a run remembers for the page.
const FAILED_KEPT: i32 = 200;
/// How often a server looks for a run another one has started.
const EVERY: Duration = Duration::from_secs(5);

static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// A run was started or resumed here.
pub fn wake() {
    WAKE.notify_one();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Made,
    /// The item keeps the thumbnail it had; one that had none gets the placeholder.
    Failed,
    /// Nothing here to make it from
    Skipped,
}

async fn there(p: &Path) -> bool {
    tokio::fs::metadata(p).await.is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Whether there is something to make item `id`'s thumbnail (`blur_only`: its blurred one) from.
async fn possible(st: &AppState, id: i64, dest: &str, mime_type: &str, blur_only: bool) -> bool {
    let p = &st.cfg().paths;
    if blur_only {
        return there(&p.t.join(crate::thumbs::file(id))).await;
    }
    mime_type == "video/youtube" || (is_plain_name(dest) && there(&p.b.join(dest)).await)
}

/// New thumbnail, blurred thumbnail and preview (songs: cover art too) of one live item, or only the
/// blurred thumbnail. Open pages get the new picture (live event `rethumb`).
pub async fn one(st: &AppState, id: i64, dest: &str, mime_type: &str, src: &str, blur_only: bool) -> Outcome {
    if !possible(st, id, dest, mime_type, blur_only).await {
        return Outcome::Skipped;
    }
    let cfg = st.cfg();
    let mut event = serde_json::json!({ "item_id": id });
    if blur_only {
        if !queue::gen_blurred_thumbnail(&cfg, id, false).await {
            return Outcome::Failed;
        }
    } else {
        let thumb = cfg.paths.t.join(crate::thumbs::file(id));
        let old = tokio::fs::read(&thumb).await.ok().filter(|b| !b.is_empty());
        let r = queue::gen_thumbnail(&cfg, dest, mime_type, id, src, false, queue::thumb_size(0)).await;
        if !r.ok {
            // It wrote a placeholder over the old one
            match old {
                Some(old) => {
                    if let Err(e) = tokio::fs::write(&thumb, old).await {
                        tracing::error!("[THUMBS] item {id}: the old thumbnail couldn't be put back: {e}");
                    }
                }
                None => _ = queue::gen_blurred_thumbnail(&cfg, id, false).await,
            }
            return Outcome::Failed;
        }
        let blurred = queue::gen_blurred_thumbnail(&cfg, id, false).await;
        if mime_type.starts_with("audio/") {
            event["has_coverart"] = r.cover_extracted.into();
            if let Err(e) = sql!("UPDATE items SET has_coverart = ", r.cover_extracted, " WHERE id = ", id as i32).execute(&st.db).await {
                tracing::error!("[THUMBS] item {id}: {e:#}");
                return Outcome::Failed;
            }
        }
        if !blurred {
            return Outcome::Failed;
        }
    }
    if let Err(e) = sql!("SELECT pg_notify('rethumb', ", event.to_string(), ")").execute(&st.db).await {
        tracing::warn!("[THUMBS] item {id}: open pages don't hear of the new thumbnail: {e:#}");
    }
    Outcome::Made
}

/// The live items of a kind, from `start` down (None: all).
fn items(select: &str, kind: &str, start: Option<i32>) -> Sql {
    let mut q = Sql::new(select);
    q.push(" FROM items WHERE active AND NOT is_deleted AND mime NOT IN ('application/x-shockwave-flash', 'application/vnd.adobe.flash.movie')");
    q.push(match kind {
        "image" => " AND mime LIKE 'image/%'",
        "video" => " AND mime LIKE 'video/%' AND mime <> 'video/youtube'",
        "audio" => " AND mime LIKE 'audio/%'",
        "pdf" => " AND mime = 'application/pdf'",
        "youtube" => " AND mime = 'video/youtube'",
        _ => "",
    });
    if let Some(id) = start {
        q.push(" AND id <= ").bind(id);
    }
    q
}

pub struct Wanted {
    pub kind: String,
    pub blur_only: bool,
    pub missing_only: bool,
    pub at_once: i16,
    /// The item to start at; the newest one without.
    pub start_id: Option<i32>,
}

/// Starts a run. False: there is one already (running or paused).
pub async fn start(st: &AppState, w: &Wanted, by: i64) -> Result<bool> {
    let total: i64 = items("SELECT count(*)", &w.kind, w.start_id).fetch_scalar(&st.db).await?.unwrap_or(0);
    let n = sql!(
        "INSERT INTO thumb_runs (kind, blur_only, missing_only, at_once, start_id, total, started_by) VALUES (",
        w.kind.clone(),
        ", ",
        w.blur_only,
        ", ",
        w.missing_only,
        ", ",
        w.at_once,
        ", ",
        w.start_id,
        ", ",
        total as i32,
        ", ",
        by as i32,
        ") ON CONFLICT DO NOTHING"
    )
    .execute(&st.db)
    .await?;
    wake();
    Ok(n > 0)
}

/// Pause, resume or stop the run that is on. False: there is none in that state.
pub async fn change(st: &AppState, action: &str) -> Result<bool> {
    let q = match action {
        "pause" => sql!("UPDATE thumb_runs SET status = 'paused', updated_at = now() WHERE status = 'running'"),
        "resume" => sql!("UPDATE thumb_runs SET status = 'running', updated_at = now() WHERE status = 'paused'"),
        "stop" => sql!("UPDATE thumb_runs SET status = 'stopped', updated_at = now(), finished_at = now() WHERE status IN ('running', 'paused')"),
        _ => return Ok(false),
    };
    let n = q.execute(&st.db).await?;
    wake();
    Ok(n > 0)
}

/// The newest run: the one that is on, or else the last one.
pub async fn latest(st: &AppState) -> Result<Option<Row>> {
    sql!(r#"SELECT r.*, u."user" AS by_name FROM thumb_runs r LEFT JOIN "user" u ON u.id = r.started_by ORDER BY r.id DESC LIMIT 1"#)
        .fetch_optional(&st.db)
        .await
}

pub fn spawn(st: &AppState) {
    let st = st.clone();
    tokio::spawn(async move {
        tokio::time::sleep(EVERY).await;
        loop {
            match step(&st).await {
                Ok(true) => {}
                Ok(false) => _ = tokio::time::timeout(EVERY, WAKE.notified()).await,
                Err(e) => {
                    tracing::warn!("[THUMBS] the run waits for a moment: {e:#}");
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
        }
    });
}

/// The next items of the run that is on. False: none is, or another server is at it.
pub async fn step(st: &AppState) -> Result<bool> {
    let running = sql!("SELECT * FROM thumb_runs WHERE status = 'running'");
    if running.fetch_optional(&st.db).await?.is_none() {
        return Ok(false);
    }
    // The lock goes with the transaction, also when this server dies
    let mut tx = st.db.begin().await?;
    if sql!("SELECT pg_try_advisory_xact_lock(hashtext('thumb_runs'))").fetch_scalar::<bool, _>(&mut *tx).await? != Some(true) {
        return Ok(false);
    }
    // (read again: the server that had the lock may just have saved its place)
    let Some(run) = running.fetch_optional(&mut *tx).await? else { return Ok(false) };
    let started = Instant::now();
    let run_id = run.i64("id").unwrap_or(0) as i32;
    let (blur_only, missing_only) = (run.bool("blur_only"), run.bool("missing_only"));
    let at_once = run.i64("at_once").unwrap_or(1).max(1) as usize;

    let mut q = items("SELECT id, dest, mime, src", &run.string("kind"), run.i64("start_id").map(|n| n as i32));
    if let Some(last) = run.i64("last_id") {
        q.push(" AND id < ").bind(last as i32);
    }
    q.push(" ORDER BY id DESC LIMIT ").bind(LOOK);
    let rows = q.fetch_all(&mut *tx).await?;
    if rows.is_empty() {
        let n = |k: &str| run.i64(k).unwrap_or(0);
        sql!("UPDATE thumb_runs SET status = 'done', updated_at = now(), finished_at = now() WHERE status = 'running' AND id = ", run_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!("[THUMBS] Run {run_id} is done: {} made, {} failed, {} left out", n("made"), n("failed"), n("skipped"));
        return Ok(true);
    }

    let (mut last_id, mut skipped, mut work) = (0i32, 0i32, vec![]);
    for r in &rows {
        let id = r.i64("id").unwrap_or(0);
        let (dest, mime_type) = (r.string("dest"), r.string("mime"));
        last_id = id as i32;
        let name = if blur_only { crate::thumbs::blur_file(id) } else { crate::thumbs::file(id) };
        if mime::is_flash(&mime_type) || (missing_only && there(&st.cfg().paths.t.join(name)).await) || !possible(st, id, &dest, &mime_type, blur_only).await {
            skipped += 1;
            continue;
        }
        let (st, src) = (st.clone(), r.string("src"));
        // (a task of its own: a panic is that item's failure, not the end of the run)
        work.push((id as i32, tokio::spawn(async move { one(&st, id, &dest, &mime_type, &src, blur_only).await })));
        if work.len() >= at_once {
            break;
        }
    }
    let (mut made, mut failed) = (0i32, vec![]);
    for (id, task) in work {
        match task.await {
            Ok(Outcome::Made) => made += 1,
            Ok(Outcome::Skipped) => skipped += 1,
            Ok(Outcome::Failed) | Err(_) => failed.push(id),
        }
    }
    // Also when it was paused or stopped meanwhile: these are done. (failed_ids: the first ones)
    sql!(
        "UPDATE thumb_runs SET updated_at = now(), last_id = ",
        last_id,
        ", made = made + ",
        made,
        ", skipped = skipped + ",
        skipped,
        ", failed = failed + ",
        failed.len() as i32,
        ", failed_ids = (failed_ids || ",
        failed,
        ")[1:",
        FAILED_KEPT,
        "], busy_ms = busy_ms + ",
        started.elapsed().as_millis() as i64,
        " WHERE id = ",
        run_id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdb;

    /// A run goes over the items newest first, a fresh start goes on after the last one, nobody loses
    /// a thumbnail, and the page starts, pauses, resumes and stops it (with and without JavaScript).
    #[tokio::test]
    async fn a_run_goes_on_where_it_was() {
        if std::process::Command::new("magick").arg("-version").output().is_err() {
            return;
        }
        let Some(t) = testdb::open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let st = &t.st;
        let paths = st.cfg().paths.clone();
        sqlx::raw_sql("UPDATE items SET active = false; UPDATE items SET active = true, is_deleted = false, mime = 'image/png', dest = 'r' || id || '.png' WHERE id IN (0, 1, 2, 3, 4)")
            .execute(t.db())
            .await
            .unwrap();
        // 4 is fine, 3 is broken and has a thumbnail, 2's file isn't here, 1 is broken without one, 0 is fine
        for id in [4, 0] {
            crate::proc::spawn("magick", &["-size", "40x30", "xc:red", &paths.b.join(format!("r{id}.png")).to_string_lossy()]).await.unwrap();
        }
        for id in [3, 1] {
            std::fs::write(paths.b.join(format!("r{id}.png")), "no picture").unwrap();
        }
        let thumb = |id: i64| paths.t.join(crate::thumbs::file(id));
        for id in [3, 2] {
            std::fs::write(thumb(id), "OLD").unwrap();
        }

        let root = format!("session={}", t.login(12).await);
        let alice = format!("session={}", t.login(10).await);
        let csrf = |page: &str| page.split("name=\"csrf_token\" value=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
        let page = t.get("/admin/thumbnails", Some(&root)).await;
        assert_eq!(page.status, 200);
        let token = csrf(&page.body);
        assert_ne!(t.get("/admin/thumbnails", Some(&alice)).await.status, 200);
        let post = async |action: &str, fields: &[(&str, &str)], json: bool| {
            let fields: Vec<(&str, &str)> = [("csrf_token", token.as_str()), ("back", "/admin/thumbnails")].iter().chain(fields).copied().collect();
            t.post(&format!("/api/v2/admin/thumbnails/{action}"), &fields, &root, json).await
        };
        let last = async || latest(st).await.unwrap().unwrap();

        assert!(!step(st).await.unwrap(), "nothing to do yet");
        assert!(post("start", &[("kind", "nonsense")], true).await.body.contains("\"success\":false"));
        let p = post("start", &[("kind", "all"), ("at_once", "2")], false).await;
        assert_eq!(p.location.as_deref(), Some("/admin/thumbnails"), "without JavaScript: back to the page");
        assert!(post("start", &[("kind", "all")], true).await.body.contains("\"success\":false"), "one at a time");
        assert_eq!(last().await.i64("total"), Some(5));

        assert!(step(st).await.unwrap());
        let r = last().await;
        assert_eq!((r.i64("last_id"), r.i64("made"), r.i64("failed")), (Some(3), Some(1), Some(1)));
        assert!(there(&thumb(4)).await && there(&paths.t.join(crate::thumbs::blur_file(4i64))).await);
        assert_eq!(std::fs::read(thumb(3)).unwrap(), b"OLD", "a failed one keeps its thumbnail");

        assert!(post("pause", &[], true).await.body.contains("\"success\":true"));
        assert!(!step(st).await.unwrap(), "paused");
        assert!(t.get("/admin/thumbnails", Some(&root)).await.body.contains("/api/v2/admin/thumbnails/resume"));
        assert!(post("resume", &[], true).await.body.contains("\"success\":true"));

        // Another process has nothing but the database: it goes on with item 2
        std::fs::remove_file(thumb(4)).unwrap();
        while step(st).await.unwrap() {}
        let r = last().await;
        assert_eq!((r.string("status").as_str(), r.i64("last_id")), ("done", Some(0)), "item 0 too");
        assert_eq!((r.i64("made"), r.i64("failed"), r.i64("skipped")), (Some(2), Some(2), Some(1)));
        assert!(!there(&thumb(4)).await, "not done a second time");
        assert_eq!(std::fs::read(thumb(2)).unwrap(), b"OLD", "no file here: left alone");
        let page = t.get("/admin/thumbnails", Some(&root)).await.body;
        assert!(page.contains("href=\"/3\"") && page.contains("href=\"/1\"") && page.contains("/api/v2/admin/thumbnails/start"), "{page}");

        // Only missing ones: 4 (its thumbnail went above); then stopped
        assert!(post("start", &[("kind", "image"), ("missing", "1")], true).await.body.contains("\"success\":true"));
        assert!(step(st).await.unwrap() && there(&thumb(4)).await);
        assert!(post("stop", &[], true).await.body.contains("\"success\":true"));
        assert!(!step(st).await.unwrap());
        assert_eq!(last().await.string("status"), "stopped");
        assert!(post("resume", &[], true).await.body.contains("\"success\":false"), "a stopped one stays stopped");

        // From an item on, that one included; an empty field is the newest
        for bad in ["x", "-1", "1.5", "99999999999"] {
            assert!(post("start", &[("start_id", bad)], true).await.body.contains("\"success\":false"), "{bad}");
        }
        assert!(post("start", &[("start_id", "0")], true).await.body.contains("\"success\":true"));
        while step(st).await.unwrap() {}
        let r = last().await;
        assert_eq!((r.i64("total"), r.i64("made"), r.i64("last_id")), (Some(1), Some(1), Some(0)));
        assert!(post("start", &[("start_id", "2")], true).await.body.contains("\"success\":true"));
        assert!(t.get("/admin/thumbnails", Some(&root)).await.body.contains("from item 2 down"));
        assert_eq!(last().await.i64("total"), Some(3));
        assert!(post("stop", &[], true).await.body.contains("\"success\":true"));
        assert!(post("start", &[("start_id", "")], true).await.body.contains("\"success\":true"));
        assert_eq!(last().await.i64("total"), Some(5));

        std::fs::remove_dir_all(dir).ok();
        t.finish().await;
    }
}
