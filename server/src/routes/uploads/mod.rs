//! Upload bypass handlers from index.mjs: `/api/v2/upload` (upload_handler.mjs),
//! `/api/v2/meta/extract-file` + `/api/v2/meta/strip-gps` (meta_*_handler.mjs) and
//! `/api/v2/items/:id/thumbnail` (rethumb_handler.mjs), and `/api/v2/items/:id/file` (replace.rs). They read the raw request body
//! themselves, so they are registered as `pre` routes like the old bypass middleware.
//!
//! The old handlers looked the session up again themselves (the middleware ran in parallel);
//! here the session middleware has already run, so `req.session` is used, which also applies
//! bans, anonymous-access rules and forced password changes.

mod meta;
pub(crate) mod replace;
mod rethumb;
pub(crate) mod upload;

use crate::db::RowExt;
use crate::http::{Req, Res, Router, json_raw};
use crate::session::Session;
use crate::sql;
use crate::state::AppState;
use axum::http::Method;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.pre(Method::POST, r"^\/api\/v2\/upload$", None, upload::handle_upload);
    r.pre(Method::POST, r"^\/api\/v2\/meta\/extract-file$", None, meta::handle_meta_extract);
    r.pre(Method::POST, r"^\/api\/v2\/meta\/strip-gps$", None, meta::handle_meta_strip);
    r.pre(Method::POST, r"^\/api\/v2\/items\/(?<id>[^/]+)\/thumbnail$", None, rethumb::handle_rethumb_upload);
    r.pre(Method::POST, r"^\/api\/v2\/items\/(?<id>[0-9]+)\/file$", None, replace::handle_replace);
}

/// Does an upload by `owner` (the name its items carry) go to the approval queue? Manual
/// approval, or fewer than the trusted threshold of their uploads approved, unless the session has the
/// `upload_skip_approval` permission.
pub(crate) async fn needs_approval(st: &AppState, session: &Session, owner: &str) -> bool {
    if crate::perms::can(st, Some(session), crate::perms::P::UploadSkipApproval) {
        return false;
    }
    if st.settings.manual_approval() {
        return true;
    }
    below_trust(st, owner).await
}

/// `owner` has fewer approved uploads than the trusted threshold (off: 0). Uploads still waiting in
/// the queue don't count, or sending in enough of them would skip it.
pub(crate) async fn below_trust(st: &AppState, owner: &str) -> bool {
    let trusted = st.settings.trusted_uploads();
    if trusted <= 0 {
        return false;
    }
    // (the guests' shared account is as many people as use it: none of them gets trusted)
    if owner == crate::guest::LOGIN {
        return true;
    }
    let q = sql!("SELECT count(*) as count FROM items WHERE username = ", owner.to_string(), " AND active = true AND is_deleted = false");
    match q.fetch_scalar::<i64, _>(&st.db).await {
        Ok(c) => c.unwrap_or(0) < trusted,
        Err(_) => true,
    }
}

/// Largest upload of this visitor in bytes. Guests (no session, or the one `guest::enter` makes)
/// can have their own limit (`guest_posting.max_file_mb`, 0: the members').
pub(crate) fn max_size(st: &AppState, cfg: &crate::config::Config, session: Option<&crate::session::Session>) -> f64 {
    if session.is_none_or(|s| s.guest) {
        if let Some(mb) = cfg.int("guest_posting.max_file_mb").filter(|mb| *mb > 0) {
            return mb as f64 * 1024.0 * 1024.0;
        }
    }
    st.settings.upload_limit(cfg, crate::perms::can(st, session, crate::perms::P::UploadLarge))
}

/// Uploads per account within [`QUOTA_HOURS`] (`main.upload_limit`).
pub(crate) fn upload_quota(cfg: &crate::config::Config) -> i64 {
    cfg.int("main.upload_limit").unwrap_or(69)
}

pub(crate) const QUOTA_HOURS: i64 = 12;

fn recent_uploads(owner: &str) -> crate::db::Sql {
    let since = (crate::util::now_secs() - QUOTA_HOURS * 3600) as i32;
    sql!("SELECT count(*) as count FROM items WHERE username = ", owner.to_string(), " AND stamp > ", since, " AND is_deleted = false")
}

/// `owner`'s uploads that count towards the quota. Only for an early answer: [`insert_in_quota`] decides.
pub(crate) async fn count_recent_uploads(st: &AppState, owner: &str) -> anyhow::Result<i64> {
    Ok(recent_uploads(owner).fetch_scalar::<i64, _>(&st.db).await?.unwrap_or(0))
}

/// Run the `insert into items … returning id` of an upload by `owner`; `None` when `quota` uploads
/// are already there. Counting and inserting happen under a lock per account, so uploads sent at the
/// same time can't all pass the check before the first one is stored.
pub(crate) async fn insert_in_quota(st: &AppState, owner: &str, quota: Option<i64>, insert: crate::db::Sql) -> anyhow::Result<Option<i64>> {
    let mut tx = st.db.begin().await?;
    if let Some(max) = quota {
        sql!("SELECT pg_advisory_xact_lock(hashtextextended(", format!("upload_quota:{owner}"), ", 0))").execute(&mut *tx).await?;
        if recent_uploads(owner).fetch_scalar::<i64, _>(&mut *tx).await?.unwrap_or(0) >= max {
            return Ok(None);
        }
    }
    let row = insert.fetch_optional(&mut *tx).await?;
    let id = row.and_then(|r| r.i64("id")).ok_or_else(|| anyhow::anyhow!("insert returned no id"))?;
    tx.commit().await?;
    Ok(Some(id))
}

