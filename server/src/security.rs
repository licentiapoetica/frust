//! IP hashing, login rate limiting, IP/fingerprint bans (port of src/inc/security.mjs).

use crate::config::Config;
use crate::db::{Row, RowExt};
use crate::http::Req;
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

const RATE_LIMIT_WINDOW_MINUTES: i64 = 600;
const MAX_ATTEMPTS: i64 = 5;
/// Failed logins / registrations from one IP (within the rate-limit window) after which a captcha
/// is required, and a harder one than usual (see `cap::challenge`).
pub const CAPTCHA_AFTER_FAILURES: i64 = MAX_ATTEMPTS;
/// Hard lockout for login / register while the captcha is on: past the captcha step the captcha
/// slows guessing down, so the lockout comes later than the `MAX_ATTEMPTS` used without one.
const LOCKOUT_WITH_CAPTCHA: i64 = 30;

pub struct IpHashSecrets {
    pub current: String,
    pub legacy: Vec<String>,
    pub source: &'static str,
}

pub fn ip_hash_secrets(cfg: &Config) -> IpHashSecrets {
    let env = std::env::var("IP_HASH_SECRET").unwrap_or_default();
    let dedicated = if !env.is_empty() { env.clone() } else { cfg.str_or("main.ip_hash_secret", "").to_string() };
    let invite = cfg.str_or("main.invite_secret", "").to_string();
    let current = if !dedicated.is_empty() { dedicated.clone() } else { invite.clone() };
    let mut legacy: Vec<String> = match cfg.get("main.ip_hash_legacy_secrets") {
        Value::Array(a) => a.iter().filter_map(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        _ => vec![],
    };
    if !dedicated.is_empty() && !invite.is_empty() && !legacy.contains(&invite) {
        legacy.push(invite);
    }
    legacy.retain(|s| *s != current);
    let source = if !env.is_empty() {
        "env IP_HASH_SECRET"
    } else if cfg.truthy("main.ip_hash_secret") {
        "config main.ip_hash_secret"
    } else {
        "config main.invite_secret (shared, set IP_HASH_SECRET)"
    };
    IpHashSecrets { current, legacy, source }
}

/// The value in config_example.yaml, known to everybody.
const EXAMPLE_SECRET: &str = "YOUR_SECRET_HERE";
/// Shortest secret taken (random letters and digits: some 95 bits).
const MIN_SECRET: usize = 16;

/// Why the IP hash secret protects nothing, if so: whoever knows or guesses it finds the address behind
/// every hash by trying all of them.
pub fn weak_secret(cfg: &Config) -> Option<String> {
    let s = ip_hash_secrets(cfg);
    let what = if s.current.is_empty() {
        "is not set".to_string()
    } else if s.current == EXAMPLE_SECRET {
        format!("is still the public example value ({})", s.source)
    } else if s.current.chars().count() < MIN_SECRET {
        format!("is shorter than {MIN_SECRET} characters ({})", s.source)
    } else {
        return None;
    };
    Some(format!(
        "The secret for hashing IP addresses {what}. Set IP_HASH_SECRET in .env to the output of `openssl rand -hex 32`, \
         and add the old secret, if there was one, to main.ip_hash_legacy_secrets in config.yaml, so that existing IP bans keep working."
    ))
}

/// HMAC-SHA256 of an IP with the current secret. Panics without a secret, like the original
/// (refusing to fall back to a predictable salt).
pub fn hash_ip_with(ip: &str, secret: &str) -> String {
    if ip.is_empty() {
        return "unknown".into();
    }
    if secret.is_empty() {
        panic!("[FATAL] No IP hash secret configured. Set IP_HASH_SECRET (env) or main.ip_hash_secret. Refusing to use a predictable fallback salt.");
    }
    crate::util::hmac_sha256_hex(secret.as_bytes(), ip.as_bytes())
}

pub fn hash_ip(cfg: &Config, ip: &str) -> String {
    hash_ip_with(ip, &ip_hash_secrets(cfg).current)
}

pub fn hash_ip_candidates(cfg: &Config, ip: &str) -> Vec<String> {
    if ip.is_empty() {
        return vec![];
    }
    let s = ip_hash_secrets(cfg);
    std::iter::once(s.current).chain(s.legacy).filter(|x| !x.is_empty()).map(|sec| hash_ip_with(ip, &sec)).collect()
}

/// Key for per-client rate limits: the IPv4 address, or the /64 of an IPv6 address (one client
/// usually gets a whole /64 and can pick a fresh address from it for every request).
pub fn rate_key(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            // Tor circuits (crate::tor_listener) all share one /64: each one is its own visitor
            if crate::tor_listener::is_circuit_addr(v6) {
                return v6.to_string();
            }
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        _ => ip.to_string(),
    }
}

/// The IP under which attempts are counted and stored (`login_attempts`): hashed, a whole IPv6 /64 as
/// one client (see [`rate_key`]).
fn attempt_hash(cfg: &Config, ip: &str) -> String {
    hash_ip(cfg, &rate_key(ip))
}

/// The network of an address as it is stored with attempts and bans: hashed, with the size of the
/// range (`<hash>/24`, IPv6 `<hash>/48`), so subnets can be listed and banned without keeping
/// addresses. `None`: this machine and Tor circuits, whose "neighbours" are everyone else.
fn subnet_of(ip: &str) -> Option<(String, u8)> {
    let addr = plain_addr(ip)?;
    if addr.is_loopback() || matches!(addr, std::net::IpAddr::V6(v6) if crate::tor_listener::is_circuit_addr(v6)) {
        return None;
    }
    let prefix = if addr.is_ipv4() { 24 } else { 48 };
    Some((format!("{}/{prefix}", mask(addr, prefix)), prefix))
}

/// The network of an address (/24, IPv6 /48); `None` as in [`subnet_of`].
pub fn network(ip: &str) -> Option<String> {
    subnet_of(ip).map(|(net, _)| net)
}

