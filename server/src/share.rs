//! Share links: a public link to one item (`/<token>`, 16 random letters and digits), like a cloud
//! drive's share link, for a site that is a private society: the link works for anyone. Its `layout` is either `plain`, only the item's media on a page of its own
//! (views/share.html, share.css), or a frontend: that frontend's bare layout around the item
//! ([`item_page`], `share_view` in the templates). Either way the page shows the shared item and
//! nothing else of the site: no uploader, title, tags, comments, navigation or menus, and none of
//! the site's settings or texts in its source ([`bare_context`]).
//!
//! - Only while `websrv.private_society` is on ([`enabled`]): else there is no share section, no
//!   `/admin/shares`, and the links answer like unknown pages (they work again when it's back on).
//! - Making links takes the `share_links` permission ([`may_share`]; by default only admins have
//!   it). Admins see and delete every link; others make links to posts they can open themselves
//!   ([`may_share_item`]) and see and delete only their own ([`only_of`]).
//! - A link may have a password (argon2 in `password_hash`): the visitor enters it before they
//!   take a view. [`PW_TRIES`] wrong ones in [`PW_WINDOW_SECS`] lock the link for the rest of it.
//! - A link has a number of views (`max_views`; 1 = burn after read, NULL = no limit) and/or an
//!   expiry (`expires_at`). Both live in Postgres (`item_shares`), so every server agrees.
//! - One view is one visitor: the first real visit takes a view and stores the sha256 of the
//!   visitor's [`COOKIE`] in `item_share_claims`. That visitor keeps the item while they use it:
//!   reloading or seeking in a video costs nothing more.
//!   The claim closes after [`IDLE_SECS`] without a request, and [`CLAIM_MAX_SECS`] after it was
//!   taken at the latest.
//! - A link with a number of views takes its view only when the visitor clicks Open on its page (a
//!   POST, like the password form): link previews and URL scanners load the page, often with a
//!   browser's User-Agent, but never post a form, so they can't use up a view ([`page`],
//!   [`unlock`]). A link without a limit takes it on the first visit (GET, no prefetch, no bot).
//! - The item's files are served under `/<token>/f/<file>`, its thumbnails and cover art under
//!   `/<token>/t|c/<alias>.webp` ([`alias`]: no post id in the page), only to an open claim (and
//!   to [`previews`]). The site's own media URLs (`/b/`, `/t/`, ...) keep their gates.
//! - A one-view link is burn after read: its page shows once (a reload or a later visit gets the
//!   expired page) and each of its files only until it went out completely once ([`track`]; the
//!   browser keeps it to loop a video), then that file is refused to the visitor.
//! - Bots and link previews get the page without the media, and never take a view.
//! - Admins, and whoever made the link while it's active, see the page as a preview that takes no
//!   view ([`previews`]).
//! - The link dies with the item (deleted, purged, made unavailable, expired) and when revoked
//!   (the row is deleted). Burn-after-read items and 4chan proxy items can't be shared.
//! - An unknown token is answered like any unknown page (the gate on a private society).

use crate::db::{Row, RowExt};
use crate::http::{CookieExpiry, Req, Res, cookie_options, html, json_resp, raw};
use crate::session::Session;
use crate::sql;
use crate::state::AppState;
use axum::http::{HeaderValue, Method, header};
use axum::response::Response;
use serde_json::{Value, json};

/// Length of a link's token.
pub const TOKEN_LEN: usize = 16;
/// The visitor's claim token (48 hex characters), one for all links.
pub const COOKIE: &str = "f0ck_share";
/// A claim closes after this long without a request for the link.
pub const IDLE_SECS: i64 = 1800;
/// ... and this long after it was taken at the latest.
pub const CLAIM_MAX_SECS: i64 = 6 * 3600;
/// `open_until` is moved on at most this often.
const BUMP_EVERY: i64 = 60;
/// Lifetime of the claim cookie.
const COOKIE_SECS: i64 = 7 * 86400;
/// Longest note.
pub const MAX_NOTE: usize = 200;
/// Most views a link can have (more is "no limit").
pub const MAX_VIEWS: i64 = 100_000;
/// Longest password.
pub const MAX_PASSWORD: usize = 200;
/// Wrong passwords a link takes in [`PW_WINDOW_SECS`] before it refuses more.
pub const PW_TRIES: i64 = 10;
pub const PW_WINDOW_SECS: i64 = 900;
/// The layout of the page with only the media.
pub const PLAIN: &str = "plain";

const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// A new random token: [`TOKEN_LEN`] letters and digits, at least one letter (so it is never an
/// item id, which the item route would take).
pub fn new_token() -> String {
    loop {
        let mut out = String::with_capacity(TOKEN_LEN);
        while out.len() < TOKEN_LEN {
            for b in crate::util::random_bytes(TOKEN_LEN * 2) {
                // 248 = 4 * 62: no bias
                if b < 248 && out.len() < TOKEN_LEN {
                    out.push(ALPHABET[(b % 62) as usize] as char);
                }
            }
        }
        if is_token(&out) {
            return out;
        }
    }
}

/// Is `s` shaped like a token?
pub fn is_token(s: &str) -> bool {
    s.len() == TOKEN_LEN && s.bytes().all(|b| b.is_ascii_alphanumeric()) && s.bytes().any(|b| b.is_ascii_alphabetic())
}

/// The public URL of a link.
pub fn url(st: &AppState, token: &str) -> String {
    format!("{}/{token}", st.cfg().url_full().trim_end_matches('/'))
}

/// A link's page (`/<token>`): its password form posts there without a session (app.rs: no CSRF
/// token, the origin is checked instead).
pub fn is_page_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|t| is_token(t.strip_suffix('/').unwrap_or(t)))
}

/// A theme or colour-scheme switch (`/theme/<x>`, `/scheme/<x>`, routes/theme.rs: a cookie, then back)
/// clicked on a link's page (its Referer, this host): a link's frontend layout keeps its theme
/// switch, so a guest on a private society gets it too (app.rs).
pub fn is_look_switch_from_link(req: &Req) -> bool {
    if !(req.path.starts_with("/theme/") || req.path.starts_with("/scheme/")) {
        return false;
    }
    let Some(referer) = req.header("referer").and_then(|r| url::Url::parse(r).ok()) else { return false };
    referer.host_str().is_some_and(|h| h.eq_ignore_ascii_case(&req.host_without_port())) && is_page_path(referer.path())
}

/// The paths of links (page, files, thumbnails, cover art), open to guests on a private society
/// (app.rs).
pub fn is_share_path(path: &str) -> bool {
    let rest = path.strip_prefix('/').unwrap_or("");
    let (token, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let file = |dir: &str| tail.strip_prefix(dir).is_some_and(|f| !f.is_empty() && !f.contains('/'));
    is_token(token) && (tail.is_empty() || file("f/") || file("t/") || file("c/"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Active,
    /// Every view is taken (open claims still see it).
    UsedUp,
    Expired,
    /// The item is deleted, purged, unavailable, expired or burn after read.
    ItemGone,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Active => "active",
            State::UsedUp => "used",
            State::Expired => "expired",
            State::ItemGone => "gone",
        }
    }
}

/// The share columns plus what the page needs of the item.
const SELECT: &str = "SELECT s.token, s.item_id, s.created_by, s.created_at, s.note, s.max_views, s.views, s.expires_at, s.last_viewed_at, \
     i.dest, i.mime, i.size, i.width, i.height, i.is_album, i.visibility, i.is_deleted, i.is_purged, i.burn_after_read, \
     i.expires_at AS item_expires_at, i.slug AS item_slug, s.layout, s.password_hash IS NOT NULL AS has_password, s.pw_fails, s.pw_fails_at";
const FROM: &str = " FROM item_shares s JOIN items i ON i.id = s.item_id";
/// [`SELECT`] with the name of the admin who made the link, for the lists.
const SELECT_LIST: &str = ", (SELECT u.user FROM \"user\" u WHERE u.id = s.created_by) AS created_by_name";

/// The link's state at `now`.
pub fn state(r: &Row, now: i64) -> State {
    let item_gone = r.bool("is_deleted")
        || r.bool("is_purged")
        || r.bool("burn_after_read")
        || r.i64("visibility") == Some(3)
        || r.i64("item_expires_at").is_some_and(|t| t <= now);
    if item_gone {
        State::ItemGone
    } else if r.i64("expires_at").is_some_and(|t| t <= now) {
        State::Expired
    } else if r.i64("max_views").is_some_and(|m| r.i64("views").unwrap_or(0) >= m) {
        State::UsedUp
    } else {
        State::Active
    }
}

/// Public links exist only while the site is a private society.
pub fn enabled(st: &AppState) -> bool {
    st.cfg().truthy("websrv.private_society")
}

/// May this session make public links: the `share_links` permission, while there are any.
pub fn may_share(st: &AppState, session: Option<&Session>) -> bool {
    enabled(st) && session.is_some_and(|s| !s.banned) && crate::perms::can(st, session, crate::perms::P::ShareLinks)
}

/// Whose links this session sees and deletes: every one (None) as an admin, else only its own.
fn only_of(session: Option<&Session>) -> Option<i64> {
    match session {
        Some(s) if s.admin => None,
        Some(s) => Some(s.id),
        None => Some(0),
    }
}

/// [`load`] for the link's own URLs: no link while public links are off.
async fn load_live(st: &AppState, token: &str) -> anyhow::Result<Option<Row>> {
    if enabled(st) { load(st, token).await } else { Ok(None) }
}

async fn load(st: &AppState, token: &str) -> anyhow::Result<Option<Row>> {
    let mut q = sql!();
    q.push(SELECT).push(FROM).push(" WHERE s.token = ").bind(token);
    q.fetch_optional(&st.db).await
}

/// May this item get a link? An error message when not.
pub fn shareable(item: &Row) -> Result<(), &'static str> {
    if item.bool("is_deleted") || item.bool("is_purged") {
        return Err("This item is deleted");
    }
    if item.i64("visibility") == Some(3) {
        return Err("This item is unavailable");
    }
    if item.bool("burn_after_read") {
        return Err("Burn-after-read items can't be shared");
    }
    Ok(())
}

// ── Claims ──────────────────────────────────────────────────────────────────

