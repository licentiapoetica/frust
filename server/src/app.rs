//! Request pipeline: the middleware chain from index.mjs, run in order, then routing.
//!
//! The old server started every middleware at once (flummpress `Promise.all`), so checks that read
//! the session (CSRF, bans) could run before the session was loaded. Here each step runs to
//! completion before the next one starts.

use crate::db::{Row, RowExt};
use crate::http::{CookieExpiry, EXPIRED, Req, Res, check_guard, cookie_options, fail, json_raw, not_found_route, raw, reply};
use crate::session::{SESSION_COLUMNS, Session, USER_COLUMNS};
use crate::settings as s;
use crate::sql;
use crate::state::AppState;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::response::Response;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::Instant;

pub async fn handle(State(st): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let start = Instant::now();
    let (parts, body) = request.into_parts();
    let mut req = Req::new(parts.method, &parts.uri, parts.headers, body, Some(addr));
    req.trust_cdn_headers = st.cfg().truthy("websrv.behind_cloudflare");
    req.tor_circuit = parts.extensions.get::<crate::tor_listener::Circuit>().map(|c| c.0);
    req.version = parts.version;
    req.extensions = parts.extensions;
    let out = req.out.clone();
    let method = req.method.clone();
    let path = req.path.clone();
    let wants_json = req.wants_json();

    // errors logged while handling it name the request and who sent it (errlog.rs)
    let ctx = std::cell::RefCell::new(crate::errlog::RequestCtx::new(method.as_str(), &path));
    let resp = match crate::errlog::REQUEST.scope(ctx, pipeline(&st, req)).await {
        Ok(r) => r,
        Err(e) => e.into_response_for(wants_json),
    };
    let resp = apply_extras(resp, &out.lock());
    let burn = out.lock().burn.take();
    let resp = match burn {
        Some((id, file)) => crate::burn::track(&st, id, file, resp),
        None => resp,
    };
    tracing::info!("{:<15}{:<15}{:<15}{}", format!("{:.2}ms", start.elapsed().as_secs_f64() * 1000.0), method.as_str(), resp.status().as_u16(), path);
    resp
}

/// Headers queued with `set_header` apply unless the response sets its own (like `writeHead`
/// overriding `setHeader`); queued cookies are dropped when the response sets cookies itself.
fn apply_extras(mut resp: Response, out: &crate::http::OutExtras) -> Response {
    let h = resp.headers_mut();
    for (name, value) in &out.headers {
        if !h.contains_key(name) {
            h.insert(name.clone(), value.clone());
        }
    }
    if !h.contains_key(header::SET_COOKIE) {
        for c in &out.cookies {
            if let Ok(v) = HeaderValue::from_str(c) {
                h.append(header::SET_COOKIE, v);
            }
        }
    }
    resp
}

/// `GET /healthz`: `200 ok` while the server answers and the database does within 3 s, else `503`.
/// Only that, for anyone (no session, no details): Docker's healthcheck reads it, and a database
/// outage shows as "unhealthy" without restarting the app (the watchdog only acts on a hang).
async fn healthz(st: &AppState) -> Response {
    let db = tokio::time::timeout(std::time::Duration::from_secs(3), sqlx::query("SELECT 1").execute(&st.db)).await;
    let mut r = match db {
        Ok(Ok(_)) => reply(200, "text/plain; charset=utf-8", "ok"),
        _ => reply(503, "text/plain; charset=utf-8", "database unreachable"),
    };
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn pipeline(st: &AppState, mut req: Req) -> Res {
    // Before sessions, gates and maintenance: Docker's healthcheck and monitors ask without a session
    if req.path == "/healthz" {
        return Ok(healthz(st).await);
    }
    if let Some(r) = security_headers(st, &req) {
        return Ok(r);
    }
    if let Some(r) = comments_disabled(st, &req) {
        return Ok(r);
    }
    if let Some(r) = cors(st, &req) {
        return Ok(r);
    }
    static_cache_headers(st, &req);
    if req.path.ends_with(".map") {
        return Ok(reply(404, "text/plain", "Not Found"));
    }
    if req.path == "/a/default.png" && !st.cfg().paths.a.join("default.png").exists() {
        let mut r = raw(302, "");
        r.headers_mut().insert(header::LOCATION, HeaderValue::from_static("/s/img/404.gif"));
        return Ok(r);
    }
    // Tor visitors, while the admin panel blocks them: before sessions, so nobody signs in either
    if let Some(r) = crate::tor_exits::intercept(st, &req) {
        return Ok(r);
    }
    if let Some(r) = session_middleware(st, &mut req).await? {
        return Ok(r);
    }
    crate::errlog::set_session(req.session.as_ref());
    if let Some(r) = csrf_middleware(st, &mut req).await? {
        return Ok(r);
    }
    if req.method == axum::http::Method::GET {
        crate::tpl::remember_frontend_query(st, &req);
    }
    dispatch(st, req).await
}

pub async fn dispatch(st: &AppState, mut req: Req) -> Res {
    // Board pages first: a board may be called like a folder of files (/a, /c, /s, /t)
    if matches!(req.method, Method::GET | Method::HEAD) {
        if let Some((board, page)) = crate::boards::page_of(st, &req.path) {
            let mut params = std::collections::HashMap::from([("board".to_string(), board.slug.clone())]);
            if let crate::boards::Page::Thread(no) = page {
                params.insert("itemid".into(), format!("post-{no}"));
            }
            if let Some(r) = crate::scraper_guard::check(st, &req, &params).await {
                return Ok(r);
            }
            return crate::routes::boards::pages::page(st.clone(), req, board, page).await;
        }
    }
    let router = st.router.get().expect("router initialised").clone();
    let Some(m) = router.find(&req.path, &req.method) else {
        return Ok(not_found_route(&req.method, &req.path));
    };
    // Clients fetching far more items/files than a person would get a check page that never ends
    if let Some(r) = crate::scraper_guard::check(st, &req, &m.params).await {
        return Ok(r);
    }
    req.params = m.params;
    // A plain form post (no JavaScript) with `back`: answer with a redirect back (crate::nojs)
    let back = crate::nojs::form_back(&mut req).await;
    let resp = async {
        if let Some(r) = crate::tor_exits::refuse_write(st, &req, back.is_some()) {
            return Ok(r);
        }
        if let Some(g) = m.endpoint.guard {
            if let Some(r) = check_guard(st, &mut req, g).await {
                return Ok(r);
            }
        }
        if m.endpoint.dashboard {
            if let Some(r) = crate::admin_confirm::check(st, &mut req).await? {
                return Ok(r);
            }
        }
        (m.endpoint.handler)(st.clone(), req).await
    }
    .await;
    match back {
        Some(back) => {
            let resp = match resp {
                Ok(r) => r,
                Err(e) => e.into_response_for(true),
            };
            Ok(crate::nojs::finish(&crate::nojs::flash_cookie_attrs(&st.cfg()), &back, resp).await)
        }
        None => resp,
    }
}

// ── Middleware steps ────────────────────────────────────────────────────────

fn security_headers(st: &AppState, req: &Req) -> Option<Response> {
    let cfg = st.cfg();
    req.set_header("x-frame-options", "SAMEORIGIN");
    req.set_header("x-content-type-options", "nosniff");
    req.set_header("referrer-policy", "strict-origin-when-cross-origin");
    req.set_header("permissions-policy", "geolocation=(), microphone=(), camera=()");
    crate::csp::apply(&cfg, req);

    if cfg.is_false("websrv.enable_tor_hs") && req.is_onion() {
        return Some(raw(503, ""));
    }
    if cfg.enabled("websrv.enable_tor_hs") && !req.is_onion() {
        if let Some(onion) = cfg.str("main.onion").filter(|o| !o.is_empty()) {
            let search = if req.raw_query.is_empty() { String::new() } else { format!("?{}", req.raw_query) };
            req.set_header("onion-location", &format!("{}{}{}", onion.trim_end_matches('/'), req.path, search));
        }
    }
    if cfg.is_secure() && !req.is_onion() {
        req.set_header("strict-transport-security", "max-age=31536000; includeSubDomains");
    }
    None
}

fn comments_disabled(st: &AppState, req: &Req) -> Option<Response> {
    if st.cfg().enabled("enable_comments") {
        return None;
    }
    static RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(
            r"^(/api/comments|/api/comment/|/api/subscribe/|/api/subscriptions|/subscriptions(/|$)|/ajax/subscriptions(/|$)|/api/polls/|/activity(/|$)|/user/[^/]+/comments|/api/v2/comments|/api/v2/user/subscribe-all-uploads)",
        )
        .unwrap()
    });
    RE.is_match(&req.path).then(|| json_raw(&json!({ "success": false, "message": "Comments are disabled" }), 404))
}