pub fn subnet_hash(cfg: &Config, ip: &str) -> Option<String> {
    subnet_of(ip).map(|(net, prefix)| format!("{}/{prefix}", hash_ip(cfg, &net)))
}

/// Is this a hashed subnet ([`subnet_hash`])?
pub fn is_subnet_hash(s: &str) -> bool {
    s.split_once('/').is_some_and(|(h, p)| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) && matches!(p, "24" | "48"))
}

/// Every hash a ban on this visitor may be stored as: the address, the network its attempts are
/// counted under (IPv6, see [`rate_key`]), its subnet.
pub fn ban_hashes(cfg: &Config, ip: &str) -> Vec<String> {
    let mut all = hash_ip_candidates(cfg, ip);
    let key = rate_key(ip);
    if key != ip {
        all.extend(hash_ip_candidates(cfg, &key));
    }
    if let Some((net, prefix)) = subnet_of(ip) {
        all.extend(hash_ip_candidates(cfg, &net).into_iter().map(|h| format!("{h}/{prefix}")));
    }
    all
}

/// An address range that can be banned: `198.51.100.0/24`, `2001:db8:1::/48`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet {
    net: std::net::IpAddr,
    prefix: u8,
}

impl Subnet {
    /// Biggest ranges taken (a slip like `/1` would lock out half the internet)
    const MIN_V4: u8 = 8;
    const MIN_V6: u8 = 16;
    /// The same for moderators: a provider's block, not a whole provider
    const MOD_MIN_V4: u8 = 16;
    const MOD_MIN_V6: u8 = 32;

    /// `None`: not written as a range. Bits past the prefix are dropped (`198.51.100.7/24`).
    pub fn parse(s: &str) -> Option<Result<Subnet, String>> {
        let (addr, prefix) = s.trim().split_once('/')?;
        let invalid = || format!("\"{}\" is not an address range like 198.51.100.0/24 or 2001:db8:1::/48", s.trim());
        let (Ok(addr), Ok(prefix)) = (addr.trim().parse::<std::net::IpAddr>(), prefix.trim().parse::<u8>()) else { return Some(Err(invalid())) };
        let (max, min) = if addr.is_ipv4() { (32, Self::MIN_V4) } else { (128, Self::MIN_V6) };
        if prefix > max {
            return Some(Err(invalid()));
        }
        if prefix < min {
            return Some(Err(format!("This range is too big: the biggest one is /{min}")));
        }
        Some(Ok(Subnet { net: mask(addr, prefix), prefix }))
    }

    /// Why a moderator (no admin) can't ban this range, if so.
    pub fn too_big_for_mods(&self) -> Option<String> {
        let min = if self.net.is_ipv4() { Self::MOD_MIN_V4 } else { Self::MOD_MIN_V6 };
        (self.prefix < min).then(|| format!("This range is too big: the biggest one moderators can ban is /{min}"))
    }

    /// The range is one address.
    pub fn single(&self) -> Option<std::net::IpAddr> {
        (self.prefix == if self.net.is_ipv4() { 32 } else { 128 }).then_some(self.net)
    }

    pub fn contains(&self, ip: &str) -> bool {
        plain_addr(ip).is_some_and(|a| a.is_ipv4() == self.net.is_ipv4() && mask(a, self.prefix) == self.net)
    }
}

impl std::fmt::Display for Subnet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.net, self.prefix)
    }
}

fn mask(ip: std::net::IpAddr, prefix: u8) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V4(a) => std::net::Ipv4Addr::from_bits(a.to_bits() & u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)).into(),
        std::net::IpAddr::V6(a) => std::net::Ipv6Addr::from_bits(a.to_bits() & u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0)).into(),
    }
}

/// The address, an IPv4 one written as IPv6 (`::ffff:198.51.100.7`) as IPv4.
pub fn plain_addr(ip: &str) -> Option<std::net::IpAddr> {
    ip.trim().parse::<std::net::IpAddr>().ok().map(|a| a.to_canonical())
}

/// Whether `ip` (an address, or the hash of one as it is stored) is the visitor's own: nobody locks
/// themselves out with a ban.
pub fn is_own_ip(cfg: &Config, req: &crate::http::Req, ip: &str) -> bool {
    let own = req.real_ip();
    match plain_addr(ip) {
        Some(a) => plain_addr(&own) == Some(a),
        None => ban_hashes(cfg, &own).iter().any(|h| h.eq_ignore_ascii_case(ip.trim())),
    }
}

/// The form in which an IP may be stored: `None` when logging is off, hashed or raw otherwise.
pub fn storable_ip(cfg: &Config, ip: &str) -> Option<String> {
    if !cfg.truthy("websrv.log_user_ips") || ip.is_empty() || ip == "unknown" {
        return None;
    }
    Some(if crate::settings::hash_user_ips(cfg) { hash_ip(cfg, ip) } else { ip.to_string() })
}

/// An address as the ban list and the audit log keep it: with hashing on the hash, also of one that was
/// typed in or stored before hashing was on. A range and what is a hash already stay as they are.
pub fn kept_ip(cfg: &Config, ip: &str) -> String {
    match plain_addr(ip) {
        Some(a) if crate::settings::hash_user_ips(cfg) => hash_ip(cfg, &a.to_string()),
        _ => ip.to_string(),
    }
}

fn window(kind: &str) -> (i64, i64, bool) {
    match kind {
        "password_reset_request" => (1440, 1, false),
        "password_reset_execution" => (60, 5, false),
        "session_password" => (1440, 5, true),
        crate::devices::MAIL_KIND => (1440, crate::devices::MAILS_PER_DAY, false),
        _ => (RATE_LIMIT_WINDOW_MINUTES, MAX_ATTEMPTS, true),
    }
}