fn visitor_token(req: &Req) -> Option<String> {
    req.cookie(COOKIE).filter(|t| t.len() == 48 && t.bytes().all(|b| b.is_ascii_hexdigit())).map(str::to_string)
}

/// May this request take a view? A real visit: GET, no prefetch, no bot or link preview.
fn may_claim_request(req: &Req) -> bool {
    req.method == Method::GET && !req.is_prefetch() && !crate::util::is_bot_ua(req.header("user-agent").unwrap_or(""))
}

/// When an open claim closes if it's used at `now`.
fn open_until(claimed_at: i64, now: i64) -> i64 {
    (now + IDLE_SECS).min(claimed_at + CLAIM_MAX_SECS)
}

/// Does the visitor with this cookie hash hold an open claim on the link? Keeps it open.
async fn has_open_claim(st: &AppState, token: &str, hash: &str, now: i64) -> bool {
    let row =
        sql!("SELECT claimed_at, open_until FROM item_share_claims WHERE token = ", token, " AND claim = ", hash, " LIMIT 1").fetch_optional(&st.db).await;
    let Ok(Some(row)) = row else { return false };
    let (claimed_at, until) = (row.i64("claimed_at").unwrap_or(0), row.i64("open_until").unwrap_or(0));
    if until < now {
        return false;
    }
    let next = open_until(claimed_at, now);
    if next - until >= BUMP_EVERY {
        let r = sql!("UPDATE item_share_claims SET open_until = ", next, " WHERE token = ", token, " AND claim = ", hash, " AND open_until < ", next)
            .execute(&st.db)
            .await;
        if let Err(e) = r {
            tracing::warn!("[SHARE] Keeping a claim open failed: {e}");
        }
    }
    true
}

/// Take one of the link's views for this cookie hash. False when none is left (or it expired).
/// One statement, so two servers can't both hand out the last view. `shown`: the page shows it
/// right now (else its next load does: after the password).
async fn take_view(st: &AppState, token: &str, hash: &str, now: i64, shown: bool) -> anyhow::Result<bool> {
    let r = sql!(
        "WITH s AS (UPDATE item_shares SET views = views + 1, last_viewed_at = ",
        now,
        " WHERE token = ",
        token,
        " AND (max_views IS NULL OR views < max_views) AND (expires_at IS NULL OR expires_at > ",
        now,
        ") RETURNING token) INSERT INTO item_share_claims (token, claim, claimed_at, open_until, shown_at, sent) SELECT token, ",
        hash,
        ", ",
        now,
        ", ",
        now + IDLE_SECS,
        ", ",
        shown.then_some(now),
        ", '' FROM s ON CONFLICT (token, claim) DO UPDATE SET claimed_at = EXCLUDED.claimed_at, open_until = EXCLUDED.open_until, \
         shown_at = EXCLUDED.shown_at, sent = '' RETURNING token"
    )
    .fetch_optional(&st.db)
    .await?;
    Ok(r.is_some())
}

fn is_admin(req: &Req) -> bool {
    req.session().is_some_and(|s| s.admin && !s.banned)
}

/// Does this request look at the link as the one who manages it, without taking a view: an admin,
/// or whoever made it (with the permission still), as long as it's active: a dead link is dead for
/// them too.
fn previews(st: &AppState, req: &Req, r: &Row, now: i64) -> bool {
    is_admin(req)
        || (state(r, now) == State::Active && req.session().is_some_and(|s| s.id > 0 && r.i64("created_by") == Some(s.id)) && may_share(st, req.session()))
}

fn private_headers(req: &Req) {
    req.set_header("cache-control", "private, no-cache, no-store, must-revalidate");
    // never to other sites; to the site itself, so the password form's post carries its Origin
    // (no-referrer sends `Origin: null`, which app.rs refuses)
    req.set_header("referrer-policy", "same-origin");
    req.set_header("x-robots-tag", "noindex, nofollow");
}

// ── Pages ───────────────────────────────────────────────────────────────────

/// What a visitor gets for a token that doesn't exist: the same as for any unknown page.
fn unknown(st: &AppState, req: &Req) -> Response {
    if st.cfg().truthy("websrv.private_society") && req.session().is_none() {
        let body = match crate::gate::custom_template(st) {
            Some(tpl) => crate::tpl::render(st, Some(req), &tpl, json!({})),
            None => crate::gate::gate_or_nginx(st, req),
        };
        let mut r = raw(200, body);
        r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        return r;
    }
    crate::burn::gone()
}

fn kind(mime: &str) -> &'static str {
    if mime == "video/youtube" {
        "youtube"
    } else if mime.starts_with("image/") {
        "image"
    } else if mime.starts_with("video/") {
        "video"
    } else if mime.starts_with("audio/") {
        "audio"
    } else {
        "file"
    }
}

/// The item's files as the page shows them: the album's entries, or the item's one file.
async fn files(st: &AppState, r: &Row) -> Vec<Value> {
    let token = r.string("token");
    let entry = |dest: &str, mime: &str, w: Option<i64>, h: Option<i64>| {
        let k = kind(mime);
        let src = if k == "youtube" { String::new() } else { format!("/{token}/f/{}", crate::util::encode_uri_component(dest)) };
        json!({ "src": src, "mime": mime, "kind": k, "width": w, "height": h, "name": dest,
                "yt": if k == "youtube" { dest.strip_prefix("yt:").unwrap_or(dest) } else { "" } })
    };
    if r.bool("is_album") {
        let id = r.i64("item_id").unwrap_or(0) as i32;
        let rows = sql!("SELECT dest, mime, width, height FROM album_items WHERE item_id = ", id, " ORDER BY order_index ASC, id ASC")
            .fetch_all(&st.db)
            .await
            .unwrap_or_default();
        if !rows.is_empty() {
            return rows.iter().map(|a| entry(&a.string("dest"), &a.string("mime"), a.i64("width"), a.i64("height"))).collect();
        }
    }
    vec![entry(&r.string("dest"), &r.string("mime"), r.i64("width"), r.i64("height"))]
}

/// What a link's page tells about its file (`share_file`, every layout): its type, MIME type,
/// size, dimensions, the number of files of an album, and how long the link shows it: until the
/// earlier of the link's and the post's own expiry, and the views left (after this visit).
pub fn file_facts(r: &Row, files: usize) -> Value {
    let mime = r.string("mime");
    let youtube = mime == "video/youtube";
    let dest = r.string("dest");
    let kind = if youtube { "YouTube".to_string() } else { dest.rsplit_once('.').map(|(_, e)| e.to_uppercase()).unwrap_or_default() };
    let dimensions = match (r.i64("width"), r.i64("height")) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(format!("{w} × {h}")),
        _ => None,
    };
    let until = [r.i64("expires_at"), r.i64("item_expires_at").filter(|t| *t > 0)].into_iter().flatten().min();
    let expires_in = until.and_then(|t| crate::util::expires_in(&json!(t)));
    let visible = match &expires_in {
        Some(when) => format!("Visible until it expires {when}"),
        None => "Doesn't expire".to_string(),
    };
    let views_left = r.i64("max_views").map(|m| (m - r.i64("views").unwrap_or(0)).max(0));
    let views = views_left.map(|left| match left {
        0 => "no views left".to_string(),
        1 => "1 more view".to_string(),
        n => format!("{n} more views"),
    });
    json!({
        "type": kind,
        "mime": mime,
        "size": (!youtube).then(|| crate::util::format_size(&json!(r.i64("size").unwrap_or(0)))),
        "dimensions": dimensions,
        "files": (files > 1).then_some(files),
        "expires_at": until,
        "expires_in": expires_in,
        "visible": visible,
        "views_left": views_left,
        "views": views,
    })
}

/// The link's facts for the templates (the item's share menu, the admin list).
pub fn row_value(st: &AppState, r: &Row, now: i64) -> Value {
    let token = r.string("token");
    let views = r.i64("views").unwrap_or(0);
    let max = r.i64("max_views");
    let expires_at = r.i64("expires_at");
    json!({
        "token": token,
        "url": url(st, &token),
        "item_id": r.i64("item_id"),
        "item_ref": r.str("item_slug").filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| r.i64("item_id").unwrap_or(0).to_string()),
        "note": r.string("note"),
        "views": views,
        "max_views": max,
        "views_left": max.map(|m| (m - views).max(0)),
        "expires_at": expires_at,
        "expires_in": expires_at.and_then(|t| crate::util::expires_in(&json!(t))),
        "created_at": r.i64("created_at"),
        "created_by_name": r.str("created_by_name"),
        "last_viewed_at": r.i64("last_viewed_at"),
        "state": state(r, now).name(),
        "layout": r.str("layout").unwrap_or(PLAIN),
        "has_password": r.bool("has_password"),
    })
}

/// The layouts a link can have: [`PLAIN`], then the site's frontends.
pub fn layouts(st: &AppState) -> Vec<String> {
    let mut v = vec![PLAIN.to_string()];
    v.extend(crate::tpl::frontend_names(st, &st.cfg()));
    v
}

/// The frontend whose item page the link shows; None for the plain page (also when its frontend
/// was removed since).
fn frontend_layout(st: &AppState, r: &Row) -> Option<String> {
    let l = r.string("layout");
    (l != PLAIN && crate::tpl::frontend_names(st, &st.cfg()).contains(&l)).then_some(l)
}

/// Is the link locked after too many wrong passwords? The seconds until it takes more.
fn pw_locked(r: &Row, now: i64) -> Option<i64> {
    let since = r.i64("pw_fails_at")?;
    (r.i64("pw_fails").unwrap_or(0) >= PW_TRIES && since + PW_WINDOW_SECS > now).then(|| since + PW_WINDOW_SECS - now)
}

/// Take a view for this visitor (their cookie, or a new one) and give them the cookie. False when
/// none is left.
async fn claim(st: &AppState, req: &Req, token: &str, item_id: i64, now: i64, shown: bool) -> anyhow::Result<bool> {
    let tok = visitor_token(req).unwrap_or_else(|| crate::util::random_hex(24));
    let ok = take_view(st, token, &crate::util::sha256(&tok), now, shown).await?;
    if ok {
        req.set_cookie(format!("{COOKIE}={tok}; {}", cookie_options(&st.cfg(), CookieExpiry::MaxAge(COOKIE_SECS), true)));
        tracing::info!("[SHARE] Link {}… to item #{item_id} opened", &token[..4]);
    }
    Ok(ok)
}

