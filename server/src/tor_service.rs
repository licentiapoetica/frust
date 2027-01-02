//! The site's own .onion service (admin panel → Site settings → Tor): whether it is on
//! (`websrv.enable_tor_hs`), its address (`main.onion`) and the port Tor connects to.
//!
//! - **The port** (`websrv.tor_port`, crate::tor_listener) is open while the service is on; the switch
//!   opens and closes it without a restart.
//! - **The address** is Tor's: it makes one on its first start and writes it to a file. With Docker the
//!   tor container copies that file (the address alone, never the keys) to where f0ckm can read it
//!   ([`BUNDLED`]); a Tor of one's own: `websrv.tor_hostname_file`. While the setting is empty it is
//!   taken from there. A server that can't read the file gets it from one that can, or from the admin.
//! - **A name of its own** ([`TITLE`]): visitors of the .onion address see that instead of the domain,
//!   and .onion links where the page gives the site's address ([`Neutral`]).

use crate::state::AppState;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

pub const ENABLED: &str = "websrv.enable_tor_hs";
pub const ADDRESS: &str = "main.onion";
/// Tor Browser is told about the address on the normal one (`Onion-Location`).
pub const ADVERTISE: &str = "websrv.onion_location";

/// The site's name for .onion visitors, so the page doesn't say which site it is. Empty: the domain.
pub const TITLE: &str = "websrv.onion_title";

/// Written by the tor container (docker-compose.yml).
const BUNDLED: &str = "f0ckm-data/onion/hostname";

/// What this server's port is doing, for the admin page.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Port {
    #[default]
    Closed,
    Open(u16),
    Failed(u16, String),
}

/// A server's Tor port (in its AppState).
#[derive(Default)]
pub struct State(Mutex<Port>);

impl State {
    fn get(&self) -> Port {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, p: Port) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = p;
    }
}

/// An .onion address as it is stored: `http://<56 characters>.onion`, without a slash at the end. Takes
/// one without `http://` (as Tor writes it), with a subdomain, a port or https.
pub fn parse_address(text: &str) -> Option<String> {
    let t = text.trim().trim_end_matches('/');
    let t = if t.contains("://") { t.to_string() } else { format!("http://{t}") };
    let u = url::Url::parse(&t).ok()?;
    if !matches!(u.scheme(), "http" | "https")
        || u.path() != "/"
        || u.query().is_some()
        || u.fragment().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return None;
    }
    let name = u.host_str()?.strip_suffix(".onion")?.rsplit('.').next()?;
    // (base32 of key, checksum and the version 3, so the last letter is always a d)
    let ok = name.len() == 56 && name.ends_with('d') && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'));
    ok.then(|| u.origin().ascii_serialization())
}

/// The site's .onion address while the service is on.
pub fn address(cfg: &crate::config::Config) -> Option<&str> {
    cfg.str(ADDRESS).filter(|o| !o.is_empty() && cfg.enabled(ENABLED))
}

/// The name (and port, if it has one) of the .onion address in links to this site, whether the service
/// is on or not: `<56 characters>.onion`.
pub fn host(cfg: &crate::config::Config) -> Option<&str> {
    cfg.str(ADDRESS).and_then(|a| a.split_once("://")).map(|(_, h)| h.trim_end_matches('/')).filter(|h| !h.is_empty())
}

/// How a page names the site for a visitor of the .onion address when [`TITLE`] is set: nothing the
/// site says about itself has the domain in it. What people write themselves stays as it is.
pub struct Neutral {
    pub title: String,
    /// The .onion address, without a slash at the end
    pub origin: String,
    full: String,
    domain: String,
}

impl Neutral {
    /// `None`: this visitor sees the site under its own name.
    pub fn of(cfg: &crate::config::Config, req: &crate::http::Req) -> Option<Neutral> {
        let title = cfg.str(TITLE).map(str::trim).filter(|t| !t.is_empty() && req.is_onion())?.to_string();
        // (the port may be reached by another name, which isn't for links: the address of the settings first)
        let origin = address(cfg).map_or_else(|| format!("http://{}", req.host_without_port()), |a| a.trim_end_matches('/').to_string());
        Some(Neutral { title, origin, full: cfg.url_full().trim_end_matches('/').to_string(), domain: cfg.domain().to_string() })
    }