/// One of the limits on `login_attempts`, as /admin/logins shows and lifts it.
pub struct LockRule {
    pub kind: &'static str,
    /// Counted per address (`ip_hash`) or per account name (`username`).
    pub column: &'static str,
    /// Attempts from which it applies.
    pub from: i64,
    /// Attempts from which the visitor is refused; `None`: they only get a captcha.
    pub locked: Option<i64>,
    pub minutes: i64,
    pub only_failures: bool,
}

/// Every limit that outlives its request ([`is_rate_limited`], [`auth_gate`], the reset requests per
/// account). `session_password` isn't one: it ends the session instead.
pub fn lock_rules(cfg: &Config) -> Vec<LockRule> {
    let captcha = |place| crate::cap::kind(cfg, place, None) != crate::cap::Kind::Off;
    let (login_captcha, register_captcha) = (captcha(crate::cap::Place::Login), captcha(crate::cap::Place::Register));
    let rule = |kind: &'static str, column: &'static str, from: i64, locked: Option<i64>| {
        let (minutes, _, only_failures) = window(kind);
        LockRule { kind, column, from, locked, minutes, only_failures }
    };
    let max = |kind: &str| window(kind).1;
    let lockout = |captcha: bool| if captcha { LOCKOUT_WITH_CAPTCHA } else { MAX_ATTEMPTS };
    let account_resets = crate::routes::register::RESET_REQUESTS_PER_ACCOUNT;
    let mut rules = vec![
        rule("login", "ip_hash", MAX_ATTEMPTS, Some(lockout(login_captcha))),
        rule("register", "ip_hash", MAX_ATTEMPTS, Some(lockout(register_captcha))),
        rule("admin_confirm", "ip_hash", max("admin_confirm"), Some(max("admin_confirm"))),
        rule("admin_confirm", "username", max("admin_confirm"), Some(max("admin_confirm"))),
        rule("password_reset_request", "ip_hash", max("password_reset_request"), Some(max("password_reset_request"))),
        rule("password_reset_request", "username", account_resets, Some(account_resets)),
        rule("password_reset_execution", "ip_hash", max("password_reset_execution"), Some(max("password_reset_execution"))),
        // (recorded before it is counted, so the next try is one more than what is stored)
        rule("board_delete", "ip_hash", max("board_delete") - 1, Some(max("board_delete") - 1)),
    ];
    if login_captcha {
        rules.push(rule("login", "username", CAPTCHA_AFTER_FAILURES, None));
    }
    rules
}

/// What an address and its subnet may be stored as in `login_attempts` (with older secrets too).
/// `None`: not an address.
pub fn attempt_hashes(cfg: &Config, ip: &str) -> Option<Vec<String>> {
    // (an IPv6 network as rate_key writes it: 2001:db8:1:2::/64)
    let addr = plain_addr(ip.trim().trim_end_matches("/64"))?;
    Some(ban_hashes(cfg, &addr.to_string()))
}

/// Longest account name stored with an attempt (an email address has at most 254 characters).
const ATTEMPT_NAME_MAX: usize = 254;

/// The account name an attempt is counted under. Trimmed and capped, so padding neither gives the
/// same account a fresh counter nor makes the row too big for its index, which would leave the
/// attempt uncounted.
fn attempt_name(username: Option<&str>) -> Option<String> {
    let name: String = username?.trim().to_lowercase().chars().filter(|c| *c != '\0').take(ATTEMPT_NAME_MAX).collect();
    (!name.is_empty()).then_some(name)
}

async fn count_attempts(st: &AppState, col: &str, value: &str, kind: &str) -> i64 {
    let (minutes, _, only_failures) = window(kind);
    let start = chrono::Utc::now() - chrono::Duration::minutes(minutes);
    let mut q = sql!("select count(*) as count from login_attempts where ");
    q.push(col).push(" = ").bind(value).push(" and type = ").bind(kind);
    if only_failures {
        q.push(" and success = false");
    }
    q.push(" and attempted_at > ").bind(start);
    q.fetch_scalar::<i64, _>(&st.db).await.ok().flatten().unwrap_or(0)
}

pub async fn record_attempt(st: &AppState, ip: &str, username: Option<&str>, kind: &str, success: bool) {
    let cfg = st.cfg();
    let ip_hash = attempt_hash(&cfg, ip);
    let uname = attempt_name(username);
    if let Err(e) = sql!(
        "insert into login_attempts (ip_hash, subnet, username, type, success) values (",
        ip_hash.clone(),
        ", ",
        subnet_hash(&cfg, ip),
        ", ",
        uname.clone(),
        ", ",
        kind,
        ", ",
        success,
        ")"
    )
    .execute(&st.db)
    .await
    {
        tracing::error!("[SECURITY] Failed to record {kind} attempt: {e}");
    }
    if !success {
        log_failed_attempt(st, ip, username, kind).await;
    }
}

/// Warn about a failed `kind` attempt (already recorded) with the IP's count.
pub async fn log_failed_attempt(st: &AppState, ip: &str, username: Option<&str>, kind: &str) {
    let ip_hash = attempt_hash(&st.cfg(), ip);
    let (_, max, _) = window(kind);
    let count = count_attempts(st, "ip_hash", &ip_hash, kind).await;
    tracing::warn!(
        "[SECURITY] Failed {kind} attempt: user={}, ip_hash={ip_hash}, ip_banned={} ({count}/{max})",
        attempt_name(username).unwrap_or_default(),
        count >= max
    );
}

/// Forget failed attempts at `username`. With `ip`, only the ones from that IP: a successful login
/// clears its own typos, never the IP's failures at other accounts (logging into an own account
/// between guesses at someone else's would otherwise reset the IP's count every time).
pub async fn clear_attempts(st: &AppState, ip: Option<&str>, username: &str) {
    let cfg = st.cfg();
    let mut q = sql!("delete from login_attempts where username = ", attempt_name(Some(username)));
    if let Some(ip) = ip {
        q.push(" and ip_hash = ").bind(attempt_hash(&cfg, ip));
    }
    if let Err(e) = q.execute(&st.db).await {
        tracing::error!("[SECURITY] Failed to clear attempts: {e}");
    }
}