/// Is the link burn after read (one view)?
fn is_burn(r: &Row) -> bool {
    r.i64("max_views") == Some(1)
}

/// A one-view link's page for the visitor holding its claim: true only the first time (the visit
/// after the password); after that the page is gone, like the post of a burn-after-read upload.
async fn show_once(st: &AppState, req: &Req, token: &str, now: i64) -> bool {
    let Some(t) = visitor_token(req) else { return false };
    let r = sql!(
        "UPDATE item_share_claims SET shown_at = ",
        now,
        " WHERE token = ",
        token,
        " AND claim = ",
        crate::util::sha256(&t),
        " AND open_until >= ",
        now,
        " AND shown_at IS NULL RETURNING token"
    )
    .fetch_optional(&st.db)
    .await;
    matches!(r, Ok(Some(_)))
}

/// Does this request's visitor hold an open claim on the link?
async fn holds_claim(st: &AppState, req: &Req, token: &str, now: i64) -> bool {
    match visitor_token(req) {
        Some(t) => has_open_claim(st, token, &crate::util::sha256(&t), now).await,
        None => false,
    }
}

/// `GET /<token>`: the link's page.
async fn page(st: AppState, req: Req) -> Res {
    let token = req.param("token").unwrap_or("").to_string();
    let Some(r) = load_live(&st, &token).await? else { return Ok(unknown(&st, &req)) };
    private_headers(&req);
    let now = crate::util::now_secs();
    let mut state = state(&r, now);
    let preview = previews(&st, &req, &r, now);
    let bot = !preview && !may_claim_request(&req);

    // Who sees the item: a preview, a visitor with an open claim, or one who takes a view now (after
    // the password, when the link has one)
    let mut show = preview && state != State::ItemGone;
    if !preview && !bot && matches!(state, State::Active | State::UsedUp) {
        show = if is_burn(&r) { show_once(&st, &req, &token, now).await } else { holds_claim(&st, &req, &token, now).await };
        if !show && state == State::Active {
            if r.bool("has_password") {
                return Ok(password_page(&st, &req, &r, None, 200));
            }
            if r.i64("max_views").is_some() {
                return Ok(open_page(&st, &req, &r));
            }
            show = claim(&st, &req, &token, r.i64("item_id").unwrap_or(0), now, true).await?;
            if !show {
                // someone else just took the last view
                state = State::UsedUp;
            }
        }
    }
    // Refreshed: the views the page shows are the ones after this visit
    let r = if show && !preview { load(&st, &token).await?.unwrap_or(r) } else { r };
    if show {
        if let Some(fe) = frontend_layout(&st, &r) {
            if let Some(resp) = item_page(&st, &req, &r, fe).await? {
                return Ok(resp);
            }
        }
    }
    let files = if show { files(&st, &r).await } else { vec![] };
    let data = json!({
        "share": row_value(&st, &r, now),
        "share_state": if show { "show" } else if bot { "bot" } else { "gone" },
        "share_preview": preview,
        "share_link_state": state.name(),
        "share_file": file_facts(&r, files.len()),
        "files": files,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "share", data)))
}

/// The password form (views/share.html, `share_state` password), with `error` after a wrong one.
fn password_page(st: &AppState, req: &Req, r: &Row, error: Option<String>, code: u16) -> Response {
    let data = json!({
        "share": { "token": r.string("token") },
        "share_state": "password",
        "share_error": error,
    });
    let mut resp = html(crate::tpl::render(st, Some(req), "share", data));
    *resp.status_mut() = axum::http::StatusCode::from_u16(code).unwrap_or(axum::http::StatusCode::OK);
    resp
}

/// The Open button of a link with a number of views: the view is taken when it's clicked
/// ([`unlock`]), not by loading the page, which link previews do.
fn open_page(st: &AppState, req: &Req, r: &Row) -> Response {
    let left = r.i64("max_views").map(|m| (m - r.i64("views").unwrap_or(0)).max(0));
    let data = json!({
        "share": { "token": r.string("token"), "max_views": r.i64("max_views"), "views_left": left },
        "share_state": "open",
    });
    html(crate::tpl::render(st, Some(req), "share", data))
}

/// `POST /<token>`: the Open button of a link with a number of views, or the password
/// (`password`). Open, or the right password: the visitor takes a view and goes back to the page;
/// a wrong password: the form again.
async fn unlock(st: AppState, mut req: Req) -> Res {
    let token = req.param("token").unwrap_or("").to_string();
    let Some(r) = load_live(&st, &token).await? else { return Ok(unknown(&st, &req)) };
    private_headers(&req);
    let now = crate::util::now_secs();
    let back = crate::http::redirect_code(&format!("/{token}"), 303);
    // Nothing to unlock (the page says why): a preview, a dead link, the visitor's own open claim,
    // a link without password or number of views
    if previews(&st, &req, &r, now) || state(&r, now) != State::Active || holds_claim(&st, &req, &token, now).await {
        return Ok(back);
    }
    if !r.bool("has_password") {
        if r.i64("max_views").is_some() {
            // Open clicked: a taken view shows the page; none left: the page says the link expired
            claim(&st, &req, &token, r.i64("item_id").unwrap_or(0), now, false).await?;
        }
        return Ok(back);
    }
    if let Some(secs) = pw_locked(&r, now) {
        let mins = (secs + 59) / 60;
        return Ok(password_page(
            &st,
            &req,
            &r,
            Some(format!("Too many wrong passwords. Try again in {mins} {}.", if mins == 1 { "minute" } else { "minutes" })),
            429,
        ));
    }
    let body = req.post().await?.clone();
    let password = match &body["password"] {
        Value::String(p) => p.clone(),
        Value::Array(a) => a.last().and_then(Value::as_str).unwrap_or("").to_string(),
        _ => String::new(),
    };
    let hash = sql!("SELECT password_hash FROM item_shares WHERE token = ", token.clone())
        .fetch_optional(&st.db)
        .await?
        .and_then(|h| h.str("password_hash").map(str::to_string));
    let right = match hash {
        Some(h) if !password.is_empty() && password.chars().count() <= MAX_PASSWORD => crate::util::verify_password(password, h).await,
        _ => false,
    };
    if !right {
        // a new window when the last one is over
        sql!(
            "UPDATE item_shares SET pw_fails = CASE WHEN pw_fails_at IS NULL OR pw_fails_at <= ",
            now - PW_WINDOW_SECS,
            " THEN 1 ELSE pw_fails + 1 END, pw_fails_at = CASE WHEN pw_fails_at IS NULL OR pw_fails_at <= ",
            now - PW_WINDOW_SECS,
            " THEN ",
            now,
            " ELSE pw_fails_at END WHERE token = ",
            token.clone()
        )
        .execute(&st.db)
        .await?;
        tracing::info!("[SHARE] Wrong password for link {}…", &token[..4]);
        return Ok(password_page(&st, &req, &r, Some("Wrong password.".to_string()), 403));
    }
    // A taken view shows the page; none left: the page says the link expired
    claim(&st, &req, &token, r.i64("item_id").unwrap_or(0), now, false).await?;
    Ok(back)
}

/// The item fields a frontend's item page gets on a link's page: what the media markup needs.
const ITEM_KEEP: &[&str] = &[
    "mime",
    "size",
    "width",
    "height",
    "is_audio",
    "has_coverart",
    "is_sfw",
    "is_nsfw",
    "is_nsfl",
    "is_album",
    "album_count",
    "dest",
    "thumbnail",
    "og_thumbnail",
    "coverart",
];
/// ... and of each album entry.
const ALBUM_KEEP: &[&str] = &[
    "dest",
    "src",
    "filename",
    "mime",
    "size",
    "width",
    "height",
    "order_index",
    "display_index",
    "is_first",
    "is_video",
    "is_youtube",
    "is_audio",
    "is_image",
    "has_coverart",
    "coverart",
    "thumb",
];

/// The alias of one of the item's thumbnails (`kind` t) or cover arts (c) in a link's URLs
/// (`/<token>/<kind>/<alias>.webp`): their names are the post's id or its files', which the page
/// doesn't show.
fn alias(token: &str, kind: &str, stem: &str) -> String {
    crate::util::sha256(&format!("{token}:{kind}:{stem}"))[..16].to_string()
}

/// A media URL of the item as the link serves it: the site's `/b/`, `/t/` and `/ca/` URLs (the
/// configured prefixes) become the link's own; others (YouTube) stay.
fn link_media_url(cfg: &crate::config::Config, token: &str, url: &str) -> String {
    let under = |key: &str, default: &str| {
        let p = cfg.str_or(key, default).trim_end_matches('/').to_string();
        url.strip_prefix(&format!("{p}/")).map(str::to_string)
    };
    if let Some(name) = under("websrv.paths.images", "/b") {
        return format!("/{token}/f/{name}");
    }
    for (key, default, kind) in [("websrv.paths.thumbnails", "/t", "t"), ("websrv.paths.coverarts", "/ca", "c")] {
        if let Some(name) = under(key, default) {
            let name = crate::util::decode_lossy(&name);
            return format!("/{token}/{kind}/{}.webp", alias(token, kind, crate::media::mime::file_stem(&name)));
        }
    }
    url.to_string()
}

/// The item as a link's page gets it: only [`ITEM_KEEP`], its media URLs the link's own, and the
/// link's token for its id and slug (titles and the page's own URL name the link, not the post).
fn bare_item(cfg: &crate::config::Config, token: &str, item: &Value) -> Value {
    let pick = |src: &Value, keep: &[&str]| -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        for k in keep {
            let v = &src[*k];
            let v = match v.as_str() {
                Some(u) if ["dest", "src", "thumbnail", "og_thumbnail", "coverart", "thumb"].contains(k) => json!(link_media_url(cfg, token, u)),
                _ => v.clone(),
            };
            m.insert((*k).to_string(), v);
        }
        m
    };
    let mut out = pick(item, ITEM_KEEP);
    let album: Vec<Value> = item["album"].as_array().map(|a| a.iter().map(|e| Value::Object(pick(e, ALBUM_KEEP))).collect()).unwrap_or_default();
    out.insert("album_json".into(), json!(crate::util::json_for_script(&json!(album))));
    out.insert("album".into(), json!(album));
    out.insert("id".into(), json!(token));
    out.insert("slug".into(), json!(token));
    out.insert("tags".into(), json!([]));
    out.insert("favorites".into(), json!([]));
    Value::Object(out)
}

