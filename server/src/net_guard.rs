//! Outgoing-request guard against SSRF.
//!
//! External tools (curl, yt-dlp) fetch user-supplied URLs. They are pointed at a small in-process
//! HTTP proxy (`--proxy`, see [`curl_args`] / [`ytdlp_args`]) that resolves every hostname itself,
//! refuses private, loopback, link-local and other special-purpose addresses, and connects to the
//! exact address it checked. That covers redirects and DNS rebinding, which a check of the URL
//! text alone cannot. The proxy listens on 127.0.0.1 and requires a random per-process token.
//!
//! With `main.socks` set the tools still talk to the guard; it dials out through that proxy
//! ([`proxy_url_via`]). They never get the SOCKS address itself: ffmpeg, which yt-dlp starts for
//! streams, can't use SOCKS and would connect directly, past the proxy and every check.

use once_cell::sync::Lazy;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..=127).contains(&b)) // CGNAT
        || (a == 169 && b == 254) // link-local
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && (c == 0 || c == 2)) // IETF protocol assignments, TEST-NET-1
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // TEST-NET-3
}

fn private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return private_v4(v4);
    }
    let seg = ip.segments();
    // NAT64 64:ff9b::/96 and 64:ff9b:1::/48 embed an IPv4 address
    if seg[0] == 0x64 && seg[1] == 0xff9b {
        let v4 = Ipv4Addr::new((seg[6] >> 8) as u8, seg[6] as u8, (seg[7] >> 8) as u8, seg[7] as u8);
        return seg[2..6].iter().all(|s| *s == 0) && private_v4(v4) || seg[2] == 1;
    }
    // IPv4-compatible ::a.b.c.d
    if seg[..6].iter().all(|s| *s == 0) {
        return true;
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg[0] & 0xfe00) == 0xfc00 // unique local
        || (seg[0] & 0xffc0) == 0xfe80 // link-local
        || (seg[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
        || seg[0] == 0x2002 // 6to4 (embeds IPv4)
        || (seg[0] == 0x2001 && seg[1] == 0) // Teredo
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
        || seg[0] == 0x0100 && seg[1..4].iter().all(|s| *s == 0) // discard-only
}

/// Addresses outgoing requests must never reach.
pub fn is_private_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => private_v4(v4),
        IpAddr::V6(v6) => private_v6(v6),
    }
}

/// Syntactic check of a user-supplied URL: http(s) only, no local hostnames, no private IP literals.
/// Hostnames are checked again at connect time by the proxy.
pub fn validate_remote_url(raw: &str) -> Option<url::Url> {
    let u = url::Url::parse(raw.trim()).ok()?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    if !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    let blocked = match u.host()? {
        url::Host::Domain(d) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost") || d.ends_with(".local") || d.ends_with(".internal") || !d.contains('.')
        }
        url::Host::Ipv4(ip) => private_v4(ip),
        url::Host::Ipv6(ip) => private_v6(ip),
    };
    (!blocked).then_some(u)
}

/// Resolve `host:port` and return the first public address; `None` if the name resolves to any
/// private address (mixed answers are refused too) or doesn't resolve.
pub async fn resolve_public(host: &str, port: u16) -> Option<SocketAddr> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return (!is_private_address(ip)).then_some(SocketAddr::new(ip, port));
    }
    let addrs: Vec<SocketAddr> = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host, port))).await.ok()?.ok()?.collect();
    if addrs.is_empty() || addrs.iter().any(|a| is_private_address(a.ip())) {
        return None;
    }
    addrs.into_iter().next()
}