/// Record a `kind` attempt as failed *before* checking it, so parallel requests see each other in
/// their counts (counting first and recording after the check let a burst of guesses all pass as
/// "under the limit"). [`settle_attempt`] turns it into a success or takes it back. `None`: it couldn't
/// be recorded, so the caller must refuse, or guesses would go uncounted.
pub async fn begin_attempt(st: &AppState, ip: &str, username: Option<&str>, kind: &str) -> Option<i64> {
    let cfg = st.cfg();
    let uname = attempt_name(username);
    let q = sql!(
        "insert into login_attempts (ip_hash, subnet, username, type, success) values (",
        attempt_hash(&cfg, ip),
        ", ",
        subnet_hash(&cfg, ip),
        ", ",
        uname,
        ", ",
        kind,
        ", false) returning id"
    );
    match q.fetch_scalar::<i32, _>(&st.db).await {
        Ok(id) => id.map(i64::from),
        Err(e) => {
            tracing::error!("[SECURITY] Failed to record {kind} attempt: {e}");
            None
        }
    }
}

/// At most one `kind` per `seconds` for an author (`who`) and, with `per_ip`, their address: records
/// this one and returns its id for [`settle_attempt`] (withdraw it when it came to nothing), or the
/// seconds left to wait. Recorded first, then compared with the earlier ones, so requests sent
/// together can't all pass.
pub async fn cooldown(st: &AppState, ip: &str, who: &str, kind: &str, seconds: i64, per_ip: bool) -> anyhow::Result<Result<i64, i64>> {
    let hash = attempt_hash(&st.cfg(), ip);
    let id: i32 = sql!("insert into login_attempts (ip_hash, username, type, success) values (", hash.clone(), ", ", who, ", ", kind, ", true) returning id")
        .fetch_scalar(&st.db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("insert returned nothing"))?;
    let mut q = sql!(
        "select ceil(",
        seconds as f64,
        " - extract(epoch from now() - max(attempted_at)))::bigint from login_attempts where type = ",
        kind,
        " and id < ",
        id
    );
    q.push(" and attempted_at > now() - ").bind(seconds as f64).push(" * interval '1 second' and (username = ").bind(who);
    if per_ip {
        q.push(" or ip_hash = ").bind(hash);
    }
    q.push(")");
    // (max() of nothing is one row with NULL)
    let wait: Option<Option<i64>> = q.fetch_scalar(&st.db).await?;
    if let Some(left) = wait.flatten() {
        settle_attempt(st, Some(id.into()), Settle::Withdraw).await;
        return Ok(Err(left.max(1)));
    }
    Ok(Ok(id.into()))
}

/// Counts a `kind` of this address, unless there were `max` of them within the last `seconds`
/// (`None`). Recorded first, then counted, so requests sent together can't all pass. Returns its
/// id for [`settle_attempt`].
pub async fn at_most(st: &AppState, ip: &str, kind: &str, max: i64, seconds: i64) -> anyhow::Result<Option<i64>> {
    let hash = attempt_hash(&st.cfg(), ip);
    let id: i32 = sql!("insert into login_attempts (ip_hash, type, success) values (", hash.clone(), ", ", kind, ", true) returning id")
        .fetch_scalar(&st.db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("insert returned nothing"))?;
    let mut q = sql!("select count(*) from login_attempts where type = ", kind, " and ip_hash = ", hash, " and id <= ", id);
    q.push(" and attempted_at > now() - ").bind(seconds as f64).push(" * interval '1 second'");
    if q.fetch_scalar::<i64, _>(&st.db).await?.unwrap_or(0) > max {
        settle_attempt(st, Some(id.into()), Settle::Withdraw).await;
        return Ok(None);
    }
    Ok(Some(id.into()))
}

/// Notes a `kind` for this address ([`count_recent`], [`take_one`]).
pub async fn remember(st: &AppState, ip: &str, kind: &str) -> anyhow::Result<()> {
    sql!("insert into login_attempts (ip_hash, type, success) values (", attempt_hash(&st.cfg(), ip), ", ", kind, ", true)").execute(&st.db).await?;
    Ok(())
}

/// How many `kind`s of this address there were within the last `seconds`.
pub async fn count_recent(st: &AppState, ip: &str, kind: &str, seconds: i64) -> anyhow::Result<i64> {
    let mut q = sql!("select count(*) from login_attempts where type = ", kind, " and ip_hash = ", attempt_hash(&st.cfg(), ip));
    q.push(" and attempted_at > now() - ").bind(seconds as f64).push(" * interval '1 second'");
    Ok(q.fetch_scalar::<i64, _>(&st.db).await?.unwrap_or(0))
}

/// How many seconds ago this address's `kind`s of the last `seconds` were, latest first.
pub async fn recent_ages(st: &AppState, ip: &str, kind: &str, seconds: i64) -> anyhow::Result<Vec<i64>> {
    let mut q = sql!(
        "select floor(extract(epoch from now() - attempted_at))::bigint as age from login_attempts where type = ",
        kind,
        " and ip_hash = ",
        attempt_hash(&st.cfg(), ip)
    );
    q.push(" and attempted_at > now() - ").bind(seconds as f64).push(" * interval '1 second' order by attempted_at desc, id desc");
    Ok(q.fetch_all(&st.db).await?.iter().filter_map(|r| r.i64("age")).collect())
}

/// Takes back every [`remember`]ed `kind` of this address.
pub async fn forget(st: &AppState, ip: &str, kind: &str) -> anyhow::Result<()> {
    sql!("delete from login_attempts where type = ", kind, " and ip_hash = ", attempt_hash(&st.cfg(), ip)).execute(&st.db).await?;
    Ok(())
}

