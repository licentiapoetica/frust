//! `POST /api/v2/upload` (`src/upload_handler.mjs`): file, URL, YouTube and album uploads.

use super::{api_key_session, assign_tag, csrf_header_ok, declared_len, ensure_tag, fail, log_anon_activity, send};
use crate::config::Config;
use crate::db::RowExt;
use crate::http::{Req, Res};
use crate::media::multipart::{self, FilePart, Form, Limits, MpError};
use crate::media::{self, TempPath, mime, queue};
use crate::perms::{self, P};
use crate::session::Session;
use crate::settings as s;
use crate::sql;
use crate::state::AppState;
use axum::body::Body;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

static YT_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new(r"(?i)(?:youtube\.com/\S*(?:(?:/e(?:mbed))?/|watch/?\?(?:\S*?&?v=))|youtu\.be/)([a-zA-Z0-9_-]{6,11})").unwrap()
});
static HTTP_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?i)^https?://").unwrap());

/// Domain-based tags for URL uploads (currently only `youtube`).
fn auto_tags_from_url(url: &str) -> Vec<String> {
    let Ok(u) = url::Url::parse(url) else { return vec![] };
    let host = u.host_str().unwrap_or("").to_lowercase();
    let parts: Vec<&str> = host.split('.').collect();
    let short_slds = ["co", "com", "net", "org", "gov", "edu", "ac", "or", "ne"];
    let domain = if parts.len() >= 3 && short_slds.contains(&parts[parts.len() - 2]) {
        parts[parts.len() - 3..].join(".")
    } else {
        parts[parts.len().saturating_sub(2)..].join(".")
    };
    let yt = |d: &str| d.ends_with("youtube.com") || d.ends_with("youtu.be");
    if yt(&domain) || yt(&host) { vec!["youtube".into()] } else { vec![] }
}

/// URL uploads must be http(s) and must not point at this machine or a private network.
/// The download itself goes through `crate::net_guard`'s proxy, which re-checks every address.
pub fn validate_remote_url(raw: &str) -> Option<url::Url> {
    crate::net_guard::validate_remote_url(raw)
}

/// Form field with the rating of one album item, followed by its place; without it the item has the album's.
const ITEM_RATING: &str = "subf0ck_rating_";

fn rating_tag_id(cfg: &Config, rating: Option<&str>) -> i64 {
    match rating {
        Some("sfw") => 1,
        Some("nsfw") => 2,
        Some("nsfl") => cfg.nsfl_tag_id(),
        _ => 0,
    }
}

fn plural(n: i64) -> &'static str {
    if n != 1 { "s" } else { "" }
}

/// Everything the request settled before processing.
struct Ctx {
    /// Where the links in the reply begin (crate::tor_service::site_url)
    site: String,
    owner: String,
    session: Session,
    manual: bool,
    visibility: i64,
    expires_at: Option<i64>,
    /// Burn after read (crate::burn); such an upload is at least unlisted.
    burn: bool,
    slug: String,
    now: i64,
    title: Option<String>,
    comment: String,
    is_oc: bool,
    is_album: bool,
    total_album_items: usize,
    rating: Option<String>,
    tags: Vec<String>,
    audit_ip: Option<String>,
    max_bytes: f64,
    /// The highest resolution the uploader wants of a link (media::at_height)
    height: Option<i64>,
    /// Uploads the account may have (super::insert_in_quota); `None`: no limit
    quota: Option<i64>,
    /// A thread on a board (crate::boards): the same file may come again, and nobody is subscribed
    board: Option<BoardThread>,
}

/// The row in `board_threads` a new thread gets together with its item.
#[derive(Clone, Copy)]
pub(crate) struct BoardThread {
    pub board: i32,
    /// Started without a file: the item has a stand-in, whatever types the site takes
    pub text_only: bool,
    pub spoiler: bool,
}

/// In the reply of an upload that worked: the new item's number and file.
#[derive(Clone)]
pub(crate) struct Uploaded {
    pub item_id: i64,
    pub dest: String,
    pub mime: String,
}

impl Ctx {
    fn user_id(&self) -> i32 {
        self.session.id as i32
    }

    fn display_name(&self) -> Value {
        self.session.display_name.clone().filter(|d| !d.is_empty()).map(Value::String).unwrap_or(Value::Null)
    }
}

/// A browser's plain form (no JavaScript, snippets/upload-plain.html): no token header, asks for a page.
fn is_plain(req: &Req) -> bool {
    !crate::auth::is_ajax(req)
        && req.header("x-csrf-token").is_none()
        && req.header("x-api-key").is_none()
        && req.header("accept").is_some_and(|a| a.contains("text/html"))
}

pub async fn handle_upload(st: AppState, req: Req) -> Res {
    if !is_plain(&req) {
        return upload(st, req, false).await;
    }
    let cookie = crate::nojs::flash_cookie_attrs(&st.cfg());
    // in the address, as a file that is too large is refused before the form's fields are read
    let back = req.query("back").and_then(crate::nojs::safe_back).unwrap_or_else(|| "/upload".into());
    let resp = match upload(st, req, true).await {
        Ok(r) => r,
        Err(e) => e.into_response_for(true),
    };
    // on to the new item; anything else back to the page the form is on, with the message
    let (parts, body) = resp.into_parts();
    let bytes = http_body_util::BodyExt::collect(body).await.map(|b| b.to_bytes()).unwrap_or_default();
    let reply: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let to = reply["redirect"].as_str().and_then(crate::nojs::safe_back).unwrap_or(back);
    Ok(crate::nojs::finish_upload(&cookie, &to, axum::response::Response::from_parts(parts, Body::from(bytes))).await)
}

/// `plain`: [`is_plain`]; the token and the captcha's answer are in the form then.
async fn upload(st: AppState, mut req: Req, plain: bool) -> Res {
    let cfg = st.cfg();
    if req.session.is_none() && cfg.enabled("websrv.enable_user_api_keys") {
        if let Some(key) = req.header("x-api-key").map(str::to_string) {
            match api_key_session(&st, &key).await {
                Ok(Some(sess)) => {
                    if sess.banned || crate::security::api_key_ip_banned(&st, &req, &sess).await {
                        return fail(403, "Account banned");
                    }
                    req.session = Some(sess);
                }
                Ok(None) => {}
                Err(e) => tracing::error!("[UPLOAD] API key lookup error: {e}"),
            }
        }
    }
    let session = match req.session.clone() {
        Some(s) => s,
        // a visitor without an account (crate::guest)
        None => match crate::guest::enter(&st, &req, P::Upload, req.header("x-csrf-token")).await? {
            Ok(s) => s,
            Err(refused) => return Ok(refused),
        },
    };
    if !perms::can(&st, Some(&session), P::Upload) {
        return Ok(perms::denied(P::Upload));
    }
    if !plain && !session.guest && !session.api_key_auth && !csrf_header_ok(&req, &session) {
        return fail(403, "Invalid CSRF token");
    }
    let no_captcha = || send(json!({ "success": false, "msg": "Please complete the captcha.", "captcha_required": "upload" }), 403);
    if !plain && !crate::cap::take_any(&st, &req, &session, crate::cap::Scope::Upload).await {
        return no_captcha();
    }

    let max = st.settings.upload_limit(&cfg, perms::can(&st, Some(&session), P::UploadLarge));

    let ct = req.content_type().to_string();
    let form = if ct.contains("multipart/form-data") {
        let Some(boundary) = multipart::boundary(&ct) else { return fail(400, "Invalid multipart boundary") };
        let body = req.take_body().unwrap_or_else(Body::empty);
        match multipart::parse(body, &boundary, declared_len(&req), &cfg.paths.tmp, Limits::total(max as u64)).await {
            Ok(f) => f,
            Err(MpError::TooLarge) => return too_large(&session, max),
            Err(MpError::Invalid(e)) => {
                tracing::warn!("[UPLOAD] Malformed multipart body from {}: {e}", session.user);
                Form::default()
            }
            Err(MpError::Io(e)) => return Err(e.into()),
        }
    } else if ct.contains("application/json") || ct.contains("application/x-www-form-urlencoded") {
        if declared_len(&req).is_some_and(|l| l as f64 > max) {
            return too_large(&session, max);
        }
        let Ok(bytes) = req.body_bytes(max as usize).await else { return too_large(&session, max) };
        if ct.contains("application/json") {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) => Form::from_json(&v),
                Err(_) => return fail(400, "Invalid JSON body"),
            }
        } else {
            Form::from_urlencoded(&bytes)
        }
    } else {
        return fail(400, "Invalid content type");
    };

    if plain {
        let (sent, token) = (form.text("csrf_token").unwrap_or("").trim(), session.csrf_token.as_deref().unwrap_or(""));
        // (a guest has none: one means the page was made for somebody whose login is over, see guest::enter)
        if session.guest && !sent.is_empty() {
            return fail(401, "You are no longer logged in.");
        }
        if !session.guest && (token.is_empty() || !crate::util::ct_eq(sent, token)) {
            return fail(403, "Invalid CSRF token");
        }
        let (id, answer) = (form.text("cap-image-id"), form.text("cap-image-answer"));
        if !crate::cap::take_answer(&st, &req, &session, crate::cap::Scope::Upload, id, answer).await {
            return no_captcha();
        }
    }
    // (the upload forms have a checkbox for it: snippets/upload-tos.html)
    if session.guest && !form.flag("tos") {
        return fail(403, "Confirm that you have read the rules and terms first.");
    }

    // Everything has arrived: from here on the upload is finished even if the connection is lost
    let work = tokio::spawn(async move {
        match process(&st, &req, &cfg, session, &form, max).await {
            Ok(r) => Ok(r),
            Err(e) => send(json!({ "success": false, "msg": crate::util::log_error(&format!("{:#}", e.0), "Upload failed") }), 500),
        }
    });
    if plain {
        // (becomes a redirect, which has to wait for the result)
        return work.await?;
    }
    crate::http::slow_json(work, crate::http::SLOW_REPLY).await
}