/// Origin (`scheme://host[:port]`) of a configured URL.
fn origin_of(url: &str) -> Option<String> {
    let u = url::Url::parse(url.trim()).ok()?;
    let o = u.origin();
    o.is_tuple().then(|| o.ascii_serialization())
}

/// One of the site's own origins: main.url.full, main.onion or websrv.cors_origins.
fn is_site_origin(st: &AppState, origin: &str) -> bool {
    let cfg = st.cfg();
    let mut list: Vec<String> = [cfg.str("main.url.full"), cfg.str("main.onion")].into_iter().flatten().filter_map(origin_of).collect();
    list.extend(cfg.str_list("websrv.cors_origins").unwrap_or_default().iter().filter_map(|o| origin_of(o)));
    list.iter().any(|o| o.eq_ignore_ascii_case(origin))
}

/// Browser and system of a User-Agent, as far as they stay the same for one browser: no versions,
/// and Android / iOS count as Linux / macOS, which is what their "desktop site" switch says.
fn browser_family(ua: &str) -> Option<(&'static str, &'static str)> {
    // (in this order: Edge and Opera also say Chrome, Chrome also says Safari)
    const BROWSERS: &[(&str, &str)] = &[
        ("Edg", "edge"),
        ("OPR/", "opera"),
        ("OPT/", "opera"),
        ("SamsungBrowser/", "samsung"),
        ("Firefox/", "firefox"),
        ("FxiOS/", "firefox"),
        ("CriOS/", "chrome"),
        ("Chrome/", "chrome"),
        ("Safari/", "safari"),
    ];
    const SYSTEMS: &[(&str, &str)] = &[
        ("Windows", "windows"),
        ("iPhone", "apple"),
        ("iPad", "apple"),
        ("iPod", "apple"),
        ("Macintosh", "apple"),
        ("Android", "linux"),
        ("Linux", "linux"),
        ("CrOS", "linux"),
        ("X11", "linux"),
    ];
    let find = |list: &[(&str, &'static str)]| list.iter().find(|(part, _)| ua.contains(part)).map(|(_, name)| *name);
    Some((find(BROWSERS)?, find(SYSTEMS).unwrap_or("")))
}

/// Whether `ua` is another browser than the one a session belongs to (`stored`, its User-Agent). A
/// session whose own browser isn't known has none to compare with. A thief can copy the User-Agent
/// too: this stops the careless ones.
fn other_browser(stored: &str, ua: &str) -> bool {
    browser_family(stored).is_some_and(|own| browser_family(ua) != Some(own))
}

/// Whether a request may come from a browser page of this site. Browsers send cookies with
/// WebSocket handshakes from any page and apply no CORS to them, so a socket carrying private
/// data must check `Origin` itself. Passes when the Origin host is the requested host or one of
/// the site's origins; requests without `Origin` (non-browser clients) pass too.
pub fn origin_allowed(st: &AppState, req: &Req) -> bool {
    let Some(origin) = req.header("origin") else { return true };
    let host = url::Url::parse(origin).ok().and_then(|u| u.host_str().map(str::to_lowercase));
    host.is_some_and(|h| h == req.host_without_port()) || is_site_origin(st, origin)
}

/// CORS for `/api/`: only the site's own origins (main.url.full, main.onion, websrv.cors_origins)
/// are reflected with credentials. The old code reflected any Origin, letting other sites read
/// authenticated API responses.
fn cors(st: &AppState, req: &Req) -> Option<Response> {
    if !req.path.starts_with("/api/") {
        return None;
    }
    let allowed = req.header("origin").filter(|origin| is_site_origin(st, origin));
    if let Some(origin) = allowed.map(str::to_string) {
        req.set_header("access-control-allow-origin", &origin);
        req.set_header("access-control-allow-credentials", "true");
        req.set_header("access-control-allow-methods", "GET, POST, PUT, DELETE, OPTIONS");
        req.set_header("access-control-allow-headers", "Content-Type, X-Requested-With, X-CSRF-Token, Authorization, X-API-Key, X-Upload-Expiry");
        req.set_header("vary", "Origin");
    }
    (req.method == Method::OPTIONS).then(|| raw(204, ""))
}

/// Thumbnails and cover art: fresh for an hour, then shown from the cache at once while the browser
/// revalidates in the background. Never `no-cache`: that costs a round trip per thumbnail on every
/// page view, which makes a grid crawl. They keep their URL when regenerated (rethumb, Flash
/// capture); the `rethumb` live event makes open tabs refetch them (f0ck-core.js), and the next
/// background revalidation catches `f0ckm regen`.
const THUMB_CACHE: &str = "public, max-age=3600, stale-while-revalidate=604800";

fn is_thumb_path(p: &str) -> bool {
    p.starts_with("/t/") || p.starts_with("/ca/")
}

/// `private` variant for gated media (never in a shared cache), same lifetimes as the public one.
fn private_cache(p: &str) -> &'static str {
    if is_thumb_path(p) { "private, max-age=3600, stale-while-revalidate=604800" } else { "private, max-age=3600" }
}

/// Site assets (`/s/`) are cached for a day. Stylesheets and scripts asked for without a version
/// (`?v=<mtime>`) are checked again every time instead (an answer of 304 while unchanged): the
/// `@import`s in f0ck-shell.css and other references the templates can't version would otherwise
/// keep an old f0ckm.css for a day after an update.
fn asset_cache(path: &str, query: &str) -> &'static str {
    let versioned = query.split('&').any(|kv| kv.starts_with("v="));
    if !versioned && (path.ends_with(".css") || path.ends_with(".js")) { "no-cache" } else { "public, max-age=86400" }
}