/// The proxy the guard dials out through (`main.socks`).
#[derive(Clone, Debug, PartialEq)]
pub struct Upstream {
    kind: UpstreamKind,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum UpstreamKind {
    Socks5,
    Http,
}

impl Upstream {
    /// `socks5://`, `socks5h://` or `http://`, with optional `user:password@`. `None`: not usable
    /// (another scheme, no host); nothing is fetched then.
    pub fn parse(raw: &str) -> Option<Upstream> {
        let u = url::Url::parse(raw.trim()).ok()?;
        let (kind, default_port) = match u.scheme() {
            "socks5" | "socks5h" => (UpstreamKind::Socks5, 1080),
            "http" => (UpstreamKind::Http, 8080),
            _ => return None,
        };
        let host = u.host_str().filter(|h| !h.is_empty())?.trim_start_matches('[').trim_end_matches(']').to_string();
        // Url drops a port that is the scheme's default (http://proxy:80)
        let port = u.port().unwrap_or(if raw.trim_end_matches('/').ends_with(":80") { 80 } else { default_port });
        let auth = (!u.username().is_empty())
            .then(|| (crate::util::decode_lossy(u.username()), crate::util::decode_lossy(u.password().unwrap_or(""))))
            .filter(|(user, pass)| user.len() <= 255 && pass.len() <= 255);
        Some(Upstream { kind, host, port, auth })
    }

    /// Looks like Tor (port 9050/9150 or a host named tor). Tor resolves names itself and refuses
    /// internal addresses. Any other proxy may reach a private network, so for those the name is
    /// resolved and checked here and the proxy only gets the address.
    pub fn is_tor(&self) -> bool {
        self.kind == UpstreamKind::Socks5 && (matches!(self.port, 9050 | 9150) || self.host.eq_ignore_ascii_case("tor"))
    }

    async fn dial(&self, host: &str, port: u16) -> anyhow::Result<TcpStream> {
        let mut s = TcpStream::connect((self.host.as_str(), self.port)).await?;
        match self.kind {
            UpstreamKind::Socks5 => self.socks5(&mut s, host, port).await?,
            UpstreamKind::Http => self.http_connect(&mut s, host, port).await?,
        }
        Ok(s)
    }

    /// RFC 1928 CONNECT, with RFC 1929 user/password when configured.
    async fn socks5(&self, s: &mut TcpStream, host: &str, port: u16) -> anyhow::Result<()> {
        s.write_all(if self.auth.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] }).await?;
        let mut r = [0u8; 2];
        s.read_exact(&mut r).await?;
        match (r, &self.auth) {
            ([5, 0], _) => {}
            ([5, 2], Some((user, pass))) => {
                let mut m = vec![1, user.len() as u8];
                m.extend_from_slice(user.as_bytes());
                m.push(pass.len() as u8);
                m.extend_from_slice(pass.as_bytes());
                s.write_all(&m).await?;
                s.read_exact(&mut r).await?;
                anyhow::ensure!(r[1] == 0, "the SOCKS proxy refused the login");
            }
            _ => anyhow::bail!("the SOCKS proxy offers no usable login method"),
        }
        let mut m = vec![5, 1, 0];
        match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                m.push(1);
                m.extend_from_slice(&ip.octets());
            }
            Ok(IpAddr::V6(ip)) => {
                m.push(4);
                m.extend_from_slice(&ip.octets());
            }
            Err(_) => {
                anyhow::ensure!(host.len() <= 255, "host name too long");
                m.extend_from_slice(&[3, host.len() as u8]);
                m.extend_from_slice(host.as_bytes());
            }
        }
        m.extend_from_slice(&port.to_be_bytes());
        s.write_all(&m).await?;
        let mut head = [0u8; 4];
        s.read_exact(&mut head).await?;
        anyhow::ensure!(head[0] == 5 && head[1] == 0, "the SOCKS proxy couldn't connect (code {})", head[1]);
        // The bound address isn't needed, but has to be read off the stream
        let len = match head[3] {
            1 => 4,
            4 => 16,
            3 => s.read_u8().await? as usize,
            t => anyhow::bail!("unexpected SOCKS address type {t}"),
        };
        s.read_exact(&mut vec![0u8; len + 2]).await?;
        Ok(())
    }

    async fn http_connect(&self, s: &mut TcpStream, host: &str, port: u16) -> anyhow::Result<()> {
        let target = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        let mut m = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if let Some((user, pass)) = &self.auth {
            use base64::Engine;
            m.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))));
        }
        m.push_str("\r\n");
        s.write_all(m.as_bytes()).await?;
        // Byte by byte: what follows the head already belongs to the target
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            anyhow::ensure!(head.len() < MAX_HEAD, "the HTTP proxy's answer is too long");
            head.push(s.read_u8().await?);
        }
        let status = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or("").to_string();
        anyhow::ensure!(status == "200", "the HTTP proxy answered {status}");
        Ok(())
    }
}

