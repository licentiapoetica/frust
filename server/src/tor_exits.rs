//! Tor visitors on the normal address (admin panel → Site settings → Tor, `websrv.tor_visitors`):
//! allowed, read only, or blocked. Whoever comes through Tor arrives from the address of a Tor exit,
//! and the exits are public. (Visitors of the .onion service come through crate::tor_listener and
//! have their own switch, crate::tor_service.)
//!
//! - **The list** is the Tor Project's: the addresses its scanner saw exits use ([`BULK`]) and the
//!   relay directory's ([`RELAYS`], the only one of the two with IPv6). Only exits, not every
//!   relay: many people run a relay at home and browse without Tor from the same address.
//! - **Refresh:** hourly and only while something needs it ([`wanted`]), through `main.socks` like every
//!   fetch, by one server at a time (advisory lock). It is kept in `site_settings` ([`KEY`]) and
//!   announced with `pg_notify`, so every server has the same one, also right after a restart. When
//!   a source can't be read, the addresses known before stay.
//! - **No list yet** (the first fetch failed): nobody is taken for a Tor visitor.
//! - **Block** is for everyone, admins and the login included: whoever has to get in comes without
//!   Tor. In **read only** signing in works, and admins can do everything.

use crate::db::RowExt;
use crate::http::{Req, json_raw, raw};
use crate::proc::{Opts, spawn_with};
use crate::sql;
use crate::state::AppState;
use anyhow::Context;
use axum::http::{HeaderValue, Method, header};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

pub const SETTING: &str = "websrv.tor_visitors";
/// Guests' posts that came through Tor are marked in their post history ([`way`]).
pub const MARK_GUESTS: &str = "websrv.tor_mark_guests";
/// `site_settings` key and pg_notify channel of the list.
pub const KEY: &str = "tor_exits";

const BULK: &str = "https://check.torproject.org/torbulkexitlist";
const RELAYS: &str = "https://onionoo.torproject.org/details?flag=Exit&running=true&fields=or_addresses,exit_addresses";
/// A source with fewer addresses than this (Tor has well over a thousand exits) is a broken answer.
const MIN_ADDRESSES: usize = 100;
const REFRESH_SECS: i64 = 3600;
/// Wait after a failed refresh.
const RETRY_SECS: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Allow,
    ReadOnly,
    Block,
}

pub fn mode(cfg: &crate::config::Config) -> Mode {
    match cfg.str(SETTING) {
        Some("readonly") => Mode::ReadOnly,
        Some("block") => Mode::Block,
        _ => Mode::Allow,
    }
}

/// The setting's options.
pub fn pick_modes(_: &AppState) -> Vec<(String, String)> {
    [("allow", "Allow"), ("readonly", "Read only"), ("block", "Block")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

/// The exits' addresses and when they were fetched (unix time, 0: never).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Exits {
    pub at: i64,
    pub ips: HashSet<IpAddr>,
}

impl Exits {
    fn has(&self, ip: &str) -> bool {
        ip.parse::<IpAddr>().is_ok_and(|ip| self.ips.contains(&ip.to_canonical()))
    }
}

/// The request came through a Tor exit. By the address alone: visitors of the .onion service never
/// have an exit's (Tor's own or their circuit's), and a Host header saying .onion can be made up.
fn from_exit(st: &AppState, req: &Req) -> bool {
    st.tor_exits.load().has(&req.real_ip())
}

/// How a guest's post came through Tor, as it is kept with it (`anon_activity_log.tor`) while
/// [`MARK_GUESTS`] is on: `onion` (the .onion address) or `exit` (the normal one). `None`: not through
/// Tor, or not recognised.
pub fn way(st: &AppState, req: &Req) -> Option<&'static str> {
    if !st.cfg().truthy(MARK_GUESTS) {
        return None;
    }
    // (an exit first: its address is certain, a Host header is not)
    if req.tor_circuit.is_none() && from_exit(st, req) {
        return Some("exit");
    }
    req.is_onion().then_some("onion")
}

