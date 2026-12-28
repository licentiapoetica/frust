//! Safe deletion of media files for symlink-deduplicated uploads (`src/inc/lib_delete.mjs`).
//!
//! With `bypass_duplicate_check`, reposts are relative symlinks to the original file. Deleting the
//! original must not remove the data while another live item still points at it: one of those
//! symlinks is promoted to hold the real file and the others are re-targeted to it.

use super::is_plain_name;
use crate::db::RowExt;
use crate::sql;
use crate::state::AppState;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `path.resolve(dirname(link), readlink(link))` — lexical, like Node.
pub(crate) fn resolve_link(link: &Path, target: &Path) -> PathBuf {
    let base = link.parent().unwrap_or(Path::new("/"));
    let joined = base.join(target);
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Live reposts by the file in `b/` they link to. Read once per operation: finding them looks at
/// every item's file.
pub struct Reposts(HashMap<PathBuf, Vec<(i64, String)>>);

impl Reposts {
    pub async fn load(st: &AppState) -> anyhow::Result<Reposts> {
        let b_dir = st.cfg().paths.b.clone();
        let rows = sql!("SELECT id, dest FROM items WHERE is_deleted = false AND is_purged = false AND active = true AND dest IS NOT NULL ORDER BY id")
            .fetch_all(&st.db)
            .await?;
        let mut map: HashMap<PathBuf, Vec<(i64, String)>> = HashMap::new();
        for r in rows {
            let (Some(id), dest) = (r.i64("id"), r.string("dest")) else { continue };
            if !is_plain_name(&dest) {
                continue;
            }
            let p = b_dir.join(&dest);
            // fails for anything but a symlink
            if let Ok(target) = tokio::fs::read_link(&p).await {
                map.entry(resolve_link(&p, &target)).or_default().push((id, dest));
            }
        }
        Ok(Reposts(map))
    }

    /// Take the reposts (not of `deleted_id`) that link to `file`.
    fn take(&mut self, file: &Path, deleted_id: i64) -> Vec<(i64, String)> {
        let mut v = self.0.remove(file).unwrap_or_default();
        v.retain(|(id, _)| *id != deleted_id);
        v
    }
}

/// Promote the first survivor to hold the real file and re-target the rest.
async fn promote(reposts: &mut Reposts, b_dir: &Path, file_path: &Path, survivors: Vec<(i64, String)>, dest: &str) -> std::io::Result<()> {
    let promoted = &survivors[0].1;
    let promoted_path = b_dir.join(promoted);
    tokio::fs::remove_file(&promoted_path).await?;
    super::move_file(file_path, &promoted_path).await?;
    tracing::info!("[DELETE] Promoted b/{promoted} as new canonical file (was b/{dest})");
    for (_, s) in &survivors[1..] {
        let sp = b_dir.join(s);
        let r = async {
            tokio::fs::remove_file(&sp).await?;
            tokio::fs::symlink(promoted, &sp).await
        }
        .await;
        match r {
            Ok(()) => tracing::info!("[DELETE] Re-targeted symlink b/{s} → {promoted}"),
            Err(e) => tracing::error!("[DELETE] Failed to re-target b/{s}: {e}"),
        }
    }
    reposts.0.insert(promoted_path, survivors[1..].to_vec());
    Ok(())
}

/// Remove `b/<dest>` of a deleted item without breaking reposts that symlink to it.
pub async fn safe_delete_media_file(st: &AppState, dest: &str, deleted_id: i64) {
    match Reposts::load(st).await {
        Ok(mut r) => delete_media_file(st, &mut r, dest, deleted_id).await,
        Err(e) => tracing::error!("[DELETE] survivor lookup failed, b/{dest} stays: {e}"),
    }
}

async fn delete_media_file(st: &AppState, reposts: &mut Reposts, dest: &str, deleted_id: i64) {
    if !is_plain_name(dest) {
        return;
    }
    let b_dir = st.cfg().paths.b.clone();
    let file_path = b_dir.join(dest);
    let Ok(meta) = tokio::fs::symlink_metadata(&file_path).await else { return };
    if meta.file_type().is_symlink() {
        let _ = tokio::fs::remove_file(&file_path).await;
        tracing::info!("[DELETE] Unlinked symlink b/{dest}");
        return;
    }
    let survivors = reposts.take(&file_path, deleted_id);
    if survivors.is_empty() {
        let _ = tokio::fs::remove_file(&file_path).await;
        tracing::info!("[DELETE] Unlinked real file b/{dest} (no surviving references)");
        return;
    }
    if let Err(e) = promote(reposts, &b_dir, &file_path, survivors, dest).await {
        tracing::error!("[DELETE] Failed to promote a repost of b/{dest}: {e}");
        let _ = tokio::fs::remove_file(&file_path).await;
    }
}

/// Move `b/<dest>` to `deleted/b/<dest>` (trash), keeping reposts that symlink to it working.
async fn move_to_deleted(st: &AppState, reposts: &mut Reposts, dest: &str, deleted_id: i64) {
    let cfg = st.cfg();
    let b_dir = cfg.paths.b.clone();
    let src = b_dir.join(dest);
    let dst = cfg.paths.deleted.join("b").join(dest);
    let Ok(meta) = tokio::fs::symlink_metadata(&src).await else { return };
    if meta.file_type().is_symlink() {
        // Copy the real data so the trash entry is self-contained
        let _ = tokio::fs::copy(&src, &dst).await;
        let _ = tokio::fs::remove_file(&src).await;
        tracing::info!("[DELETE] Moved symlink b/{dest} to deleted/ (copied real data)");
        return;
    }
    let survivors = reposts.take(&src, deleted_id);
    if survivors.is_empty() {
        match super::move_file(&src, &dst).await {
            Ok(()) => tracing::info!("[DELETE] Moved real file b/{dest} to deleted/"),
            Err(e) => tracing::error!("[DELETE] Failed to move b/{dest} to deleted/, it is still public: {e}"),
        }
        return;
    }
    if let Err(e) = tokio::fs::copy(&src, &dst).await {
        tracing::error!("[DELETE] Failed to copy b/{dest} to deleted/: {e}");
    }
    if let Err(e) = promote(reposts, &b_dir, &src, survivors, dest).await {
        tracing::error!("[DELETE] Promotion failed for a repost of b/{dest}: {e}");
        let _ = tokio::fs::remove_file(&src).await;
    }
}

/// Names of every file an item can have: its own and its album entries'.
struct ItemFiles {
    /// in `b/`
    media: Vec<String>,
    /// in `t/`
    thumbs: Vec<String>,
    /// in `ca/`
    covers: Vec<String>,
}

async fn item_files(st: &AppState, id: i64, dest: &str) -> anyhow::Result<ItemFiles> {
    let mut f = ItemFiles {
        media: vec![],
        thumbs: vec![crate::thumbs::file(id), crate::thumbs::blur_file(id), crate::thumbs::board_file(id)],
        covers: vec![crate::thumbs::file(id)],
    };
    if is_plain_name(dest) && !dest.starts_with("yt:") {
        f.media.push(dest.to_string());
    }
    for r in sql!("SELECT dest FROM album_items WHERE item_id = ", id as i32, " ORDER BY order_index").fetch_all(&st.db).await? {
        let sub = r.string("dest");
        if !is_plain_name(&sub) || sub.starts_with("yt:") {
            continue;
        }
        let thumb = album_thumb_name(&sub);
        if thumb != sub || sub.ends_with(".webp") {
            f.thumbs.push(thumb.clone());
            f.thumbs.push(format!("{}_blur.webp", thumb.trim_end_matches(".webp")));
            f.covers.push(thumb);
        }
        // the first entry is usually the item's own file
        if !f.media.contains(&sub) {
            f.media.push(sub);
        }
    }
    Ok(f)
}

/// The files of the replies in a board's thread (`c/`; the thread's own file is the item's) that go where
/// the thread goes. Not one a living comment elsewhere names. (Comments under other uploads keep theirs.)
async fn reply_files(st: &AppState, id: i64) -> anyhow::Result<Vec<(i32, String, String)>> {
    let id = id as i32;
    let rows = sql!(
        "SELECT f.id, f.dest, f.checksum FROM comment_files f JOIN board_posts p ON p.comment_id = f.comment_id WHERE p.item_id = ",
        id,
        " AND NOT EXISTS (SELECT 1 FROM comments c JOIN items i ON i.id = c.item_id
             WHERE strpos(c.content, f.dest) > 0 AND c.item_id <> ",
        id,
        " AND NOT i.is_deleted AND NOT COALESCE(c.is_deleted, false)) ORDER BY f.id"
    )
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().map(|r| (r.i64("id").unwrap_or(0) as i32, r.string("dest"), r.string("checksum"))).filter(|f| is_plain_name(&f.1)).collect())
}