/// How the guard reaches the outside.
#[derive(Clone, Debug, PartialEq)]
enum Route {
    Direct,
    Via(Upstream),
    /// `main.socks` is set but unusable: refuse, rather than quietly connect without the proxy.
    Broken,
}

/// The upstreams handed out by [`proxy_url_via`], by the user name in their proxy URL (one, unless
/// `main.socks` is changed while running).
static UPSTREAMS: Lazy<RwLock<HashMap<String, Route>>> = Lazy::new(Default::default);

/// A name that can be handed to a proxy to resolve: not an IP address and not a local name.
fn is_public_name(host: &str) -> bool {
    validate_remote_url(&format!("http://{host}/")).is_some_and(|u| matches!(u.host(), Some(url::Host::Domain(_))))
}

enum Dial {
    Connected(TcpStream),
    /// A private address, or a name that doesn't resolve to public ones only.
    Refused,
}

/// Connect to `host:port` by `route`, never to a private address.
async fn dial(route: &Route, host: &str, port: u16) -> anyhow::Result<Dial> {
    match route {
        Route::Broken => anyhow::bail!("main.socks is not a usable proxy (socks5://, socks5h:// or http://)"),
        Route::Via(up) => {
            let target = if up.is_tor() && is_public_name(host) {
                host.trim_end_matches('.').to_string()
            } else {
                match resolve_public(host, port).await {
                    Some(addr) => addr.ip().to_string(),
                    None => return Ok(Dial::Refused),
                }
            };
            // Building a Tor circuit takes its time
            Ok(Dial::Connected(tokio::time::timeout(Duration::from_secs(60), up.dial(&target, port)).await??))
        }
        Route::Direct => match resolve_public(host, port).await {
            Some(addr) => Ok(Dial::Connected(tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(addr)).await??)),
            None => Ok(Dial::Refused),
        },
    }
}

struct Proxy {
    port: u16,
    token: String,
}

static PROXY: OnceLock<Proxy> = OnceLock::new();

/// Start the guard proxy (idempotent). Called at boot and by CLI commands that download.
pub async fn start() -> anyhow::Result<()> {
    if PROXY.get().is_some() {
        return Ok(());
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let token = crate::util::random_hex(16);
    if PROXY.set(Proxy { port, token: token.clone() }).is_err() {
        return Ok(());
    }
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { continue };
            let token = token.clone();
            tokio::spawn(async move {
                if let Err(e) = handle(sock, &token).await {
                    tracing::debug!("[NET GUARD] {e}");
                }
            });
        }
    });
    tracing::info!("[BOOT] outgoing request guard on 127.0.0.1:{port}");
    Ok(())
}

/// The user name in the proxy URL says how the guard connects: this one directly, others by [`UPSTREAMS`].
const USER_DIRECT: &str = "f0ckm";

/// The route for a `Proxy-Authorization` value; `None`: not one of ours.
fn authorize(value: &str, token: &str) -> Option<Route> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(value.strip_prefix("Basic ")?.trim()).ok()?;
    let (user, pass) = std::str::from_utf8(&raw).ok()?.split_once(':')?;
    if !crate::util::ct_eq(pass, token) {
        return None;
    }
    if user == USER_DIRECT { Some(Route::Direct) } else { UPSTREAMS.read().get(user).cloned() }
}

/// Proxy URL with credentials for external tools (`None` if the guard isn't running).
pub fn proxy_url() -> Option<String> {
    url_for(USER_DIRECT)
}

fn url_for(user: &str) -> Option<String> {
    PROXY.get().map(|p| format!("http://{user}:{}@127.0.0.1:{}", p.token, p.port))
}