fn static_cache_headers(st: &AppState, req: &Req) {
    let p = req.path.as_str();
    // a board called like a folder of files (/a/2, /c/catalog) is a page
    if crate::boards::is_page_path(st, p) {
        return;
    }
    let starts = |prefixes: &[&str]| prefixes.iter().any(|x| p.starts_with(x));
    if starts(&["/t/", "/ca/", "/media/", "/s/", "/a/"]) {
        req.set_header("access-control-allow-origin", "*");
    }
    if st.settings.protect_files() || crate::private_items::is_private_path(st, p) {
        return;
    }
    if p.starts_with("/media/") {
        req.set_header("cache-control", "public, max-age=31536000, immutable");
    } else if is_thumb_path(p) {
        req.set_header("cache-control", THUMB_CACHE);
    } else if p.starts_with("/s/") && !starts(&["/s/emojis/", "/s/koepfe/", "/s/files/"]) {
        req.set_header("cache-control", asset_cache(p, &req.raw_query));
    } else if p.starts_with("/a/") {
        req.set_header("cache-control", "public, max-age=3600, stale-while-revalidate=86400");
    } else if starts(&["/memes/", "/s/emojis/", "/s/koepfe/", "/s/files/"]) {
        req.set_header("cache-control", "public, max-age=3600");
    }
}

/// Where a media address from before `/b/` (uploads) and `/c/` (files in comments) became `/media/`
/// is now: posts, embeds and mirrors (remote.rs) still link to the old ones. Only real file names
/// (with an extension).
fn old_media_url(req: &Req) -> Option<String> {
    let name = req.path.strip_prefix("/b/").or_else(|| req.path.strip_prefix("/c/"))?;
    if name.contains('/') || !name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty()) {
        return None;
    }
    Some(if req.raw_query.is_empty() { format!("/media/{name}") } else { format!("/media/{name}?{}", req.raw_query) })
}

/// Minimal session row for media gating (id, user, admin, mod, banned, anon fingerprint).
pub(crate) async fn media_user(st: &AppState, session_cookie: &str) -> Option<Row> {
    let hash = crate::util::sha256(session_cookie);
    if let Some(r) = st.caches.session.get(&hash) {
        return Some(r);
    }
    let row = sql!(
        r#"select "user".id, "user".user, "user".admin, "user".is_moderator, "user".banned, "user".ban_expires,
        "anon_identities".fingerprint as anon_fingerprint
        from "user_sessions" left join "user" on "user".id = "user_sessions".user_id
        left join "anon_identities" on "anon_identities".user_id = "user_sessions".user_id
        where "user_sessions".session = "#,
        hash.clone(),
        " limit 1"
    )
    .fetch_optional(&st.db)
    .await
    .ok()
    .flatten()?;
    st.caches.session.set(&hash, row.clone());
    Some(row)
}

/// Who is asking for a media file: a session that doesn't resolve to a user, or a banned user,
/// counts as a guest; anonymous-access sessions only while anonymous access is enabled.
async fn media_viewer(st: &AppState, req: &Req) -> crate::media_gate::Viewer {
    use crate::media_gate::Viewer;
    let Some(cookie) = req.cookie("session") else { return Viewer::Guest };
    let Some(u) = media_user(st, cookie).await else { return Viewer::Guest };
    let name = u.string("user");
    if u.i64("id").is_none() || name.is_empty() || u.bool("banned") {
        return Viewer::Guest;
    }
    if u.str("anon_fingerprint").is_some() {
        return if s::enable_anonymous_access(&st.cfg()) { Viewer::Anon } else { Viewer::Guest };
    }
    if name == "anonymous" || name.starts_with("anon_") {
        return Viewer::Anon;
    }
    Viewer::Member
}

fn no_store(r: &Req) {
    r.set_header("cache-control", "private, no-cache, no-store, must-revalidate");
}

fn html_200(body: String) -> Response {
    let mut r = raw(200, body);
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    r
}