fn too_large(session: &Session, limit: f64) -> Res {
    // the uploader picked too big a file: a warning, not a server error
    tracing::warn!("[UPLOAD] [BODY_TOO_LARGE] User: {}. Limit: {}", session.user, crate::util::format_size_f(limit));
    fail(413, &format!("File too large (max {})", crate::util::format_size_f(limit)))
}

async fn process(st: &AppState, req: &Req, cfg: &Config, session: Session, form: &Form, max: f64) -> Res {
    let count = |n: &str| form.entries.iter().filter(|(k, _)| k == n).count();
    let mut raw_files: Vec<FilePart> = if count("files") > 1 {
        form.files("files").into_iter().cloned().collect()
    } else if count("file") > 1 {
        form.files("file").into_iter().cloned().collect()
    } else if let Some(f) = form.file("files") {
        vec![f.clone()]
    } else if let Some(f) = form.file("file") {
        vec![f.clone()]
    } else {
        vec![]
    };
    let mut input_url: Option<String> = form.text("url").map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
    if input_url.is_none() {
        if let Some(f) = form.text("file").map(str::trim).filter(|f| HTTP_RE.is_match(f)) {
            input_url = Some(f.to_string());
        }
    }
    if let Some(u) = &input_url {
        raw_files.clear();
        if let Ok(mut parsed) = url::Url::parse(u) {
            if parsed.query_pairs().any(|(k, _)| k == "igsh") {
                let kept: Vec<(String, String)> = parsed.query_pairs().filter(|(k, _)| k != "igsh").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
                if kept.is_empty() {
                    parsed.set_query(None);
                } else {
                    parsed.query_pairs_mut().clear().extend_pairs(kept);
                }
                input_url = Some(parsed.to_string());
            }
        }
    }
    let file: Option<FilePart> = raw_files.first().cloned();

    let rating = form.text("rating").map(str::to_string);
    let comment = form.joined("comment").map(|c| c.trim().to_string()).unwrap_or_default();
    let mut title: Option<String> = form.joined("title").map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).map(|t| t.chars().take(500).collect());
    let is_oc = form.flag("is_oc");

    let album_urls: Vec<(usize, String)> =
        (0..101).filter_map(|i| form.text(&format!("subf0ck_url_{i}")).map(str::trim).filter(|u| HTTP_RE.is_match(u)).map(|u| (i, u.to_string()))).collect();
    let total_album_items = raw_files.len() + album_urls.len();
    let album_requested = form.flag("is_album") || (total_album_items > 1 && !form.truthy("is_shitpost"));
    if album_requested && !cfg.enabled("websrv.albums_enabled") {
        return fail(403, "Albums are disabled");
    }
    let is_album = album_requested && total_album_items > 1;
    let is_shitpost = !is_album && (form.flag("is_shitpost") || cfg.get("websrv.shitpost_mode") == &Value::Bool(true));

    let max_album = [cfg.int("websrv.max_album_items"), cfg.int("websrv.max_album_images")].into_iter().flatten().find(|v| *v != 0).unwrap_or(100);
    if is_album && total_album_items as i64 > max_album {
        return fail(400, &format!("Album exceeds maximum limit of {max_album} items"));
    }
    if file.is_none() && input_url.is_none() && album_urls.is_empty() {
        return fail(400, "No file or URL provided");
    }
    if file.is_none() && input_url.is_none() {
        input_url = Some(album_urls[0].1.clone());
    }
    if input_url.is_some() && cfg.is_false("websrv.web_url_upload") {
        return fail(403, "URL uploads are disabled");
    }
    if input_url.is_some() && !perms::can(st, Some(&session), P::UploadUrl) {
        return Ok(perms::denied(P::UploadUrl));
    }
    if let Some(u) = &input_url {
        if validate_remote_url(u).is_none() {
            return fail(400, "Invalid URL");
        }
    }

    // Visibility: header, body field, user default, system default
    let raw_visibility = req.header("x-upload-visibility").filter(|h| !h.is_empty()).map(str::to_string).or_else(|| form.joined("visibility"));
    let mut visibility = media::upload_visibility(cfg, &session, raw_visibility);

    let raw_expiry = req
        .header("x-upload-expiry")
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .or_else(|| form.joined("expiry").filter(|v| !v.is_empty()))
        .or_else(|| form.joined("expires_at").filter(|v| !v.is_empty()));
    let raw_expiry = match media::resolve_custom_expiry(raw_expiry, form.joined("expiry_amount").as_deref(), form.joined("expiry_unit").as_deref()) {
        Ok(e) => e,
        Err(msg) => return fail(400, msg),
    };
    let now = crate::util::now_secs();
    let expires_at = media::calculate_expires_at(cfg, raw_expiry.as_deref(), now);
    // Burn after read belongs to the expiring uploads; it keeps the upload out of every listing
    let burn = s::enable_expiring_uploads(cfg)
        && media::truthy_flag(req.header("x-upload-burn").map(str::to_string).or_else(|| form.joined("burn_after_read")).as_deref());
    if burn {
        visibility = visibility.max(1);
    }
    // (private is for its uploader alone: a guest couldn't open it again)
    if session.guest {
        visibility = visibility.min(1);
    }
    let slug = crate::util::generate_slug(11);

    if let Some(max_len) = cfg.get("main.comment_max_length").as_f64() {
        if !comment.is_empty() && comment.chars().count() as f64 > max_len {
            return fail(400, &format!("Comment too long (max {} characters)", crate::util::js_num(max_len)));
        }
    }

    let effective_rating = rating.filter(|r| ["sfw", "nsfw", "nsfl"].contains(&r.as_str()));
    let admin_api = session.api_key_auth && session.admin;
    if !is_shitpost && !admin_api && effective_rating.is_none() {
        return fail(400, "Rating (sfw/nsfw/nsfl) is required");
    }
    if is_shitpost && !admin_api && cfg.get("websrv.shitpost_require_rating") == &Value::Bool(true) && effective_rating.is_none() {
        return fail(400, "Rating (sfw/nsfw/nsfl) is required for each item");
    }
    // The upload's rating and those of single album items (`subf0ck_rating_<place>`)
    let own_ratings = form.entries.iter().filter(|(k, _)| is_album && k.starts_with(ITEM_RATING)).filter_map(|(k, _)| form.text(k)).filter(|r| !r.is_empty());
    for r in effective_rating.as_deref().into_iter().chain(own_ratings) {
        if !["sfw", "nsfw", "nsfl"].contains(&r) {
            return fail(400, "Unknown rating of an album item");
        }
        if r == "nsfl" && !cfg.enable_nsfl() {
            return fail(400, "NSFL mode is currently disabled");
        }
        if session.guest && !crate::guest::may_rate_as(cfg, r) {
            return fail(403, &format!("{} uploads need an account", r.to_uppercase()));
        }
    }

    let is_rating = |t: &str| ["sfw", "nsfw", "nsfl"].contains(&t.to_lowercase().as_str());
    let user_tags: Vec<String> =
        form.joined("tags").map(|t| t.split(',').map(str::trim).filter(|t| !t.is_empty() && !is_rating(t)).map(str::to_string).collect()).unwrap_or_default();
    let auto_tags = match (&input_url, &file) {
        (Some(u), None) => auto_tags_from_url(u),
        _ => vec![],
    };
    let mut tags: Vec<String> = Vec::new();
    for t in user_tags.iter().chain(auto_tags.iter()) {
        if !tags.contains(t) {
            tags.push(t.clone());
        }
    }

    let min_tags = st.settings.min_tags();
    let shitpost_min = if is_shitpost { crate::config::as_int(cfg.get("websrv.shitpost_min_tags")).unwrap_or(0) } else { 0 };
    if !is_shitpost && min_tags > 0 && (user_tags.len() as i64) < min_tags {
        return fail(400, &format!("At least {min_tags} tag{} required", plural(min_tags)));
    }
    if is_shitpost && shitpost_min > 0 && (user_tags.len() as i64) < shitpost_min {
        return fail(400, &format!("At least {shitpost_min} tag{} required", plural(shitpost_min)));
    }

    let allowed = mime::allowed_mimes(cfg);
    if let (Some(f), None) = (&file, &input_url) {
        let mut m = f.content_type.clone();
        if (m == "application/octet-stream" || m.is_empty() || m == "application/x-www-form-urlencoded") && f.filename.to_lowercase().ends_with(".swf") {
            m = "application/x-shockwave-flash".into();
        }
        if !allowed.contains(&m) {
            return fail(400, &format!("Invalid file type: {m}"));
        }
    }
    if is_album {
        for (i, f) in raw_files.iter().enumerate() {
            if f.size == 0 {
                return fail(400, &format!("Album item #{} is empty", i + 1));
            }
        }
    }

    let owner = s::session_owner_name(Some(&session)).unwrap_or_else(|| session.user.clone());
    let manual = super::needs_approval(st, &session, &owner).await;
    // (guests share an account: theirs counts per address, below)
    let audit_ip = if session.guest { crate::guest::stored_ip(cfg, req) } else { crate::security::storable_ip(cfg, &req.real_ip()) };
    let quota = (!manual && !session.guest && !perms::can(st, Some(&session), P::UploadUnlimited)).then(|| super::upload_quota(cfg));
    if let Some(limit) = quota {
        if super::count_recent_uploads(st, &owner).await? >= limit {
            return over_quota(limit);
        }
    }

    let ctx = Ctx {
        site: crate::tor_service::site_url(cfg, req),
        owner,
        session,
        manual,
        visibility,
        expires_at,
        burn,
        slug,
        now,
        title: title.take(),
        comment,
        is_oc,
        is_album,
        total_album_items,
        rating: effective_rating,
        tags,
        audit_ip,
        max_bytes: max,
        height: form.text("max_height").and_then(|h| h.trim().parse().ok()),
        quota,
        board: None,
    };

    if file.is_none() {
        if let Some(u) = &input_url {
            if let Some(c) = YT_RE.captures(u) {
                if cfg.enabled("websrv.enable_youtube_upload") {
                    return youtube_upload(st, req, cfg, &ctx, c[1].to_string(), &album_urls).await;
                }
            }
            if !st.settings.bypass_duplicate_check() {
                if let Some(id) = queue::check_repost_link(st, u).await? {
                    return already(st, &ctx.session, "This URL has already been uploaded", id).await;
                }
            }
        }
    }

    if !ctx.session.guest {
        return file_upload(st, req, cfg, &ctx, form, file, raw_files, input_url, album_urls).await;
    }
    let counted = match crate::guest::throttle(st, req, P::Upload).await? {
        Ok(id) => id,
        Err(refused) => return Ok(refused),
    };
    let r = file_upload(st, req, cfg, &ctx, form, file, raw_files, input_url, album_urls).await;
    if !r.as_ref().is_ok_and(|r| r.extensions().get::<Uploaded>().is_some()) {
        crate::security::settle_attempt(st, Some(counted), crate::security::Settle::Withdraw).await;
    }
    r
}