/// Takes back one [`remember`]ed `kind` of the last `seconds`; false when there is none left.
pub async fn take_one(st: &AppState, ip: &str, kind: &str, seconds: i64) -> anyhow::Result<bool> {
    let mut q =
        sql!("delete from login_attempts where id = (select id from login_attempts where type = ", kind, " and ip_hash = ", attempt_hash(&st.cfg(), ip));
    q.push(" and attempted_at > now() - ").bind(seconds as f64).push(" * interval '1 second' order by id limit 1 for update skip locked)");
    Ok(q.execute(&st.db).await? > 0)
}

pub enum Settle {
    /// The attempt succeeded.
    Success,
    /// The attempt never got to the check (missing captcha, lockout): don't count it.
    Withdraw,
}

pub async fn settle_attempt(st: &AppState, id: Option<i64>, how: Settle) {
    let Some(id) = id.and_then(|i| i32::try_from(i).ok()) else { return };
    let q = match how {
        Settle::Success => sql!("update login_attempts set success = true where id = ", id),
        Settle::Withdraw => sql!("delete from login_attempts where id = ", id),
    };
    if let Err(e) = q.execute(&st.db).await {
        tracing::error!("[SECURITY] Failed to settle attempt: {e}");
    }
}

/// `kind` attempts at one account (any IP) within the kind's window: failed ones for login and
/// register, all of them for the password-reset kinds.
pub async fn failed_attempts_for_user(st: &AppState, username: &str, kind: &str) -> i64 {
    match attempt_name(Some(username)) {
        Some(name) => count_attempts(st, "username", &name, kind).await,
        None => 0,
    }
}

pub async fn is_rate_limited(st: &AppState, ip: &str, username: Option<&str>, kind: &str) -> bool {
    let cfg = st.cfg();
    let ip_hash = attempt_hash(&cfg, ip);
    let (_, max, _) = window(kind);
    let ip_count = count_attempts(st, "ip_hash", &ip_hash, kind).await;
    if ip_count >= max {
        tracing::warn!("[SECURITY] Rate limit hit for {kind}: ip_hash={ip_hash}, attempts={ip_count}/{max}");
        return true;
    }
    if let Some(u) = attempt_name(username) {
        let c = count_attempts(st, "username", &u, kind).await;
        if c >= max {
            tracing::warn!("[SECURITY] Rate limit hit for {kind}: user={u}, attempts={c}/{max}");
            return true;
        }
    }
    false
}

/// Failed `kind` attempts from this IP within the rate-limit window.
pub async fn failed_attempts(st: &AppState, ip: &str, kind: &str) -> i64 {
    let ip_hash = attempt_hash(&st.cfg(), ip);
    count_attempts(st, "ip_hash", &ip_hash, kind).await
}

/// This IP failed login or registration often enough to get the harder captcha.
pub async fn needs_hard_captcha(st: &AppState, ip: &str) -> bool {
    for kind in ["login", "register"] {
        if failed_attempts(st, ip, kind).await >= CAPTCHA_AFTER_FAILURES {
            return true;
        }
    }
    false
}

/// The current password, asked again inside a session (new password, email, API key, ...). `Err`:
/// the message and status. Counted per session, before the check, so requests sent together can't
/// slip past; after a few wrong ones the session is over: whoever has a stolen one can't guess on,
/// and the account's owner isn't locked out anywhere else.
pub async fn check_session_password(st: &AppState, req: &Req, given: Option<String>, hash: String) -> Result<(), (&'static str, u16)> {
    const KIND: &str = "session_password";
    const OVER: (&str, u16) = ("Too many wrong passwords. You have been logged out.", 401);
    let Some(given) = given.filter(|p| !p.is_empty()) else { return Err(("Current password is required", 400)) };
    let key = format!("session:{}", req.session().map(|s| s.sess_id).unwrap_or(0));
    if begin_attempt(st, &req.real_ip(), Some(&key), KIND).await.is_none() {
        return Err(("Please try again later", 500));
    }
    let (_, max, _) = window(KIND);
    let tries = failed_attempts_for_user(st, &key, KIND).await;
    if tries <= max && crate::util::verify_password(given, hash).await {
        clear_attempts(st, None, &key).await;
        return Ok(());
    }
    log_failed_attempt(st, &req.real_ip(), Some(&key), KIND).await;
    if tries >= max {
        if let Err(e) = crate::auth::destroy_session(st, req).await {
            tracing::error!("[SECURITY] Failed to end {key} after {tries} wrong passwords: {e:#}");
        }
        return Err(OVER);
    }
    // Slows down guessing
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    Err(("Incorrect current password", 401))
}

pub enum AuthGate {
    /// Too many failures: refuse outright.
    Locked,
    /// Go ahead; `captcha`: a (hard) captcha must be solved first.
    Open { captcha: bool, failures: i64 },
}

/// Rate limit for login / register (`kind`) from this IP. `captcha_on`: Cap is required for this
/// request (`cap::enabled`). Without a captcha the old lockout after `MAX_ATTEMPTS` failures stays.
/// `pending`: this request's own attempt, already recorded by [`begin_attempt`] (not counted).
pub async fn auth_gate(st: &AppState, ip: &str, kind: &str, captcha_on: bool, pending: bool) -> AuthGate {
    let failures = (failed_attempts(st, ip, kind).await - i64::from(pending)).max(0);
    let lockout = if captcha_on { LOCKOUT_WITH_CAPTCHA } else { MAX_ATTEMPTS };
    if failures >= lockout {
        tracing::warn!("[SECURITY] Rate limit hit for {kind}: ip_hash={}, attempts={failures}/{lockout}", attempt_hash(&st.cfg(), ip));
        return AuthGate::Locked;
    }
    AuthGate::Open { captcha: captcha_on && failures >= CAPTCHA_AFTER_FAILURES, failures }
}

pub async fn log_user_ip(st: &AppState, user_id: i64, ip: &str) {
    let cfg = st.cfg();
    let Some(ip) = storable_ip(&cfg, ip) else { return };
    if user_id == 0 {
        return;
    }
    if let Err(e) = sql!("insert into user_ips (user_id, ip) values (", user_id as i32, ", ", ip, ") on conflict (user_id, ip) do update set last_seen = now()")
        .execute(&st.db)
        .await
    {
        tracing::error!("[SECURITY] Failed to log user IP: {e}");
    }
}