/// `sendJson(res, data, code)`: `application/json` without charset.
pub(crate) fn send(v: Value, code: u16) -> Res {
    Ok(json_raw(&v, code))
}

pub(crate) fn fail(code: u16, msg: &str) -> Res {
    send(json!({ "success": false, "msg": msg }), code)
}

/// The handlers accept the CSRF token only from the `X-CSRF-Token` header (checked before the body
/// is read, so a forged upload is rejected without streaming it to disk).
pub(crate) fn csrf_header_ok(req: &Req, session: &Session) -> bool {
    match (session.csrf_token.as_deref().filter(|t| !t.is_empty()), req.header("x-csrf-token")) {
        (Some(expected), Some(got)) => crate::util::ct_eq(got, expected),
        _ => false,
    }
}

/// `Content-Length` when present and numeric.
pub(crate) fn declared_len(req: &Req) -> Option<u64> {
    req.header("content-length").and_then(|v| v.trim().parse().ok())
}

/// Session for an `X-Api-Key` upload (`user_api_keys`, which only has the key's SHA-256); `None`
/// when the key is unknown.
pub(crate) async fn api_key_session(st: &AppState, key: &str) -> anyhow::Result<Option<Session>> {
    let mut q = sql!("SELECT ");
    q.push(crate::session::USER_COLUMNS)
        .push(
            r#" FROM user_api_keys k JOIN "user" ON "user".id = k.user_id LEFT JOIN "user_options" ON "user_options".user_id = "user".id WHERE k.key_hash = "#,
        )
        .bind(crate::util::sha256(key))
        .push(" LIMIT 1");
    let Some(row) = q.fetch_optional(&st.db).await? else { return Ok(None) };
    let mut s = Session::from_row(row)?;
    s.api_key_auth = true;
    Ok(Some(s))
}

/// Tag id by normalized name, creating the tag when missing. None for the ratings, however they are
/// written ("nsfw!" has the same normalized name): those are set as a rating, not as a tag.
pub(crate) async fn ensure_tag(st: &AppState, name: &str) -> anyhow::Result<Option<i64>> {
    if is_rating_name(st, name).await? { Ok(None) } else { ensure_any_tag(st, name).await }
}

/// [`ensure_tag`] for the ratings too.
pub(crate) async fn ensure_any_tag(st: &AppState, name: &str) -> anyhow::Result<Option<i64>> {
    let find = || sql!("select id from tags where normalized = (select slugify(", name, ")) limit 1");
    if let Some(r) = find().fetch_optional(&st.db).await? {
        return Ok(r.i64("id"));
    }
    sql!("insert into tags (tag) values (", name, ")").execute(&st.db).await?;
    Ok(find().fetch_optional(&st.db).await?.and_then(|r| r.i64("id")))
}

/// The database takes this tag name for one of the ratings.
pub(crate) async fn is_rating_name(st: &AppState, name: &str) -> anyhow::Result<bool> {
    Ok(sql!("select slugify(", name, ") in ('sfw', 'nsfw', 'nsfl')").fetch_scalar::<bool, _>(&st.db).await?.unwrap_or(false))
}

/// `INSERT INTO tags_assign ... ON CONFLICT DO NOTHING`
pub(crate) async fn assign_tag(st: &AppState, item_id: i64, tag_id: i64, user_id: i64) -> anyhow::Result<()> {
    sql!("insert into tags_assign (item_id, tag_id, user_id) values (", item_id as i32, ", ", tag_id as i32, ", ", user_id as i32, ") on conflict do nothing")
        .execute(&st.db)
        .await?;
    Ok(())
}

/// `logAnonActivity` (anon_auth.mjs) for anonymous sessions.
pub(crate) async fn log_anon_activity(st: &AppState, req: &Req, action: &str, target_id: Option<i64>, details: Value) {
    let Some(s) = req.session() else { return };
    if s.id == 0 {
        return;
    }
    let cfg = st.cfg();
    let raw_ip = req.real_ip();
    let ip = crate::security::storable_ip(&cfg, &raw_ip);
    let fp = s.fingerprint.clone().or_else(|| s.anon_fingerprint.clone());
    let r = sql!(
        "INSERT INTO anon_activity_log (user_id, fingerprint, hw_fingerprint, ip, action, target_id, details) VALUES (",
        s.id as i32,
        ", ",
        fp,
        ", ",
        Option::<String>::None,
        ", ",
        ip,
        ", ",
        action,
        ", ",
        target_id.map(|t| t as i32),
        ", ",
        details,
        ")"
    )
    .execute(&st.db)
    .await;
    if let Err(e) = r {
        tracing::error!("[ANON_ACTIVITY_LOG] Failed to log activity: {e}");
        return;
    }
    crate::security::log_user_ip(st, s.id, &raw_ip).await;
}