/// A link's page in the frontend it was made with: that frontend's item page in `share_view`, which
/// leaves out everything but the item and the bare layout (the templates; `bare_context` empties
/// the site's values). The page data is only the item ([`bare_item`]). None when the item can't be
/// loaded (the plain page then).
async fn item_page(st: &AppState, req: &Req, r: &Row, fe: String) -> anyhow::Result<Option<Response>> {
    let item_id = r.i64("item_id").unwrap_or(0);
    let opts = crate::f0cklib::FeedOpts {
        itemid: Some(item_id.to_string()),
        mode: Some(req.mode),
        bypass_filter: true,
        shared: true,
        // not a view of the site's own page: no counters, no "seen"
        prefetch: true,
        lang: Some(crate::routes::index::req_lang(st, req)),
        req: Some(req),
        ..Default::default()
    };
    let loaded = crate::f0cklib::getf0ck(st, &opts).await?;
    if !loaded["success"].as_bool().unwrap_or(false) || !loaded["item"].is_object() {
        tracing::warn!("[SHARE] Item #{item_id} of link {}… didn't load: {}", &r.string("token")[..4], loaded["message"]);
        return Ok(None);
    }
    let album = loaded["item"]["album"].as_array().map(Vec::len).unwrap_or(0);
    let data = json!({
        "share_view": true,
        "share_file": file_facts(r, album),
        "item": bare_item(&st.cfg(), &r.string("token"), &loaded["item"]),
        "session": false,
        "hidePagination": true,
        "pagination": {},
        "link": { "main": "/", "suffix": "" },
        "tmp": {},
        "isSubscribed": false,
        "comments": [],
        "commentsJSON": null,
        // the site as if it were public (no gate chrome), without comments
        "private_society": false,
        "hide_comments_from_public": true,
    });
    let mut tpl_req = crate::routes::index::req_with_session(req, None);
    tpl_req.extensions.insert(crate::tpl::ForcedFrontend(fe));
    Ok(Some(html(crate::tpl::render(st, Some(&tpl_req), "item", data))))
}

/// The site-wide template values a link's page keeps ([`bare_context`]): the site's name, brand,
/// themes and fonts (the bare layout), the request's language and theme, and what the media
/// markup asks.
const CONTEXT_KEEP: &[&str] = &[
    "site",
    "domain",
    "theme_color",
    "themes",
    "themes_json",
    "default_theme",
    "theme",
    "color_scheme",
    "custom_favicon",
    "custom_brand_image",
    "custom_brand_images_json",
    "custom_navbar_brand_text",
    "brand_glitch_text",
    "brand_glitch_image",
    "brand_case",
    "brand_size",
    "brand_sizes",
    "brand_font",
    "brand_weight",
    "brand_font_css",
    "fy_brand",
    "default_font",
    "fonts",
    "font_sizes",
    "site_font",
    "font_faces",
    "user_font_css",
    "user_font_weight",
    "user_font_size",
    "default_layout",
    "show_background_cfg",
    "audio_tuner_json",
    "nojs_pref_classes",
    "nojs_prefs",
    "lang",
    "__date_lang",
    "csp_nonce",
    "mode",
    "ts",
    "git_hash",
    "url",
    "frontend",
    "enable_swf",
    "enable_pdf",
    "enable_item_slugs",
    "enable_nsfl",
    "nsfl_tag_id",
    "paths_images",
    "enable_dynamic_thumbs",
    "default_thumb_size",
    "item_has_dimensions",
];

/// A link's page (`share_view`, crate::tpl::render): every template value that isn't the page's own
/// data (`page`) or in [`CONTEXT_KEEP`] gets an empty one of its kind (false, 0, "", [], {}), so
/// none of the site's switches, texts, lists or the visitor's state reach the page, and what hangs
/// on them (menus, dialogs, chat, uploads) isn't rendered. JSON kept as text stays valid JSON.
pub fn bare_context(ctx: &mut serde_json::Map<String, Value>, page: &std::collections::HashSet<String>) {
    for (k, v) in ctx.iter_mut() {
        if page.contains(k) || CONTEXT_KEEP.contains(&k.as_str()) || k.starts_with("shell_") {
            continue;
        }
        *v = match v {
            Value::Bool(_) => json!(false),
            Value::Number(_) => json!(0),
            Value::String(s) if s.trim_start().starts_with('[') => json!("[]"),
            Value::String(s) if s.trim_start().starts_with('{') => json!("{}"),
            Value::String(_) => json!(""),
            Value::Array(_) => json!([]),
            Value::Object(_) => json!({}),
            Value::Null => Value::Null,
        };
    }
}

/// May this request have the link's files: a preview ([`previews`]), or a visitor with an open claim on it (also
/// after the link's views are used up), as long as the link and its item live.
async fn files_allowed(st: &AppState, req: &Req, r: &Row, now: i64) -> bool {
    match state(r, now) {
        State::ItemGone => false,
        State::Expired => is_admin(req),
        _ => previews(st, req, r, now) || holds_claim(st, req, &r.string("token"), now).await,
    }
}

/// `GET /<token>/t/<alias>.webp`, `/<token>/c/<alias>.webp`: one of the item's thumbnails or cover
/// arts ([`alias`]), for an open claim or a preview. Their names are the item's id or the stems of
/// its files.
async fn picture(st: AppState, req: Req) -> Res {
    let token = req.param("token").unwrap_or("").to_string();
    let kind = req.param("kind").unwrap_or("").to_string();
    let wanted = req.param("alias").unwrap_or("").to_string();
    let Some(r) = load_live(&st, &token).await? else { return Ok(crate::burn::gone()) };
    private_headers(&req);
    if !files_allowed(&st, &req, &r, crate::util::now_secs()).await {
        return Ok(crate::burn::gone());
    }
    let id = r.i64("item_id").unwrap_or(0);
    let mut stems = vec![id.to_string(), crate::media::mime::file_stem(&r.string("dest")).to_string()];
    let album = sql!("SELECT dest FROM album_items WHERE item_id = ", id as i32).fetch_all(&st.db).await?;
    stems.extend(album.iter().map(|a| crate::media::mime::file_stem(&a.string("dest")).to_string()));
    let Some(stem) = stems.into_iter().find(|s| alias(&token, &kind, s) == wanted) else { return Ok(crate::burn::gone()) };
    let cfg = st.cfg();
    let dir = if kind == "c" { &cfg.paths.ca } else { &cfg.paths.t };
    let Some(path) = crate::http::files::safe_join(dir, &format!("{stem}.webp")) else { return Ok(crate::burn::gone()) };
    req.set_header("cache-control", "private, max-age=3600");
    Ok(crate::http::files::serve_file(&req, &path, None).await)
}

/// `GET /<token>/f/<file>`: one of the item's files, for an open claim or a preview.
async fn file(st: AppState, req: Req) -> Res {
    let token = req.param("token").unwrap_or("").to_string();
    let Some(name) = crate::http::files::plain_name(req.param("file").unwrap_or("")) else { return Ok(crate::burn::gone()) };
    let Some(r) = load_live(&st, &token).await? else { return Ok(crate::burn::gone()) };
    private_headers(&req);
    let now = crate::util::now_secs();
    if !files_allowed(&st, &req, &r, now).await {
        return Ok(crate::burn::gone());
    }
    // Only the item's own files
    let own = r.string("dest") == name || {
        let id = r.i64("item_id").unwrap_or(0) as i32;
        sql!("SELECT 1 AS one FROM album_items WHERE item_id = ", id, " AND dest = ", name.clone(), " LIMIT 1").fetch_optional(&st.db).await?.is_some()
    };
    if !own || name.starts_with("yt:") {
        return Ok(crate::burn::gone());
    }
    // The visitor's browser may keep it (to loop a video), shared caches never
    req.set_header("cache-control", "private, max-age=3600");
    // burn after read: once a file went out completely it's gone for the visitor; until then,
    // count what goes out to them (app.rs → track)
    if is_burn(&r) && !previews(&st, &req, &r, now) {
        if let Some(t) = visitor_token(&req) {
            let claim = crate::util::sha256(&t);
            if already_sent(&st, &token, &claim, &name).await {
                return Ok(crate::burn::gone());
            }
            req.out.lock().share_sent = Some((token.clone(), claim, name.clone()));
        }
    }
    if let Some(resp) = crate::remote::serve_file(&st, &req, &name).await {
        return Ok(resp);
    }
    Ok(crate::http::files::serve_file(&req, &st.cfg().paths.b.join(&name), None).await)
}

/// A one-view link's file response to its visitor (app.rs, `OutExtras::share_sent`): the bytes that
/// actually go out are recorded when the response ends ([`record_sent`]).
pub fn track(st: &AppState, token: String, claim: String, file: String, resp: Response) -> Response {
    use futures::StreamExt;
    let Some((start, size)) = crate::burn::span(&resp) else { return resp };
    let (parts, body) = resp.into_parts();
    let mut sent = Sent { st: st.clone(), token, claim, file, size, from: start, to: start };
    let stream = http_body_util::BodyExt::into_data_stream(body).map(move |chunk| {
        // the whole guard moves into the stream (not just the field), so it's dropped with it
        let sent: &mut Sent = &mut sent;
        if let Ok(b) = &chunk {
            sent.to += b.len() as u64;
        }
        chunk
    });
    Response::from_parts(parts, axum::body::Body::from_stream(stream))
}

/// What one response sent; recorded when it's dropped (finished or broken off).
struct Sent {
    st: AppState,
    token: String,
    claim: String,
    file: String,
    size: u64,
    from: u64,
    to: u64,
}

impl Drop for Sent {
    fn drop(&mut self) {
        if self.to <= self.from {
            return;
        }
        let (st, token, claim, file, size, from, to) =
            (self.st.clone(), std::mem::take(&mut self.token), std::mem::take(&mut self.claim), std::mem::take(&mut self.file), self.size, self.from, self.to);
        tokio::spawn(async move {
            if let Err(e) = record_sent(&st, &token, &claim, &file, size, from, to).await {
                tracing::warn!("[SHARE] Recording what a link sent failed: {e}");
            }
        });
    }
}