/// `cf_<name>.webp`
pub(crate) fn comment_thumb_name(dest: &str) -> String {
    format!("cf_{}.webp", dest.split('.').next().unwrap_or(""))
}

/// Move the files of a thread's replies to the trash. Harmless when they are there already.
pub async fn trash_replies(st: &AppState, id: i64) -> anyhow::Result<()> {
    let cfg = st.cfg();
    for (file, dest, checksum) in reply_files(st, id).await? {
        let (src, dst) = (cfg.paths.c.join(&dest), cfg.paths.deleted.join("c").join(&dest));
        let thumb = comment_thumb_name(&dest);
        move_if_there(&cfg.paths.t.join(&thumb), &cfg.paths.deleted.join("t").join(&thumb)).await;
        let Ok(meta) = tokio::fs::symlink_metadata(&src).await else { continue };
        // the same file in other posts may only be a link to this one
        for o in sql!("SELECT dest FROM comment_files WHERE checksum = ", checksum, " AND id <> ", file).fetch_all(&st.db).await? {
            let o = o.string("dest");
            if is_plain_name(&o) {
                crate::routes::comments::take_over(&src, &cfg.paths.c.join(o)).await;
            }
        }
        let r = if meta.file_type().is_symlink() {
            // The data itself, what it links to can be deleted meanwhile
            match tokio::fs::copy(&src, &dst).await {
                Ok(_) => tokio::fs::remove_file(&src).await,
                Err(e) => Err(e),
            }
        } else {
            super::move_file(&src, &dst).await
        };
        if let Err(e) = r {
            tracing::error!("[DELETE] Failed to move c/{dest} to deleted/, it is still public: {e}");
        }
    }
    Ok(())
}