/// A guest's stored address (crate::guest::stored_ip) is one of a Tor exit now. Also finds posts from
/// before they were marked.
pub fn is_stored_exit(st: &AppState, stored: &str) -> bool {
    let (cfg, exits) = (st.cfg(), st.tor_exits.load());
    if stored.len() != 64 {
        return exits.ips.iter().any(|ip| crate::security::rate_key(&ip.to_string()) == stored);
    }
    exits.ips.iter().any(|ip| crate::security::hash_ip_candidates(&cfg, &crate::security::rate_key(&ip.to_string())).iter().any(|h| h == stored))
}

/// The list is needed: Tor visitors are limited, or guests can post and their posts are marked.
fn wanted(cfg: &crate::config::Config) -> bool {
    mode(cfg) != Mode::Allow || (cfg.truthy(MARK_GUESTS) && crate::guest::any_on(cfg))
}

// ── What Tor visitors get ───────────────────────────────────────────────────

fn is_admin(req: &Req) -> bool {
    // also an admin impersonating a user or previewing a role (they could not switch back)
    req.session.as_ref().is_some_and(|s| s.admin || s.is_impersonating || s.preview_role.is_some())
}

/// Writes that stay possible in read only: ending a session, signing in to an anonymous account
/// that exists, and what pages send by themselves while someone reads.
fn is_reading(path: &str) -> bool {
    static READING: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(
            r"^/api/(notifications/.+|v2/view/\d+|dm/read/\d+|v2/anon/logout|v2/anon/passkey/auth/(begin|finish)|v2/user/warnings/\d+/acknowledge)/?$",
        )
        .unwrap()
    });
    READING.is_match(path)
}

/// Setting "Block": the answer for a Tor visitor, `None` for everyone else. For everyone and
/// everything, signing in and admins too, so it comes before the session is even looked at
/// (app::pipeline). Only static files stay open, the page needs its CSS. A private society answers
/// with its gate, which hides that there is a site at all.
pub fn intercept(st: &AppState, req: &Req) -> Option<Response> {
    let cfg = st.cfg();
    if mode(&cfg) != Mode::Block || !from_exit(st, req) {
        return None;
    }
    if req.path.starts_with("/s/") && !crate::boards::is_page_path(st, &req.path) {
        return None;
    }
    if cfg.truthy("websrv.private_society") {
        return Some(crate::private_items::render_502(st, req));
    }
    Some(refuse(st, req, Mode::Block, false))
}

/// Setting "Read only": the answer for a Tor visitor who wants to change something (register, post,
/// comment, upload, vote, ...). In app::dispatch: a plain form with `back` goes back to its page with the
/// message (crate::nojs reads it from the JSON), one without gets a page.
pub fn refuse_write(st: &AppState, req: &Req, back: bool) -> Option<Response> {
    if is_get(req) || mode(&st.cfg()) != Mode::ReadOnly || !from_exit(st, req) || is_admin(req) {
        return None;
    }
    if crate::maintenance::is_open_path(&req.path) || is_reading(&req.path) {
        return None;
    }
    Some(refuse(st, req, Mode::ReadOnly, back))
}

