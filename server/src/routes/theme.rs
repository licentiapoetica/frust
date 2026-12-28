//! Theme, fullscreen and frontend toggles (port of src/inc/routes/theme.mjs).

use crate::http::{CookieExpiry, Req, Res, Router, cookie_options, raw, redirect_code};
use crate::state::AppState;
use axum::http::{HeaderValue, header};

pub fn register(r: &mut Router) {
    r.get(r"^\/theme\/", theme);
    r.get(r"^\/tfull\/", tfull);
    r.get(r"^\/frontend\/(?<name>[A-Za-z0-9_-]{1,32})\/?$", frontend);
    r.get(r"^\/scheme\/(?<scheme>light|dark|auto|default)\/?$", scheme);
    r.get(r"^\/scheme\/chan\/?$", chan_style);
}

/// These GET links change a setting: a prefetch (a hovered link loaded ahead) gets nothing and
/// changes nothing, only the real click does.
pub(crate) fn prefetch_ignored() -> axum::response::Response {
    let mut r = raw(204, "");
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn redirect_301(target: &str, cookie: &str) -> axum::response::Response {
    let mut r = raw(301, "");
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, public"));
    if let Ok(v) = HeaderValue::from_str(cookie) {
        h.insert(header::SET_COOKIE, v);
    }
    h.insert(header::LOCATION, HeaderValue::from_str(target).unwrap_or(HeaderValue::from_static("/")));
    r
}

async fn theme(st: AppState, req: Req) -> Res {
    if req.is_prefetch() {
        return Ok(prefetch_ignored());
    }
    let cfg = st.cfg();
    // an unknown name: the default theme
    let themes = crate::settings::site_themes(&cfg);
    let default = cfg.str_or("websrv.theme", "amoled").to_string();
    let mut theme = req.path.split('/').nth(2).map(str::to_string).unwrap_or_else(|| default.clone());
    if !themes.contains(&theme) {
        theme = default;
    }
    let cookie = format!("theme={theme}; {}", cookie_options(&cfg, CookieExpiry::None, false));
    Ok(redirect_301(req.header("referer").unwrap_or("/"), &cookie))
}

async fn tfull(st: AppState, req: Req) -> Res {
    if req.is_prefetch() {
        return Ok(prefetch_ignored());
    }
    let cfg = st.cfg();
    let current = req.session().map(|s| crate::config::as_int(&s.fullscreen).unwrap_or(0)).unwrap_or(0);
    let full = if current == 1 { 0 } else { 1 };
    let cookie = format!("fullscreen={full}; {}", cookie_options(&cfg, CookieExpiry::None, false));
    Ok(redirect_301(req.header("referer").unwrap_or("/"), &cookie))
}

/// `/frontend/<name>`: remember the visitor's frontend in a cookie (see `tpl::frontend_cookie`)
/// and go back. 303, so browsers don't cache the switch.
async fn frontend(st: AppState, req: Req) -> Res {
    if req.is_prefetch() {
        return Ok(prefetch_ignored());
    }
    let cfg = st.cfg();
    let name = req.param("name").unwrap_or_default();
    let back = req.header("referer").unwrap_or("/");
    let mut r = redirect_code(back, 303);
    if let Some(v) = crate::tpl::frontend_cookie(&st, &cfg, name).and_then(|c| HeaderValue::from_str(&c).ok()) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `/scheme/chan?style=<name>`: the style of the chan frontend (crate::chan_style), in a cookie (`auto`:
/// none, each board has its own); then
/// back (303), or 204 for chan.js switching in place.
async fn chan_style(st: AppState, req: Req) -> Res {
    if req.is_prefetch() {
        return Ok(prefetch_ignored());
    }
    let mut r = if req.accepts_json() { raw(204, "") } else { redirect_code(req.header("referer").unwrap_or("/"), 303) };
    let pick = match req.query("style") {
        Some(crate::chan_style::AUTO) => Some(("", CookieExpiry::Expires(crate::http::EXPIRED))),
        s => s.and_then(crate::chan_style::find).map(|s| (s.name, CookieExpiry::MaxAge(365 * 24 * 3600))),
    };
    if let Some((name, expiry)) = pick {
        let cookie = format!("{}={name}; {}", crate::chan_style::COOKIE, cookie_options(&st.cfg(), expiry, false));
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            r.headers_mut().insert(header::SET_COOKIE, v);
        }
    }
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `/scheme/<light|dark|auto|default>`: the colour scheme of the frontends that have a light and a
/// dark look (f0ckgle, f0ckyou; views/frontends/README.md), kept in the `scheme` cookie (`auto`:
/// the device's, `default`: the frontend's own, clears the cookie). A plain link goes back (303);
/// with `Accept: application/json` (scheme-early.js switching in place) it answers 204.
async fn scheme(st: AppState, req: Req) -> Res {
    if req.is_prefetch() {
        return Ok(prefetch_ignored());
    }
    let cfg = st.cfg();
    let cookie = match req.param("scheme").unwrap_or("default") {
        s @ ("light" | "dark" | "auto") => format!("scheme={s}; {}", cookie_options(&cfg, CookieExpiry::MaxAge(365 * 24 * 3600), false)),
        _ => format!("scheme=; {}", cookie_options(&cfg, CookieExpiry::Expires(crate::http::EXPIRED), false)),
    };
    let mut r = if req.accepts_json() { raw(204, "") } else { redirect_code(req.header("referer").unwrap_or("/"), 303) };
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}