/// What went out of each file to a claim's visitor: file → (size, merged byte ranges).
type SentFiles = std::collections::BTreeMap<String, (u64, Vec<(u64, u64)>)>;

/// Bytes `[from, to)` of `file` (`size` bytes) went out to the visitor holding `claim` on a
/// one-view link. True when that file is now out completely: from then on it's refused to them
/// ([`already_sent`]). In Postgres (one row lock per claim), so the range requests of one video
/// may go to any server.
async fn record_sent(st: &AppState, token: &str, claim: &str, file: &str, size: u64, from: u64, to: u64) -> anyhow::Result<bool> {
    let mut tx = st.db.begin().await?;
    let row: Option<(String,)> = sqlx::query_as("SELECT sent FROM item_share_claims WHERE token = $1 AND claim = $2 FOR UPDATE")
        .bind(token)
        .bind(claim)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((sent,)) = row else { return Ok(false) };
    let mut files: SentFiles = serde_json::from_str(&sent).unwrap_or_default();
    let e = files.entry(file.to_string()).or_insert_with(|| (size, Vec::new()));
    e.0 = size;
    crate::burn::add_range(&mut e.1, from, to);
    let done = crate::burn::complete(e.0, &e.1);
    sqlx::query("UPDATE item_share_claims SET sent = $3 WHERE token = $1 AND claim = $2")
        .bind(token)
        .bind(claim)
        .bind(serde_json::to_string(&files)?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if done {
        tracing::info!("[SHARE] A file of link {}… went out to its visitor: burned for them", &token[..4.min(token.len())]);
    }
    Ok(done)
}

/// Did `file` of a one-view link already go out completely to the visitor holding `claim`?
async fn already_sent(st: &AppState, token: &str, claim: &str, file: &str) -> bool {
    let row = sql!("SELECT sent FROM item_share_claims WHERE token = ", token, " AND claim = ", claim).fetch_optional(&st.db).await;
    let Ok(Some(row)) = row else { return false };
    let files: SentFiles = serde_json::from_str(row.str("sent").unwrap_or("")).unwrap_or_default();
    files.get(file).is_some_and(|(size, ranges)| crate::burn::complete(*size, ranges))
}

// ── Make, list, revoke (the `share_links` permission) ───────────────────────

/// The links of an item for its share menu, `of`: only this user's ([`only_of`]).
pub async fn item_links(st: &AppState, item_id: i64, of: Option<i64>) -> Vec<Value> {
    let mut q = sql!();
    q.push(SELECT).push(SELECT_LIST).push(FROM).push(" WHERE s.item_id = ").bind(item_id as i32);
    if let Some(uid) = of {
        q.push(" AND s.created_by = ").bind(uid);
    }
    q.push(" ORDER BY s.created_at DESC LIMIT 100");
    let rows = match q.fetch_all(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("[SHARE] Loading the links of item #{item_id} failed: {e}");
            vec![]
        }
    };
    let now = crate::util::now_secs();
    rows.iter().map(|r| row_value(st, r, now)).collect()
}

/// May this session (with [`may_share`]) make a link to this item, whose details it can open by its
/// id: everyone's posts and its own, staff any. Not someone else's unlisted or private one.
/// ([`create`] asks the item page itself; this is the menu's answer.)
fn may_share_item(session: Option<&Session>, visibility: i64, uploader: &str) -> bool {
    visibility == 0 || session.is_some_and(|s| s.admin || s.is_moderator || (!s.user.is_empty() && s.user.to_lowercase() == uploader.to_lowercase()))
}

/// The item page's share menu (snippets/share-modal.html): the item's link and, with the
/// permission, its public links (`public`). `share_menu` in the item templates.
pub async fn item_menu(st: &AppState, session: Option<&Session>, item: &Value) -> Value {
    let Some(id) = item["id"].as_i64() else { return Value::Null };
    if crate::config::truthy(&item["is_chan"]) {
        return Value::Null;
    }
    let cfg = st.cfg();
    let item_ref = item["slug"].as_str().filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| id.to_string());
    let public = may_share(st, session);
    let links = if public { item_links(st, id, only_of(session)).await } else { vec![] };
    let mime = item["mime"].as_str().unwrap_or("");
    let visibility = item["visibility"].as_i64().unwrap_or(0);
    let shareable = public
        && !crate::config::truthy(&item["burn_after_read"])
        && visibility != 3
        && !mime.is_empty()
        && may_share_item(session, visibility, item["username"].as_str().unwrap_or(""));
    json!({
        "item_url": format!("{}/{item_ref}", cfg.url_full().trim_end_matches('/')),
        "public": public,
        "can_share": shareable,
        "links": links,
        "layouts": if shareable { json!(layouts(st)) } else { json!([]) },
    })
}

fn fail(msg: &str, code: u16) -> Res {
    Ok(json_resp(&json!({ "success": false, "msg": msg }), code))
}

fn field(body: &Value, k: &str) -> Option<String> {
    match &body[k] {
        Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(a) => a.last().and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// The views a form asked for: `views` = a number, `unlimited`, or `custom` with `views_custom`.
/// Ok(None): no limit.
pub fn parse_views(views: Option<&str>, custom: Option<&str>) -> Result<Option<i64>, &'static str> {
    const BAD: &str = "Enter a number of views (at least 1)";
    let raw = match views.unwrap_or("1") {
        "unlimited" | "0" => return Ok(None),
        "custom" => custom.ok_or(BAD)?,
        v => v,
    };
    let n: i64 = raw.trim().parse().map_err(|_| BAD)?;
    if n < 1 {
        return Err(BAD);
    }
    Ok(if n > MAX_VIEWS { None } else { Some(n) })
}

/// The expiry a form asked for (the upload form's choices, `custom` with amount and unit) as a unix
/// time; Ok(None): never.
pub fn parse_expiry(expiry: Option<String>, amount: Option<&str>, unit: Option<&str>, now: i64) -> Result<Option<i64>, &'static str> {
    let raw = crate::media::resolve_custom_expiry(expiry, amount, unit)?;
    let Some(v) = raw.map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty()) else { return Ok(None) };
    if matches!(v.as_str(), "permanent" | "never" | "0") {
        return Ok(None);
    }
    if let Some(secs) = crate::media::expiry_preset_secs(&v) {
        return Ok(Some(now + secs));
    }
    // resolve_custom_expiry's seconds
    match v.parse::<i64>() {
        Ok(secs) if secs > 0 => Ok(Some(now + secs.max(crate::media::MIN_EXPIRY))),
        _ => Err("Unknown expiration"),
    }
}

/// The answer of the share endpoints while public links are off.
fn off() -> Res {
    fail("Public links only exist while the site is a private society", 403)
}

/// Can this request open the item on the site itself (by its id, whatever the rating filter is
/// set to)? The item page's own answer, so nobody shares what they can't see.
async fn can_open(st: &AppState, req: &Req, item_id: i32) -> anyhow::Result<bool> {
    let opts = crate::f0cklib::FeedOpts {
        itemid: Some(item_id.to_string()),
        mode: Some(req.mode),
        bypass_filter: true,
        prefetch: true,
        session: req.session(),
        req: Some(req),
        ..Default::default()
    };
    Ok(crate::f0cklib::getf0ck(st, &opts).await?["success"].as_bool().unwrap_or(false))
}

/// `POST /api/v2/admin/shares`: a new link to `item_id`.
async fn create(st: AppState, mut req: Req) -> Res {
    if !enabled(&st) {
        return off();
    }
    let body = req.post().await?.clone();
    let Some(item_id) = field(&body, "item_id").and_then(|v| v.parse::<i32>().ok()) else { return fail("Missing item id", 400) };
    let max_views = match parse_views(field(&body, "views").as_deref(), field(&body, "views_custom").as_deref()) {
        Ok(v) => v,
        Err(msg) => return fail(msg, 400),
    };
    let now = crate::util::now_secs();
    let expires_at = match parse_expiry(field(&body, "expiry"), field(&body, "expiry_amount").as_deref(), field(&body, "expiry_unit").as_deref(), now) {
        Ok(v) => v,
        Err(msg) => return fail(msg, 400),
    };
    let note: String = field(&body, "note").unwrap_or_default().chars().filter(|c| !c.is_control()).take(MAX_NOTE).collect();
    let layout = field(&body, "layout").unwrap_or_else(|| PLAIN.to_string());
    if !layouts(&st).contains(&layout) {
        return fail("Unknown layout", 400);
    }
    // as typed (spaces count), none when empty
    let password = match &body["password"] {
        Value::String(p) => p.clone(),
        Value::Array(a) => a.last().and_then(Value::as_str).unwrap_or("").to_string(),
        _ => String::new(),
    };
    if password.chars().count() > MAX_PASSWORD {
        return fail("The password is too long", 400);
    }
    let password_hash = if password.trim().is_empty() { None } else { Some(crate::util::hash_password(password).await).filter(|h| !h.is_empty()) };
    let Some(item) =
        sql!("SELECT id, visibility, is_deleted, is_purged, burn_after_read FROM items WHERE id = ", item_id, " LIMIT 1").fetch_optional(&st.db).await?
    else {
        return fail("Item not found", 404);
    };
    // (the same answer as for an id that doesn't exist)
    if !is_admin(&req) && !can_open(&st, &req, item_id).await? {
        return fail("Item not found", 404);
    }
    if let Err(msg) = shareable(&item) {
        return fail(msg, 400);
    }
    let uid = req.session().map(|s| s.id).unwrap_or(0);
    let token = new_token();
    sql!(
        "INSERT INTO item_shares (token, item_id, created_by, created_at, note, max_views, expires_at, layout, password_hash) VALUES (",
        token.clone(),
        ", ",
        item_id,
        ", ",
        (uid > 0).then_some(uid),
        ", ",
        now,
        ", ",
        note.clone(),
        ", ",
        max_views.map(|v| v as i32),
        ", ",
        expires_at,
        ", ",
        layout.clone(),
        ", ",
        password_hash.clone(),
        ")"
    )
    .execute(&st.db)
    .await?;
    crate::social::helpers::audit_log(
        &st,
        uid,
        "share_create",
        "item",
        &item_id.to_string(),
        Some(json!({ "link": format!("{}…", &token[..4]), "max_views": max_views, "expires_at": expires_at, "note": note, "layout": layout, "password": password_hash.is_some() })),
    )
    .await;
    tracing::info!("[SHARE] Link {}… to item #{item_id} made", &token[..4]);
    let links = item_links(&st, item_id as i64, only_of(req.session())).await;
    let link = links.iter().find(|l| l["token"] == token.as_str()).cloned().unwrap_or(Value::Null);
    let row_html =
        crate::tpl::render(&st, Some(&req), "snippets/share-row", json!({ "l": link, "csrf_token": req.session().and_then(|s| s.csrf_token.clone()) }));
    Ok(json_resp(&json!({ "success": true, "msg": "Link made", "link": link, "row_html": row_html }), 200))
}