pub async fn is_ip_banned(st: &AppState, ip: &str) -> Option<Row> {
    if ip.is_empty() || ip == "unknown" {
        return None;
    }
    let cfg = st.cfg();
    if cfg.development() && ip == "127.0.0.1" && !cfg.truthy("test_ban_localhost") {
        return None;
    }
    // Ranges are compared with the address itself: they work with hashed IPs too
    let hashes = ban_hashes(&cfg, ip);
    sql!(
        "select id, ip, ip_hash, reason, created_at as since, expires_at as expires from banned_ips where (ip = ",
        ip,
        " or ip = any(",
        hashes.clone(),
        ") or ip_hash = any(",
        hashes,
        ") or ip_hash = ",
        ip,
        " or subnet >>= ",
        plain_addr(ip).map(|a| a.to_string()),
        "::text::inet) and (expires_at is null or expires_at > now()) limit 1"
    )
    .fetch_optional(&st.db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("[SECURITY] Error checking isIpBanned: {e}");
        None
    })
}

/// Whether an API key is used from a banned address (`s`: the key's account). Like the check of a
/// session (app.rs): not for admins.
pub async fn api_key_ip_banned(st: &AppState, req: &Req, s: &crate::session::Session) -> bool {
    !s.admin && is_ip_banned(st, &req.real_ip()).await.is_some()
}

pub async fn is_fingerprint_banned(st: &AppState, fp: &str) -> Option<Row> {
    if fp.is_empty() {
        return None;
    }
    sql!(
        "select id, fingerprint, reason, expires_at as expires, banned_by from banned_fingerprints where fingerprint = ",
        fp,
        " and (expires_at is null or expires_at > now()) limit 1"
    )
    .fetch_optional(&st.db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("[SECURITY] Error checking isFingerprintBanned: {e}");
        None
    })
}

pub async fn is_hardware_banned(st: &AppState, hw: &str) -> Option<Row> {
    if hw.is_empty() {
        return None;
    }
    sql!(
        "select id, hw_fingerprint, reason, expires_at as expires, banned_by from banned_hardware_fingerprints where hw_fingerprint = ",
        hw,
        " and (expires_at is null or expires_at > now()) limit 1"
    )
    .fetch_optional(&st.db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("[SECURITY] Error checking isHardwareBanned: {e}");
        None
    })
}

pub struct AnonBan {
    pub user_id: Option<i64>,
    pub fingerprint: Option<String>,
    pub hw_fingerprint: Option<String>,
    pub banned_by: Option<i64>,
    pub reason: String,
    /// ISO timestamp or None for permanent
    pub expires: Option<chrono::DateTime<chrono::Utc>>,
    pub ban_ips: bool,
    pub ban_hardware: bool,
}

async fn first_str(st: &AppState, q: crate::db::Sql, col: &str) -> Option<String> {
    q.fetch_optional(&st.db).await.ok().flatten().and_then(|r| r.str(col).map(str::to_string))
}

