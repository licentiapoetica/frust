//! How long threads live.
//!
//! * A reply moves its thread to the top (**bump**), unless it was posted with "sage" or the thread
//!   has as many replies as the board's bump limit.
//! * A board keeps `max_threads` live threads. The one at the bottom is **archived** when a new one
//!   needs its place, or after `archive_hours` without a bump. Pinned threads never are.
//! * An archived thread can be read, not answered, and is listed at `/<board>/archive`. After
//!   `purge_days` (0: never, the default) it is deleted for good with its files: archiving sets the
//!   item's `expires_at`, so the purger of expiring uploads ([`crate::media::delete`]) does it and
//!   every frontend shows the time that is left.
//!
//! A deleted board takes its threads along with every file ([`delete_board`]). The threads of a board that
//! was deleted and left them are uploads of the site; [`leftovers`] still knows them.
//!
//! [`spawn`] checks every minute; one server at a time (advisory lock), and again is harmless.

use super::Board;
use crate::db::{Row, RowExt};
use crate::media::delete::Reposts;
use crate::sql;
use crate::state::AppState;
use std::time::Duration;

/// Bump a thread for a new reply.
pub async fn bump(st: &AppState, board: &Board, item_id: i64, sage: bool) -> anyhow::Result<()> {
    if sage {
        return Ok(());
    }
    sql!(
        "UPDATE board_threads SET bumped_at = now() WHERE item_id = ",
        item_id as i32,
        " AND archived_at IS NULL AND (SELECT count(*) FROM comments c WHERE c.item_id = ",
        item_id as i32,
        " AND NOT COALESCE(c.is_deleted, false)) - 1 <= ",
        board.bump_limit
    )
    .execute(&st.db)
    .await?;
    Ok(())
}