/// `POST /api/v2/admin/shares/revoke`: delete a link (`token`), own ones only unless admin.
async fn revoke(st: AppState, mut req: Req) -> Res {
    if !enabled(&st) {
        return off();
    }
    let body = req.post().await?.clone();
    let token = field(&body, "token").unwrap_or_default();
    if !is_token(&token) {
        return fail("Missing link", 400);
    }
    let mut q = sql!("DELETE FROM item_shares WHERE token = ", token.clone());
    if let Some(uid) = only_of(req.session()) {
        q.push(" AND created_by = ").bind(uid);
    }
    q.push(" RETURNING item_id");
    let gone = q.fetch_optional(&st.db).await?;
    let Some(gone) = gone else { return fail("This link doesn't exist (anymore)", 404) };
    let item_id = gone.i64("item_id").unwrap_or(0);
    let uid = req.session().map(|s| s.id).unwrap_or(0);
    crate::social::helpers::audit_log(&st, uid, "share_revoke", "item", &item_id.to_string(), Some(json!({ "link": format!("{}…", &token[..4]) }))).await;
    Ok(json_resp(&json!({ "success": true, "msg": "Link deleted", "token": token }), 200))
}

/// `POST /api/v2/admin/shares/prune`: delete every link that isn't active anymore (used up,
/// expired, its post gone), also where a last visitor still has it open. Own ones only unless admin.
async fn prune(st: AppState, req: Req) -> Res {
    if !enabled(&st) {
        return off();
    }
    let now = crate::util::now_secs();
    let mut q = sql!(
        "DELETE FROM item_shares s USING items i WHERE i.id = s.item_id AND (s.expires_at <= ",
        now,
        " OR (s.max_views IS NOT NULL AND s.views >= s.max_views) OR i.is_deleted OR i.is_purged OR i.visibility = 3 OR i.burn_after_read OR i.expires_at <= ",
        now,
        ")"
    );
    if let Some(uid) = only_of(req.session()) {
        q.push(" AND s.created_by = ").bind(uid);
    }
    let n = q.execute(&st.db).await?;
    let uid = req.session().map(|s| s.id).unwrap_or(0);
    if n > 0 {
        crate::social::helpers::audit_log(&st, uid, "share_prune", "share", "", Some(json!({ "deleted": n }))).await;
    }
    Ok(json_resp(&json!({ "success": true, "msg": format!("{n} dead {} deleted", if n == 1 { "link" } else { "links" }), "deleted": n }), 200))
}