/// Proxy URL for tools whose requests go out through `upstream` (`main.socks`; `None`: directly).
/// Without a running guard it's an unreachable proxy, so the tool fails instead of fetching unguarded.
pub fn proxy_url_via(upstream: Option<&str>) -> String {
    let url = match upstream {
        None => proxy_url(),
        Some(raw) => {
            let user = format!("{USER_DIRECT}-{}", &crate::util::sha256(raw)[..12]);
            if !UPSTREAMS.read().contains_key(&user) {
                UPSTREAMS.write().insert(user.clone(), Upstream::parse(raw).map_or(Route::Broken, Route::Via));
            }
            url_for(&user)
        }
    };
    url.unwrap_or_else(|| "http://127.0.0.1:9".into())
}

/// Arguments that make curl fetch through the guard. Refuses to run unguarded.
pub fn curl_args() -> Vec<String> {
    match proxy_url() {
        Some(p) => vec!["--proxy".into(), p, "--noproxy".into(), "".into()],
        // Unreachable proxy: curl fails instead of fetching unguarded.
        None => vec!["--proxy".into(), "http://127.0.0.1:9".into()],
    }
}

/// Arguments that make yt-dlp fetch through the guard.
pub fn ytdlp_args() -> Vec<String> {
    vec!["--proxy".into(), proxy_url().unwrap_or_else(|| "http://127.0.0.1:9".into())]
}

const MAX_HEAD: usize = 32 * 1024;

async fn reply(sock: &mut TcpStream, status: &str) {
    let _ = sock.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").as_bytes()).await;
}

fn split_host_port(hp: &str, default: u16) -> Option<(String, u16)> {
    if let Some(rest) = hp.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None => default,
        };
        return Some((h.to_string(), port));
    }
    match hp.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), p.parse().ok()?)),
        _ => Some((hp.to_string(), default)),
    }
}

/// [`dial`], with the refusal or failure already answered to the tool.
async fn connect(sock: &mut TcpStream, route: &Route, host: &str, port: u16) -> Option<TcpStream> {
    match dial(route, host, port).await {
        Ok(Dial::Connected(s)) => Some(s),
        Ok(Dial::Refused) => {
            tracing::warn!("[NET GUARD] blocked a connection to {host}:{port}");
            reply(sock, "403 Forbidden").await;
            None
        }
        Err(e) => {
            tracing::warn!("[NET GUARD] connecting to {host}:{port} failed: {e}");
            reply(sock, "502 Bad Gateway").await;
            None
        }
    }
}