fn over_quota(limit: i64) -> Res {
    fail(429, &format!("Rate limit exceeded. You can only upload {limit} files every {} hours.", super::QUOTA_HOURS))
}

/// Insert an `album_items` row; returns its id.
#[allow(clippy::too_many_arguments)]
async fn insert_album_item(
    st: &AppState,
    item_id: i64,
    dest: &str,
    mime: &str,
    size: i64,
    checksum: &str,
    phash: Option<String>,
    dims: Option<(i32, i32)>,
    order: i64,
    slug: &str,
) -> anyhow::Result<Option<i64>> {
    let row = sql!(
        "INSERT INTO album_items (item_id, dest, mime, size, checksum, phash, width, height, order_index, slug) VALUES (",
        item_id as i32,
        ", ",
        dest,
        ", ",
        mime,
        ", ",
        size.min(i32::MAX as i64) as i32,
        ", ",
        checksum,
        ", ",
        phash,
        ", ",
        dims.map(|d| d.0),
        ", ",
        dims.map(|d| d.1),
        ", ",
        order as i32,
        ", ",
        slug,
        ") RETURNING id"
    )
    .fetch_optional(&st.db)
    .await?;
    Ok(row.and_then(|r| r.i64("id")))
}

async fn add_common_tags(st: &AppState, ctx: &Ctx, item_id: i64, extra: &[&str]) -> anyhow::Result<()> {
    let uid = ctx.session.id;
    for t in ctx.tags.iter().map(String::as_str).chain(if ctx.is_oc { vec!["oc", "original content"] } else { vec![] }).chain(extra.iter().copied()) {
        if let Some(tag_id) = ensure_tag(st, t).await? {
            assign_tag(st, item_id, tag_id, uid).await?;
        }
    }
    Ok(())
}

async fn insert_comment(st: &AppState, ctx: &Ctx, item_id: i64) {
    if ctx.comment.is_empty() || !st.cfg().enabled("enable_comments") {
        return;
    }
    let content = crate::wordfilter::apply_word_filter(st, &ctx.comment).await;
    if let Err(e) = sql!(
        "INSERT INTO comments (item_id, user_id, content, ip) VALUES (",
        item_id as i32,
        ", ",
        ctx.user_id(),
        ", ",
        content,
        ", ",
        ctx.audit_ip.clone(),
        ")"
    )
    .execute(&st.db)
    .await
    {
        tracing::error!("[UPLOAD HANDLER] Failed to insert comment: {e}");
    }
}

async fn subscribe_uploader(st: &AppState, cfg: &Config, ctx: &Ctx, item_id: i64) {
    if !cfg.enabled("enable_comments") || ctx.board.is_some() || ctx.session.guest {
        return;
    }
    if let Err(e) = sql!("INSERT INTO comment_subscriptions (user_id, item_id) VALUES (", ctx.user_id(), ", ", item_id as i32, ") ON CONFLICT DO NOTHING")
        .execute(&st.db)
        .await
    {
        tracing::error!("[UPLOAD HANDLER] Failed to auto-subscribe uploader: {e}");
    }
}

fn new_item_payload(cfg: &Config, ctx: &Ctx, item_id: i64, dest: &str, mime: &str) -> Value {
    json!({
        "id": item_id,
        "dest": dest,
        "mime": mime,
        "username": ctx.owner,
        "display_name": ctx.display_name(),
        "tag_id": rating_tag_id(cfg, ctx.rating.as_deref()),
        "is_oc": ctx.is_oc,
        // the item's address only uses the slug when slugs are enabled (item_slugs)
        "slug": if crate::settings::enable_item_slugs(cfg) { json!(ctx.slug) } else { Value::Null },
        "visibility": ctx.visibility,
        "is_album": ctx.is_album,
        "album_count": if ctx.is_album { ctx.total_album_items } else { 0 },
    })
}

async fn notify_new_item(st: &AppState, payload: &Value) {
    if let Err(e) = sql!("SELECT pg_notify('new_item', ", payload.to_string(), ")").execute(&st.db).await {
        tracing::error!("[UPLOAD] new_item notify failed: {e}");
    }
}

#[allow(clippy::too_many_arguments)]
fn success(cfg: &Config, ctx: &Ctx, item_id: i64, dest: &str, mime: &str, file_url: Value) -> Res {
    if ctx.expires_at.is_some() {
        crate::media::delete::expiry_changed();
    }
    let base = &ctx.site;
    // the new item's address: its slug when slugs are enabled, else its id (like every item link)
    let slugs = crate::settings::enable_item_slugs(cfg);
    let route = if slugs { format!("/{}", ctx.slug) } else { format!("/{item_id}") };
    let msg = if ctx.manual { "Upload successful! Your upload is pending admin approval." } else { "Upload successful! Your upload is now live." };
    let mut v = json!({
        "success": true,
        "msg": msg,
        "itemid": item_id,
        "slug": if slugs { json!(ctx.slug) } else { Value::Null },
        "visibility": ctx.visibility,
        "burn_after_read": ctx.burn,
        "manual_approval": ctx.manual,
        "redirect": if ctx.manual { Value::Null } else { Value::String(route.clone()) },
        "url": if ctx.manual { format!("{base}/pending#i{item_id}") } else { format!("{base}{route}") },
        "status": if ctx.manual { "pending" } else { "live" },
        "status_url": format!("{base}/pending#i{item_id}"),
        "status_api": format!("{base}/api/v2/uploads/{item_id}/status"),
        "file_url": file_url,
        "dest": dest,
        "mime": mime,
        "tag_id": rating_tag_id(cfg, ctx.rating.as_deref()),
        "is_oc": ctx.is_oc,
        "thumb": if ctx.manual { format!("/pending/t/{item_id}.webp") } else { crate::thumbs::url(item_id) },
    });
    let o = v.as_object_mut().expect("object");
    let album_count = if ctx.is_album { ctx.total_album_items } else { 0 };
    // Key order of the old responses (YouTube vs. file uploads differ slightly)
    if mime == "video/youtube" {
        o.insert("display_name".into(), ctx.display_name());
        o.insert("username".into(), json!(ctx.owner));
        o.insert("is_album".into(), json!(ctx.is_album));
        o.insert("album_count".into(), json!(album_count));
    } else {
        o.insert("is_album".into(), json!(ctx.is_album));
        o.insert("album_count".into(), json!(album_count));
        o.insert("display_name".into(), ctx.display_name());
        o.insert("username".into(), json!(ctx.owner));
    }
    let mut r = send(v, 200)?;
    r.extensions_mut().insert(Uploaded { item_id, dest: dest.into(), mime: mime.into() });
    Ok(r)
}

// ── YouTube embeds ──────────────────────────────────────────────────────────