/// Session loading, bans, impersonation, per-request counters and filter cookies.
async fn session_middleware(st: &AppState, req: &mut Req) -> Result<Option<Response>, crate::http::AppError> {
    let cfg = st.cfg();
    req.session = None;
    let path = req.path.clone();

    let board_page = crate::boards::is_page_path(st, &path);
    if path.starts_with("/s/") && !path.starts_with("/s/emojis/") && !board_page {
        return Ok(None);
    }
    if path == "/manifest.json" || path == "/sw.js" {
        return Ok(None);
    }
    if let Some(url) = old_media_url(req) {
        let r = crate::http::redirect_code(&url, 301);
        return Ok(Some(crate::http::with_header(r, "cache-control", "public, max-age=86400")));
    }

    // Media URLs: private/unavailable items and protect_files
    static MEDIA: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/(media|c|t|ca|a|memes)/").unwrap());
    if !board_page && (MEDIA.is_match(&path) || path.starts_with("/s/emojis/")) {
        // Maintenance mode: item media only for admins (emojis stay, the login page uses them)
        if MEDIA.is_match(&path) && st.settings.maintenance_on() && !cfg.truthy("websrv.private_society") {
            let admin = match req.cookie("session") {
                Some(c) => media_user(st, c).await.is_some_and(|u| u.bool("admin") && !u.bool("banned")),
                None => false,
            };
            if !admin {
                return Ok(Some(crate::maintenance::media_unavailable()));
            }
        }
        if let Some(hit) = crate::private_items::from_path(st, &path) {
            let user = match req.cookie("session") {
                Some(c) => media_user(st, c).await,
                None => None,
            };
            let banned = user.as_ref().map(|u| u.bool("banned")).unwrap_or(true);
            if hit.is_unavailable {
                let is_admin = !banned && user.as_ref().map(|u| u.bool("admin")).unwrap_or(false);
                if !is_admin {
                    return Ok(Some(crate::private_items::render_451(req)));
                }
                no_store(req);
                return Ok(None);
            }
            let authorized = !banned
                && user
                    .as_ref()
                    .map(|u| {
                        let name = u.string("user").to_lowercase();
                        (!name.is_empty() && name == hit.owner.to_lowercase()) || u.bool("admin") || u.bool("is_moderator")
                    })
                    .unwrap_or(false);
            if !authorized {
                return Ok(Some(crate::private_items::render_502(st, req)));
            }
            no_store(req);
            return Ok(None);
        }
        // nsfw/nsfl/untagged item media: 401 for guests (403 for anon users) who may not see that rating;
        // NSFP-tagged item media: 403 for everyone not signed in
        let mut viewer = None;
        match crate::media_gate::check(st, &path, || async {
            let v = media_viewer(st, req).await;
            viewer = Some(v);
            v
        })
        .await
        {
            crate::media_gate::Decision::Deny { nsfp } => {
                let guest = viewer == Some(crate::media_gate::Viewer::Guest);
                // Private society: guests keep getting the gate's 502, which hides that the site exists
                if guest && cfg.truthy("websrv.private_society") {
                    return Ok(Some(crate::private_items::render_502(st, req)));
                }
                let status = if guest && !nsfp { 401 } else { 403 };
                return Ok(Some(crate::private_items::render_denied(st, req, status)));
            }
            // Never in a shared (CDN) cache, or guests would get it from there
            crate::media_gate::Decision::Restricted => req.set_header("cache-control", private_cache(&path)),
            crate::media_gate::Decision::Public => {}
        }
        if st.settings.protect_files() {
            let v = match viewer {
                Some(v) => v,
                None => media_viewer(st, req).await,
            };
            if v == crate::media_gate::Viewer::Guest {
                if cfg.truthy("websrv.private_society") {
                    return Ok(Some(html_200(crate::gate::gate_or_nginx(st, req))));
                }
                return Ok(Some(raw(401, "Unauthorized")));
            }
            req.set_header("cache-control", private_cache(&path));
        }
        // Burn after read: the file only for the item's first viewer (who may claim it right here
        // by opening the direct URL), its uploader and staff. Last, so a visitor refused anyway
        // never burns it.
        if let Some(id) = crate::burn::item_for_path(&path) {
            let user = match req.cookie("session") {
                Some(c) => media_user(st, c).await,
                None => None,
            };
            let privileged = user
                .as_ref()
                .filter(|u| !u.bool("banned"))
                .is_some_and(|u| u.bool("admin") || u.bool("is_moderator") || crate::burn::is_owner(id, &u.string("user")));
            if !crate::burn::may_view(st, req, id, privileged, path.starts_with("/media/"), true).await {
                return Ok(Some(crate::burn::gone()));
            }
            // The first viewer's copy of the file: count what goes out (handle → burn::track); their
            // browser may keep it to loop or replay it, the item is gone once it's all out
            if !privileged {
                if let Some(file) = path.strip_prefix("/media/").and_then(crate::http::files::plain_name) {
                    req.set_header("cache-control", "private, max-age=86400");
                    req.out.lock().burn = Some((id, file));
                }
            }
        }
        return Ok(None);
    }

    let themes = s::site_themes(&cfg);
    let default_theme = cfg.str_or("websrv.theme", "amoled").to_string();
    req.theme = match req.cookie("theme") {
        Some(t) if themes.iter().any(|x| x == t) => t.to_string(),
        _ => default_theme,
    };
    req.fullscreen = req.cookie("fullscreen").map(str::to_string);

    if let Some(cookie) = req.cookie("session").map(str::to_string) {
        let hash = crate::util::sha256(&cookie);
        let row = match st.caches.session.get(&hash).filter(|r| r.contains_key("sess_id")) {
            Some(r) => Some(r),
            None => {
                let mut q = sql!("select ");
                q.push(SESSION_COLUMNS).push(
                    r#" from "user_sessions"
                    left join "user" on "user".id = "user_sessions".user_id
                    left join "user_options" on "user_options".user_id = "user_sessions".user_id
                    left join "anon_identities" on "anon_identities".user_id = "user_sessions".user_id
                    where "user_sessions".session = "#,
                );
                q.bind(hash.clone()).push(" limit 1");
                let r = q.fetch_optional(&st.db).await?;
                if let Some(r) = &r {
                    st.caches.session.set(&hash, r.clone());
                }
                r
            }
        };
        // In another browser than its own: a copied cookie. The session is over, for both.
        let row = match row {
            Some(r) if cfg.enabled("websrv.session_browser_check") && other_browser(r.str("sess_browser").unwrap_or(""), req.user_agent()) => {
                tracing::warn!("[SECURITY] Ended session {} of user {}: used in another browser", r.i64("sess_id").unwrap_or(0), r.i64("id").unwrap_or(0));
                sql!("delete from user_sessions where id = ", r.i64("sess_id").unwrap_or(0) as i32).execute(&st.db).await?;
                st.invalidate_session_cache(&hash);
                None
            }
            // Older than a login may get: sign in again
            Some(r) if crate::devices::expired(&cfg, &r) => {
                sql!("delete from user_sessions where id = ", r.i64("sess_id").unwrap_or(0) as i32).execute(&st.db).await?;
                st.invalidate_session_cache(&hash);
                None
            }
            r => r,
        };

        let Some(row) = row else {
            // Unknown session: delete the cookie and reload
            let mut r = raw(307, "");
            let h = r.headers_mut();
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, public"));
            if let Ok(v) = HeaderValue::from_str(&format!("session=; {}", cookie_options(&cfg, CookieExpiry::Expires(EXPIRED), true))) {
                h.insert(header::SET_COOKIE, v);
            }
            // Same URL again, but never `//host` or `/\host`: browsers read those as another site
            let same_page = format!("/{}", req.original_url.trim_start_matches(['/', '\\']));
            let loc = HeaderValue::from_str(&same_page).unwrap_or(HeaderValue::from_static("/"));
            h.insert(header::LOCATION, loc);
            return Ok(Some(r));
        };

        let real_row = row.clone();
        let mut session = Session::from_row(row)?;
        let mut has_session = true;
        if let Some(fp) = session.anon_fingerprint.clone() {
            if !s::enable_anonymous_access(&cfg) {
                has_session = false;
                req.set_cookie(format!("session=; {}", cookie_options(&cfg, CookieExpiry::Expires(EXPIRED), true)));
            } else {
                session.is_anon = true;
                session.fingerprint = Some(fp);
                session.anon_login = Some(session.login.clone());
                session.user = "anonymous".into();
                session.display_name = Some("Anonymous".into());
            }
        }

        if has_session {
            // Ban check (account)
            static BAN_EXEMPT: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/(banned|logout)(/)?$").unwrap());
            if session.banned && !BAN_EXEMPT.is_match(&path) {
                let expired =
                    session.ban_expires.as_deref().and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok()).map(|e| e < chrono::Utc::now()).unwrap_or(false);
                if expired {
                    sql!(r#"update "user" set banned = false, ban_reason = null, ban_expires = null where id = "#, session.id as i32).execute(&st.db).await?;
                    session.banned = false;
                } else {
                    return Ok(Some(crate::security::ban_response(req, session.ban_reason.as_deref(), session.ban_expires.as_deref())));
                }
            }

            // Ban check (IP and fingerprint)
            static IPBAN_EXEMPT: once_cell::sync::Lazy<regex::Regex> =
                once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/(banned|logout|s/|a/|t/|media/|c/|favicon\.ico)(/)?$").unwrap());
            // Not for admins: a moderator's ban of an address (or a range) must not lock them out
            if !session.admin && !IPBAN_EXEMPT.is_match(&path) {
                let ip = req.real_ip();
                let mut ban = crate::security::is_ip_banned(st, &ip).await;
                if ban.is_none() {
                    if let Some(fp) = session.fingerprint.clone().or_else(|| session.anon_fingerprint.clone()) {
                        ban = crate::security::is_fingerprint_banned(st, &fp).await;
                    }
                }
                if let Some(b) = ban {
                    return Ok(Some(crate::security::ban_response(req, b.str("reason"), b.str("expires"))));
                }
            }

            // Forced password change (an admin set the password): API/XHR calls are refused, every
            // page goes to the change form (routes/password_change.rs), in every frontend
            static PW_EXEMPT: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
                regex::Regex::new(r"^/(api/v2/settings/password|password-change|logout|banned|favicon\.ico|robots\.txt)(/)?$").unwrap()
            });
            if session.force_password_change && !session.is_anon && !PW_EXEMPT.is_match(&path) {
                if req.is_xhr() || req.accepts_json() || path.starts_with("/api/") {
                    return Ok(Some(json_raw(
                        &json!({ "success": false, "msg": "Password change required", "force_password_change": true, "redirect": crate::routes::password_change::PATH }),
                        403,
                    )));
                }
                let mut r = crate::http::redirect_code(crate::routes::password_change::PATH, 303);
                r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
                return Ok(Some(r));
            }

            // Admin impersonation overlay
            if session.admin && !path.starts_with("/api/v2/admin/stop-impersonate") && !path.starts_with("/api/v2/admin/impersonate") {
                if let Some(imp) = req.cookie("impersonate").map(str::to_string) {
                    let mut target = impersonation_target(st, &imp, &cookie).await;
                    // With the dashboard's extra lock it lasts as long as the admin's confirmation
                    let level = crate::admin_confirm::level(&cfg);
                    if target.is_some()
                        && level != crate::admin_confirm::Level::Off
                        && !crate::admin_confirm::opens(st, req, level, session.id, session.sess_id).await?
                    {
                        target = None;
                        // A page that still shows the other account must not act as the admin: only
                        // opening a page anew drops the cookie
                        if !matches!(req.method, Method::GET | Method::HEAD) && path != "/logout" {
                            return Ok(Some(fail(403, "Viewing the site as another user has ended. Reload the page.")));
                        }
                        let opened = req.header("sec-fetch-mode").map(|m| m == "navigate").unwrap_or(!req.wants_json());
                        if opened {
                            req.set_cookie(format!("impersonate=; {}", cookie_options(&cfg, CookieExpiry::Expires(EXPIRED), true)));
                        }
                    }
                    if let Some(target) = target {
                        let admin_user = session.user.clone();
                        let admin_display = session.display_name.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| session.user.clone());
                        let mut t = target;
                        t.csrf_token = session.csrf_token.clone();
                        t.sess_id = session.sess_id;
                        t.is_impersonating = true;
                        t.impersonated_by = Some(admin_user);
                        t.impersonated_by_display = Some(admin_display);
                        t.admin = false;
                        t.is_moderator = false;
                        session = t;
                    }
                }
            }

            // Admin role preview
            if let Some(role) = req.cookie("preview_role").map(str::to_string) {
                if (role == "mod" || role == "user") && session.admin && !session.is_impersonating {
                    session.admin = false;
                    session.is_moderator = role == "mod";
                    session.preview_role = Some(role);
                }
            }

            // Permissions of the (impersonated / previewed) session, for the templates and scripts
            session.can = crate::perms::all(&cfg, &st.settings.permissions(), &session);
            session.can_chan = session.can.get("chan").copied().unwrap_or(false);

            // Last action (fire and forget)
            if !path.starts_with("/api/notifications") {
                let st2 = st.clone();
                let ip = req.real_ip();
                let ua = req.user_agent().chars().take(255).collect::<String>();
                let last_action = path.chars().take(255).collect::<String>();
                let sess_id = real_row.i64("sess_id").unwrap_or(0) as i32;
                let user_id = real_row.i64("id").unwrap_or(0);
                tokio::spawn(async move {
                    let cfg = st2.cfg();
                    let mut q =
                        sql!("update \"user_sessions\" set last_used = ", crate::util::now_secs() as i32, ", last_action = ", last_action, ", browser = ", ua);
                    if s::log_user_ips(&cfg) {
                        let ip_val = if s::hash_user_ips(&cfg) { crate::security::hash_ip(&cfg, &ip) } else { ip.clone() };
                        q.push(", ip = ").bind(ip_val);
                    }
                    q.push(" where id = ").bind(sess_id);
                    if let Err(e) = q.execute(&st2.db).await {
                        tracing::error!("[MIDDLEWARE] Session update failed: {e}");
                    }
                    if let Err(e) =
                        sql!(r#"update "user" set last_seen = "#, crate::util::now_secs() as i32, " where id = ", user_id as i32).execute(&st2.db).await
                    {
                        tracing::error!("[MIDDLEWARE] last_seen update failed: {e}");
                    }
                    crate::security::log_user_ip(&st2, user_id, &ip).await;
                });
            }

            if session.admin {
                let c = sql!(r#"select count(*) as c from "items" where active = false and is_deleted = false"#).fetch_scalar::<i64, _>(&st.db).await?;
                session.pending_count = Some(c.unwrap_or(0));
            }

            if let Some(owner) = s::session_owner_name(Some(&session)) {
                let key = owner.to_lowercase();
                session.own_pending_count = Some(match st.caches.pending_count.get(&key) {
                    Some(c) => c,
                    None => {
                        let c = sql!(
                            "select count(*)::int as c from items where lower(username) = ",
                            key.clone(),
                            " and active = false and is_deleted = false and is_purged = false"
                        )
                        .fetch_scalar::<i32, _>(&st.db)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or(0) as i64;
                        st.caches.pending_count.set(&key, c);
                        c
                    }
                });
            }

            if !session.can.get("upload_unlimited").copied().unwrap_or(false) {
                let count = match st.caches.upload_count.get(&session.user) {
                    Some(c) => c,
                    None => {
                        let since = crate::util::now_secs() - 12 * 3600;
                        let c = sql!(
                            "SELECT count(*) as count FROM items WHERE username = ",
                            session.user.clone(),
                            " AND stamp > ",
                            since,
                            " AND is_deleted = false"
                        )
                        .fetch_scalar::<i64, _>(&st.db)
                        .await?
                        .unwrap_or(0);
                        st.caches.upload_count.set(&session.user, c);
                        c
                    }
                };
                session.uploads_remaining = Some((cfg.int_or("main.upload_limit", 0) - count).max(0));
            }

            session.theme = Some(req.theme.clone());
            session.fullscreen = req.fullscreen.clone().map(Value::String).unwrap_or(Value::Null);
            session.min_tags = st.settings.min_tags();
            session.mimes_json = crate::util::json_string(&Value::Object(cfg.mimes()));
            session.allowed_mimes = cfg.mimes().keys().cloned().collect::<Vec<_>>().join(",");
            let max = st.settings.upload_limit(&cfg, session.can.get("upload_large").copied().unwrap_or(false));
            session.max_file_size = crate::util::format_size_f(max);
            session.max_file_size_bytes = max.floor() as i64;

            sync_user_options(st, &real_row, &session, &req.theme);
            req.session = Some(session);
        }
    }

    // A banned address can't try passwords or make accounts either (with a session it is refused
    // above). Passkeys stay: they can't be guessed, and get an admin in from a banned range.
    static AUTH_FORMS: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/(login|register|register/passkey|forgot-password|reset-password)/?$").unwrap());
    if req.session.is_none()
        && req.method == Method::POST
        && AUTH_FORMS.is_match(&path)
        && let Some(b) = crate::security::is_ip_banned(st, &req.real_ip()).await
    {
        if !crate::auth::is_ajax(req) {
            return Ok(Some(crate::security::ban_response(req, b.str("reason"), b.str("expires"))));
        }
        let reason = b.str("reason").filter(|r| !r.is_empty()).unwrap_or("none");
        return Ok(Some(json_raw(
            &json!({ "success": false, "banned": true, "msg": format!("You are banned! Reason: {reason}"), "redirect": "/banned" }),
            200,
        )));
    }

    // Feed mode
    let query_mode = req.query("mode").map(|m| m.trim().parse::<i64>().unwrap_or(0));
    req.mode = match (query_mode, &req.session) {
        (Some(m), _) => m,
        (None, Some(sess)) => sess.mode.unwrap_or(0),
        (None, None) => req.cookie("mode").and_then(|m| m.trim().parse::<i64>().ok()).unwrap_or(0),
    };

    let is_guest = req.session.as_ref().map(|s| s.user.is_empty()).unwrap_or(true);
    let long = |c: &Req, name: &str, val: &str| c.set_cookie(format!("{name}={val}; {}", cookie_options(&cfg, CookieExpiry::MaxAge(31536000), false)));
    let clear = |c: &Req, name: &str| c.set_cookie(format!("{name}=; {}", cookie_options(&cfg, CookieExpiry::MaxAge(0), false)));
    const ALL_MIMES: [&str; 5] = ["video", "audio", "image", "flash", "pdf"];

    if is_guest {
        req.mode = 0;
        if req.cookie("mode") != Some("0") {
            req.cookies.insert("mode".into(), "0".into());
            long(req, "mode", "0");
        }
        if req.cookie("ratings") != Some("sfw") {
            req.cookies.insert("ratings".into(), "sfw".into());
            long(req, "ratings", "sfw");
        }
        // the types guests may filter by, as the feed reads them (f0cklib::resolve_mime_sql)
        let allowed = s::filter_mimes(&cfg, None);
        if let Some(m) = req.cookie("mime").map(str::to_string) {
            let raw_m: Vec<String> = crate::util::decode_lossy(&m).split(',').filter(|x| ALL_MIMES.contains(x)).map(str::to_string).collect();
            let valid: Vec<String> = raw_m.iter().filter(|x| allowed.contains(x)).cloned().collect();
            if valid.len() != raw_m.len() {
                if !valid.is_empty() {
                    let v = valid.join(",");
                    req.cookies.insert("mime".into(), v.clone());
                    long(req, "mime", &v);
                } else {
                    req.cookies.remove("mime");
                    clear(req, "mime");
                }
            }
        }
    } else if s::is_anon_session(req.session.as_ref()) {
        let can_filter = s::can_anon_do(&cfg, "filter");
        let modes = s::anon_allowed_modes(&cfg);
        let mimes = s::anon_allowed_mimes(&cfg);
        let cur = s::MODE_NAMES.get(req.mode as usize).copied().unwrap_or("sfw");
        if !can_filter || !modes.iter().any(|m| m == cur) {
            let fallback = modes.iter().find(|m| s::MODE_NAMES.contains(&m.as_str())).map(String::as_str).unwrap_or("sfw");
            req.mode = s::MODE_NAMES.iter().position(|m| *m == fallback).unwrap_or(0) as i64;
        }
        if let Some(cm) = req.cookie("mode").map(str::to_string) {
            if cm.trim().parse::<i64>().ok() != Some(req.mode) {
                let m = req.mode.to_string();
                req.cookies.insert("mode".into(), m.clone());
                long(req, "mode", &m);
            }
        }
        if let Some(r) = req.cookie("ratings").map(str::to_string) {
            let raw_r: Vec<String> =
                crate::util::decode_lossy(&r).split(['|', ',']).filter(|x| ["sfw", "nsfw", "nsfl", "untagged"].contains(x)).map(str::to_string).collect();
            let mut valid: Vec<String> = if can_filter { raw_r.iter().filter(|x| modes.contains(x)).cloned().collect() } else { vec![] };
            if valid.len() != raw_r.len() {
                if valid.is_empty() && modes.len() == 1 && !modes.iter().any(|m| m == "all") {
                    valid = vec![modes[0].clone()];
                }
                if !valid.is_empty() {
                    let v = valid.join("|");
                    req.cookies.insert("ratings".into(), v.clone());
                    long(req, "ratings", &v);
                } else {
                    req.cookies.remove("ratings");
                    clear(req, "ratings");
                }
            }
        }
        if let Some(m) = req.cookie("mime").map(str::to_string) {
            let raw_m: Vec<String> = crate::util::decode_lossy(&m).split(',').filter(|x| ALL_MIMES.contains(x)).map(str::to_string).collect();
            if mimes.len() == 1 {
                if m != mimes[0] {
                    let v = mimes[0].clone();
                    req.cookies.insert("mime".into(), v.clone());
                    long(req, "mime", &v);
                }
            } else if !can_filter {
                req.cookies.remove("mime");
                clear(req, "mime");
            } else {
                let valid: Vec<String> = raw_m.iter().filter(|x| mimes.contains(x)).cloned().collect();
                if valid.len() != raw_m.len() {
                    if !valid.is_empty() {
                        let v = valid.join(",");
                        req.cookies.insert("mime".into(), v.clone());
                        long(req, "mime", &v);
                    } else {
                        req.cookies.remove("mime");
                        clear(req, "mime");
                    }
                }
            }
        }
    }

    // Maintenance mode: everyone but admins gets the maintenance page
    if let Some(resp) = crate::maintenance::intercept(st, req) {
        return Ok(Some(resp));
    }

    // Private society: login required for everything else
    // (share links, crate::share: public by design, answered like any unknown page when unknown)
    if cfg.truthy("websrv.private_society") && req.session.is_none() && !crate::share::is_share_path(&path) && !crate::share::is_look_switch_from_link(req) {
        // api/v2/settings/passkeys/login: the gate's "Sign in with Passkey" (login_begin/login_finish)
        static PUBLIC: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
            // Pages without anything below them only as themselves: what is below isn't part of them
            regex::Regex::new(r"^/((login|logout|register|register/passkey|forgot-password|reset-password|banned|manifest\.json|sw\.js|robots\.txt|favicon\.(ico|png|gif))/?|(s|api/cap|api/csp-report|flash-frame|activate|api/v2/auth|api/v2/upload|api/v2/settings/passkeys/login)(/.*)?)$").unwrap()
        });
        // `/` in nginx mode: the index page shows the login itself
        if !PUBLIC.is_match(&path) && (path != "/" || req.is_xhr() || crate::gate::custom_template(st).is_some() || crate::gate::is_cloudflare_mode(st)) {
            return Ok(Some(crate::gate::response(st, req)));
        }
    }
    Ok(None)
}