/// Move `src` if it exists.
async fn move_if_there(src: &Path, dst: &Path) {
    if tokio::fs::symlink_metadata(src).await.is_ok() {
        super::move_safe(src, dst).await;
    }
}

/// Move all files of a deleted item (live or pending, album entries included) to the trash.
pub async fn trash_item(st: &AppState, id: i64, dest: &str) -> anyhow::Result<()> {
    trash_item_with(st, &mut Reposts::load(st).await?, id, dest).await
}

/// [`trash_item`] for several items: `reposts` is loaded once, after they're marked deleted.
pub async fn trash_item_with(st: &AppState, reposts: &mut Reposts, id: i64, dest: &str) -> anyhow::Result<()> {
    let cfg = st.cfg();
    let (pending, deleted) = (&cfg.paths.pending, &cfg.paths.deleted);
    // First: a reply's file can be a link to the item's
    trash_replies(st, id).await?;
    let f = item_files(st, id, dest).await?;
    for name in &f.media {
        move_if_there(&pending.join("b").join(name), &deleted.join("b").join(name)).await;
        // Public file: keep reposts that symlink to it working
        move_to_deleted(st, reposts, name, id).await;
    }
    for (public, sub, names) in [(&cfg.paths.t, "t", &f.thumbs), (&cfg.paths.ca, "ca", &f.covers)] {
        for name in names {
            for from in [pending.join(sub), public.clone()] {
                move_if_there(&from.join(name), &deleted.join(sub).join(name)).await;
            }
        }
    }
    Ok(())
}