/// `GET /admin/shares`: every link for admins, else the session's own.
async fn admin_page(st: AppState, req: Req) -> Res {
    if !enabled(&st) {
        return Ok(crate::routes::halls::error_page(&st, &req, "Public links only exist while the site is a private society.", 404));
    }
    let of = only_of(req.session());
    let mut q = sql!();
    q.push(SELECT).push(SELECT_LIST).push(FROM);
    if let Some(uid) = of {
        q.push(" WHERE s.created_by = ").bind(uid);
    }
    q.push(" ORDER BY s.created_at DESC LIMIT 500");
    let rows = q.fetch_all(&st.db).await?;
    let now = crate::util::now_secs();
    let links: Vec<Value> = rows.iter().map(|r| row_value(&st, r, now)).collect();
    let active = links.iter().filter(|l| l["state"] == "active").count();
    let data = json!({
        "session": req.session_value(),
        "links": links,
        "active_count": active,
        "dead_count": links.len() - active,
        "own_only": of.is_some(),
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/shares", data)))
}

/// Retention: claims closed a day ago, links dead for 30 days.
pub async fn cleanup(st: &AppState) -> u64 {
    let now = crate::util::now_secs();
    let claims = sql!("DELETE FROM item_share_claims WHERE open_until < ", now - 86400).execute(&st.db).await.unwrap_or(0);
    let old = now - 30 * 86400;
    let links = sql!(
        "DELETE FROM item_shares WHERE expires_at < ",
        old,
        " OR (max_views IS NOT NULL AND views >= max_views AND COALESCE(last_viewed_at, created_at) < ",
        old,
        ")"
    )
    .execute(&st.db)
    .await
    .unwrap_or(0);
    claims + links
}

pub fn register(r: &mut crate::http::Router) {
    use crate::http::Guard;
    let share = Guard::Perm(crate::perms::P::ShareLinks);
    r.get(r"^\/(?<token>[A-Za-z0-9]{16})\/?$", page);
    r.post(r"^\/(?<token>[A-Za-z0-9]{16})\/?$", unlock);
    r.get(r"^\/(?<token>[A-Za-z0-9]{16})\/f\/(?<file>[^/]+)$", file);
    r.get(r"^\/(?<token>[A-Za-z0-9]{16})\/(?<kind>t|c)\/(?<alias>[0-9a-f]{16})\.webp$", picture);
    r.get_g(r"^\/admin\/shares\/?$", share, admin_page);
    r.post_g(r"^\/api\/v2\/admin\/shares\/?$", share, create);
    r.post_g(r"^\/api\/v2\/admin\/shares\/revoke\/?$", share, revoke);
    r.post_g(r"^\/api\/v2\/admin\/shares\/prune\/?$", share, prune);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        for _ in 0..200 {
            let t = new_token();
            assert!(is_token(&t), "{t}");
        }
        assert!(!is_token("1234567890123456"), "all digits is an item id");
        assert!(!is_token("abc"));
        assert!(!is_token("abcdefghijklmno-"));
        assert!(is_share_path("/AbCdEfGh12345678"));
        assert!(is_share_path("/AbCdEfGh12345678/"));
        assert!(is_share_path("/AbCdEfGh12345678/f/x.mp4"));
        assert!(!is_share_path("/AbCdEfGh12345678/f/"));
        assert!(!is_share_path("/AbCdEfGh12345678/f/a/b"));
        assert!(!is_share_path("/AbCdEfGh12345678/x"));
        assert!(!is_share_path("/settings"));
        assert!(!is_share_path("/"));
    }

    #[test]
    fn views() {
        assert_eq!(parse_views(Some("1"), None), Ok(Some(1)));
        assert_eq!(parse_views(Some("3"), None), Ok(Some(3)));
        assert_eq!(parse_views(Some("unlimited"), None), Ok(None));
        assert_eq!(parse_views(Some("custom"), Some("42")), Ok(Some(42)));
        assert!(parse_views(Some("custom"), None).is_err());
        assert!(parse_views(Some("custom"), Some("0")).is_err());
        assert!(parse_views(Some("-2"), None).is_err());
        assert_eq!(parse_views(Some("999999999"), None), Ok(None));
    }

    #[test]
    fn expiry() {
        let now = 1_000_000;
        assert_eq!(parse_expiry(None, None, None, now), Ok(None));
        assert_eq!(parse_expiry(Some("permanent".into()), None, None, now), Ok(None));
        assert_eq!(parse_expiry(Some("1hour".into()), None, None, now), Ok(Some(now + 3600)));
        assert_eq!(parse_expiry(Some("custom".into()), Some("2"), Some("days"), now), Ok(Some(now + 2 * 86400)));
        assert!(parse_expiry(Some("custom".into()), None, Some("days"), now).is_err());
    }

    /// One visitor is one view: their reopening costs nothing, the last view goes to one visitor
    /// only, a revoked link is gone. Items 2 (a live SFW item), 10 (burn after read) and 9
    /// (expired) of the edge-case data set.
    #[tokio::test]
    async fn views_are_visitors() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let st = &t.st;
        let now = crate::util::now_secs();
        let tok = new_token();
        sql!("INSERT INTO item_shares (token, item_id, created_at, max_views) VALUES (", tok.clone(), ", 2, ", now, ", 2)").execute(&st.db).await.unwrap();
        let r = load(st, &tok).await.unwrap().unwrap();
        assert_eq!(state(&r, now), State::Active);

        assert!(take_view(st, &tok, "a", now, true).await.unwrap());
        assert!(has_open_claim(st, &tok, "a", now + 10).await, "a keeps it");
        assert!(!has_open_claim(st, &tok, "b", now).await);
        assert!(take_view(st, &tok, "b", now, true).await.unwrap());
        assert!(!take_view(st, &tok, "c", now, true).await.unwrap(), "no third view");
        let r = load(st, &tok).await.unwrap().unwrap();
        assert_eq!(r.i64("views"), Some(2));
        assert_eq!(state(&r, now), State::UsedUp);
        // used up, but the visitors who have it keep it while they use it, not after
        assert!(has_open_claim(st, &tok, "a", now + 60).await);
        assert!(!has_open_claim(st, &tok, "b", now + IDLE_SECS + 1).await);
        assert!(!has_open_claim(st, &tok, "a", now + 60 + CLAIM_MAX_SECS).await);

        // expired links give no view
        let old = new_token();
        sql!("INSERT INTO item_shares (token, item_id, created_at, expires_at) VALUES (", old.clone(), ", 2, ", now - 100, ", ", now - 1, ")")
            .execute(&st.db)
            .await
            .unwrap();
        assert!(!take_view(st, &old, "a", now, true).await.unwrap());
        assert_eq!(state(&load(st, &old).await.unwrap().unwrap(), now), State::Expired);

        // the item decides too
        for (item, want) in [(10, State::ItemGone), (9, State::ItemGone)] {
            let k = new_token();
            sql!("INSERT INTO item_shares (token, item_id, created_at) VALUES (", k.clone(), ", ", item, ", ", now, ")").execute(&st.db).await.unwrap();
            assert_eq!(state(&load(st, &k).await.unwrap().unwrap(), now), want, "item {item}");
        }

        // the item's share menu lists its links, newest first, with their state
        let links = item_links(st, 2, None).await;
        assert_eq!(links.len(), 2);
        assert_eq!(links.iter().map(|l| l["state"].as_str().unwrap()).collect::<Vec<_>>(), ["used", "expired"]);

        // revoked: claims go with the link
        sql!("DELETE FROM item_shares WHERE token = ", tok.clone()).execute(&st.db).await.unwrap();
        assert!(load(st, &tok).await.unwrap().is_none());
        assert!(!has_open_claim(st, &tok, "a", now + 60).await);
        t.finish().await;
    }

    /// A link with a password and a frontend layout, on a private society: the form first (no view
    /// taken), a wrong password, the right one takes the view; then w0bm's page of a private item
    /// (6, alice's), whose files open through the site's URLs for that visitor only. Too many wrong
    /// passwords lock a link.
    #[tokio::test]
    async fn password_and_frontend_layout() {
        let Some(t) = crate::testdb::open(|c| c["websrv"]["private_society"] = json!(true)).await else { return };
        let st = &t.st;
        let now = crate::util::now_secs();
        let hash = crate::util::hash_password("hunter2".into()).await;
        let tok = new_token();
        sql!(
            "INSERT INTO item_shares (token, item_id, created_at, max_views, layout, password_hash) VALUES (",
            tok.clone(),
            ", 6, ",
            now,
            ", 1, 'w0bm', ",
            hash.clone(),
            ")"
        )
        .execute(&st.db)
        .await
        .unwrap();
        let (me, other) = ("ab".repeat(24), "cd".repeat(24));
        let (my_cookie, other_cookie) = (format!("{COOKIE}={me}"), format!("{COOKIE}={other}"));
        let views = || async { load(st, &tok).await.unwrap().unwrap().i64("views").unwrap() };
        let page = format!("/{tok}");

        let p = t.get(&page, Some(&my_cookie)).await;
        assert_eq!(p.status, 200);
        assert!(p.body.contains("class=\"sh-lock\""), "the password form: {}", p.body);
        assert_eq!(views().await, 0, "the form takes no view");

        let p = t.post(&page, &[("password", "nope")], &my_cookie, false).await;
        assert_eq!(p.status, 403);
        assert!(p.body.contains("Wrong password."), "{}", p.body);
        assert_eq!(views().await, 0);

        let p = t.post(&page, &[("password", "hunter2")], &my_cookie, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some(page.as_str())));
        assert_eq!(views().await, 1);

        let p = t.get(&page, Some(&my_cookie)).await;
        assert_eq!(p.status, 200);
        assert!(p.body.contains("/s/fe/w0bm/") && p.body.contains("edge6.jpg"), "w0bm's item page: {}", p.body);
        assert!(!p.body.contains("sh-lock"));
        assert_eq!(views().await, 1, "coming back is free");
        // every frontend's item page, without the gate's chrome: the item and the bare layout, no
        // link into the site but the logo and the look, none of its texts (a planted MOTD)
        sql!("UPDATE site_settings SET value = 'MOTDMARK' WHERE key = 'motd'").execute(&st.db).await.unwrap();
        crate::settings::load_from_db(st).await;
        assert_eq!(st.settings.get().motd, "MOTDMARK");
        let layouts = layouts(st);
        assert!(layouts.len() > 2, "{layouts:?}");
        for fe in layouts.iter().filter(|l| *l != PLAIN) {
            sql!("UPDATE item_shares SET layout = ", fe.as_str(), " WHERE token = ", tok.clone()).execute(&st.db).await.unwrap();
            // (a one-view link shows its page once: as if it were that first time)
            sql!("UPDATE item_share_claims SET shown_at = NULL WHERE token = ", tok.clone()).execute(&st.db).await.unwrap();
            let p = t.get(&page, Some(&my_cookie)).await;
            assert_eq!(p.status, 200, "{fe}");
            assert!(p.body.contains("edge6.jpg") && !p.body.contains("sh-main") && !p.body.contains("private-gate-active"), "{fe}: {}", p.body);
            // only the item, its files through the link: no uploader, tags, neighbours, the post's
            // own id, slug or file URLs
            assert!(p.body.contains(&format!("/{tok}/f/edge6.jpg")), "{fe}");
            // the file's facts: type, MIME type, how long it stays
            for fact in ["JPG", "image/jpeg"] {
                assert!(p.body.contains(fact), "{fe} lacks {fact}");
            }
            // (f0ckgle: rows of its own)
            let (expiry, views) = if fe == "f0ckgle" { ("<dd>never</dd>", "<dt>Views left</dt><dd>0</dd>") } else { ("t expire", "no views left") };
            assert!(p.body.contains(expiry) && p.body.contains(views), "{fe} lacks how long it stays");
            // a picture keeps its layout's expanded view
            let expand = match fe.as_str() {
                "f0ckm" => Some("id=\"image-modal\""),
                "w0bm" => Some("id=\"w0bm-zoom\""),
                _ => None,
            };
            assert!(expand.is_none_or(|e| p.body.contains(e)), "{fe} has no expanded view");
            for no in ["alice", "MOTDMARK", "href=\"/tag/", "edgeItem00", "/b/edge", "/t/6.webp", "/t/6_blur"] {
                assert!(!p.body.contains(no), "{fe} has {no}");
            }
            for href in p.body.split("href=\"").skip(1).filter_map(|h| h.split('"').next()) {
                let ok = href.is_empty()
                    || href == "/"
                    || href == "/manifest.json"
                    || ["#", "/s/", "/theme/", "/scheme/"].iter().any(|p| href.starts_with(p))
                    || href.trim_end_matches('/').ends_with(&format!("/{tok}"))
                    || href.starts_with(&format!("/{tok}/"));
                assert!(ok, "{fe} links to {href}");
            }
        }

        // the item's files only through the link, for the visitor who has it
        let req_with = |cookie: &str| {
            let mut r = Req::new(Method::GET, &"/".parse().unwrap(), Default::default(), axum::body::Body::empty(), None);
            r.cookies.insert(COOKIE.into(), cookie.into());
            r
        };
        let row = load(st, &tok).await.unwrap().unwrap();
        assert!(files_allowed(st, &req_with(&me), &row, now).await);
        assert!(!files_allowed(st, &req_with(&other), &row, now).await);

        // the one view is taken: the right password gets another visitor the expired page
        let p = t.post(&page, &[("password", "hunter2")], &other_cookie, false).await;
        assert_eq!(p.status, 303);
        assert!(t.get(&page, Some(&other_cookie)).await.body.contains("This link has expired."));

        // too many wrong passwords: even the right one waits
        let tok2 = new_token();
        sql!("INSERT INTO item_shares (token, item_id, created_at, layout, password_hash) VALUES (", tok2.clone(), ", 2, ", now, ", 'plain', ", hash, ")")
            .execute(&st.db)
            .await
            .unwrap();
        let page2 = format!("/{tok2}");
        for _ in 0..PW_TRIES {
            assert_eq!(t.post(&page2, &[("password", "guess")], &other_cookie, false).await.status, 403);
        }
        let p = t.post(&page2, &[("password", "hunter2")], &other_cookie, false).await;
        assert_eq!(p.status, 429);
        assert!(p.body.contains("Too many wrong passwords"));
        assert_eq!(load(st, &tok2).await.unwrap().unwrap().i64("views"), Some(0));
        t.finish().await;
    }

    /// The share section is for the `share_links` permission, on a private society only: by default
    /// admins. A member with it (bob) shares what he can open, sees and deletes his own links, and
    /// previews them without taking a view.
    #[tokio::test]
    async fn permission_and_private_society() {
        const API: &str = "/api/v2/admin/shares";
        let Some(t) = crate::testdb::open(|c| c["websrv"]["private_society"] = json!(true)).await else { return };
        let st = &t.st;
        let cookie = |s: String| format!("session={s}");
        let (bob, root) = (cookie(t.login(11).await), cookie(t.login(12).await));
        let make = |who: String, item: &'static str| {
            let t = &t;
            async move { t.post(API, &[("csrf_token", "testcsrf"), ("item_id", item), ("views", "1")], &who, true).await }
        };
        let token_of = |p: &crate::testdb::Page| serde_json::from_str::<Value>(&p.body).unwrap()["link"]["token"].as_str().unwrap().to_string();
        let section = "class=\"sm-section sm-public\"";

        // by default: admins only
        assert!(t.get("/2", Some(&root)).await.body.contains(section));
        let p = t.get("/2", Some(&bob)).await;
        assert!(p.body.contains("id=\"share-modal\"") && !p.body.contains(section), "only the post's link");
        assert_eq!(make(bob.clone(), "2").await.status, 403);
        assert_eq!(t.get("/admin/shares", Some(&bob)).await.status, 403);
        let of_root = make(root.clone(), "2").await;
        assert_eq!(of_root.status, 200, "{}", of_root.body);
        let of_root = token_of(&of_root);

        // bob gets the permission
        sql!("UPDATE \"user\" SET permissions = '{\"share_links\": true}'::jsonb WHERE id = 11").execute(&st.db).await.unwrap();
        let bob = cookie(t.login(11).await);
        let of_bob = make(bob.clone(), "2").await;
        assert_eq!(of_bob.status, 200, "{}", of_bob.body);
        let of_bob = token_of(&of_bob);
        // not for posts he can't open: alice's unlisted and private ones, an inactive one
        for item in ["5", "6", "7", "8"] {
            assert_eq!(make(bob.clone(), item).await.status, 404, "item {item}");
        }
        // his own links only, admins see all
        for path in ["/2", "/admin/shares"] {
            let p = t.get(path, Some(&bob)).await;
            assert!(p.status == 200 && p.body.contains(&of_bob) && !p.body.contains(&of_root), "{path}");
            let p = t.get(path, Some(&root)).await;
            assert!(p.body.contains(&of_bob) && p.body.contains(&of_root), "{path}");
        }
        let revoke = |who: String, token: String| {
            let t = &t;
            async move { t.post(&format!("{API}/revoke"), &[("csrf_token", "testcsrf"), ("token", &token)], &who, true).await.status }
        };
        assert_eq!(revoke(bob.clone(), of_root.clone()).await, 404);
        assert!(load(st, &of_root).await.unwrap().is_some());

        // looking at his own link takes no view; someone else's is an ordinary visit (Open takes it)
        let views = |tok: String| async move { load(st, &tok).await.unwrap().unwrap().i64("views") };
        assert!(t.get(&format!("/{of_bob}"), Some(&bob)).await.body.contains("sh-preview"));
        assert_eq!(views(of_bob.clone()).await, Some(0));
        assert_eq!(t.post(&format!("/{of_bob}"), &[], &bob, false).await.status, 303);
        assert_eq!(views(of_bob.clone()).await, Some(0), "nor does his Open");
        assert!(!t.get(&format!("/{of_root}"), Some(&bob)).await.body.contains("sh-preview"));
        assert_eq!(t.post(&format!("/{of_root}"), &[], &bob, false).await.status, 303);
        assert_eq!(views(of_root.clone()).await, Some(1));
        // a dead link is dead for its maker too, and he only clears his own
        sql!("UPDATE item_shares SET views = 1 WHERE token = ", of_bob.clone()).execute(&st.db).await.unwrap();
        assert!(t.get(&format!("/{of_bob}"), Some(&bob)).await.body.contains("This link has expired."));
        assert_eq!(t.post(&format!("{API}/prune"), &[("csrf_token", "testcsrf")], &bob, true).await.status, 200);
        assert!(load(st, &of_bob).await.unwrap().is_none() && load(st, &of_root).await.unwrap().is_some());
        t.finish().await;

        // not a private society: no section, page or links, for admins neither
        let Some(t) = crate::testdb::open(|c| c["websrv"]["private_society"] = json!(false)).await else { return };
        let root = cookie(t.login(12).await);
        let p = t.get("/2", Some(&root)).await;
        assert!(p.body.contains("id=\"share-modal\"") && !p.body.contains(section));
        assert_eq!(t.get("/admin/shares", Some(&root)).await.status, 404);
        assert_eq!(t.post(API, &[("csrf_token", "testcsrf"), ("item_id", "2")], &root, true).await.status, 403);
        let tok = new_token();
        sql!("INSERT INTO item_shares (token, item_id, created_at) VALUES (", tok.clone(), ", 2, ", crate::util::now_secs(), ")")
            .execute(&t.st.db)
            .await
            .unwrap();
        assert_eq!(t.get(&format!("/{tok}"), None).await.status, 404);
        t.finish().await;
    }

    #[test]
    fn media_urls_through_the_link() {
        let cfg = crate::config::Config { raw: json!({}), paths: crate::config::resolve_paths(std::path::Path::new("/tmp")), base: "/tmp".into() };
        let t = "AbCdEfGh12345678";
        assert_eq!(link_media_url(&cfg, t, "/b/x.mp4"), format!("/{t}/f/x.mp4"));
        assert_eq!(link_media_url(&cfg, t, "/t/101.webp"), format!("/{t}/t/{}.webp", alias(t, "t", "101")));
        assert_eq!(link_media_url(&cfg, t, "/ca/101.webp"), format!("/{t}/c/{}.webp", alias(t, "c", "101")));
        assert_eq!(link_media_url(&cfg, t, "yt:abc"), "yt:abc");
        assert!(!link_media_url(&cfg, t, "/t/101.webp").contains("101"));
        assert_ne!(alias(t, "t", "101"), alias("ZyXwVuTs98765432", "t", "101"), "per link");
        assert!(is_share_path(&format!("/{t}/t/{}.webp", alias(t, "t", "1"))));
        assert!(is_share_path(&format!("/{t}/c/x.webp")));
    }

    /// A link's page keeps its own data and the look; the site's switches, texts and lists go.
    #[test]
    fn bare_context_empties_the_site() {
        let mut ctx = json!({ "item": { "id": "x" }, "motd": "hello", "halls": [1], "enable_comments": true, "upload_limit": 5,
            "koepfe_json": "[\"/s/a.png\"]", "anon_permissions_json": "{\"a\":1}", "domain": "example.com", "themes": ["a"], "share_view": true });
        let m = ctx.as_object_mut().unwrap();
        let page = ["item".to_string(), "share_view".to_string()].into_iter().collect();
        bare_context(m, &page);
        assert_eq!(m["item"], json!({ "id": "x" }));
        assert_eq!((&m["motd"], &m["halls"], &m["enable_comments"], &m["upload_limit"]), (&json!(""), &json!([]), &json!(false), &json!(0)));
        assert_eq!((&m["koepfe_json"], &m["anon_permissions_json"]), (&json!("[]"), &json!("{}")));
        assert_eq!((&m["domain"], &m["themes"]), (&json!("example.com"), &json!(["a"])));
    }

    /// A one-view link is burn after read: loading its page takes no view (a link preview with a
    /// browser's User-Agent, like the test client's), clicking Open does; then its page shows once,
    /// its file only until it went out completely once (in two ranges here, as a video player
    /// asks), then it's refused.
    #[tokio::test]
    async fn one_view_burns() {
        let Some(t) = crate::testdb::open(|c| c["websrv"]["private_society"] = json!(true)).await else { return };
        let st = &t.st;
        let now = crate::util::now_secs();
        let tok = new_token();
        sql!("INSERT INTO item_shares (token, item_id, created_at, max_views) VALUES (", tok.clone(), ", 2, ", now, ", 1)").execute(&st.db).await.unwrap();
        let me = "ef".repeat(24);
        let cookie = format!("{COOKIE}={me}");
        let page = format!("/{tok}");
        let views = |tok: String| async move { load(st, &tok).await.unwrap().unwrap().i64("views") };
        // a link preview (or the visitor before clicking): the Open button, no file, no view
        for cookie in [None, Some("f0ck_share=".to_string() + &"12".repeat(24)), Some(cookie.clone())] {
            let p = t.get(&page, cookie.as_deref()).await;
            assert!(p.body.contains("sh-open") && !p.body.contains(&format!("/{tok}/f/")), "the Open button: {}", p.body);
        }
        assert_eq!(views(tok.clone()).await, Some(0), "loading the page takes no view");
        let open = t.post(&page, &[], &cookie, false).await;
        assert_eq!((open.status, open.location.as_deref()), (303, Some(page.as_str())));
        assert_eq!(views(tok.clone()).await, Some(1), "Open takes it");
        let first = t.get(&page, Some(&cookie)).await;
        assert!(first.body.contains(&format!("/{tok}/f/")), "the visit after Open shows it: {}", first.body);
        let again = t.get(&page, Some(&cookie)).await;
        assert!(again.body.contains("This link has expired."), "a reload doesn't: {}", again.body);
        // someone else's Open gets them the expired page
        let late = format!("{COOKIE}={}", "34".repeat(24));
        assert_eq!(t.post(&page, &[], &late, false).await.status, 303);
        assert!(t.get(&page, Some(&late)).await.body.contains("This link has expired."));
        assert_eq!(views(tok.clone()).await, Some(1));

        let hash = crate::util::sha256(&me);
        let dest = load(st, &tok).await.unwrap().unwrap().string("dest");
        assert!(!already_sent(st, &tok, &hash, &dest).await, "the file loads for the page");
        assert!(!record_sent(st, &tok, &hash, &dest, 1000, 0, 600).await.unwrap());
        assert!(!already_sent(st, &tok, &hash, &dest).await, "part of it is out");
        assert!(record_sent(st, &tok, &hash, &dest, 1000, 600, 1000).await.unwrap());
        assert!(already_sent(st, &tok, &hash, &dest).await, "all of it is out: burned");
        assert!(!already_sent(st, &tok, &crate::util::sha256("someone else"), &dest).await);

        // with a password: the visit after it shows the page, the next one doesn't
        let hashed = crate::util::hash_password("pw".into()).await;
        let tok2 = new_token();
        sql!("INSERT INTO item_shares (token, item_id, created_at, max_views, password_hash) VALUES (", tok2.clone(), ", 2, ", now, ", 1, ", hashed, ")")
            .execute(&st.db)
            .await
            .unwrap();
        let page2 = format!("/{tok2}");
        assert_eq!(t.post(&page2, &[("password", "pw")], &cookie, false).await.status, 303);
        assert!(t.get(&page2, Some(&cookie)).await.body.contains(&format!("/{tok2}/f/")));
        assert!(t.get(&page2, Some(&cookie)).await.body.contains("This link has expired."));
        t.finish().await;
    }

    #[test]
    fn facts_of_a_file() {
        let now = crate::util::now_secs();
        let mut r = Row::new();
        for (k, v) in [("mime", json!("video/mp4")), ("dest", json!("abc.mp4")), ("size", json!(2048)), ("width", json!(640)), ("height", json!(360))] {
            r.insert(k.into(), v);
        }
        r.insert("max_views".into(), json!(3));
        r.insert("views".into(), json!(1));
        let f = file_facts(&r, 1);
        assert_eq!((f["type"].as_str(), f["mime"].as_str(), f["dimensions"].as_str()), (Some("MP4"), Some("video/mp4"), Some("640 × 360")));
        assert_eq!(f["size"], json!("2 kB"));
        assert_eq!((f["visible"].as_str(), f["views"].as_str(), &f["files"]), (Some("Doesn't expire"), Some("2 more views"), &Value::Null));
        // the earlier of the link's and the post's expiry
        r.insert("expires_at".into(), json!(now + 7 * 86400));
        r.insert("item_expires_at".into(), json!(now + 2 * 3600 + 30));
        let f = file_facts(&r, 3);
        assert_eq!(f["expires_at"], json!(now + 2 * 3600 + 30));
        assert!(f["visible"].as_str().unwrap().starts_with("Visible until it expires in 2 hour"), "{}", f["visible"]);
        assert_eq!(f["files"], json!(3));
    }

    #[test]
    fn locked_after_tries() {
        let mut r = Row::new();
        r.insert("pw_fails".into(), json!(PW_TRIES));
        r.insert("pw_fails_at".into(), json!(1000));
        assert_eq!(pw_locked(&r, 1000 + 60), Some(PW_WINDOW_SECS - 60));
        assert_eq!(pw_locked(&r, 1000 + PW_WINDOW_SECS), None, "the window is over");
        r.insert("pw_fails".into(), json!(PW_TRIES - 1));
        assert_eq!(pw_locked(&r, 1000 + 60), None);
    }

    #[test]
    fn claims_close() {
        assert_eq!(open_until(0, 10), 10 + IDLE_SECS);
        assert_eq!(open_until(0, CLAIM_MAX_SECS), CLAIM_MAX_SECS);
    }
}