/// Archive what no longer fits on a board or had no bump for too long. Returns the items.
pub async fn enforce(st: &AppState, b: &Board) -> anyhow::Result<Vec<i64>> {
    let mut tx = st.db.begin().await?;
    sql!("SELECT pg_advisory_xact_lock(hashtext('boards'), ", b.id as i32, ")").execute(&mut *tx).await?;
    let mut q = sql!(
        "UPDATE board_threads SET archived_at = now() WHERE item_id IN (
            SELECT item_id FROM (
                SELECT t.item_id, t.bumped_at, row_number() OVER (ORDER BY t.bumped_at DESC, t.item_id DESC) AS place
                  FROM board_threads t JOIN items i ON i.id = t.item_id
                 WHERE t.board_id = ",
        b.id as i32,
        " AND t.archived_at IS NULL AND NOT t.sticky AND i.active AND NOT i.is_deleted) x WHERE place > ",
        b.max_threads
    );
    if b.archive_hours > 0 {
        q.push(" OR bumped_at < now() - ").bind(b.archive_hours as i32).push(" * interval '1 hour'");
    }
    q.push(") RETURNING item_id");
    let ids: Vec<i32> = q.fetch_scalar_list(&mut *tx).await?;
    if !ids.is_empty() {
        archived(&mut tx, b, &ids).await?;
    }
    tx.commit().await?;
    if !ids.is_empty() {
        tracing::info!("[BOARDS] /{}/: archived {} thread(s)", b.slug, ids.len());
        crate::media::delete::expiry_changed();
    }
    Ok(ids.into_iter().map(i64::from).collect())
}

/// Archived threads are closed, and expire when the board says so.
async fn archived(db: &mut sqlx::PgConnection, b: &Board, ids: &[i32]) -> anyhow::Result<()> {
    let mut q = sql!("UPDATE items SET is_comments_locked = true, expires_at = ", purge_at(b, crate::util::now_secs()));
    q.push(" WHERE id = ANY(").bind(ids.to_vec()).push("::int[])");
    q.execute(db).await?;
    Ok(())
}

fn purge_at(b: &Board, archived: i64) -> Option<i64> {
    (b.purge_days > 0).then(|| archived + b.purge_days * 24 * 3600)
}

/// Archive one thread now, or bring it back to the top of its board.
pub async fn set_archived(st: &AppState, b: &Board, item_id: i64, on: bool) -> anyhow::Result<()> {
    let id = item_id as i32;
    let mut tx = st.db.begin().await?;
    if on {
        sql!("UPDATE board_threads SET archived_at = COALESCE(archived_at, now()), sticky = false WHERE item_id = ", id).execute(&mut *tx).await?;
        archived(&mut tx, b, &[id]).await?;
    } else {
        sql!("UPDATE board_threads SET archived_at = NULL, bumped_at = now() WHERE item_id = ", id).execute(&mut *tx).await?;
        sql!("UPDATE items SET is_comments_locked = false, expires_at = NULL WHERE id = ", id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    crate::media::delete::expiry_changed();
    Ok(())
}

/// The board's `purge_days` changed: also for the threads that are archived already.
pub async fn reschedule(st: &AppState, b: &Board) -> anyhow::Result<()> {
    let days = b.purge_days as i32;
    sql!(
        "UPDATE items i SET expires_at = CASE WHEN ",
        days,
        " > 0 THEN extract(epoch FROM t.archived_at)::bigint + ",
        days,
        "::bigint * 86400 END FROM board_threads t WHERE t.item_id = i.id AND t.archived_at IS NOT NULL AND t.board_id = ",
        b.id as i32,
        " AND i.is_purged = false"
    )
    .execute(&st.db)
    .await?;
    crate::media::delete::expiry_changed();
    Ok(())
}

/// A thread's rating is its board's: put it right on every thread that has another one (the board's
/// rating was changed, the thread moved, a rating tag was removed). Returns how many had.
pub async fn sync_ratings(st: &AppState) -> anyhow::Result<u64> {
    if super::list(st).is_empty() {
        return Ok(0);
    }
    let anon = super::anon_user(st).await?;
    let nsfl = st.cfg().nsfl_tag_id() as i32;
    let mut tx = st.db.begin().await?;
    let n = sql!(
        "WITH r AS (SELECT 1 AS id, 'sfw' AS name UNION ALL SELECT 2, 'nsfw' UNION ALL SELECT COALESCE((SELECT id FROM tags WHERE normalized = 'nsfl' LIMIT 1), ",
        nsfl,
        "), 'nsfl'),
              want AS (SELECT t.item_id, r.id AS tag_id FROM board_threads t JOIN boards b ON b.id = t.board_id JOIN r ON r.name = b.rating JOIN items i ON i.id = t.item_id AND NOT i.is_purged),
              gone AS (DELETE FROM tags_assign a USING want w WHERE a.item_id = w.item_id AND a.tag_id <> w.tag_id AND a.tag_id IN (SELECT id FROM r))
         INSERT INTO tags_assign (item_id, tag_id, user_id)
         SELECT w.item_id, w.tag_id, ",
        anon as i32,
        " FROM want w JOIN tags g ON g.id = w.tag_id WHERE NOT EXISTS (SELECT 1 FROM tags_assign a WHERE a.item_id = w.item_id AND a.tag_id = w.tag_id) ON CONFLICT DO NOTHING"
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(n)
}

/// The replies of purged threads: their files, then the comments (the item itself is gone already).
pub async fn purge_replies(st: &AppState) -> anyhow::Result<u64> {
    let rows = sql!(
        // (not by the thread: its board can be gone)
        "SELECT c.id, c.item_id FROM comments c JOIN board_posts p ON p.comment_id = c.id JOIN items i ON i.id = p.item_id WHERE i.is_purged ORDER BY c.id LIMIT 1000"
    )
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for r in &rows {
        let id = r.i64("id").unwrap_or(0);
        crate::routes::comments::delete_files(st, id as i32, r.i64("item_id").map(|i| i as i32)).await?;
        n += sql!("DELETE FROM comments WHERE id = ", id as i32).execute(&st.db).await?;
    }
    if n > 0 {
        tracing::info!("[BOARDS] Deleted {n} post(s) of purged threads");
    }
    Ok(n)
}

/// Delete a board with its threads. They are gone for everyone when this returns; the files are deleted
/// by [`purge_deleted_boards`], which goes on after a restart. The address is free again.
pub async fn delete_board(st: &AppState, b: &Board, by: Option<i32>) -> anyhow::Result<usize> {
    let id = b.id as i32;
    let mut tx = st.db.begin().await?;
    sql!("UPDATE boards SET deleted = true, banners = '{}', slug = '~' || id WHERE id = ", id).execute(&mut *tx).await?;
    let items: Vec<i32> =
        sql!("UPDATE items SET is_deleted = true, active = false FROM board_threads t WHERE t.item_id = items.id AND t.board_id = ", id, " RETURNING items.id")
            .fetch_scalar_list(&mut *tx)
            .await?;
    tx.commit().await?;
    crate::hidden_items::invalidate();
    let n = items.len();
    crate::routes::reports::resolve_for_deleted_items(st, items, by).await;
    Ok(n)
}

/// One thread (`id`, `dest`, `is_purged`) for good: its files, all that was written under it with its files.
async fn purge_thread(st: &AppState, reposts: &mut Reposts, r: &Row) -> anyhow::Result<()> {
    let id = r.i64("id").unwrap_or(0);
    if !r.bool("is_purged") {
        crate::media::delete::purge_item_with(st, reposts, id, &r.string("dest")).await?;
        sql!("UPDATE items SET is_deleted = true, is_purged = true, active = false WHERE id = ", id as i32).execute(&st.db).await?;
    }
    let posts: Vec<i32> = sql!("SELECT DISTINCT f.comment_id FROM comment_files f JOIN comments c ON c.id = f.comment_id WHERE c.item_id = ", id as i32)
        .fetch_scalar_list(&st.db)
        .await?;
    for c in posts {
        crate::routes::comments::delete_files(st, c, Some(id as i32)).await?;
    }
    sql!("DELETE FROM comments WHERE item_id = ", id as i32).execute(&st.db).await?;
    sql!("DELETE FROM board_threads WHERE item_id = ", id as i32).execute(&st.db).await?;
    crate::private_items::reload_item(st, id).await;
    Ok(())
}

/// Items (`i`) that were threads of a board which is gone: kept as uploads, or in the trash.
const LEFT_OVER: &str = "NOT i.is_purged AND EXISTS (SELECT 1 FROM board_posts p WHERE p.item_id = i.id AND p.is_op)
    AND NOT EXISTS (SELECT 1 FROM board_threads t WHERE t.item_id = i.id)";

/// The threads boards left behind when they were deleted, newest first, at most `max`; `total` in each row.
pub async fn leftovers(st: &AppState, max: i64) -> anyhow::Result<Vec<Row>> {
    let mut q = sql!(
        "SELECT i.id, i.dest, i.is_deleted, i.stamp, count(*) OVER () AS total,
                left(COALESCE(NULLIF(i.title, ''), (SELECT c.content FROM comments c JOIN board_posts p ON p.comment_id = c.id WHERE p.item_id = i.id AND p.is_op), ''), 120) AS title,
                (SELECT count(*) FROM comments c WHERE c.item_id = i.id) - 1 AS replies,
                (SELECT count(*) FROM comment_files f JOIN comments c ON c.id = f.comment_id WHERE c.item_id = i.id) AS files
           FROM items i WHERE "
    );
    q.push(LEFT_OVER).push(" ORDER BY i.id DESC LIMIT ").bind(max);
    q.fetch_all(&st.db).await
}

/// Take [`leftovers`] offline, `only` these or all of them. Their files are deleted by [`purge_leftovers`].
pub async fn hide_leftovers(st: &AppState, only: Option<Vec<i32>>, by: Option<i32>) -> anyhow::Result<Vec<i32>> {
    let mut q = sql!("UPDATE items i SET is_deleted = true, active = false WHERE ");
    q.push(LEFT_OVER);
    if let Some(ids) = only {
        q.push(" AND i.id = ANY(").bind(ids).push("::int[])");
    }
    q.push(" RETURNING i.id");
    let ids: Vec<i32> = q.fetch_scalar_list(&st.db).await?;
    crate::hidden_items::invalidate();
    crate::routes::reports::resolve_for_deleted_items(st, ids.clone(), by).await;
    Ok(ids)
}

/// These [`leftovers`] for good, with every file. One that was cut off is still among them, in the trash.
pub async fn purge_leftovers(st: &AppState, ids: Vec<i32>) -> anyhow::Result<()> {
    let mut q = sql!("SELECT i.id, i.dest, i.is_purged FROM items i WHERE i.is_deleted AND i.id = ANY(", ids, "::int[]) AND ");
    q.push(LEFT_OVER);
    let rows = q.fetch_all(&st.db).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut reposts = Reposts::load(st).await?;
    for r in &rows {
        purge_thread(st, &mut reposts, r).await?;
    }
    tracing::info!("[BOARDS] Deleted {} thread(s) that deleted boards had left", rows.len());
    Ok(())
}

/// Threads in the trash whose replies' files stayed public (deleting a thread left them there once).
pub async fn trash_public_replies(st: &AppState) -> anyhow::Result<()> {
    let ids: Vec<i32> = sql!(
        "SELECT i.id FROM items i WHERE i.is_deleted AND NOT i.is_purged
            AND EXISTS (SELECT 1 FROM board_posts p JOIN comment_files f ON f.comment_id = p.comment_id WHERE p.item_id = i.id) ORDER BY i.id"
    )
    .fetch_scalar_list(&st.db)
    .await?;
    for id in ids {
        crate::media::delete::trash_replies(st, id.into()).await?;
    }
    Ok(())
}

/// The threads of deleted boards for good, whatever state they are in (also what was in the trash): their
/// files, the replies with theirs, then the board. Safe to run twice.
pub async fn purge_deleted_boards(st: &AppState) -> anyhow::Result<()> {
    let threads = || async {
        sql!("SELECT i.id, i.dest, i.is_purged FROM board_threads t JOIN boards b ON b.id = t.board_id JOIN items i ON i.id = t.item_id WHERE b.deleted ORDER BY i.id LIMIT 200")
            .fetch_all(&st.db)
            .await
    };
    let mut rows = threads().await?;
    if !rows.is_empty() {
        let mut reposts = Reposts::load(st).await?;
        while !rows.is_empty() {
            for r in &rows {
                purge_thread(st, &mut reposts, r).await?;
            }
            rows = threads().await?;
        }
    }
    let n = sql!("DELETE FROM boards b WHERE b.deleted AND NOT EXISTS (SELECT 1 FROM board_threads t WHERE t.board_id = b.id)").execute(&st.db).await?;
    if n > 0 {
        tracing::info!("[BOARDS] {n} deleted board(s): all threads and files are gone");
    }
    Ok(())
}

pub async fn run_once(st: &AppState) -> anyhow::Result<()> {
    purge_deleted_boards(st).await?;
    for b in super::list(st).iter() {
        enforce(st, b).await?;
    }
    purge_replies(st).await?;
    sync_ratings(st).await?;
    Ok(())
}

pub fn spawn(st: &AppState) {
    let st = st.clone();
    tokio::spawn(async move {
        let mut first = true;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            // One server at a time; the lock goes with the connection
            let r: anyhow::Result<()> = async {
                let mut c = st.db.begin().await?;
                let mine: Option<bool> = sql!("SELECT pg_try_advisory_xact_lock(hashtext('board_lifetime'))").fetch_scalar(&mut *c).await?;
                if mine == Some(true) {
                    if std::mem::take(&mut first) {
                        trash_public_replies(&st).await?;
                    }
                    run_once(&st).await?;
                }
                c.commit().await?;
                Ok(())
            }
            .await;
            if let Err(e) = r {
                tracing::error!("[BOARDS] Lifetime check failed: {e:#}");
            }
        }
    });
}