/// Validate the signed `impersonate` cookie and load the target user.
async fn impersonation_target(st: &AppState, cookie: &str, session_cookie: &str) -> Option<Session> {
    let (payload, sig) = cookie.split_once('.')?;
    let expected = crate::util::hmac_sha256_hex(st.impersonation_secret().as_bytes(), payload.as_bytes());
    if !crate::util::ct_eq(sig, &expected) {
        return None;
    }
    use base64::Engine;
    let data: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?).ok()?;
    if data["orig"].as_str()? != crate::util::sha256(session_cookie) {
        return None;
    }
    let uid = crate::config::as_int(&data["uid"])?;
    user_session(st, uid).await
}

/// A session for the account `uid` (without a session row): for impersonation, and to check the
/// permissions of an account acting through the bot.
pub async fn user_session(st: &AppState, uid: i64) -> Option<Session> {
    let mut q = sql!("SELECT ");
    q.push(USER_COLUMNS)
        .push(r#" FROM "user" LEFT JOIN "user_options" ON "user_options".user_id = "user".id WHERE "user".id = "#)
        .bind(uid as i32)
        .push(" LIMIT 1");
    match q.fetch_optional(&st.db).await {
        Ok(Some(r)) => Session::from_row(r).ok(),
        Ok(None) => None,
        Err(e) => {
            tracing::error!("[SESSION] user lookup failed: {e}");
            None
        }
    }
}

/// Upsert user_options (creates the row for new users; keeps theme/fullscreen in sync).
fn sync_user_options(st: &AppState, row: &Row, session: &Session, theme: &str) {
    let cfg = st.cfg();
    let user_id = row.i64("id").unwrap_or(0) as i32;
    if user_id == 0 {
        return;
    }
    let mode = row.i64("mode").unwrap_or(0) as i32;
    let fullscreen = session.fullscreen.as_str().and_then(|f| f.parse::<i16>().ok()).or_else(|| session.fullscreen.as_i64().map(|f| f as i16)).unwrap_or(0);
    let excluded: Vec<i32> = session.excluded_tags.iter().map(|t| *t as i32).collect();
    let ruffle_volume: Option<f64> = session.ruffle_volume.as_deref().and_then(|v| v.parse().ok());
    let lang = session.language.as_deref().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string);
    let cdm = session.comment_display_mode.unwrap_or_else(|| cfg.int("websrv.default_comment_display_mode").unwrap_or(0)) as i32;
    let q = sql!(
        r#"insert into "user_options" (user_id, mode, theme, fullscreen, excluded_tags, font, disable_autoplay, disable_swiping, show_background, ruffle_volume, ruffle_background, quote_emojis, embed_youtube_in_comments, hide_koepfe, language, use_alternative_infobox, use_alternative_steuerung, comment_display_mode, force_comment_display_mode) values ("#,
        user_id,
        ", ",
        mode,
        ", ",
        theme.to_string(),
        ", ",
        fullscreen,
        ", ",
        excluded,
        ", ",
        session.font.clone(),
        ", ",
        session.disable_autoplay.unwrap_or(cfg.is_false("websrv.enable_autoplay")),
        ", ",
        session.disable_swiping.unwrap_or(cfg.is_false("websrv.enable_swiping")),
        ", ",
        session.show_background.unwrap_or(cfg.enabled("websrv.background")),
        ", ",
        match ruffle_volume {
            Some(v) => crate::db::Bind::F64(v),
            None => crate::db::Bind::NullText,
        },
        "::numeric, ",
        session.ruffle_background.unwrap_or(true),
        ", ",
        session.quote_emojis.unwrap_or(true),
        ", ",
        session.embed_youtube_in_comments.unwrap_or(cfg.enabled("websrv.embed_youtube_in_comments")),
        ", ",
        session.hide_koepfe.unwrap_or(false),
        ", ",
        lang,
        ", ",
        session.use_alternative_infobox.unwrap_or(cfg.enabled("websrv.user_alternative_infobox")),
        ", ",
        session.use_alternative_steuerung.unwrap_or(cfg.enabled("websrv.user_alternative_steuerung")),
        ", ",
        cdm,
        ", ",
        session.force_comment_display_mode.unwrap_or(0) as i32,
        r#") on conflict ("user_id") do update set
          theme = excluded.theme, fullscreen = excluded.fullscreen, excluded_tags = excluded.excluded_tags,
          font = excluded.font, disable_autoplay = excluded.disable_autoplay, disable_swiping = excluded.disable_swiping,
          show_background = excluded.show_background, ruffle_volume = excluded.ruffle_volume,
          ruffle_background = excluded.ruffle_background, quote_emojis = excluded.quote_emojis,
          embed_youtube_in_comments = excluded.embed_youtube_in_comments, hide_koepfe = excluded.hide_koepfe,
          language = excluded.language, use_alternative_infobox = excluded.use_alternative_infobox,
          use_alternative_steuerung = excluded.use_alternative_steuerung,
          comment_display_mode = excluded.comment_display_mode,
          force_comment_display_mode = excluded.force_comment_display_mode, user_id = excluded.user_id"#
    );
    let st2 = st.clone();
    tokio::spawn(async move {
        if let Err(e) = q.execute(&st2.db).await {
            tracing::error!("[MIDDLEWARE] Options sync failed: {e}");
        }
    });
}