fn is_get(req: &Req) -> bool {
    matches!(req.method, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    r
}

fn refuse(st: &AppState, req: &Req, mode: Mode, json: bool) -> Response {
    let msg = match mode {
        Mode::ReadOnly => "You are using Tor: you can look around here, but not post or change anything.",
        _ => "This site can't be used through Tor.",
    };
    if json || req.wants_json() {
        return no_store(json_raw(&json!({ "success": false, "tor": true, "msg": msg, "message": msg }), 403));
    }
    let cfg = st.cfg();
    // the .onion address is let in on its own: point there when there is one
    let onion = crate::tor_service::address(&cfg);
    let mut r = raw(403, crate::tpl::render(st, Some(req), "tor-blocked", json!({ "onion": onion, "read_only": mode == Mode::ReadOnly })));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    no_store(r)
}

// ── The list ────────────────────────────────────────────────────────────────

/// One address per line.
fn parse_bulk(text: &str) -> HashSet<IpAddr> {
    text.lines().filter_map(|l| l.trim().parse().ok()).filter(is_public).collect()
}

/// The relay directory's answer: `{"relays":[{"or_addresses":["192.0.2.1:443","[2001:db8::1]:443"],
/// "exit_addresses":["192.0.2.1"]}]}`
fn parse_relays(v: &Value) -> HashSet<IpAddr> {
    let list = |r: &Value, k: &str| r[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    let mut out = HashSet::new();
    for r in v["relays"].as_array().into_iter().flatten() {
        out.extend(list(r, "or_addresses").iter().filter_map(|a| a.parse::<std::net::SocketAddr>().ok()).map(|a| a.ip()));
        out.extend(list(r, "exit_addresses").iter().filter_map(|a| a.parse::<IpAddr>().ok()));
    }
    out.retain(is_public);
    out
}

/// Never an address of this network: everyone behind the proxy could have it.
fn is_public(ip: &IpAddr) -> bool {
    !crate::http::is_proxy_addr(*ip) && !ip.is_unspecified()
}

async fn fetch(st: &AppState, url: &str) -> anyhow::Result<Vec<u8>> {
    let proxy = crate::media::proxy_url(&st.cfg());
    let args = ["--proxy", &proxy, "-sS", "-f", "--proto", "=https", "--compressed", "--max-time", "60", "--max-filesize", "10000000", "--", url];
    Ok(spawn_with("curl", &args, Opts { timeout: Duration::from_secs(70), quiet: true, ..Default::default() }).await?.stdout)
}

fn enough(ips: HashSet<IpAddr>) -> anyhow::Result<HashSet<IpAddr>> {
    anyhow::ensure!(ips.len() >= MIN_ADDRESSES, "only {} addresses in the answer", ips.len());
    Ok(ips)
}

/// What both sources say; the `old` addresses stay as well while one of them can't be read.
fn merge(old: &Exits, sources: [anyhow::Result<HashSet<IpAddr>>; 2], now: i64) -> anyhow::Result<Exits> {
    let mut ips = HashSet::new();
    let mut failed = Vec::new();
    for s in sources {
        match s {
            Ok(s) => ips.extend(s),
            Err(e) => failed.push(format!("{e:#}")),
        }
    }
    anyhow::ensure!(!ips.is_empty(), "{}", failed.join("; "));
    if !failed.is_empty() {
        tracing::warn!("[TOR] One of the two lists of exits can't be read, keeping the addresses known before: {}", failed.join("; "));
        ips.extend(&old.ips);
    }
    Ok(Exits { at: now, ips })
}

/// Reads the stored list (startup, and when a server stored a new one).
pub async fn load(st: &AppState) -> anyhow::Result<()> {
    let row = sql!("SELECT value FROM site_settings WHERE key = ", KEY).fetch_optional(&st.db).await?;
    if let Some(r) = row {
        let list: Exits = serde_json::from_str(&r.string("value")).context("the stored list")?;
        st.tor_exits.store(Arc::new(list));
    }
    Ok(())
}

fn is_stale(st: &AppState, now: i64) -> bool {
    now - st.tor_exits.load().at >= REFRESH_SECS
}

async fn refresh(st: &AppState) -> anyhow::Result<()> {
    // One server at a time; the lock goes with the connection
    let mut tx = st.db.begin().await?;
    let mine: Option<bool> = sql!("SELECT pg_try_advisory_xact_lock(hashtext('tor_exits'))").fetch_scalar(&mut *tx).await?;
    if mine != Some(true) {
        return Ok(());
    }
    // another server may just have done it
    load(st).await?;
    let now = crate::util::now_secs();
    if !is_stale(st, now) {
        return Ok(());
    }
    let (bulk, relays) = tokio::join!(fetch(st, BULK), fetch(st, RELAYS));
    let bulk = bulk.and_then(|b| enough(parse_bulk(&String::from_utf8_lossy(&b)))).context("check.torproject.org");
    let relays = relays.and_then(|b| enough(parse_relays(&serde_json::from_slice(&b)?))).context("onionoo.torproject.org");
    let list = merge(&st.tor_exits.load(), [bulk, relays], now)?;
    let n = list.ips.len();
    sql!(
        "INSERT INTO site_settings (key, value) VALUES (",
        KEY,
        ", ",
        serde_json::to_string(&list)?,
        ") ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value"
    )
    .execute(&mut *tx)
    .await?;
    sql!("SELECT pg_notify(", KEY, ", '')").execute(&mut *tx).await?;
    tx.commit().await?;
    st.tor_exits.store(Arc::new(list));
    tracing::info!("[TOR] {n} addresses of Tor exits");
    Ok(())
}

/// Keeps the list fresh while it is needed; switching a setting on fetches within seconds.
pub fn spawn(st: &AppState) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = load(&st).await {
            tracing::error!("[TOR] Loading the list of exits failed: {e:#}");
        }
        let mut not_before = 0;
        loop {
            let now = crate::util::now_secs();
            if wanted(&st.cfg()) && now >= not_before && is_stale(&st, now) {
                if let Err(e) = refresh(&st).await {
                    tracing::error!("[TOR] The list of exits can't be refreshed ({} known addresses stay): {e:#}", st.tor_exits.load().ips.len());
                    not_before = now + RETRY_SECS;
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// For the admin page: the setting, how many addresses are known, and since when.
pub fn status(st: &AppState) -> Value {
    let l = st.tor_exits.load();
    let at = chrono::DateTime::from_timestamp(l.at, 0).filter(|_| l.at > 0).map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string());
    let mode = match mode(&st.cfg()) {
        Mode::Allow => "allow",
        Mode::ReadOnly => "readonly",
        Mode::Block => "block",
    };
    json!({ "mode": mode, "wanted": wanted(&st.cfg()), "count": l.ips.len(), "at": at })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{ConnectInfo, State};

    fn ips(list: &[&str]) -> HashSet<IpAddr> {
        list.iter().map(|i| i.parse().unwrap()).collect()
    }

    #[test]
    fn reads_both_lists() {
        assert_eq!(parse_bulk("192.0.2.1\n 192.0.2.2 \n\n<html>\n127.0.0.1\n10.0.0.5\n"), ips(&["192.0.2.1", "192.0.2.2"]));
        let v = json!({ "relays": [
            { "or_addresses": ["192.0.2.1:443", "[2001:db8::1]:443"], "exit_addresses": ["192.0.2.9"] },
            { "or_addresses": ["192.0.2.3:9001"] },
            { "or_addresses": ["nonsense", "192.168.0.1:1"] },
        ]});
        assert_eq!(parse_relays(&v), ips(&["192.0.2.1", "2001:db8::1", "192.0.2.9", "192.0.2.3"]));
        assert!(parse_relays(&json!([])).is_empty());
        assert!(enough(ips(&["192.0.2.1"])).is_err(), "a broken answer");
    }

    #[test]
    fn a_failed_source_keeps_the_old_addresses() {
        let old = Exits { at: 1, ips: ips(&["192.0.2.1"]) };
        let (a, b) = (ips(&["192.0.2.2"]), ips(&["2001:db8::1"]));
        assert_eq!(merge(&old, [Ok(a.clone()), Ok(b)], 5).unwrap(), Exits { at: 5, ips: ips(&["192.0.2.2", "2001:db8::1"]) });
        assert_eq!(merge(&old, [Ok(a), Err(anyhow::anyhow!("x"))], 5).unwrap().ips, ips(&["192.0.2.1", "192.0.2.2"]));
        assert!(merge(&old, [Err(anyhow::anyhow!("x")), Err(anyhow::anyhow!("y"))], 5).is_err());
    }

    #[test]
    fn matches_however_the_address_is_written() {
        let l = Exits { at: 1, ips: ips(&["192.0.2.1", "2001:db8::1"]) };
        assert!(l.has("192.0.2.1") && l.has("::ffff:192.0.2.1") && l.has("2001:DB8:0::1"));
        assert!(!l.has("192.0.2.2") && !l.has("unknown") && !l.has(""));
        let back: Exits = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(back, l);
    }

    const EXIT: &str = "192.0.2.66";
    const ONION: &str = "http://gzt2k3zl2ia3wbodieqsz6dwardmmzl5lmq2nvdfftjqpxajw7yf6wyd.onion";
    const HOME: &str = "198.51.100.7";

    /// A request as nginx passes it on: status, Location, flash cookie or body.
    async fn ask(st: &AppState, ip: &str, method: &str, path: &str, cookie: &str, form: Option<&str>, json: bool) -> (u16, String) {
        let mut b = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("x-real-ip", ip)
            .header("user-agent", "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0")
            .header("accept", if json { "application/json" } else { "text/html" })
            .header("cookie", cookie);
        if form.is_some() {
            b = b.header("content-type", "application/x-www-form-urlencoded");
        }
        let req = b.body(axum::body::Body::from(form.unwrap_or("").to_string())).unwrap();
        let r = crate::app::handle(State(st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await;
        let status = r.status().as_u16();
        let cookies: String = r.headers().get_all("set-cookie").iter().filter_map(|c| c.to_str().ok()).collect::<Vec<_>>().join("\n");
        let body = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
        (status, format!("{cookies}\n{}", String::from_utf8_lossy(&body)))
    }

    async fn set(st: &AppState, mode: &str) {
        crate::site_config::save(st, &[(SETTING, json!(mode))]).await.unwrap();
        st.tor_exits.store(Arc::new(Exits { at: crate::util::now_secs(), ips: ips(&[EXIT]) }));
    }

    #[tokio::test]
    async fn tor_visitors_are_allowed_read_only_or_blocked() {
        let Some(t) = crate::testdb::open(|c| {
            c["main"]["onion"] = ONION.into();
            c["websrv"]["enable_tor_hs"] = true.into();
        })
        .await
        else {
            return;
        };
        let st = &t.st;
        let alice = format!("session={}", t.login(10).await);
        let root = format!("session={}", t.login(12).await);
        let report = Some("csrf_token=testcsrf&item_id=2&reason=spam&back=%2F2");
        let refused = "You are using Tor";

        set(st, "allow").await;
        assert_eq!(ask(st, EXIT, "GET", "/2", "", None, false).await.0, 200);
        assert!(!ask(st, EXIT, "POST", "/api/v2/report", &alice, report, true).await.1.contains(refused));

        set(st, "readonly").await;
        assert_eq!(ask(st, EXIT, "GET", "/2", "", None, false).await.0, 200);
        let (s, b) = ask(st, EXIT, "POST", "/api/v2/report", &alice, report, true).await;
        assert!(s == 403 && b.contains(refused), "{s} {b}");
        // without JavaScript: back to the page, with the message
        let (s, b) = ask(st, EXIT, "POST", "/api/v2/report", &alice, report, false).await;
        assert!(s == 303 && b.contains("You%20are%20using%20Tor"), "{s} {b}");
        for path in ["/register", "/register/passkey"] {
            assert!(ask(st, EXIT, "POST", path, "", Some("username=x"), true).await.1.contains(refused), "{path}");
        }
        let (s, b) = ask(st, EXIT, "POST", "/register", "", Some("username=x"), false).await;
        assert!(s == 403 && b.contains("<h1") && b.contains("not register"), "a page, not JSON: {s} {b}");
        for (ip, who, path) in [(HOME, &alice, "/api/v2/report"), (EXIT, &root, "/api/v2/report"), (EXIT, &alice, "/api/notifications/1/read")] {
            assert!(!ask(st, ip, "POST", path, who, report, true).await.1.contains(refused), "{ip} {path}");
        }
        assert!(!ask(st, EXIT, "POST", "/login", "", Some("username=x&password=y"), true).await.1.contains(refused));

        set(st, "block").await;
        for who in ["", alice.as_str()] {
            let (s, b) = ask(st, EXIT, "GET", "/2", who, None, false).await;
            assert!(s == 403 && b.contains(ONION), "{s} {b}");
            assert_eq!(ask(st, EXIT, "GET", "/media/x.mp4", who, None, false).await.0, 403);
            assert_eq!(ask(st, EXIT, "GET", "/api/v2/random", who, None, true).await.0, 403);
        }
        // nobody signs in, and an admin who is signed in doesn't get in either
        for path in ["/login", "/login?form", "/", "/admin", "/robots.txt"] {
            assert_eq!(ask(st, EXIT, "GET", path, &root, None, false).await.0, 403, "{path}");
        }
        for path in ["/login", "/api/v2/settings/passkeys/login/begin", "/api/v2/anon/session", "/register"] {
            assert_eq!(ask(st, EXIT, "POST", path, "", Some("username=root&password=x"), true).await.0, 403, "{path}");
        }
        assert_eq!(ask(st, EXIT, "GET", "/s/css/tor-blocked.css", "", None, false).await.0, 200);
        assert_eq!(ask(st, HOME, "GET", "/admin", &root, None, false).await.0, 200);
        assert_eq!(ask(st, HOME, "GET", "/2", "", None, false).await.0, 200);
        assert_eq!(ask(st, EXIT, "GET", "/media/x.mp4", &root, None, false).await.0, 403);
        // saying it's the .onion address doesn't help
        let req = axum::http::Request::builder().uri("/2").header("x-real-ip", EXIT).header("x-forwarded-host", "abc.onion");
        let r = crate::app::handle(State(st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req.body(axum::body::Body::empty()).unwrap()).await;
        assert_eq!(r.status().as_u16(), 403);

        // a private society doesn't tell that it exists
        crate::site_config::save(st, &[("websrv.private_society", json!(true))]).await.unwrap();
        for (method, path) in [("GET", "/2"), ("GET", "/login"), ("POST", "/login"), ("GET", "/media/x.mp4")] {
            let (s, b) = ask(st, EXIT, method, path, "", None, false).await;
            assert!(s == 502 && !b.contains("Tor"), "{method} {path}: {s} {b}");
        }
        t.finish().await;
    }

    /// The stored list reaches a server that starts later.
    #[tokio::test]
    async fn the_list_is_shared_through_the_database() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        load(&t.st).await.unwrap();
        assert!(t.st.tor_exits.load().ips.is_empty());
        let l = Exits { at: 7, ips: ips(&[EXIT, "2001:db8::1"]) };
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2)").bind(KEY).bind(serde_json::to_string(&l).unwrap()).execute(t.db()).await.unwrap();
        load(&t.st).await.unwrap();
        assert_eq!(**t.st.tor_exits.load(), l);
        t.finish().await;
    }

    /// The real lists: `cargo test the_real_lists -- --ignored` (needs the internet).
    #[tokio::test]
    #[ignore]
    async fn the_real_lists() {
        let Some(t) = crate::testdb::open(|c| c["main"]["socks"] = std::env::var("F0CKM_TEST_SOCKS").unwrap_or_default().into()).await else { return };
        crate::net_guard::start().await.unwrap();
        refresh(&t.st).await.unwrap();
        let l = t.st.tor_exits.load();
        assert!(l.ips.len() > 1000 && l.ips.iter().any(IpAddr::is_ipv6), "{}", l.ips.len());
        eprintln!("{} addresses", l.ips.len());
        drop(l);
        t.finish().await;
    }

    /// Guests' posts through Tor are marked when they are made, and the post history says so.
    #[tokio::test]
    async fn guests_from_tor_show_in_the_post_history() {
        for hashed in [false, true] {
            let Some(t) = crate::testdb::open(|c| {
                c["guest_posting"] = json!({ "comment": true, "tag": true });
                c["cap"] = json!({ "enabled": false });
                c["websrv"]["log_user_ips"] = true.into();
                c["websrv"]["hash_user_ips"] = hashed.into();
                c["websrv"]["enable_tor_hs"] = true.into();
                c["main"]["hide_comments_from_public"] = false.into();
            })
            .await
            else {
                return;
            };
            let st = &t.st;
            assert!(wanted(&st.cfg()), "the list is fetched for the marks, with Tor allowed");
            set(st, "allow").await;
            let say = |ip: &'static str, text: &'static str| async move {
                let (s, b) = ask(st, ip, "POST", "/api/comments", "", Some(&format!("item_id=2&content={text}")), true).await;
                assert!(s == 200 && b.contains("\"success\":true"), "{s} {b}");
            };
            say(HOME, "fromhome").await;
            say(EXIT, "fromexit").await;
            let (_, b) = ask(st, EXIT, "POST", "/api/v2/tags/2", "", Some("tagname=exittag"), true).await;
            assert!(b.contains("\"success\":true"), "{b}");
            // on the .onion service's own port
            let mut req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/comments")
                .header("accept", "application/json")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from("item_id=2&content=fromonion"))
                .unwrap();
            req.extensions_mut().insert(crate::tor_listener::Circuit(0x0001_0002));
            let r = crate::app::handle(State(st.clone()), ConnectInfo("[fc00:dead:beef:4dad::1:2]:5555".parse().unwrap()), req).await;
            assert_eq!(r.status().as_u16(), 200);

            let log: Vec<(String, Option<String>)> = sqlx::query_as("SELECT action, tor FROM anon_activity_log ORDER BY id").fetch_all(t.db()).await.unwrap();
            let log: Vec<(&str, Option<&str>)> = log.iter().map(|(a, t)| (a.as_str(), t.as_deref())).collect();
            assert_eq!(log, [("comment", None), ("comment", Some("exit")), ("tag", Some("exit")), ("comment", Some("onion"))]);

            let root = format!("session={}", t.login(12).await);
            let history = |text: &'static str| {
                let (t, root) = (&t, root.clone());
                async move {
                    let id: i32 = sqlx::query_scalar("SELECT id FROM comments WHERE content = $1").bind(text).fetch_one(t.db()).await.unwrap();
                    t.get(&format!("/mod/history/comment/{id}"), Some(&root)).await.body
                }
            };
            assert!(!history("fromhome").await.contains("<dt>Tor</dt>"));
            let p = history("fromexit").await;
            assert!(p.contains("Yes, a Tor exit") && p.contains("2 of 2 posts") && p.matches("came through a Tor exit").count() == 2, "{p}");
            let p = history("fromonion").await;
            assert!(p.contains("Yes, the .onion address") && p.contains("came through the .onion address\""), "{p}");
            // nobody else learns it
            let p = ask(st, HOME, "GET", "/2", "", None, false).await.1;
            assert!(p.contains("fromexit") && !p.contains("Tor exit"));

            // from before they were marked: recognised by the address
            sqlx::query("UPDATE anon_activity_log SET tor = NULL").execute(t.db()).await.unwrap();
            assert!(history("fromexit").await.contains("known as one now"), "hashed: {hashed}");
            crate::site_config::save(st, &[(MARK_GUESTS, json!(false))]).await.unwrap();
            assert!(!wanted(&st.cfg()));
            say(EXIT, "unmarked").await;
            let n: i64 = sqlx::query_scalar("SELECT count(tor) FROM anon_activity_log").fetch_one(t.db()).await.unwrap();
            assert_eq!(n, 0);
            t.finish().await;
        }
    }
}