    /// An address of this site as its .onion one; others stay.
    pub fn url(&self, url: &str) -> String {
        let bases = [self.full.clone(), format!("https://{}", self.domain), format!("http://{}", self.domain)];
        bases
            .iter()
            .filter(|b| !b.ends_with("://") && !b.is_empty())
            .find_map(|b| url.strip_prefix(b.as_str()).filter(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#'])))
            .map_or_else(|| url.to_string(), |rest| format!("{}{rest}", self.origin))
    }

    /// A short text of the site (its brand, its description) with the title where it has the domain.
    pub fn text(&self, text: &str) -> String {
        if self.domain.is_empty() {
            return text.to_string();
        }
        let re = regex::Regex::new(&format!("(?i)(?:https?://)?(?:www\\.)?{}", regex::escape(&self.domain))).expect("an escaped name");
        re.replace_all(text, regex::NoExpand(&self.title)).into_owned()
    }

    /// [`Neutral::url`] for the strings in `v` that are addresses.
    pub fn urls(&self, v: &mut Value) {
        match v {
            Value::String(s) => *s = self.url(s),
            Value::Array(a) => a.iter_mut().for_each(|v| self.urls(v)),
            Value::Object(o) => o.values_mut().for_each(|v| self.urls(v)),
            _ => {}
        }
    }

    /// The values of a page (crate::tpl::render). `texts`: also the brand and the description, which
    /// the admin pages need as they were typed.
    pub fn page(&self, ctx: &mut serde_json::Map<String, Value>, texts: bool) {
        for key in ["domain", "site_domain"] {
            ctx.insert(key.into(), json!(self.title));
        }
        for key in ["site", "site_origin"] {
            ctx.insert(key.into(), json!(self.origin));
        }
        // the scripts know links to the site by it, without the page spelling the domain out
        ctx.insert("domain_key".into(), json!(host_key(&self.domain)));
        if let Some(pv) = ctx.get_mut("pv").and_then(Value::as_object_mut) {
            pv.insert("domain".into(), json!(self.title));
        }
        // (where the page has the site's address; "l": one link, snippets/share-row.html)
        for key in ["page_meta", "share_menu", "share", "l"] {
            if let Some(v) = ctx.get_mut(key) {
                self.urls(v);
            }
        }
        if let Some(meta) = ctx.get_mut("page_meta") {
            for key in ["title", "description"] {
                if let Some(s) = meta[key].as_str().map(|s| self.text(s)) {
                    meta[key] = json!(s);
                }
            }
        }
        // a source on this site: the pages show none when it is the site itself
        if let Some(src) = ctx.get_mut("item").and_then(|i| i.get_mut("src")).filter(|s| s.is_object()) {
            if src["short"].as_str().is_some_and(|s| !self.domain.is_empty() && s.trim_start_matches("www.").eq_ignore_ascii_case(&self.domain)) {
                src["short"] = json!(self.title);
                self.urls(&mut src["long"]);
            }
        }
        if texts {
            for key in ["custom_navbar_brand_text", "chan_name", "site_description"] {
                if let Some(s) = ctx.get(key).and_then(Value::as_str).map(|s| self.text(s)) {
                    ctx.insert(key.into(), json!(s));
                }
            }
        }
    }
}

/// Where links to the site that an answer carries begin: the site's address, for a visitor [`Neutral`]
/// is for the .onion one.
pub fn site_url(cfg: &crate::config::Config, req: &crate::http::Req) -> String {
    Neutral::of(cfg, req).map_or_else(|| cfg.url_full().to_string(), |n| n.origin)
}

/// A host name as a number (FNV-1a, 32 bits), as `f0ckHostKey` in f0ck-core.js makes it. No secret, it
/// only keeps the name out of sight.
fn host_key(host: &str) -> u32 {
    let h = host.to_ascii_lowercase();
    h.strip_prefix("www.").unwrap_or(&h).bytes().fold(0x811c_9dc5, |k, b| (k ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// The address Tor wrote down, if this server can read it.
pub async fn from_tor(cfg: &crate::config::Config) -> Option<String> {
    let file = cfg.str("websrv.tor_hostname_file").filter(|f| !f.is_empty()).map_or_else(|| PathBuf::from(BUNDLED), PathBuf::from);
    let text = tokio::fs::read_to_string(cfg.base.join(file)).await.ok()?;
    parse_address(&text)
}

/// Takes Tor's address over when the service is on and no address is set.
pub async fn fill(st: &AppState) -> anyhow::Result<()> {
    let cfg = st.cfg();
    if !cfg.truthy(ENABLED) || cfg.str(ADDRESS).is_some_and(|a| !a.is_empty()) {
        return Ok(());
    }
    let Some(found) = from_tor(&cfg).await else { return Ok(()) };
    crate::site_config::save(st, &[(ADDRESS, json!(found))]).await?;
    tracing::info!("[TOR] The site's .onion address, from Tor: {found}");
    Ok(())
}

pub fn port(cfg: &crate::config::Config) -> u16 {
    cfg.int("websrv.tor_port").and_then(|p| u16::try_from(p).ok()).unwrap_or(1338)
}

/// Keeps the port and the address as the settings say.
pub fn spawn(st: &AppState, app: axum::Router) {
    let st = st.clone();
    tokio::spawn(async move {
        let mut running: Option<(u16, tokio::task::JoinHandle<()>)> = None;
        loop {
            let cfg = st.cfg();
            let want = cfg.truthy(ENABLED).then(|| port(&cfg));
            if running.as_ref().map(|(p, _)| *p) != want {
                if let Some((p, task)) = running.take() {
                    task.abort();
                    // (the port is free once the task is gone)
                    let _ = task.await;
                    tracing::info!("[TOR] Service port {p} closed");
                }
                match want {
                    None => st.tor_service.set(Port::Closed),
                    Some(p) => match tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], p))).await {
                        Ok(l) => {
                            tracing::info!("[TOR] Service port {p} open");
                            running = Some((p, tokio::spawn(crate::tor_listener::serve(l, app.clone()))));
                            st.tor_service.set(Port::Open(p));
                        }
                        Err(e) => {
                            let failed = Port::Failed(p, e.to_string());
                            if st.tor_service.get() != failed {
                                tracing::error!("[TOR] Cannot listen on port {p} for the Tor service: {e}");
                                st.tor_service.set(failed);
                            }
                        }
                    },
                }
            }
            if let Err(e) = fill(&st).await {
                tracing::error!("[TOR] Saving the .onion address failed: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

/// For the admin page. `address`: the one in use; `found`: Tor's, when it is another one.
pub async fn status(st: &AppState) -> Value {
    let cfg = st.cfg();
    let set = cfg.str(ADDRESS).filter(|a| !a.is_empty());
    let found = from_tor(&cfg).await.filter(|f| Some(f.as_str()) != set);
    let (open, error) = match st.tor_service.get() {
        Port::Open(_) => (true, None),
        Port::Failed(_, e) => (false, Some(e)),
        Port::Closed => (false, None),
    };
    json!({
        "on": cfg.truthy(ENABLED), "address": set, "found": found, "port": port(&cfg), "open": open, "error": error,
        "exits": crate::tor_exits::status(st),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONION: &str = "gzt2k3zl2ia3wbodieqsz6dwardmmzl5lmq2nvdfftjqpxajw7yf6wyd.onion";

    #[test]
    fn addresses() {
        let full = format!("http://{ONION}");
        for ok in [ONION.to_string(), format!("{ONION}\n"), full.clone(), format!(" {full}/ "), full.to_uppercase()] {
            assert_eq!(parse_address(&ok).as_deref(), Some(full.as_str()), "{ok}");
        }
        assert_eq!(parse_address(&format!("https://www.{ONION}:8443")), Some(format!("https://www.{ONION}:8443")));
        for bad in [
            "",
            "http://your-onion-address.onion",
            "https://example.org",
            &ONION[1..],
            &full[..full.len() - 2],
            &format!("{full}/x"),
            &format!("javascript://{ONION}"),
            &format!("http://a@{ONION}"),
        ] {
            assert_eq!(parse_address(bad), None, "{bad}");
        }
    }

    /// Switched on, the address comes from Tor's file; one that is set stays, and is reported when Tor
    /// has another.
    #[tokio::test]
    async fn the_address_comes_from_tor() {
        let dir = std::env::temp_dir().join(format!("f0ckm-onion-{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hostname");
        let Some(t) = crate::testdb::open(|c| c["websrv"]["tor_hostname_file"] = file.to_str().unwrap().into()).await else { return };
        let (st, full) = (&t.st, format!("http://{ONION}"));
        let root = format!("session={}", t.login(12).await);
        let set = |key: &'static str, v: &'static str| {
            let root = root.clone();
            let t = &t;
            async move {
                let p = t.post("/api/v2/admin/settings", &[("csrf_token", "testcsrf"), ("section", "tor"), (&format!("set:{key}"), v)], &root, true).await;
                assert!(p.body.contains("\"success\":true"), "{}", p.body);
            }
        };
        assert!(!st.cfg().truthy(ENABLED), "off by default");

        std::fs::write(&file, format!("{ONION}\n")).unwrap();
        fill(st).await.unwrap();
        assert_eq!(address(&st.cfg()), None, "not while it is off");
        assert!(t.get("/admin/settings", Some(&root)).await.body.contains(ONION), "but the page knows it");

        set(ENABLED, "on").await;
        assert_eq!(address(&st.cfg()), Some(full.as_str()), "there with the same click");
        let page = t.get("/admin/settings", Some(&root)).await.body;
        assert!(page.contains(&format!("href=\"{full}\"")), "shown");

        let other = ONION.replace('g', "h");
        std::fs::write(&file, &other).unwrap();
        fill(st).await.unwrap();
        assert_eq!(address(&st.cfg()), Some(full.as_str()), "a set one stays");
        assert!(t.get("/admin/settings", Some(&root)).await.body.contains(&other));
        set(ADDRESS, "").await;
        assert_eq!(address(&st.cfg()), Some(format!("http://{other}").as_str()), "emptied: taken again");
        let p =
            t.post("/api/v2/admin/settings", &[("csrf_token", "testcsrf"), ("section", "tor"), ("set:main.onion", "https://example.org")], &root, true).await;
        assert!(p.body.contains("\"success\":false"), "{}", p.body);

        set(ENABLED, "off").await;
        assert_eq!(address(&st.cfg()), None);
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }

    /// With a title of its own, no page of the .onion address has the domain in it, in any frontend; the
    /// normal address stays as it was.
    #[tokio::test]
    async fn a_title_of_its_own_hides_the_domain() {
        const DOMAIN: &str = "clearname.example";
        let full = format!("http://{ONION}");
        let Some(t) = crate::testdb::open(|c| {
            c["main"]["url"] = json!({ "full": format!("https://{DOMAIN}"), "domain": DOMAIN });
            c["websrv"]["description"] = format!("The best of {DOMAIN}").into();
        })
        .await
        else {
            return;
        };
        let st = &t.st;
        crate::site_config::save(st, &[(ENABLED, json!(true)), (ADDRESS, json!(full))]).await.unwrap();
        let id: i32 = crate::sql!("SELECT max(id) FROM items WHERE active AND NOT is_deleted AND visibility = 0 AND src = ''")
            .fetch_scalar::<i32, _>(&st.db)
            .await
            .unwrap()
            .unwrap();
        // a source on the site itself
        crate::sql!("UPDATE items SET src = ", format!("https://{DOMAIN}/media/x.mp4"), " WHERE id = ", id).execute(&st.db).await.unwrap();
        let user = format!("session={}", t.login(12).await);
        let (item, ajax, api) = (format!("/{id}"), format!("/ajax/item/{id}"), format!("/api/v2/item/{id}"));
        assert!(t.get_at(Some(ONION), "/", None).await.body.contains(DOMAIN), "without a title: the domain");

        let title = "Quiet & Place";
        crate::site_config::save(st, &[(TITLE, json!(title))]).await.unwrap();
        let shown = "Quiet &amp; Place";
        let guest_pages = [
            "/",
            &item,
            "/about",
            "/rules",
            "/terms",
            "/privacy",
            "/login",
            "/register",
            "/tags",
            "/lists",
            "/ranking",
            "/search",
            "/random",
            "/abyss",
            "/nope",
            "/manifest.json",
            "/help/how-search-works",
            "/boards",
        ];
        let member_pages = ["/", &item, &ajax, &api, "/upload", "/settings", "/messages", "/notifications", "/subscriptions"];
        let mut bad = vec![];
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            for (pages, session) in [(&guest_pages[..], ""), (&member_pages[..], user.as_str())] {
                let cookies = format!("frontend={fe}; {session}");
                for path in pages {
                    let p = t.get_at(Some(ONION), path, Some(&cookies)).await;
                    assert!(p.status == 200 || !(path.contains(&id.to_string()) || *path == "/"), "{fe} {path}: {}", p.status);
                    if let Some(at) = p.body.to_lowercase().find(DOMAIN) {
                        let from = (0..=at.saturating_sub(90)).rev().find(|i| p.body.is_char_boundary(*i)).unwrap_or(0);
                        bad.push(format!("{fe} {path} {}: …{}", p.status, p.body[from..].chars().take(140).collect::<String>().replace('\n', " ")));
                    }
                }
            }
            let front = t.get_at(Some(ONION), "/rules", Some(&format!("frontend={fe}"))).await.body;
            let head = front.split("</title>").next().unwrap_or("").rsplit("<title>").next().unwrap_or("").to_string();
            assert!(head.contains(shown), "{fe}: {head}");
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));

        let page = t.get_at(Some(ONION), &item, Some(&user)).await.body;
        assert!(page.contains(ONION), "its links are .onion links");
        let clear = t.get_at(Some(DOMAIN), &item, Some(&user)).await.body;
        assert!(clear.contains(DOMAIN) && !clear.contains(shown), "nothing of it on the normal address");
        assert!(t.get_at(Some(DOMAIN), "/manifest.json", None).await.body.contains(DOMAIN));
        t.finish().await;
    }

    #[test]
    fn neutral_texts_and_links() {
        let full = format!("http://{ONION}");
        let n = Neutral { title: "T$1".into(), origin: full.clone(), full: "https://f0ck.me".into(), domain: "f0ck.me".into() };
        assert_eq!(n.url("https://f0ck.me/123?x=1"), format!("{full}/123?x=1"));
        assert_eq!(n.url("https://f0ck.me"), full);
        for other in ["https://f0ck.me.uk/1", "https://example.org/https://f0ck.me/1", "/123", ""] {
            assert_eq!(n.url(other), other);
        }
        assert_eq!(n.text("Welcome to F0ck.me, https://www.f0ck.me"), "Welcome to T$1, T$1");
        assert_eq!(Neutral { domain: String::new(), ..n }.text("as it is"), "as it is");
        // the same numbers as f0ckHostKey in f0ck-core.js
        assert_eq!(host_key(""), 0x811c_9dc5);
        assert_eq!(host_key("a"), 0xe40c_292c);
        assert_eq!(host_key("www.F0ck.me"), host_key("f0ck.me"));
    }

    /// The switch opens and closes the port of a running server.
    #[tokio::test]
    async fn the_switch_moves_the_port() {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let Some(t) = crate::testdb::open(|c| c["websrv"]["tor_port"] = free.into()).await else { return };
        let open = || async { tokio::net::TcpStream::connect(("127.0.0.1", free)).await.is_ok() };
        spawn(&t.st, axum::Router::new());
        for on in [true, false, true] {
            crate::site_config::save(&t.st, &[(ENABLED, json!(on))]).await.unwrap();
            let mut tries = 0;
            while open().await != on {
                tries += 1;
                assert!(tries < 100, "{on}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        t.finish().await;
    }
}