/// Paths that do their own CSRF handling (or authenticate without a session cookie).
const CSRF_EXEMPT: &[&str] = &[
    "/login",
    "/register",
    "/register/passkey",
    "/api/v2/anon/session",
    "/api/v2/anon/logout",
    "/api/v2/anon/passkey/register/begin",
    "/api/v2/anon/passkey/register/finish",
    "/api/v2/anon/passkey/auth/begin",
    "/api/v2/anon/passkey/auth/finish",
    "/api/v2/settings/passkeys/register/begin",
    "/api/v2/settings/passkeys/register/finish",
    "/api/v2/settings/passkeys/delete",
    "/api/v2/settings/passkeys/login/begin",
    "/api/v2/settings/passkeys/login/finish",
    "/api/v2/upload",
    "/api/v2/settings/uploadAvatar",
    "/api/v2/settings/uploadBanner",
    "/api/v2/admin/memes",
    "/api/v2/admin/emojis",
    "/api/v2/meta/extract-file",
    "/api/v2/meta/strip-gps",
    "/api/v2/scroller/external/rehost-meta",
    "/api/v2/comments/upload",
    "/api/v2/admin/sticker-packs/import",
    "/admin/brand_image/upload",
    "/admin/brand_image/delete",
    // (multipart forms without JavaScript: the handlers check the token in the form)
    "/admin/fy_brand_image/upload",
    "/admin/settings/image/upload",
    "/api/v2/admin/koepfe/upload",
    "/api/v2/admin/boards/banners",
    "/admin/favicon/upload",
    "/admin/fonts/upload",
    "/admin/files/upload",
    "/admin/maintenance/save",
    // checks the form's token itself (multipart, also without JavaScript)
    "/api/v2/boards/post",
    // No session state involved: captcha puzzles and browser CSP reports
    "/api/cap/challenge",
    "/api/cap/redeem",
    "/api/cap/human",
    crate::csp::REPORT_PATH,
    "/flash-frame",
];