async fn youtube_upload(st: &AppState, req: &Req, cfg: &Config, ctx: &Ctx, video_id: String, album_urls: &[(usize, String)]) -> Res {
    let yt_url = format!("https://www.youtube.com/watch?v={video_id}");
    let filename = format!("yt:{video_id}");
    let checksum = format!("yt_{video_id}_{}", crate::util::now_ms());
    let insert = sql!(
        "insert into items (src, dest, mime, size, checksum, phash, username, userchannel, usernetwork, stamp, active, is_oc, title, visibility, slug, expires_at, uploader_ip, burn_after_read) values (",
        yt_url.clone(),
        ", ",
        filename.clone(),
        ", 'video/youtube', 0, ",
        checksum,
        ", NULL, ",
        ctx.owner.clone(),
        ", 'web', 'web', ",
        ctx.now as i32,
        ", ",
        !ctx.manual,
        ", ",
        ctx.is_oc,
        ", ",
        ctx.title.clone(),
        ", ",
        ctx.visibility as i32,
        ", ",
        ctx.slug.clone(),
        ", ",
        ctx.expires_at,
        ", ",
        ctx.audit_ip.clone(),
        ", ",
        ctx.burn,
        ") RETURNING id"
    );
    let Some(item_id) = super::insert_in_quota(st, &ctx.owner, ctx.quota, insert).await? else {
        return over_quota(ctx.quota.unwrap_or(0));
    };
    st.invalidate_upload_count_cache(&ctx.owner);

    if ctx.session.is_anon {
        log_anon_activity(st, req, "upload", Some(item_id), json!({ "type": "youtube", "videoId": video_id, "slug": ctx.slug })).await;
    }
    if ctx.visibility == 2 {
        crate::private_items::reload_item(st, item_id).await;
    }
    subscribe_uploader(st, cfg, ctx, item_id).await;

    let t = queue::gen_thumbnail(cfg, &filename, "video/youtube", item_id, &yt_url, ctx.manual, 512).await;
    let _ = t;

    if ctx.rating.is_some() {
        assign_tag(st, item_id, rating_tag_id(cfg, ctx.rating.as_deref()), ctx.session.id).await?;
        queue::gen_blurred_thumbnail(cfg, item_id, ctx.manual).await;
    }
    for tag in &ctx.tags {
        if let Some(id) = ensure_tag(st, tag).await? {
            assign_tag(st, item_id, id, ctx.session.id).await?;
        }
    }
    insert_comment(st, ctx, item_id).await;
    if ctx.is_oc {
        for name in ["oc", "original content"] {
            if let Some(id) = ensure_tag(st, name).await? {
                assign_tag(st, item_id, id, ctx.session.id).await?;
            }
        }
    }
    if !ctx.manual {
        st.caches.feed_count.clear();
        notify_new_item(st, &new_item_payload(cfg, ctx, item_id, &filename, "video/youtube")).await;
    }

    // URL-only album: the first video is the cover, further YouTube links become sub-items
    if ctx.is_album && !album_urls.is_empty() {
        let cover_checksum = format!("yt_{video_id}_cover_{}", crate::util::now_ms());
        insert_album_item(st, item_id, &filename, "video/youtube", 0, &cover_checksum, None, None, 0, &crate::util::generate_slug(11)).await?;
        sql!("UPDATE items SET is_album = true, album_count = ", ctx.total_album_items as i32, " WHERE id = ", item_id as i32).execute(&st.db).await?;
        for (ui, (_, u)) in album_urls.iter().enumerate().skip(1) {
            let Some(c) = YT_RE.captures(u) else { continue };
            let sub_id = &c[1];
            let sub_checksum = format!("yt_{sub_id}_{}_{ui}", crate::util::now_ms());
            insert_album_item(st, item_id, &format!("yt:{sub_id}"), "video/youtube", 0, &sub_checksum, None, None, ui as i64, &crate::util::generate_slug(11))
                .await?;
            // The old code also rendered t/<album_item_id>.webp here, which overwrote the
            // thumbnail of the unrelated item with that id; album YouTube thumbs come from
            // img.youtube.com, so nothing is generated.
        }
    }
    if ctx.burn {
        crate::burn::reload_item(st, item_id).await;
    }
    success(cfg, ctx, item_id, &filename, "video/youtube", Value::Null)
}

// ── Files and downloaded URLs ───────────────────────────────────────────────

/// Removes leftovers named `<uuid>.*` in the temp dir (partial yt-dlp downloads etc.).
struct PrefixCleanup {
    dir: PathBuf,
    prefix: String,
}