/// Ban an anonymous identity with its fingerprints and associated IPs.
pub async fn ban_anonymous_user(st: &AppState, b: AnonBan) -> anyhow::Result<Value> {
    let cfg = st.cfg();
    let mut user_id = b.user_id;
    let mut fp = b.fingerprint.clone();
    let mut hw = b.hw_fingerprint.clone();
    let banned_by = b.banned_by.map(|v| v as i32);
    let expires: crate::db::Bind = b.expires.into();

    // Everybody who posts without an account shares one: banning it would ban all their addresses
    let guests = crate::guest::account_id(st).await?;
    if fp.as_deref() == Some(crate::guest::FINGERPRINT) || (user_id.is_some() && user_id == guests) {
        anyhow::bail!("All visitors without an account share this one. Ban the address instead.");
    }

    if let (Some(uid), None) = (user_id, &fp) {
        fp = first_str(st, sql!("select fingerprint from anon_identities where user_id = ", uid as i32, " limit 1"), "fingerprint").await;
    }
    if let (Some(uid), None) = (user_id, &hw) {
        hw = first_str(
            st,
            sql!("select hw_fingerprint from anon_identities where user_id = ", uid as i32, " and hw_fingerprint is not null limit 1"),
            "hw_fingerprint",
        )
        .await;
    }
    if let (Some(f), None) = (&fp, user_id) {
        user_id = sql!("select user_id from anon_identities where fingerprint = ", f.clone(), " limit 1")
            .fetch_optional(&st.db)
            .await?
            .and_then(|r| r.i64("user_id"));
    }
    if let (Some(f), None) = (&fp, &hw) {
        hw = first_str(
            st,
            sql!("select hw_fingerprint from anon_identities where fingerprint = ", f.clone(), " and hw_fingerprint is not null limit 1"),
            "hw_fingerprint",
        )
        .await;
    }

    if let Some(uid) = user_id {
        let mut q = sql!(r#"update "user" set banned = true, ban_reason = "#, b.reason.clone(), ", ban_expires = ");
        q.bind(expires.clone()).push(" where id = ").bind(uid as i32);
        q.execute(&st.db).await?;
        sql!(r#"delete from "user_sessions" where user_id = "#, uid as i32).execute(&st.db).await?;
    }

    if let Some(f) = &fp {
        let mut q = sql!(
            "insert into banned_fingerprints (fingerprint, banned_by, reason, expires_at) values (",
            f.clone(),
            ", ",
            banned_by,
            ", ",
            b.reason.clone(),
            ", "
        );
        q.bind(expires.clone())
            .push(") on conflict (fingerprint) do update set reason = excluded.reason, expires_at = excluded.expires_at, banned_by = excluded.banned_by");
        q.execute(&st.db).await?;
    }

    let collect = |rows: Vec<Row>, col: &str, set: &mut Vec<String>| {
        for r in rows {
            if let Some(v) = r.str(col).filter(|v| !v.is_empty()) {
                if !set.iter().any(|x| x == v) {
                    set.push(v.to_string());
                }
            }
        }
    };

    let mut hws: Vec<String> = Vec::new();
    if b.ban_hardware {
        if let Some(h) = &hw {
            hws.push(h.clone());
        }
        if let Some(uid) = user_id {
            collect(
                sql!("select distinct hw_fingerprint from anon_activity_log where user_id = ", uid as i32, " and hw_fingerprint is not null")
                    .fetch_all(&st.db)
                    .await?,
                "hw_fingerprint",
                &mut hws,
            );
            collect(
                sql!("select hw_fingerprint from anon_identities where user_id = ", uid as i32, " and hw_fingerprint is not null").fetch_all(&st.db).await?,
                "hw_fingerprint",
                &mut hws,
            );
        }
        if let Some(f) = &fp {
            collect(
                sql!("select distinct hw_fingerprint from anon_activity_log where fingerprint = ", f.clone(), " and hw_fingerprint is not null")
                    .fetch_all(&st.db)
                    .await?,
                "hw_fingerprint",
                &mut hws,
            );
        }
        for h in &hws {
            let mut q = sql!(
                "insert into banned_hardware_fingerprints (hw_fingerprint, banned_by, reason, expires_at) values (",
                h.clone(),
                ", ",
                banned_by,
                ", ",
                b.reason.clone(),
                ", "
            );
            q.bind(expires.clone()).push(
                ") on conflict (hw_fingerprint) do update set reason = excluded.reason, expires_at = excluded.expires_at, banned_by = excluded.banned_by",
            );
            if let Err(e) = q.execute(&st.db).await {
                tracing::error!("[SECURITY] Error inserting banned hardware fingerprint: {e}");
            }
        }
    }

    let mut ips: Vec<String> = Vec::new();
    if b.ban_ips {
        if let Some(uid) = user_id {
            let uid = uid as i32;
            collect(sql!("select distinct ip from anon_activity_log where user_id = ", uid).fetch_all(&st.db).await?, "ip", &mut ips);
            collect(sql!("select distinct ip from user_ips where user_id = ", uid).fetch_all(&st.db).await?, "ip", &mut ips);
            collect(sql!("select distinct ip from comments where user_id = ", uid, " and ip is not null").fetch_all(&st.db).await?, "ip", &mut ips);
        }
        if let Some(f) = &fp {
            collect(sql!("select distinct ip from anon_activity_log where fingerprint = ", f.clone()).fetch_all(&st.db).await?, "ip", &mut ips);
            let rows = sql!("select created_ip, last_ip from anon_identities where fingerprint = ", f.clone()).fetch_all(&st.db).await?;
            collect(rows.clone(), "created_ip", &mut ips);
            collect(rows, "last_ip", &mut ips);
        }
        if let Some(h) = &hw {
            collect(sql!("select distinct ip from anon_activity_log where hw_fingerprint = ", h.clone()).fetch_all(&st.db).await?, "ip", &mut ips);
        }
        static HASH: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new("(?i)^[a-f0-9]{64}$").unwrap());
        for ip in &ips {
            if ip == "unknown" {
                continue;
            }
            let ip_hash = if HASH.is_match(ip) { ip.clone() } else { hash_ip(&cfg, ip) };
            let mut q = sql!(
                "insert into banned_ips (ip, ip_hash, banned_by, reason, expires_at) values (",
                ip.clone(),
                ", ",
                ip_hash,
                ", ",
                banned_by,
                ", ",
                b.reason.clone(),
                ", "
            );
            q.bind(expires.clone()).push(") on conflict (ip) do update set reason = excluded.reason, expires_at = excluded.expires_at, banned_by = excluded.banned_by, ip_hash = excluded.ip_hash");
            if let Err(e) = q.execute(&st.db).await {
                tracing::error!("[SECURITY] Error inserting banned IP: {e}");
            }
        }
    }

    let payload = json!({
        "userId": user_id,
        "fingerprint": fp,
        "hwFingerprints": hws.iter().take(50).collect::<Vec<_>>(),
        "ips": ips.iter().take(50).collect::<Vec<_>>(),
        "reason": b.reason.chars().take(300).collect::<String>(),
        "expires": b.expires.map(|e| e.to_rfc3339()),
    });
    if let Err(e) = sql!("select pg_notify('bans', ", payload.to_string(), ")").execute(&st.db).await {
        tracing::error!("[SECURITY] Error notifying bans channel: {e}");
    }

    Ok(json!({ "success": true, "userId": user_id, "fingerprint": fp, "hwFingerprint": hw }))
}

/// Answer for a banned client (JSON for XHR/API, redirect otherwise, also for a plain form sent to the API).
pub fn ban_response(req: &crate::http::Req, reason: Option<&str>, expires: Option<&str>) -> axum::response::Response {
    let form = req.method == axum::http::Method::POST && req.header("accept").is_some_and(|a| a.contains("text/html"));
    if req.is_xhr() || (req.path.starts_with("/api/") && !form) {
        let expires_text = expires
            .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
            .map(|d| crate::tpl::locale_string_str(&d.with_timezone(&chrono::Local), None))
            .unwrap_or_else(|| "Permanent".into());
        return crate::http::json_raw(
            &json!({
                "success": false,
                "banned": true,
                "msg": "YOU ARE BANNED!",
                "reason": reason.filter(|r| !r.is_empty()).unwrap_or("Banned"),
                "expires": expires_text,
                "redirect": "/banned"
            }),
            403,
        );
    }
    // (307 would send a form there again)
    let get = matches!(req.method, axum::http::Method::GET | axum::http::Method::HEAD);
    let mut r = crate::http::raw(if get { 307 } else { 303 }, "");
    r.headers_mut().insert(axum::http::header::LOCATION, axum::http::HeaderValue::from_static("/banned"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets() {
        let p = |s: &str| Subnet::parse(s).unwrap();
        assert!(Subnet::parse("198.51.100.7").is_none(), "a single address");
        let n = p("198.51.100.7/24").unwrap();
        assert_eq!(n.to_string(), "198.51.100.0/24");
        assert!(n.contains("198.51.100.255") && n.contains("::ffff:198.51.100.1") && !n.contains("198.51.101.0") && !n.contains("unknown"));
        assert!(!n.contains("2001:db8::1"));
        let n = p(" 2001:DB8:1:2::9/48 ").unwrap();
        assert_eq!(n.to_string(), "2001:db8:1::/48");
        assert!(n.contains("2001:db8:1:ffff::1") && !n.contains("2001:db8:2::1") && !n.contains("198.51.100.1"));
        assert_eq!(p("198.51.100.7/32").unwrap().single(), plain_addr("198.51.100.7"));
        assert_eq!(n.single(), None);
        for (range, ok) in [("10.0.0.0/8", false), ("10.0.0.0/15", false), ("10.0.0.0/16", true), ("2001:db8::/31", false), ("2001:db8::/32", true)] {
            assert_eq!(p(range).unwrap().too_big_for_mods().is_none(), ok, "{range}");
        }
        for bad in ["198.51.100.0/33", "198.51.100.0/", "x/24", "0.0.0.0/0", "10.0.0.0/7", "::/0", "2001::/129", "2001::/-1"] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }
    fn cfg_of(raw: serde_json::Value) -> crate::config::Config {
        let base = std::path::PathBuf::from("/nonexistent");
        crate::config::Config { raw, paths: crate::config::resolve_paths(&base), base }
    }

    #[test]
    fn addresses_are_hashed_unless_switched_off() {
        let cfg = |websrv| cfg_of(json!({ "websrv": websrv, "main": { "ip_hash_secret": "a-secret-for-the-tests" } }));
        let (ip, on) = ("198.51.100.7", cfg(json!({ "log_user_ips": true })));
        let hash = super::hash_ip(&on, ip);
        assert_eq!(super::storable_ip(&on, ip).as_ref(), Some(&hash), "the key is missing");
        assert_eq!(super::kept_ip(&on, ip), hash);
        assert_eq!(super::kept_ip(&on, "::ffff:198.51.100.7"), hash);
        for same in [hash.as_str(), "198.51.100.0/24"] {
            assert_eq!(super::kept_ip(&on, same), same);
        }
        let off = cfg(json!({ "log_user_ips": true, "hash_user_ips": false }));
        assert_eq!(super::storable_ip(&off, ip).as_deref(), Some(ip));
        assert_eq!(super::kept_ip(&off, ip), ip);
    }

    #[test]
    fn weak_secrets_are_found() {
        // (the environment's secret would win)
        if std::env::var("IP_HASH_SECRET").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let weak = |main| super::weak_secret(&cfg_of(json!({ "main": main })));
        assert!(weak(json!({})).unwrap().contains("not set"));
        assert!(weak(json!({ "invite_secret": "YOUR_SECRET_HERE" })).unwrap().contains("example"));
        let short = weak(json!({ "ip_hash_secret": "hunter2" })).unwrap();
        assert!(short.contains("shorter") && !short.contains("hunter2"));
        assert!(weak(json!({ "ip_hash_secret": "0123456789abcdef", "invite_secret": "YOUR_SECRET_HERE" })).is_none());
    }

    /// An address a moderator types in is kept hashed in the ban list and in the audit log, and the hash
    /// with an old invite request goes with the other stored addresses.
    #[tokio::test]
    async fn no_plain_address_is_kept() {
        let Some(t) = crate::testdb::open(|c| {
            c["websrv"].as_object_mut().unwrap().remove("hash_user_ips");
        })
        .await
        else {
            return;
        };
        let (ip, root) = ("203.0.113.7", format!("session={}", t.login(12).await));
        let hash = super::hash_ip(&t.st.cfg(), ip);
        for what in ["ban", "unban"] {
            let f = [("csrf_token", "testcsrf"), ("ip", ip), ("duration", "1h"), ("reason", "spam")];
            let p = t.post(&format!("/api/v2/admin/bans/ip/{what}"), &f, &root, true).await;
            assert!(p.body.contains("\"success\":true"), "{what}: {} {}", p.status, p.body);
            assert_eq!(super::is_ip_banned(&t.st, ip).await.is_some(), what == "ban", "{what}");
            let kept: String =
                sqlx::query_scalar("SELECT details->>'ip' FROM audit_log WHERE action = $1").bind(format!("{what}_ip")).fetch_one(t.db()).await.unwrap();
            assert_eq!(kept, hash, "{what}");
        }

        sqlx::query("INSERT INTO invite_requests (user_id, fingerprint, ip_hash, created_at) VALUES (13, 'old', 'x', now() - interval '31 days'), (13, 'new', 'x', now())")
            .execute(t.db())
            .await
            .unwrap();
        crate::retention::run_retention(&t.st).await;
        let left: Vec<String> = sqlx::query_scalar("SELECT fingerprint FROM invite_requests WHERE ip_hash IS NOT NULL").fetch_all(t.db()).await.unwrap();
        assert_eq!(left, ["new"]);
        t.finish().await;
    }

    #[test]
    fn rate_key_groups_ipv6_by_64() {
        assert_eq!(super::rate_key("2001:db8:1:2:aaaa::1"), super::rate_key("2001:db8:1:2:bbbb::9"));
        assert_ne!(super::rate_key("2001:db8:1:2::1"), super::rate_key("2001:db8:1:3::1"));
        assert_eq!(super::rate_key("198.51.100.7"), "198.51.100.7");
        // Tor circuits are told apart
        assert_ne!(super::rate_key("fc00:dead:beef:4dad::1:2"), super::rate_key("fc00:dead:beef:4dad::1:3"));
    }
}