/// Beacons a page sends while it is being left (f0ckInterestEngine, f0ck-core.js). A guest's page
/// left by logging in, or still open in another tab, has the new session's cookie but no token:
/// refused like any other, but nothing is wrong, so it isn't logged as an error.
const TRACKING_BEACONS: &[&str] = &["/api/v2/track/interaction", "/api/v2/track/search"];

/// Check the CSRF token of the session against header, body or query.
pub async fn validate_csrf(req: &mut Req) -> bool {
    let Some(expected) = req.session.as_ref().and_then(|s| s.csrf_token.clone()).filter(|t| !t.is_empty()) else {
        return true;
    };
    let mut token = req.header("x-csrf-token").map(str::to_string).or_else(|| req.query("csrf_token").map(str::to_string));
    // Only JSON / urlencoded bodies are read here; multipart and raw uploads stay unread for their handlers.
    let ct = req.content_type().to_ascii_lowercase();
    let readable = ct.starts_with("application/json") || ct.starts_with("application/x-www-form-urlencoded") || ct.starts_with("text/plain") || ct.is_empty();
    if token.is_none() && readable && matches!(req.method, Method::POST | Method::PUT | Method::DELETE | Method::PATCH) {
        token = req.post_str("csrf_token").await;
    }
    match token {
        Some(t) if crate::util::ct_eq(&t, &expected) => true,
        None if req.body_cut_off() || TRACKING_BEACONS.contains(&req.path.as_str()) => {
            let why = if req.body_cut_off() { "Body cut off" } else { "Missing token" };
            tracing::debug!("[CSRF] Refused {} {}. Reason: {why}", req.method, req.path);
            false
        }
        t => {
            // Who sent it is in the error list's entry (errlog.rs); a name in the message would make
            // one kind of error per account
            tracing::error!("[CSRF] Blocked {} {}. Reason: {}", req.method, req.path, if t.is_none() { "Missing token" } else { "Token mismatch" });
            false
        }
    }
}