async fn handle(mut sock: TcpStream, token: &str) -> anyhow::Result<()> {
    // Read the request head
    let mut buf = Vec::with_capacity(4096);
    let head_end = loop {
        let mut chunk = [0u8; 4096];
        let n = tokio::time::timeout(Duration::from_secs(30), sock.read(&mut chunk)).await??;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            reply(&mut sock, "431 Request Header Fields Too Large").await;
            return Ok(());
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let (method, target, version) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or("HTTP/1.1"));
    let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();

    let auth =
        headers.iter().filter_map(|h| h.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("proxy-authorization")).map_or("", |(_, v)| v.trim());
    let Some(route) = authorize(auth, token) else {
        reply(&mut sock, "407 Proxy Authentication Required").await;
        return Ok(());
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = split_host_port(target, 443) else {
            reply(&mut sock, "400 Bad Request").await;
            return Ok(());
        };
        let Some(mut upstream) = connect(&mut sock, &route, &host, port).await else { return Ok(()) };
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        if buf.len() > head_end {
            upstream.write_all(&buf[head_end..]).await?;
        }
        tokio::io::copy_bidirectional(&mut sock, &mut upstream).await?;
        return Ok(());
    }

    // Plain HTTP in absolute form: GET http://host/path HTTP/1.1
    let Ok(url) = url::Url::parse(target) else {
        reply(&mut sock, "400 Bad Request").await;
        return Ok(());
    };
    if url.scheme() != "http" {
        reply(&mut sock, "400 Bad Request").await;
        return Ok(());
    }
    let host = url.host_str().unwrap_or("").to_string();
    let port = url.port().unwrap_or(80);
    let Some(mut upstream) = connect(&mut sock, &route, &host, port).await else { return Ok(()) };
    let path = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let mut out = format!("{method} {path} {version}\r\n");
    for h in &headers {
        let name = h.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        if name.starts_with("proxy-") {
            continue;
        }
        out.push_str(h);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    upstream.write_all(out.as_bytes()).await?;
    if buf.len() > head_end {
        upstream.write_all(&buf[head_end..]).await?;
    }
    tokio::io::copy_bidirectional(&mut sock, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_ranges() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
        ] {
            assert!(is_private_address(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "192.0.78.9", "2606:4700::1111"] {
            assert!(!is_private_address(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn url_validation() {
        assert!(validate_remote_url("https://example.com/a.png").is_some());
        for bad in [
            "--exec=id",
            "file:///etc/passwd",
            "http://localhost:5454/",
            "http://127.0.0.1/",
            "http://10.1.2.3/",
            "http://[::1]/",
            "http://user:pw@example.com/",
            "http://intranet/",
            "gopher://example.com/",
        ] {
            assert!(validate_remote_url(bad).is_none(), "{bad}");
        }
    }

    /// One test: the guard is one per process and lives in the runtime of the test that started it.
    #[tokio::test]
    async fn running_guard() {
        start().await.unwrap();
        blocks_private_and_requires_token().await;
        tools_always_get_the_guard().await;
    }

    async fn blocks_private_and_requires_token() {
        let p = PROXY.get().unwrap();
        // Without credentials
        let mut s = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
        s.write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n").await.unwrap();
        let mut r = String::new();
        s.read_to_string(&mut r).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 407"), "{r}");
        // With credentials, to a private address
        use base64::Engine;
        let auth = base64::engine::general_purpose::STANDARD.encode(format!("f0ckm:{}", p.token));
        let mut s = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
        s.write_all(format!("CONNECT 127.0.0.1:5454 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n").as_bytes()).await.unwrap();
        let mut r = String::new();
        s.read_to_string(&mut r).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        let mut s = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
        s.write_all(format!("GET http://localhost:5454/ HTTP/1.1\r\nHost: localhost\r\nProxy-Authorization: Basic {auth}\r\n\r\n").as_bytes()).await.unwrap();
        let mut r = String::new();
        s.read_to_string(&mut r).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    }

    /// A SOCKS5 proxy that records the targets it's asked for and then plays the web server.
    async fn fake_socks(login: Option<(&'static str, &'static str)>) -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let n = {
                    s.read_u8().await.unwrap();
                    s.read_u8().await.unwrap()
                };
                s.read_exact(&mut vec![0u8; n as usize]).await.unwrap();
                if let Some((user, pass)) = login {
                    s.write_all(&[5, 2]).await.unwrap();
                    let mut got = Vec::new();
                    s.read_u8().await.unwrap();
                    for _ in 0..2 {
                        let mut b = vec![0u8; s.read_u8().await.unwrap() as usize];
                        s.read_exact(&mut b).await.unwrap();
                        got.push(String::from_utf8(b).unwrap());
                    }
                    assert_eq!(got, [user, pass]);
                    s.write_all(&[1, 0]).await.unwrap();
                } else {
                    s.write_all(&[5, 0]).await.unwrap();
                }
                let mut h = [0u8; 4];
                s.read_exact(&mut h).await.unwrap();
                let host = match h[3] {
                    1 => {
                        let mut b = [0u8; 4];
                        s.read_exact(&mut b).await.unwrap();
                        Ipv4Addr::from(b).to_string()
                    }
                    3 => {
                        let mut b = vec![0u8; s.read_u8().await.unwrap() as usize];
                        s.read_exact(&mut b).await.unwrap();
                        String::from_utf8(b).unwrap()
                    }
                    t => panic!("address type {t}"),
                };
                let port = s.read_u16().await.unwrap();
                s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                tx.send(format!("{host}:{port}")).unwrap();
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").await;
                let _ = s.shutdown().await;
            }
        });
        (port, rx)
    }

    async fn refused(route: &Route, host: &str) -> bool {
        matches!(dial(route, host, 80).await.unwrap(), Dial::Refused)
    }

    #[test]
    fn upstreams() {
        let u = Upstream::parse("socks5h://tor:9050").unwrap();
        assert!(u.is_tor() && u.auth.is_none());
        assert_eq!((u.host.as_str(), u.port), ("tor", 9050));
        let u = Upstream::parse("socks5://me:p%40ss@10.0.0.5:1081").unwrap();
        assert!(!u.is_tor());
        assert_eq!(u.auth, Some(("me".into(), "p@ss".into())));
        assert_eq!(Upstream::parse("http://proxy:80").unwrap().port, 80);
        assert_eq!(Upstream::parse("http://proxy:3128/").unwrap().port, 3128);
        for bad in ["socks4://h:1", "https://h:1", "nonsense", ""] {
            assert_eq!(Upstream::parse(bad), None, "{bad}");
        }
    }

    /// Private targets never reach the upstream proxy, whatever kind it is; Tor gets names, another
    /// proxy only addresses checked here.
    #[tokio::test]
    async fn upstream_never_sees_private_targets() {
        let (port, mut seen) = fake_socks(None).await;
        let mut tor = Upstream::parse(&format!("socks5h://127.0.0.1:{port}")).unwrap();
        let other = Route::Via(tor.clone());
        for host in ["127.0.0.1", "10.0.0.1", "169.254.169.254", "::1", "localhost", "localhost."] {
            assert!(refused(&other, host).await, "{host}");
        }
        assert!(matches!(dial(&other, "1.1.1.1", 443).await.unwrap(), Dial::Connected(_)));
        assert_eq!(seen.recv().await.unwrap(), "1.1.1.1:443");

        // the same proxy, taken for Tor: names go to it unresolved, private addresses and local names don't
        tor.host = "tor".into();
        assert!(tor.is_tor());
        for host in ["127.0.0.1", "192.168.0.1", "::1", "localhost", "db.internal"] {
            assert!(refused(&Route::Via(tor.clone()), host).await, "{host}");
        }
        assert!(is_public_name("example.com") && is_public_name("abcdef.onion"));
        assert!(!is_public_name("127.0.0.1") && !is_public_name("0x7f.1") && !is_public_name("2130706433") && !is_public_name("tor"));
        assert!(seen.try_recv().is_err(), "nothing else reached the proxy");
    }

    #[tokio::test]
    async fn socks_login_and_names() {
        let (port, mut seen) = fake_socks(Some(("me", "pw"))).await;
        let up = Upstream::parse(&format!("socks5h://me:pw@127.0.0.1:{port}")).unwrap();
        up.dial("abcdef.onion", 80).await.unwrap();
        assert_eq!(seen.recv().await.unwrap(), "abcdef.onion:80");
    }

    /// The tools get the guard's address, never the SOCKS proxy's, and an unusable `main.socks`
    /// doesn't turn into a direct connection.
    async fn tools_always_get_the_guard() {
        let (port, mut seen) = fake_socks(None).await;
        let url = proxy_url_via(Some(&format!("socks5h://127.0.0.1:{port}")));
        assert!(url.starts_with("http://f0ckm-") && !url.contains(&format!(":{port}")), "{url}");
        let get = async |proxy: &str, target: &str| {
            use base64::Engine;
            let u = url::Url::parse(proxy).unwrap();
            let auth = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", u.username(), u.password().unwrap()));
            let mut s = TcpStream::connect(("127.0.0.1", u.port().unwrap())).await.unwrap();
            s.write_all(format!("GET {target} HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            let mut r = String::new();
            let _ = s.read_to_string(&mut r).await;
            r
        };
        assert!(get(&url, "http://1.1.1.1/x").await.ends_with("hi"));
        assert_eq!(seen.recv().await.unwrap(), "1.1.1.1:80");
        assert!(get(&url, "http://127.0.0.1:5454/").await.starts_with("HTTP/1.1 403"));
        assert!(get(&proxy_url_via(Some("socks4://127.0.0.1:1")), "http://1.1.1.1/x").await.starts_with("HTTP/1.1 502"));
        assert!(get(&url.replace("f0ckm-", "other-"), "http://1.1.1.1/x").await.starts_with("HTTP/1.1 407"));
        assert!(seen.try_recv().is_err());
    }
}