impl Drop for PrefixCleanup {
    fn drop(&mut self) {
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(&self.prefix) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

fn last_line(out: &crate::proc::Output) -> Option<String> {
    out.stdout_str().lines().map(str::trim).rfind(|l| !l.is_empty()).map(str::to_string)
}

enum Download {
    Ok(PathBuf),
    Failed(&'static str),
}

/// yt-dlp (preferred format, then any), then plain curl.
async fn download(cfg: &Config, url: &str, uuid: &str, max: f64) -> Download {
    let tmp = &cfg.paths.tmp;
    let out_tpl = tmp.join(format!("{uuid}.%(ext)s")).to_string_lossy().into_owned();
    let max_k = format!("{}k", crate::util::js_num(max / 1024.0));
    // The SSRF guard (crate::net_guard), which goes out through main.socks when set
    let proxy = media::proxy_url_for(cfg, url);
    let mut base: Vec<&str> = Vec::new();
    base.extend(["--proxy", proxy.as_str()]);
    let js_runtime = media::ytdlp_js_runtime(cfg);
    base.extend(["--js-runtimes", js_runtime.as_str(), "--geo-bypass", "--newline", "--no-colors"]);
    let cookies = media::youtube_cookies::CookieFile::for_link(cfg, url).map(|c| (c.args(), c));
    base.extend(cookies.iter().flat_map(|(a, _)| a.iter().map(String::as_str)));
    // `--max-filesize` only knows the size the server announces; this one watches what arrives
    let size_limit = crate::proc::SizeLimit { dir: tmp.clone(), prefix: format!("{uuid}."), max: max as u64 };
    let quiet = || crate::proc::Opts { quiet: true, size_limit: Some(size_limit.clone()), ..Default::default() };
    const TOO_LARGE: Download = Download::Failed("File too large");

    let mut a1 = base.clone();
    let d = media::ytdlp_download_args(cfg, url, &out_tpl, &max_k, true);
    a1.extend(d.iter().map(String::as_str));
    let mut downloaded = match crate::proc::spawn_with("yt-dlp", &a1, quiet()).await {
        Ok(o) => last_line(&o),
        Err(e) if e.is::<crate::proc::TooLarge>() => return TOO_LARGE,
        Err(_) if url.to_lowercase().contains("instagram.com") => return Download::Failed("Failed to download Instagram URL"),
        Err(_) => {
            let mut a2 = base.clone();
            let d = media::ytdlp_download_args(cfg, url, &out_tpl, &max_k, false);
            a2.extend(d.iter().map(String::as_str));
            match crate::proc::spawn_with("yt-dlp", &a2, quiet()).await {
                Ok(o) => last_line(&o),
                Err(e) if e.is::<crate::proc::TooLarge>() => return TOO_LARGE,
                // (curl would only get YouTube's page)
                Err(e) if media::youtube_cookies::is_youtube(url) => {
                    let why = media::youtube_cookies::refusal(&e.to_string(), cookies.is_some()).unwrap_or_default();
                    tracing::warn!("[UPLOAD] YouTube refused {url}: {why}");
                    return Download::Failed("YouTube won't hand over the video");
                }
                Err(_) => {
                    let fallback = tmp.join(format!("{uuid}.curl_tmp"));
                    let fb = fallback.to_string_lossy().into_owned();
                    let referer = url::Url::parse(url)
                        .ok()
                        .map(|u| {
                            let mut host = u.host_str().unwrap_or("").to_string();
                            if host.contains("imgur.com") {
                                host = "imgur.com".into();
                            }
                            format!("{}://{host}/", u.scheme())
                        })
                        .unwrap_or_else(|| url.to_string());
                    let max_b = crate::util::js_num(max);
                    let mut c: Vec<&str> = vec![
                        "-s",
                        "-S",
                        "-f",
                        "-L",
                        "--proto",
                        "=http,https",
                        "--proto-redir",
                        "=http,https",
                        url,
                        "-o",
                        &fb,
                        "--max-filesize",
                        &max_b,
                        "--connect-timeout",
                        "30",
                        "--max-time",
                        "300",
                        "--user-agent",
                        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
                        "--referer",
                        &referer,
                        "-H",
                        "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
                        "-H",
                        "Accept-Language: en-US,en;q=0.9",
                    ];
                    c.extend(["--proxy", proxy.as_str()]);
                    match crate::proc::spawn_with("curl", &c, quiet()).await {
                        Ok(_) => {}
                        Err(e) if e.is::<crate::proc::TooLarge>() => return TOO_LARGE,
                        Err(_) => return Download::Failed("Failed to download file from URL"),
                    }
                    Some(fb)
                }
            }
        }
    };
    // yt-dlp reports the final path: accept it only inside our temp dir and with our prefix
    let tmp_real = tokio::fs::canonicalize(tmp).await.unwrap_or(tmp.clone());
    if let Some(p) = downloaded.take() {
        let pb = PathBuf::from(&p);
        if let Ok(real) = tokio::fs::canonicalize(&pb).await {
            let inside =
                real.parent() == Some(tmp_real.as_path()) && real.file_name().map(|n| n.to_string_lossy().starts_with(&format!("{uuid}."))).unwrap_or(false);
            if inside && real.is_file() {
                return Download::Ok(real);
            }
        }
    }
    Download::Failed("Failed to download file from URL")
}

async fn analyse_sub(path: &Path, mime: &str) -> (anyhow::Result<String>, Option<String>, Option<(i32, i32)>) {
    tokio::join!(queue::sha256_file(path), queue::generate_phash(path), queue::dimensions(path, mime))
}

#[allow(clippy::too_many_arguments)]
async fn file_upload(
    st: &AppState,
    req: &Req,
    cfg: &Config,
    ctx: &Ctx,
    form: &Form,
    file: Option<FilePart>,
    raw_files: Vec<FilePart>,
    input_url: Option<String>,
    album_urls: Vec<(usize, String)>,
) -> Res {
    let uuid = queue::genuuid();
    let _cleanup = PrefixCleanup { dir: cfg.paths.tmp.clone(), prefix: format!("{uuid}.") };
    let tmp = TempPath::new(cfg.paths.tmp.join(format!("{uuid}.tmp")));
    for d in [cfg.paths.tmp.clone(), cfg.paths.pending.join("b"), cfg.paths.pending.join("t"), cfg.paths.pending.join("ca")] {
        tokio::fs::create_dir_all(d).await?;
    }

    if let Some(f) = &file {
        media::move_file(&f.path, &tmp.path).await?;
    } else if let Some(u) = &input_url {
        let own = crate::proc::own_download_turn(cfg, &ctx.owner).await;
        let got = download(&media::at_height(cfg, ctx.height), u, &uuid, ctx.max_bytes).await;
        drop(own);
        match got {
            Download::Ok(p) => {
                if tokio::fs::metadata(&p).await?.len() as f64 > ctx.max_bytes {
                    return fail(400, "File too large");
                }
                if p != tmp.path {
                    media::move_file(&p, &tmp.path).await?;
                }
            }
            Download::Failed(msg) => return fail(400, msg),
        }
    }

    let mut actual = mime::detect(&tmp.path).await?;
    let allowed = mime::allowed_mimes(cfg);
    // (a board has its own types: routes/boards/post.rs has checked them)
    if !allowed.contains(&actual) && ctx.board.is_none() {
        return fail(400, &format!("Invalid file type detected: {actual}"));
    }
    if actual == "application/pdf" && !st.settings.enable_pdf() {
        return fail(403, "PDF uploads are currently disabled.");
    }
    if mime::too_many_pixels(&tmp.path, &actual).await {
        return fail(400, mime::TOO_MANY_PIXELS);
    }
    let archive = mime::is_archive_mime(cfg, &actual);
    if archive && cfg.is_false("websrv.enable_archive") {
        return fail(403, "Archive uploads are currently disabled.");
    }
    if mime::needs_transcode(&actual) {
        let converted = TempPath::new(PathBuf::from(format!("{}.mp4", tmp.path.display())));
        match media::transcode::transcode_to_mp4(&tmp.path, &converted.path).await {
            Ok(()) => {
                tokio::fs::rename(&converted.path, &tmp.path).await?;
                actual = "video/mp4".into();
            }
            Err(e) => {
                tracing::error!("[UPLOAD] Transcode to mp4 failed: {e}");
                return fail(400, "Could not convert this video to a playable format.");
            }
        }
    }

    // (before the checksum: a repaired file has another one)
    if !media::repair_timestamps(&tmp.path, &actual).await {
        return fail(400, media::BROKEN_TIMESTAMPS_MSG);
    }

    // Phase A: checksum, perceptual hash, dimensions, audio-only MP4 detection
    let needs_audio_probe = actual == "video/mp4" || actual == "video/quicktime";
    let orig_ext = match (&file, &input_url) {
        (Some(f), _) => f.filename.rsplit('.').next().unwrap_or("").to_lowercase(),
        (None, Some(u)) => u.split('?').next().unwrap_or("").rsplit('.').next().unwrap_or("").to_lowercase(),
        _ => String::new(),
    };
    let tp = tmp.path.clone();
    let (checksum, phash, dims, audio_mp4) = tokio::join!(
        queue::sha256_file(&tp),
        async { if archive { None } else { queue::generate_phash(&tp).await } },
        async { if archive { None } else { queue::dimensions(&tp, &actual).await } },
        async {
            if !needs_audio_probe {
                return None;
            }
            if orig_ext == "m4a" || orig_ext == "aac" {
                return Some("audio/mp4");
            }
            let p = tp.to_string_lossy().into_owned();
            match crate::proc::spawn_with(
                "ffprobe",
                &["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_type", "-of", "csv=p=0", &p],
                crate::proc::Opts { quiet: true, ..Default::default() },
            )
            .await
            {
                Ok(o) if o.stdout_str().trim().is_empty() => Some("audio/mp4"),
                _ => None,
            }
        }
    );
    let checksum = checksum?;
    if let Some(m) = audio_mp4 {
        actual = m.to_string();
        tracing::info!("[UPLOAD] Reclassified to {m}");
    }
    if media::sound_required(cfg, &actual) && media::video_has_no_sound(&tmp.path).await {
        return fail(400, media::NO_SOUND_MSG);
    }
    let ext = mime::stored_ext(cfg, &tmp.path, &actual).await.unwrap_or_else(|| mime::usual_ext(&actual).into());
    let filename = format!("{uuid}.{ext}");
    let dest_path = cfg.paths.pending.join("b").join(&filename);

    // Phase B: duplicates
    let bypass = st.settings.bypass_duplicate_check() || ctx.board.is_some();
    if !bypass {
        let (by_sum, by_phash) = tokio::join!(queue::check_repost_sum(st, &checksum), queue::check_repost_phash(st, phash.as_deref()));
        if let Some(id) = by_sum? {
            return already(st, &ctx.session, "This file already exists", id).await;
        }
        if let Some(id) = by_phash? {
            return already(st, &ctx.session, "This file is a visual duplicate", id).await;
        }
    }

    // The album's other files, before anything is stored: one silent or broken video rejects the
    // whole upload, and nobody sees an album that is still missing files
    let mut subs = vec![];
    if ctx.is_album {
        use futures::StreamExt;
        let allowed = mime::allowed_mimes(cfg);
        let work: Vec<_> = raw_files.iter().enumerate().skip(1).map(|(i, sub)| prepare_sub(st, cfg, ctx.manual, &allowed, i, sub)).collect();
        let mut work = futures::stream::iter(work).buffered(ALBUM_FILES_AT_ONCE);
        while let Some(sub) = work.next().await {
            match sub? {
                Ok(sub) => subs.extend(sub),
                Err(msg) => return fail(400, &msg),
            }
        }
    }

    // Bypass mode: link to an existing copy of the same file instead of storing it twice
    let mut linked = false;
    if bypass {
        if let Some(dest) = queue::existing_copy(st, &checksum).await? {
            let r = async {
                let real = tokio::fs::canonicalize(cfg.paths.b.join(&dest)).await?;
                let link = if ctx.manual { dest_path.clone() } else { cfg.paths.b.join(&filename) };
                let dir = link.parent().map(Path::to_path_buf).unwrap_or_default();
                let dir = tokio::fs::canonicalize(&dir).await.unwrap_or(dir);
                let rel = media::relative_path(&dir, &real);
                tokio::fs::symlink(&rel, &link).await?;
                tracing::info!("[UPLOAD] bypass: symlinked {} → {}", link.display(), rel.display());
                std::io::Result::Ok(())
            }
            .await;
            match r {
                Ok(()) => linked = true,
                Err(e) => tracing::error!("[UPLOAD ERROR] bypass symlink failed: {e}"),
            }
        }
    }
    let size = tokio::fs::metadata(&tmp.path).await.map(|m| m.len() as i64).unwrap_or(0);
    if !linked {
        media::move_file(&tmp.path, &dest_path).await?;
        media::make_public(&dest_path).await;
    }
    drop(tmp);
    let insert_checksum = if bypass { format!("{checksum}_bypass_{}", crate::util::now_ms()) } else { checksum.clone() };

    let original_filename: Option<String> = match (&file, &input_url) {
        (Some(f), _) => Some(multipart::sanitize_filename(&f.filename)).filter(|n| !n.is_empty()),
        (None, Some(u)) => url::Url::parse(u)
            .ok()
            .and_then(|p| p.path_segments().and_then(|mut s| s.next_back().map(str::to_string)))
            .map(|n| multipart::sanitize_filename(&n))
            .filter(|n| !n.is_empty()),
        _ => None,
    };

    let insert = sql!(
        "insert into items (src, dest, mime, size, checksum, phash, username, userchannel, usernetwork, stamp, active, is_oc, original_filename, title, width, height, visibility, slug, expires_at, uploader_ip, is_album, album_count, burn_after_read, chat_name) values (",
        input_url.clone().unwrap_or_default(),
        ", ",
        filename.clone(),
        ", ",
        actual.clone(),
        ", ",
        size.min(i32::MAX as i64) as i32,
        ", ",
        insert_checksum.clone(),
        ", ",
        phash.clone(),
        ", ",
        ctx.owner.clone(),
        ", 'web', 'web', ",
        ctx.now as i32,
        ", ",
        !ctx.manual,
        ", ",
        ctx.is_oc,
        ", ",
        original_filename,
        ", ",
        ctx.title.clone(),
        ", ",
        dims.map(|d| d.0),
        ", ",
        dims.map(|d| d.1),
        ", ",
        ctx.visibility as i32,
        ", ",
        ctx.slug.clone(),
        ", ",
        ctx.expires_at,
        ", ",
        ctx.audit_ip.clone(),
        ", ",
        ctx.is_album,
        ", ",
        if ctx.is_album { ctx.total_album_items as i32 } else { 0 },
        ", ",
        ctx.burn,
        ", ",
        ctx.session.guest_name.clone(),
        ") RETURNING id"
    );
    let Some(item_id) = super::insert_in_quota(st, &ctx.owner, ctx.quota, insert).await? else {
        // Stored just above under a name of its own (or linked, see bypass)
        for p in [&dest_path, &cfg.paths.b.join(&filename)] {
            let _ = tokio::fs::remove_file(p).await;
        }
        return over_quota(ctx.quota.unwrap_or(0));
    };
    // (at once: the live event and the site's listings have to know that it is a thread)
    if let Some(b) = ctx.board {
        sql!(
            "INSERT INTO board_threads (item_id, board_id, spoiler, text_only) VALUES (",
            item_id as i32,
            ", ",
            b.board,
            ", ",
            b.spoiler,
            ", ",
            b.text_only,
            ")"
        )
        .execute(&st.db)
        .await?;
    }
    st.invalidate_upload_count_cache(&ctx.owner);

    if ctx.is_album {
        album_items(
            st,
            cfg,
            ctx,
            form,
            item_id,
            &filename,
            &actual,
            size,
            &insert_checksum,
            phash.clone(),
            dims,
            subs,
            raw_files.len(),
            &album_urls,
            file.is_none(),
            input_url.as_deref(),
        )
        .await?;
    }

    if ctx.session.guest {
        crate::guest::log(st, req, &ctx.session, "upload", Some(item_id), json!({ "filename": filename, "mime": actual, "slug": ctx.slug })).await;
    } else if ctx.session.is_anon {
        log_anon_activity(st, req, "upload", Some(item_id), json!({ "filename": filename, "mime": actual, "slug": ctx.slug })).await;
    }
    if ctx.visibility == 2 {
        crate::private_items::reload_item(st, item_id).await;
    }
    subscribe_uploader(st, cfg, ctx, item_id).await;

    // Thumbnail & cover art
    let is_pending = if linked { ctx.manual } else { true };
    let mut thumb_done = false;
    if mime::is_flash(&actual) {
        if let Some(thumb) = form.file("thumbnail").filter(|t| t.size > 0) {
            match custom_flash_thumb(cfg, thumb, item_id, is_pending).await {
                Ok(()) => {
                    thumb_done = true;
                    tracing::info!("[UPLOAD] Custom thumbnail processed for Flash item {item_id}");
                }
                Err(e) => tracing::error!("[UPLOAD] Custom thumbnail processing failed for item {item_id}: {e:#}"),
            }
        }
    }
    if !thumb_done {
        let r = queue::gen_thumbnail(cfg, &filename, &actual, item_id, "", is_pending, 512).await;
        if actual.starts_with("audio/") && r.cover_extracted {
            sql!("UPDATE items SET has_coverart = TRUE WHERE id = ", item_id as i32).execute(&st.db).await?;
        }
    }
    queue::gen_blurred_thumbnail(cfg, item_id, is_pending).await;

    insert_comment(st, ctx, item_id).await;

    if ctx.rating.is_some() {
        let rid = rating_tag_id(cfg, ctx.rating.as_deref());
        assign_tag(st, item_id, rid, ctx.session.id).await?;
    }
    let swf_tags: &[&str] = if mime::is_flash(&actual) { &["Flash", "SWF"] } else { &[] };
    add_common_tags(st, ctx, item_id, swf_tags).await?;

    if !ctx.manual {
        st.caches.feed_count.clear();
        if !linked {
            let p = &cfg.paths.pending;
            media::move_safe(&dest_path, &cfg.paths.b.join(&filename)).await;
            media::move_safe(&p.join("t").join(crate::thumbs::file(item_id)), &cfg.paths.t.join(crate::thumbs::file(item_id))).await;
            if actual.starts_with("audio") {
                media::move_safe(&p.join("ca").join(crate::thumbs::file(item_id)), &cfg.paths.ca.join(crate::thumbs::file(item_id))).await;
            }
            media::move_safe(&p.join("t").join(crate::thumbs::blur_file(item_id)), &cfg.paths.t.join(crate::thumbs::blur_file(item_id))).await;
            for name in [crate::thumbs::preview_blur_file(item_id), crate::thumbs::preview_file(item_id)] {
                let from = p.join("t").join(&name);
                if from.is_file() {
                    media::move_safe(&from, &cfg.paths.t.join(&name)).await;
                }
            }
        }
    }

    // Notifications run after the response (the old code regenerated the thumbnail here a
    // second time; it was already generated above from the same file, so that step is gone).
    {
        let st = st.clone();
        let cfg = st.cfg();
        let payload = new_item_payload(&cfg, ctx, item_id, &filename, &actual);
        // (threads of boards that are apart from the site aren't announced as its uploads)
        let announce = ctx.visibility == 0 && !(ctx.board.is_some() && crate::boards::apart(&cfg));
        let (manual, owner) = (ctx.manual, ctx.owner.clone());
        tokio::spawn(async move {
            if !manual {
                notify_new_item(&st, &payload).await;
                if announce {
                    st.bot.announce(&st, &crate::bot::upload_notice(&st, &owner, "item", item_id).await).await;
                }
            } else {
                queue::notify_admins(&st, item_id).await;
            }
        });
    }

    let images = cfg.str("websrv.paths.images").filter(|p| !p.is_empty()).unwrap_or("/media");
    let file_url = if ctx.manual { Value::Null } else { Value::String(format!("{}{images}/{filename}", ctx.site)) };
    if ctx.burn {
        crate::burn::reload_item(st, item_id).await;
    }
    success(cfg, ctx, item_id, &filename, &actual, file_url)
}

/// What a new thread on a board brings (crate::routes::boards).
pub(crate) struct BoardUpload {
    /// The boards' shared account
    pub session: Session,
    pub file: FilePart,
    pub title: Option<String>,
    pub rating: String,
    /// Waits for approval like any upload
    pub pending: bool,
    pub max_bytes: f64,
    pub thread: BoardThread,
}

/// Store the file that starts a thread. The reply carries [`Uploaded`] when it worked.
pub(crate) async fn board_upload(st: &AppState, req: &Req, cfg: &Config, u: BoardUpload) -> Res {
    let ctx = Ctx {
        site: crate::tor_service::site_url(cfg, req),
        owner: u.session.user.clone(),
        session: u.session,
        manual: u.pending,
        visibility: 0,
        expires_at: None,
        burn: false,
        slug: crate::util::generate_slug(11),
        now: crate::util::now_secs(),
        title: u.title,
        comment: String::new(),
        is_oc: false,
        is_album: false,
        total_album_items: 1,
        rating: Some(u.rating),
        tags: vec![],
        audit_ip: crate::security::storable_ip(cfg, &req.real_ip()),
        max_bytes: u.max_bytes,
        height: None,
        quota: None,
        board: Some(u.thread),
    };
    file_upload(st, req, cfg, &ctx, &Form::default(), Some(u.file.clone()), vec![u.file], None, vec![]).await
}

/// The refusal of a duplicate; names the existing item only to those who can open it.
pub(super) async fn already(st: &AppState, session: &Session, msg: &str, id: i64) -> Res {
    match crate::f0cklib::openable_id(st, Some(session), id).await? {
        Some(id) => send(json!({ "success": false, "msg": msg, "repost": id }), 409),
        None => send(json!({ "success": false, "msg": msg }), 409),
    }
}

/// Custom thumbnail for Flash items: must be a raster image (checked by content).
async fn custom_flash_thumb(cfg: &Config, thumb: &FilePart, item_id: i64, pending: bool) -> anyhow::Result<()> {
    let m = mime::detect(&thumb.path).await?;
    if !m.starts_with("image/") || m.contains("svg") {
        anyhow::bail!("thumbnail is not a raster image ({m})");
    }
    if mime::too_many_pixels(&thumb.path, &m).await {
        anyhow::bail!("{}", mime::TOO_MANY_PIXELS);
    }
    let (_, t_dir, _) = queue::dirs(cfg, pending).await;
    let dest = t_dir.join(crate::thumbs::file(item_id));
    let src = format!("{}[0]", thumb.path.display());
    crate::proc::spawn("magick", &[&src, "-resize", "512x512^", "-gravity", "center", "-crop", "512x512+0+0", "+repage", &dest.to_string_lossy()]).await?;
    Ok(())
}

/// Detected MIME of an album sub-file, or `None` if it isn't allowed. A client-declared type is
/// only trusted when libmagic agrees on the top-level type (the old code took any declared type
/// that appeared in `cfg.mimes`, so the content check could be bypassed).
/// Type of an album entry: the detected one when allowed. The declared type only stands in for an
/// audio/video detection libmagic names differently (`audio/x-hx-aac-adts` for `audio/aac`), never
/// for images (an SVG declared as `image/png` would reach ImageMagick) or playlists (`.m3u`).
fn sub_mime(allowed: &[String], detected: &str, declared: &str) -> Option<String> {
    if allowed.iter().any(|a| a == detected) {
        return Some(detected.to_string());
    }
    let top = |m: &str| m.split('/').next().unwrap_or("").to_string();
    let av = matches!(top(detected).as_str(), "audio" | "video");
    let playlist = ["mpegurl", "scpls", "x-ms-asx", "xspf", "smil"].iter().any(|p| detected.contains(p));
    (av && !playlist && allowed.iter().any(|a| a == declared) && top(detected) == top(declared)).then(|| declared.to_string())
}

/// Files of one album that are looked at at the same time.
const ALBUM_FILES_AT_ONCE: usize = 4;

/// A file of an album after the first, checked and in its place. Its files go away again when it
/// is dropped before [`album_items`] has made its row.
struct PreparedSub {
    /// Its place in the album
    index: usize,
    filename: String,
    mime: String,
    size: i64,
    checksum: String,
    phash: Option<String>,
    dims: Option<(i32, i32)>,
    files: [TempPath; 3],
}

/// Check file `i` of an album, store it and make its thumbnail. `Ok(Err(..))`: the message that
/// rejects the whole album; `Ok(Ok(None))`: the album goes without this file.
async fn prepare_sub(
    st: &AppState,
    cfg: &Config,
    manual: bool,
    allowed: &[String],
    i: usize,
    sub: &FilePart,
) -> anyhow::Result<Result<Option<PreparedSub>, String>> {
    let detected = mime::detect(&sub.path).await.unwrap_or_default();
    if media::sound_required(cfg, &detected) && media::video_has_no_sound(&sub.path).await {
        return Ok(Err(format!("Album item #{}: {}", i + 1, media::NO_SOUND_MSG)));
    }
    if !media::repair_timestamps(&sub.path, &detected).await {
        return Ok(Err(format!("Album item #{}: {}", i + 1, media::BROKEN_TIMESTAMPS_MSG)));
    }
    let Some(sub_mime) = sub_mime(allowed, &detected, &sub.content_type) else {
        tracing::warn!("[UPLOAD] Skipping album item #{} ({detected})", i + 1);
        return Ok(Ok(None));
    };
    // The same switches as for the album's first file
    let disabled =
        (sub_mime == "application/pdf" && !st.settings.enable_pdf()) || (mime::is_archive_mime(cfg, &sub_mime) && cfg.is_false("websrv.enable_archive"));
    if disabled {
        tracing::warn!("[UPLOAD] Skipping album item #{} ({sub_mime} uploads are disabled)", i + 1);
        return Ok(Ok(None));
    }
    if mime::too_many_pixels(&sub.path, &sub_mime).await {
        tracing::warn!("[UPLOAD] Skipping album item #{} (too many pixels)", i + 1);
        return Ok(Ok(None));
    }
    let (sum, phash, dims) = analyse_sub(&sub.path, &sub_mime).await;
    let checksum = sum?;
    let p = &cfg.paths;
    let (b_dir, t_dir, c_dir) =
        if manual { (p.pending.join("b"), p.pending.join("t"), p.pending.join("ca")) } else { (p.b.clone(), p.t.clone(), p.ca.clone()) };
    let sub_uuid = queue::genuuid();
    let sub_ext = mime::stored_ext(cfg, &sub.path, &sub_mime).await.unwrap_or_else(|| "webp".into());
    let sub_filename = format!("{sub_uuid}.{sub_ext}");
    let sub_dest = b_dir.join(&sub_filename);
    let thumb = t_dir.join(format!("{sub_uuid}.webp"));
    let cover = c_dir.join(format!("{sub_uuid}.webp"));
    let files = [&sub_dest, &thumb, &cover].map(|p| TempPath::new(p.clone()));
    let size = tokio::fs::metadata(&sub.path).await.map(|m| m.len() as i64).unwrap_or(sub.size as i64);
    media::move_file(&sub.path, &sub_dest).await?;
    media::make_public(&sub_dest).await;

    // Filmstrip thumbnail t/<subUuid>.webp
    let (sd, th) = (sub_dest.to_string_lossy().into_owned(), thumb.to_string_lossy().into_owned());
    let r: anyhow::Result<()> = async {
        if sub_mime.starts_with("image/") {
            crate::proc::spawn("magick", &[&format!("{sd}[0]"), "-resize", "256x256^", "-gravity", "center", "-crop", "256x256+0+0", "+repage", &th]).await?;
        } else if sub_mime.starts_with("video/") {
            if crate::proc::spawn("ffmpegthumbnailer", &["-i", &sd, "-s", "256", "-o", &th]).await.is_err() {
                crate::proc::spawn(
                    "ffmpeg",
                    &["-y", "-ss", "00:00:01", "-i", &sd, "-vframes", "1", "-vf", "scale=256:256:force_original_aspect_ratio=increase,crop=256:256", &th],
                )
                .await?;
            }
        } else if sub_mime.starts_with("audio/") {
            let ca = cover.to_string_lossy().into_owned();
            let quiet = crate::proc::Opts { quiet: true, ..Default::default() };
            if crate::proc::spawn_with(
                "ffmpeg",
                &["-y", "-max_pixels", mime::MAX_PIXELS_ARG, "-i", &sd, "-an", "-vcodec", "webp", "-frames:v", "1", &ca],
                quiet,
            )
            .await
            .is_ok()
                && tokio::fs::metadata(&ca).await.map(|m| m.len() > 0).unwrap_or(false)
            {
                let _ =
                    crate::proc::spawn("magick", &[&format!("{ca}[0]"), "-resize", "256x256^", "-gravity", "center", "-crop", "256x256+0+0", "+repage", &th])
                        .await;
            }
        }
        Ok(())
    }
    .await;
    if let Err(e) = r {
        tracing::warn!("[UPLOAD] Failed to generate thumbnail for album item {sub_filename}: {e}");
    }
    Ok(Ok(Some(PreparedSub { index: i, filename: sub_filename, mime: sub_mime, size, checksum, phash, dims, files })))
}

#[allow(clippy::too_many_arguments)]
async fn album_items(
    st: &AppState,
    cfg: &Config,
    ctx: &Ctx,
    form: &Form,
    item_id: i64,
    filename: &str,
    actual: &str,
    size: i64,
    checksum: &str,
    phash: Option<String>,
    dims: Option<(i32, i32)>,
    subs: Vec<PreparedSub>,
    files: usize,
    album_urls: &[(usize, String)],
    url_only: bool,
    input_url: Option<&str>,
) -> anyhow::Result<()> {
    // (row, place on the upload page: the files and links are numbered together there)
    let mut rows: Vec<(Option<i64>, usize)> = vec![];
    let is_link = |i: &usize| !url_only && album_urls.iter().any(|(l, _)| l == i);
    let file_places: Vec<usize> = (0..).filter(|i| !is_link(i)).take(files.max(1)).collect();
    let cover = insert_album_item(st, item_id, filename, actual, size, checksum, phash, dims, 0, &crate::util::generate_slug(11)).await?;
    rows.push((cover, file_places[0]));

    for sub in subs {
        let i = sub.index;
        let slug = crate::util::generate_slug(11);
        let id = insert_album_item(st, item_id, &sub.filename, &sub.mime, sub.size, &sub.checksum, sub.phash, sub.dims, i as i64, &slug).await?;
        let _ = sub.files.map(TempPath::keep);
        rows.push((id, file_places[i]));
    }

    // YouTube links added to the album
    for (pos, (index, u)) in album_urls.iter().enumerate() {
        if url_only && pos == 0 && Some(u.as_str()) == input_url {
            continue; // the cover, already stored as the item itself
        }
        let Some(c) = YT_RE.captures(u) else { continue };
        let vid = &c[1];
        let sum = format!("yt_{vid}_{}_{index}", crate::util::now_ms());
        let place = (files + pos) as i64;
        let id = insert_album_item(st, item_id, &format!("yt:{vid}"), "video/youtube", 0, &sum, None, None, place, &crate::util::generate_slug(11)).await?;
        rows.push((id, *index));
    }

    // Every item has its own rating or the album's, its own tags and, if asked for, the album's
    let uid = ctx.session.id;
    let mut shared: Vec<i64> = vec![];
    if form.flag("tag_all") {
        for t in &ctx.tags {
            shared.extend(ensure_tag(st, t).await?);
        }
    }
    for (id, place) in rows {
        let Some(id) = id else { continue };
        let rating = form.text(&format!("{ITEM_RATING}{place}")).filter(|r| !r.is_empty()).or(ctx.rating.as_deref());
        if rating.is_some() {
            tag_album_item(st, id, rating_tag_id(cfg, rating), uid).await?;
        }
        for tag in &shared {
            tag_album_item(st, id, *tag, uid).await?;
        }
        let own = [format!("subf0ck_tags_{place}"), format!("subtags_{place}")].iter().find_map(|n| form.joined(n).filter(|t| !t.is_empty()));
        for t in own.as_deref().unwrap_or("").split([',', ';', '\n']).map(str::trim).filter(|t| !t.is_empty() && t.chars().count() <= 85) {
            // (a rating isn't a tag to type)
            let done = async {
                if let Some(tag) = ensure_tag(st, t).await? {
                    tag_album_item(st, id, tag, uid).await?;
                    assign_tag(st, item_id, tag, uid).await?;
                }
                anyhow::Ok(())
            };
            if let Err(e) = done.await {
                tracing::warn!("[UPLOAD] Error assigning tag \"{t}\" to subf0ck {id}: {e}");
            }
        }
    }
    Ok(())
}

async fn tag_album_item(st: &AppState, album_item_id: i64, tag_id: i64, user_id: i64) -> anyhow::Result<()> {
    sql!(
        "INSERT INTO album_items_tags_assign (album_item_id, tag_id, user_id) VALUES (",
        album_item_id as i32,
        ", ",
        tag_id as i32,
        ", ",
        user_id as i32,
        ") ON CONFLICT DO NOTHING"
    )
    .execute(&st.db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An album is stored whole and in order, or not at all.
    /// F0CKM_TEST_ALBUM=<number> sets its size (to measure a large one).
    #[tokio::test]
    async fn albums_are_stored_whole() {
        let Some(t) = crate::testdb::open(|c| {
            c["cap"] = json!({ "enabled": false });
            c["websrv"]["albums_enabled"] = true.into();
            c["websrv"]["require_video_sound"] = true.into();
            c["websrv"]["max_album_items"] = 1000.into();
            c["websrv"]["bypass_duplicate_check"] = true.into();
        })
        .await
        else {
            return;
        };
        let dir = t.scratch_storage();
        let n = std::env::var("F0CKM_TEST_ALBUM").ok().and_then(|n| n.parse().ok()).unwrap_or(9usize);
        let silent = dir.join("silent.mp4").to_string_lossy().into_owned();
        let pictures = dir.join("p%03d.png").to_string_lossy().into_owned();
        let made = async {
            crate::proc::spawn("magick", &["-version"]).await?;
            crate::proc::spawn("file", &["--version"]).await?;
            crate::proc::spawn("ffmpeg", &["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=800x600:r=1", "-frames:v", &n.to_string(), &pictures]).await?;
            crate::proc::spawn("ffmpeg", &["-v", "error", "-f", "lavfi", "-i", "testsrc2=d=1", "-pix_fmt", "yuv420p", &silent]).await
        };
        if made.await.is_err() {
            eprintln!("ffmpeg, ImageMagick or file missing: uploads skipped");
            std::fs::remove_dir_all(dir).unwrap();
            return t.finish().await;
        }
        let data: Vec<Vec<u8>> = (1..=n).map(|i| std::fs::read(dir.join(format!("p{i:03}.png"))).unwrap()).collect();
        let names: Vec<String> = (1..=n).map(|i| format!("{i}.png")).collect();
        let good: Vec<(&str, &str, &[u8])> = names.iter().zip(&data).map(|(name, d)| ("files", name.as_str(), d.as_slice())).collect();
        let video = std::fs::read(&silent).unwrap();
        let bad = [&good[..], &[("files", "silent.mp4", video.as_slice())]].concat();
        let ck = format!("session={}", t.login(12).await);
        let fields = [("rating", "sfw"), ("tags", "one,two,three,four,five"), ("is_album", "true")];
        let stored = || {
            let p = &t.st.cfg().paths;
            [&p.b, &p.t, &p.tmp, &p.pending.join("b"), &p.pending.join("t")].iter().map(|d| std::fs::read_dir(d).unwrap().count()).sum::<usize>()
        };
        let before = stored();

        // every frontend that takes albums has the checkbox for the tags (F0CKM_DUMP_ALBUM_FORM=<dir> writes the pages out)
        for fe in ["f0ckm", "f0ckv2", "f0ckgle", "f0ckyou"] {
            let p = t.get("/upload", Some(&format!("{ck}; frontend={fe}"))).await;
            if let Ok(dir) = std::env::var("F0CKM_DUMP_ALBUM_FORM") {
                std::fs::write(format!("{dir}/{fe}.html"), &p.body).unwrap();
            }
            assert!(p.body.contains("name=\"tag_all\""), "{fe}");
        }

        // the last file is refused: nothing of the others is left
        let p = t.multipart_files("/api/v2/upload", &fields, &bad, &ck).await;
        assert!(p.status == 400 && p.body.contains(&format!("Album item #{}: {}", n + 1, media::NO_SOUND_MSG)), "{} {}", p.status, p.body);
        assert_eq!(stored(), before);

        let start = std::time::Instant::now();
        let p = t.multipart_files("/api/v2/upload", &fields, &good, &ck).await;
        eprintln!("{n} files: {:?}", start.elapsed());
        let reply: Value = serde_json::from_str(&p.body).unwrap();
        assert_eq!(reply["success"], true, "{}", p.body);
        let rows: Vec<(i32, String, Option<String>)> = sqlx::query_as(
            "SELECT order_index, dest, checksum FROM album_items WHERE item_id = (SELECT max(id) FROM items WHERE is_album) ORDER BY order_index",
        )
        .fetch_all(&t.st.db)
        .await
        .unwrap();
        assert_eq!(rows.len(), n);
        for (i, (order, dest, _)) in rows.iter().enumerate() {
            assert_eq!(*order as usize, i);
            let p = &t.st.cfg().paths;
            let file = [p.b.join(dest), p.pending.join("b").join(dest)].into_iter().find(|f| f.is_file()).expect("stored");
            assert_eq!(std::fs::read(file).unwrap(), data[i], "file {i}");
            if i > 0 {
                let thumb = format!("{}.webp", dest.split('.').next().unwrap());
                assert!(p.t.join(&thumb).is_file() || p.pending.join("t").join(&thumb).is_file(), "thumbnail {i}");
            }
        }

        // the rating is every item's, the cover's too; so are own tags, and with "tag_all" the album's
        // (one that is new on the site as well)
        let tags_of = async || {
            sqlx::query_scalar::<_, String>(
                "SELECT coalesce(string_agg(t.tag, ',' ORDER BY t.tag), '') FROM album_items ai LEFT JOIN album_items_tags_assign a ON a.album_item_id = ai.id
                 LEFT JOIN tags t ON t.id = a.tag_id WHERE ai.item_id = (SELECT max(id) FROM items WHERE is_album) GROUP BY ai.order_index ORDER BY ai.order_index",
            )
            .fetch_all(&t.st.db)
            .await
            .unwrap()
        };
        assert_eq!(tags_of().await, vec!["sfw"; n]);
        let fields = [
            ("rating", "nsfw"),
            ("tags", "one,brand new,three,four,five"),
            ("is_album", "true"),
            ("subf0ck_tags_0", "mine"),
            // (2 is a link between the files)
            ("subf0ck_url_2", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            ("subf0ck_tags_2", "link"),
            ("subf0ck_tags_3", "third, nsfl"),
            // only the last file has a rating of its own
            ("subf0ck_rating_0", ""),
            ("subf0ck_rating_3", "sfw"),
        ];
        let p = t.multipart_files("/api/v2/upload", &[&fields[..], &[("subf0ck_rating_1", "nice")]].concat(), &good[..3], &ck).await;
        assert!(p.status == 400 && p.body.contains("Unknown rating"), "{}", p.body);
        for all in [false, true] {
            let more = [&fields[..], &[("tag_all", if all { "1" } else { "0" })]].concat();
            let p = t.multipart_files("/api/v2/upload", &more, &good[..3], &ck).await;
            assert!(p.body.contains("\"success\":true"), "{}", p.body);
            let sorted = |own: &str, rating: &str| {
                let mut v: Vec<&str> = if all { vec!["brand new", "five", "four", "one", "three"] } else { vec![] };
                v.extend([own, rating].into_iter().filter(|o| !o.is_empty()));
                v.sort();
                v.join(",")
            };
            let got: Vec<String> = tags_of()
                .await
                .iter()
                .map(|t| {
                    let mut v: Vec<&str> = t.split(',').collect();
                    v.sort();
                    v.join(",")
                })
                .collect();
            assert_eq!(got, [sorted("mine", "nsfw"), sorted("", "nsfw"), sorted("third", "sfw"), sorted("link", "nsfw")]);
        }
        std::fs::remove_dir_all(dir).unwrap();
        t.finish().await;
    }

    #[test]
    fn youtube_ids() {
        let id = |u: &str| YT_RE.captures(u).map(|c| c[1].to_string());
        assert_eq!(id("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("https://youtu.be/dQw4w9WgXcQ?t=1").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("https://www.youtube.com/embed/dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("https://www.youtube.com/watch?feature=x&v=dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("https://vimeo.com/123456"), None);
    }

    #[test]
    fn auto_tags() {
        assert_eq!(auto_tags_from_url("https://m.youtube.com/watch?v=x"), vec!["youtube"]);
        assert_eq!(auto_tags_from_url("https://youtu.be/x"), vec!["youtube"]);
        assert!(auto_tags_from_url("https://example.co.uk/a.png").is_empty());
        assert!(auto_tags_from_url("not a url").is_empty());
    }

    #[test]
    fn remote_urls() {
        assert!(validate_remote_url("https://example.com/a.png").is_some());
        assert!(validate_remote_url("--exec=id").is_none());
        assert!(validate_remote_url("file:///etc/passwd").is_none());
        assert!(validate_remote_url("http://localhost:5454/").is_none());
        assert!(validate_remote_url("http://127.0.0.1/").is_none());
        assert!(validate_remote_url("http://10.1.2.3/").is_none());
        assert!(validate_remote_url("http://192.168.0.1/").is_none());
        assert!(validate_remote_url("http://[::1]/").is_none());
        assert!(validate_remote_url("http://[::ffff:127.0.0.1]/").is_none());
        assert!(validate_remote_url("http://169.254.169.254/latest").is_none());
        assert!(validate_remote_url("http://100.64.0.1/").is_none());
        assert!(validate_remote_url("ftp://example.com/").is_none());
    }

    #[test]
    fn sub_mime_decisions() {
        let allowed: Vec<String> = ["image/png", "image/jpeg", "audio/mpeg", "audio/aac"].iter().map(|s| s.to_string()).collect();
        assert_eq!(sub_mime(&allowed, "image/png", "image/jpeg").as_deref(), Some("image/png"));
        assert_eq!(sub_mime(&allowed, "audio/x-hx-aac-adts", "audio/aac").as_deref(), Some("audio/aac"));
        assert_eq!(sub_mime(&allowed, "text/html", "image/png"), None, "declared type can't override content");
        assert_eq!(sub_mime(&allowed, "image/svg+xml", "image/svg+xml"), None);
        assert_eq!(sub_mime(&allowed, "image/svg+xml", "image/png"), None, "images never take the declared type");
        assert_eq!(sub_mime(&allowed, "audio/x-mpegurl", "audio/mpeg"), None, "no playlists");
    }

    #[test]
    fn rating_ids() {
        let c = crate::media::test_cfg("nsfl_tag_id: 7");
        assert_eq!(rating_tag_id(&c, Some("sfw")), 1);
        assert_eq!(rating_tag_id(&c, Some("nsfl")), 7);
        assert_eq!(rating_tag_id(&c, None), 0);
    }
}