async fn csrf_middleware(st: &AppState, req: &mut Req) -> Result<Option<Response>, crate::http::AppError> {
    if matches!(req.method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(None);
    }
    let p = req.path.as_str();
    // a share link's password form (crate::share): posted by visitors without a session
    if CSRF_EXEMPT.contains(&p) || crate::share::is_page_path(p) {
        // No session token to check (login, register, anon sessions, ...), but a browser always sends
        // Origin on a cross-site POST: refuse other sites, so they can't log a visitor into an
        // account of theirs (login CSRF) or start sessions. The sandboxed Flash frame posts with
        // `Origin: null`, CSP reports carry none of the site's state.
        if p != "/flash-frame" && p != crate::csp::REPORT_PATH && !origin_allowed(st, req) {
            tracing::warn!("[CSRF] Blocked {} {} from origin {:?}", req.method, p, req.header("origin"));
            return Ok(Some(json_raw(&json!({ "success": false, "msg": "Invalid origin" }), 403)));
        }
        return Ok(None);
    }
    static SKIP: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/api/dm/attachment/upload/").unwrap());
    if SKIP.is_match(p) {
        return Ok(None);
    }
    let cfg = st.cfg();
    static HALLS: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/api/v2/admin/lists(/|$)").unwrap());
    if cfg.enabled("websrv.halls_enabled") && HALLS.is_match(p) {
        return Ok(None);
    }
    static USER_HALL_IMG: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/api/v2/me/lists/[^/]+/image$").unwrap());
    // The upload checks its token itself; DELETE of the image doesn't, so it stays checked here
    if req.method == Method::POST && cfg.enabled("websrv.userhalls_enabled") && cfg.enabled("websrv.enable_userhall_image_upload") && USER_HALL_IMG.is_match(p)
    {
        return Ok(None);
    }
    // A form with a file, which isn't read here: the route checks its token itself, always (uploads/replace.rs)
    static ITEM_FILE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"^/api/v2/items/[0-9]+/file$").unwrap());
    if req.method == Method::POST && ITEM_FILE.is_match(p) {
        return Ok(None);
    }
    // Without a session there is no token to compare: another site's form is refused by its Origin
    if req.session.as_ref().and_then(|s| s.csrf_token.as_deref()).is_none_or(str::is_empty) && !origin_allowed(st, req) {
        tracing::warn!("[CSRF] Blocked {} {} from origin {:?}", req.method, req.path, req.header("origin"));
        return Ok(Some(json_raw(&json!({ "success": false, "msg": "Invalid origin" }), 403)));
    }
    if !validate_csrf(req).await {
        return Ok(Some(json_raw(&json!({ "success": false, "msg": "Invalid CSRF token" }), 403)));
    }
    let _ = fail;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, Bytes};

    /// Level and message of every event (errlog's own layer has one queue per process)
    #[derive(Clone, Default)]
    struct Seen(std::sync::Arc<parking_lot::Mutex<Vec<String>>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Seen {
        fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
            struct Message(String);
            impl tracing::field::Visit for Message {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut m = Message(String::new());
            event.record(&mut m);
            self.0.lock().push(format!("{} {}", event.metadata().level(), m.0));
        }
    }

    /// Whether a logged-in user's POST passes the CSRF check, and what it logged.
    async fn csrf_check(path: &str, body: Body) -> (bool, Vec<String>) {
        use tracing_subscriber::layer::SubscriberExt;
        let seen = Seen::default();
        let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(seen.clone()));
        let mut h = axum::http::HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        let mut req = crate::http::Req::new(axum::http::Method::POST, &path.parse().unwrap(), h, body, None);
        req.session = Some(crate::session::Session { id: 7, csrf_token: Some("tok".into()), ..Default::default() });
        let ok = super::validate_csrf(&mut req).await;
        let logged = seen.0.lock().clone();
        (ok, logged)
    }

    /// Half a body, then the connection is gone
    fn cut_off() -> Body {
        let parts: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(b"{\"item_id\":5,\"csrf_")), Err(std::io::ErrorKind::ConnectionReset.into())];
        Body::from_stream(futures::stream::iter(parts))
    }

    /// A request whose body never fully arrived, and a tracking beacon without a token, are refused
    /// but aren't errors; a real missing or wrong token still is one.
    #[tokio::test]
    async fn csrf_errors_are_only_real_ones() {
        const TRACK: &str = "/api/v2/track/interaction";
        const FAV: &str = "/api/v2/togglefav";
        const SEARCH: &str = "/api/v2/track/search";
        let quiet = |path: &str, why: &str| (false, vec![format!("DEBUG [CSRF] Refused POST {path}. Reason: {why}")]);
        let blocked = |path: &str, why: &str| (false, vec![format!("ERROR [CSRF] Blocked POST {path}. Reason: {why}")]);

        assert_eq!(csrf_check(TRACK, Body::from(r#"{"csrf_token":"tok"}"#)).await, (true, vec![]));
        assert_eq!(csrf_check(TRACK, cut_off()).await, quiet(TRACK, "Body cut off"));
        assert_eq!(csrf_check(FAV, cut_off()).await, quiet(FAV, "Body cut off"));
        assert_eq!(csrf_check(TRACK, Body::from(r#"{"item_id":5}"#)).await, quiet(TRACK, "Missing token"));
        assert_eq!(csrf_check(SEARCH, Body::from(r#"{"tag":"cat"}"#)).await, quiet(SEARCH, "Missing token"));

        assert_eq!(csrf_check(TRACK, Body::from(r#"{"csrf_token":"old"}"#)).await, blocked(TRACK, "Token mismatch"));
        assert_eq!(csrf_check(FAV, Body::from("{}")).await, blocked(FAV, "Missing token"));
        let too_large = Body::from(vec![b' '; crate::http::DEFAULT_BODY_LIMIT + 1]);
        assert_eq!(csrf_check(FAV, too_large).await, blocked(FAV, "Missing token"), "arrived, only too large");
    }

    #[test]
    fn unversioned_styles_and_scripts_are_checked_again() {
        assert_eq!(super::asset_cache("/s/css/f0ckm.css", ""), "no-cache");
        assert_eq!(super::asset_cache("/s/js/f0ck-core.js", "x=1"), "no-cache");
        assert_eq!(super::asset_cache("/s/css/f0ckm.css", "v=1796308699025"), "public, max-age=86400");
        assert_eq!(super::asset_cache("/s/img/swf.png", ""), "public, max-age=86400");
    }
}