/// Move all files of an item (album entries included) from the trash or the approval queue to the
/// public folders.
pub async fn publish_item(st: &AppState, id: i64, dest: &str) -> anyhow::Result<()> {
    let cfg = st.cfg();
    let f = item_files(st, id, dest).await?;
    for from in [&cfg.paths.deleted, &cfg.paths.pending] {
        for (public, sub, names) in [(&cfg.paths.b, "b", &f.media), (&cfg.paths.t, "t", &f.thumbs), (&cfg.paths.ca, "ca", &f.covers)] {
            for name in names {
                move_if_there(&from.join(sub).join(name), &public.join(name)).await;
            }
        }
    }
    for (_, dest, _) in reply_files(st, id).await? {
        let thumb = comment_thumb_name(&dest);
        move_if_there(&cfg.paths.deleted.join("c").join(&dest), &cfg.paths.c.join(&dest)).await;
        move_if_there(&cfg.paths.deleted.join("t").join(&thumb), &cfg.paths.t.join(&thumb)).await;
    }
    Ok(())
}

/// Permanently delete all files of an item, wherever they are, and its album entries. Of a board's thread
/// also the replies' files (their comments are deleted by the caller or [`crate::boards::lifetime`]).
pub async fn purge_item(st: &AppState, id: i64, dest: &str) -> anyhow::Result<()> {
    purge_item_with(st, &mut Reposts::load(st).await?, id, dest).await
}

/// [`purge_item`] for several items.
pub async fn purge_item_with(st: &AppState, reposts: &mut Reposts, id: i64, dest: &str) -> anyhow::Result<()> {
    let cfg = st.cfg();
    let (pending, deleted) = (&cfg.paths.pending, &cfg.paths.deleted);
    let f = item_files(st, id, dest).await?;
    for name in &f.media {
        delete_media_file(st, reposts, name, id).await;
        for dir in [pending, deleted] {
            let _ = tokio::fs::remove_file(dir.join("b").join(name)).await;
        }
    }
    for (public, sub, names) in [(&cfg.paths.t, "t", &f.thumbs), (&cfg.paths.ca, "ca", &f.covers)] {
        for name in names {
            for dir in [public.clone(), pending.join(sub), deleted.join(sub)] {
                let _ = tokio::fs::remove_file(dir.join(name)).await;
            }
        }
    }
    let posts: Vec<i32> =
        sql!("SELECT DISTINCT f.comment_id FROM comment_files f JOIN board_posts p ON p.comment_id = f.comment_id WHERE p.item_id = ", id as i32)
            .fetch_scalar_list(&st.db)
            .await?;
    for c in posts {
        crate::routes::comments::delete_files(st, c, Some(id as i32)).await?;
    }
    sql!("DELETE FROM album_items WHERE item_id = ", id as i32).execute(&st.db).await?;
    Ok(())
}

/// Which of an item's files are still in the public folders (`f0ckm clean-trash`).
pub async fn public_files(st: &AppState, id: i64, dest: &str) -> anyhow::Result<Vec<PathBuf>> {
    let cfg = st.cfg();
    let f = item_files(st, id, dest).await?;
    let mut out = vec![];
    for (dir, names) in [(&cfg.paths.b, &f.media), (&cfg.paths.t, &f.thumbs), (&cfg.paths.ca, &f.covers)] {
        for name in names {
            let p = dir.join(name);
            if tokio::fs::symlink_metadata(&p).await.is_ok() {
                out.push(p);
            }
        }
    }
    for (_, dest, _) in reply_files(st, id).await? {
        out.extend([cfg.paths.c.join(&dest), cfg.paths.t.join(comment_thumb_name(&dest))].into_iter().filter(|p| std::fs::symlink_metadata(p).is_ok()));
    }
    Ok(out)
}

/// `dest.replace(/\.[^.]+$/, '.webp')`
pub fn album_thumb_name(dest: &str) -> String {
    match dest.rfind('.') {
        Some(i) if i + 1 < dest.len() => format!("{}.webp", &dest[..i]),
        _ => dest.to_string(),
    }
}

/// Purge items whose `expires_at` has passed: files, thumbnails, cover art, album files, and
/// mark the row deleted + purged.
pub async fn purge_expired_uploads(st: &AppState) {
    let cfg = st.cfg();
    let now = crate::util::now_secs();
    let mut q = sql!("SELECT id, dest FROM items WHERE expires_at IS NOT NULL AND expires_at <= ", now, " AND is_purged = false");
    // Opened burn-after-read items and archived threads (crate::boards::lifetime) go even with the feature switched off since
    if !crate::settings::enable_expiring_uploads(&cfg) {
        q.push(" AND (burn_after_read OR EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = items.id AND b.archived_at IS NOT NULL))");
    }
    let items = match q.fetch_all(&st.db).await {
        Ok(r) => r,
        Err(e) => return tracing::error!("[EXPIRING UPLOADS] Failed running purgeExpiredUploads check: {e}"),
    };
    if items.is_empty() {
        return;
    }
    tracing::info!("[EXPIRING UPLOADS] Found {} expired item(s) to purge.", items.len());
    for item in items {
        let Some(id) = item.i64("id") else { continue };
        let dest = item.string("dest");
        let res = async {
            purge_item(st, id, &dest).await?;
            sql!("UPDATE items SET is_deleted = true, is_purged = true, active = false WHERE id = ", id as i32).execute(&st.db).await?;
            crate::private_items::reload_item(st, id).await;
            crate::burn::forget(id);
            anyhow::Ok(())
        }
        .await;
        match res {
            Ok(()) => tracing::info!("[EXPIRING UPLOADS] Successfully purged expired item #{id}"),
            Err(e) => tracing::error!("[EXPIRING UPLOADS] Error purging item #{id}: {e}"),
        }
    }
}

/// Wakes the expiry purger early: an expiry was set or moved ([`expiry_changed`]).
static EXPIRY_CHANGED: once_cell::sync::Lazy<tokio::sync::Notify> = once_cell::sync::Lazy::new(tokio::sync::Notify::new);

/// Longest the purger sleeps without a due item in sight (catches expiries set elsewhere, e.g. SQL).
const PURGER_MAX_SLEEP: Duration = Duration::from_secs(30);

/// Call after setting an item's `expires_at`, so the purger plans for it (it sleeps until the next one due).
pub fn expiry_changed() {
    EXPIRY_CHANGED.notify_one();
}

/// The earliest `expires_at` still waiting to be purged (unix seconds).
async fn next_expiry(st: &AppState) -> Option<i64> {
    let mut q = sql!("SELECT min(expires_at) AS next FROM items WHERE expires_at IS NOT NULL AND is_purged = false");
    if !crate::settings::enable_expiring_uploads(&st.cfg()) {
        q.push(" AND (burn_after_read OR EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = items.id AND b.archived_at IS NOT NULL))");
    }
    q.fetch_optional(&st.db).await.ok().flatten().and_then(|r| r.i64("next"))
}

/// Purge expired uploads on time: 10 s after boot, then always at the next `expires_at` (to the
/// second; at most [`PURGER_MAX_SLEEP`] apart), and again whenever an expiry changes.
pub fn spawn_expiry_purger(st: &AppState) {
    let st = st.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            purge_expired_uploads(&st).await;
            let wait = match next_expiry(&st).await {
                // just after the second it's due (expires_at <= now then holds)
                Some(at) => Duration::from_millis(u64::try_from(at * 1000 - crate::util::now_ms() + 50).unwrap_or(0)).min(PURGER_MAX_SLEEP),
                None => PURGER_MAX_SLEEP,
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = EXPIRY_CHANGED.notified() => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_resolution() {
        let b = Path::new("/srv/b/new.webm");
        assert_eq!(resolve_link(b, Path::new("orig.webm")), PathBuf::from("/srv/b/orig.webm"));
        assert_eq!(resolve_link(Path::new("/srv/pending/b/x.webm"), Path::new("../../b/orig.webm")), PathBuf::from("/srv/b/orig.webm"));
        assert_eq!(resolve_link(b, Path::new("/abs/file")), PathBuf::from("/abs/file"));
    }

    #[test]
    fn album_thumbs() {
        assert_eq!(album_thumb_name("abc.png"), "abc.webp");
        assert_eq!(album_thumb_name("yt:dQw4w9WgXcQ"), "yt:dQw4w9WgXcQ");
        assert_eq!(album_thumb_name("a.b.mp4"), "a.b.webp");
    }
}
