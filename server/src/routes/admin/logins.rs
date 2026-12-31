//! Failed logins (`login_attempts`, see security.rs) for admins: one row per address, the locked ones
//! first, with its attempts folded in, a button that lifts what they led to, and bans for the address
//! and its subnet (`/api/v2/admin/bans/ip/…`). `?view=subnets` lists subnets, `?sort=most` the worst
//! first. Addresses and subnets are only stored hashed: the search takes a real address and looks
//! for its hashes.
//!
//! Plain links and forms (`back`, see crate::nojs); public/s/js/views/admin/logins.js filters,
//! unlocks and refreshes in place. The look is the user manager's (`adm-users`).

use super::{body_str, err_msg};
use crate::db::{RowExt, Sql};
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::security::{self, LockRule};
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};
use std::collections::HashMap;

const PER_PAGE: i64 = 50;
/// Names shown in a row; one address may have tried many.
const NAMES_SHOWN: usize = 4;
/// Lines folded into a row, the newest ones.
const LINES_SHOWN: i64 = 30;

/// `type` → what it is called here (what isn't listed shows as it is stored).
const KINDS: [(&str, &str); 7] = [
    ("login", "Login"),
    ("register", "Registration"),
    ("admin_confirm", "Dashboard confirmation"),
    ("session_password", "Current password asked again"),
    ("password_reset_request", "Password reset request"),
    ("password_reset_execution", "Password reset"),
    ("board_delete", "Password of a board post"),
];

/// Not failures, but limited all the same: listed, never on top.
fn is_reset(kind: &str) -> bool {
    kind.starts_with("password_reset_")
}

fn kind_label(kind: &str) -> &str {
    KINDS.iter().find(|(k, _)| *k == kind).map_or(kind, |(_, l)| l)
}

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/logins\/?$", Guard::Auth, page);
    r.post_g(r"^\/api\/v2\/admin\/logins\/unlock\/?$", Guard::Auth, unlock);
}

/// What the search box holds: an address (as its hashes), the start of a hash, or part of a name.
enum Search {
    None,
    Address(Vec<String>),
    Text(String),
}

struct Filter {
    q: String,
    kind: String,
    /// One row per subnet instead of per address
    subnets: bool,
    /// The most attempts first
    most: bool,
    search: Search,
}

/// Enough hex digits to be a hash and not a name.
fn is_hash(s: &str) -> bool {
    let hex = s.split('/').next().unwrap_or("");
    hex.len() >= 12 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Filter {
    fn of(st: &AppState, req: &Req) -> Filter {
        let q: String = req.query("q").unwrap_or("").trim().chars().filter(|c| *c != '\0').take(254).collect();
        let kind = req.query("kind").filter(|k| KINDS.iter().any(|(n, _)| n == k)).unwrap_or("").to_string();
        let search = if q.is_empty() {
            Search::None
        } else if let Some(hashes) = security::attempt_hashes(&st.cfg(), &q) {
            Search::Address(hashes)
        } else {
            Search::Text(q.to_lowercase())
        };
        Filter { q, kind, subnets: req.query("view") == Some("subnets"), most: req.query("sort") == Some("most"), search }
    }

    /// `WHERE` for the attempts listed (`l`, with the session's account `su`).
    fn sql(&self) -> Sql {
        let mut w = sql!(" WHERE (l.success = false OR l.type LIKE 'password\\_reset\\_%')");
        if !self.kind.is_empty() {
            w.push(" AND l.type = ").bind(self.kind.clone());
        }
        if self.subnets {
            w.push(" AND l.subnet IS NOT NULL");
        }
        match &self.search {
            Search::None => {}
            Search::Address(hashes) => {
                w.push(" AND l.").push(self.column()).push(" = ANY(").bind(hashes.clone()).push(")");
            }
            Search::Text(t) => {
                w.push(" AND (coalesce(su.login, l.username) ILIKE ").bind(format!("%{}%", crate::util::escape_like(t)));
                if is_hash(t) {
                    w.push(" OR l.ip_hash LIKE ").bind(format!("{t}%")).push(" OR l.subnet LIKE ").bind(format!("{t}%"));
                }
                w.push(")");
            }
        }
        w
    }

    /// What the rows are.
    fn column(&self) -> &'static str {
        if self.subnets { "subnet" } else { "ip_hash" }
    }

    fn href(&self, page: i64) -> String {
        let page = if page > 1 { page.to_string() } else { String::new() };
        let qs: Vec<String> = [
            ("q", self.q.as_str()),
            ("kind", &self.kind),
            ("view", if self.subnets { "subnets" } else { "" }),
            ("sort", if self.most { "most" } else { "" }),
            ("page", &page),
        ]
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", crate::util::encode_uri_component(v)))
        .collect();
        if qs.is_empty() { "/admin/logins".to_string() } else { format!("/admin/logins?{}", qs.join("&")) }
    }
}

/// `WHERE` for the attempts a rule counts.
fn counted(rule: &LockRule) -> Sql {
    let mut w = sql!(" WHERE type = ", rule.kind, " AND attempted_at > now() - make_interval(mins => ", rule.minutes as i32, ")");
    if rule.only_failures {
        w.push(" AND success = false");
    }
    w
}

/// What is in force for an address or an account.
#[derive(Default)]
struct Lock {
    /// 3 locked, 2 captcha, 1 only password resets
    level: i32,
    /// The kinds of that level
    labels: Vec<&'static str>,
    until: Value,
    last: Value,
    count: i64,
    /// Addresses the attempts came from
    addresses: i64,
}

/// Every lock right now, by address (`ip_hash`) or account (`username`).
async fn locks(st: &AppState) -> anyhow::Result<HashMap<(&'static str, String), Lock>> {
    let mut out: HashMap<(&'static str, String), Lock> = HashMap::new();
    for rule in security::lock_rules(&st.cfg()) {
        // the n-th newest attempt decides when the count drops below n again
        let mut q = sql!("SELECT value, count(*) AS count, count(DISTINCT ip_hash) AS addresses, max(attempted_at) AS last, ");
        for (n, name) in [(rule.from, "captcha_at"), (rule.locked.unwrap_or(i64::MAX), "locked_at")] {
            q.push("max(attempted_at) FILTER (WHERE n = ").bind(n).push(") + make_interval(mins => ").bind(rule.minutes as i32).push(") AS ");
            q.push(name).push(if name == "captcha_at" { ", " } else { " FROM (SELECT " });
        }
        q.push(rule.column).push(" AS value, ip_hash, attempted_at, row_number() OVER (PARTITION BY ").push(rule.column);
        q.push(" ORDER BY attempted_at DESC, id DESC) AS n FROM login_attempts").append(&counted(&rule));
        q.push(" AND ").push(rule.column).push(" IS NOT NULL) a GROUP BY value HAVING count(*) >= ").bind(rule.from);
        q.push(" ORDER BY last DESC LIMIT 1000");
        for r in q.fetch_all(&st.db).await? {
            let locked = r.str("locked_at").is_some();
            let level = if is_reset(rule.kind) { 1 } else { 2 + i32::from(locked) };
            let l = out.entry((rule.column, r.string("value"))).or_default();
            if level > l.level {
                *l = Lock { level, ..Lock::default() };
            }
            if level < l.level {
                continue;
            }
            l.labels.push(KINDS.iter().find(|(k, _)| *k == rule.kind).map_or(rule.kind, |(_, n)| n));
            // (times are ISO strings: the later one)
            let until = r.val(if locked { "locked_at" } else { "captcha_at" });
            if until.as_str() > l.until.as_str() {
                l.until = until.clone();
            }
            if r.str("last") > l.last.as_str() {
                l.last = r.val("last").clone();
            }
            l.count = l.count.max(r.i64("count").unwrap_or(0));
            l.addresses = l.addresses.max(r.i64("addresses").unwrap_or(0));
        }
    }
    Ok(out)
}

/// The attempts, with the account of a session that was asked for its password again.
const FROM: &str = " FROM login_attempts l
    LEFT JOIN user_sessions us ON l.type = 'session_password' AND l.username = 'session:' || us.id
    LEFT JOIN \"user\" su ON su.id = us.user_id";
/// The name an attempt was at (none for a session that is over).
const NAME: &str = "coalesce(su.login, CASE WHEN l.type = 'session_password' THEN NULL ELSE l.username END)";

/// The attempts of each of `values` (addresses or accounts), one line per name and kind (for an
/// account: per address and kind), the newest first.
async fn attempts(st: &AppState, f: &Filter, column: &str, values: Vec<String>) -> anyhow::Result<HashMap<String, Vec<Value>>> {
    let mut out: HashMap<String, Vec<Value>> = HashMap::new();
    if values.is_empty() {
        return Ok(out);
    }
    let by_ip = column == "ip_hash";
    let mut q = sql!(
        "SELECT a.*, EXISTS (SELECT 1 FROM \"user\" u WHERE u.login = a.name) AS known FROM (SELECT g.*, row_number() OVER (PARTITION BY value ORDER BY last DESC, name) AS n FROM (SELECT l."
    );
    q.push(column).push(" AS value, l.type, ").push(if by_ip { NAME } else { "l.ip_hash" });
    q.push(" AS name, count(*) AS count, max(l.attempted_at) AS last").push(FROM).append(&f.sql());
    q.push(" AND l.").push(column).push(" = ANY(").bind(values).push(") GROUP BY 1, 2, 3) g) a WHERE n <= ").bind(LINES_SHOWN).push(" ORDER BY n");
    for r in q.fetch_all(&st.db).await? {
        out.entry(r.string("value")).or_default().push(json!({
            "label": kind_label(&r.string("type")),
            "name": r.val("name"),
            "known": !by_ip || r.bool("known"),
            "count": r.i64("count"),
            "last": r.val("last"),
        }));
    }
    Ok(out)
}

/// The bans in force on these hashes (addresses and subnets), by hash.
async fn bans(st: &AppState, hashes: Vec<String>) -> anyhow::Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    let mut q = sql!("SELECT ip, ip_hash, reason, expires_at FROM banned_ips WHERE (expires_at IS NULL OR expires_at > now()) AND (ip = ANY(");
    q.bind(hashes.clone()).push(") OR ip_hash = ANY(").bind(hashes).push("))");
    for r in q.fetch_all(&st.db).await? {
        let ban = json!({ "ip": r.val("ip"), "reason": r.val("reason"), "until": r.val("expires_at") });
        for key in ["ip", "ip_hash"].iter().filter_map(|k| r.str(k)) {
            out.insert(key.to_string(), ban.clone());
        }
    }
    Ok(out)
}

/// A row of the list: an address, a subnet, or an account tried from several addresses (`by`: ip,
/// net, name). `lock`: what is in force for it.
fn row(by: &str, value: &str, lock: Option<&Lock>, count: i64, last: &Value, names: &[String], attempts: Vec<Value>) -> Value {
    json!({
        "id": format!("{by}-{}", &crate::util::sha256(value)[..12]),
        "by": by,
        "value": value,
        "level": lock.map_or(0, |l| l.level),
        "lock_labels": lock.map(|l| l.labels.join(", ")),
        "until": lock.map(|l| l.until.clone()),
        "count": count,
        "last": last,
        "names": names.iter().take(NAMES_SHOWN).collect::<Vec<_>>(),
        "more_names": names.len().saturating_sub(NAMES_SHOWN),
        "what": attempts.first().map(|a| a["label"].clone()),
        "older": (count - attempts.iter().filter_map(|a| a["count"].as_i64()).sum::<i64>()).max(0),
        "attempts": attempts,
    })
}

async fn page(st: AppState, req: Req) -> Res {
    let f = Filter::of(&st, &req);
    let locks = locks(&st).await?;
    let column = f.column();

    let mut cq = sql!("SELECT count(*) AS total, count(DISTINCT l.");
    cq.push(column).push(") AS found").push(FROM).append(&f.sql());
    let sum = cq.fetch_optional(&st.db).await?.unwrap_or_default();
    let found = sum.i64("found").unwrap_or(0);
    let pages = ((found + PER_PAGE - 1) / PER_PAGE).max(1);
    let page = req.query("page").and_then(|p| p.parse::<i64>().ok()).unwrap_or(1).clamp(1, pages);

    let mut q = sql!("SELECT l.");
    q.push(column).push(" AS value, max(l.subnet) AS subnet, count(DISTINCT l.ip_hash) AS addresses, count(*) AS count, max(l.attempted_at) AS last, ");
    q.push("array_remove(array_agg(DISTINCT ").push(NAME).push("), NULL) AS names").push(FROM).append(&f.sql());
    q.push(" GROUP BY l.").push(column).push(" ORDER BY ");
    if f.most {
        q.push("count DESC, ");
    } else if !f.subnets {
        // locked, captcha, then the newest
        for level in [3, 2] {
            let of_level: Vec<String> = locks.iter().filter(|((c, _), l)| *c == "ip_hash" && l.level == level).map(|((_, v), _)| v.clone()).collect();
            q.push("l.ip_hash = ANY(").bind(of_level).push(") DESC, ");
        }
    }
    q.push("last DESC, value LIMIT ").bind(PER_PAGE).push(" OFFSET ").bind((page - 1) * PER_PAGE);
    let list = q.fetch_all(&st.db).await?;
    let mut tries = attempts(&st, &f, column, list.iter().map(|r| r.string("value")).collect()).await?;
    let bans = bans(&st, list.iter().flat_map(|r| [r.string("value"), r.string("subnet")]).filter(|v| !v.is_empty()).collect()).await?;

    let mut rows: Vec<Value> = Vec::new();
    // accounts tried from several addresses (with one, its row says it all), on the first page
    if page == 1 && !f.most && !f.subnets {
        let mut accounts: Vec<(&String, &Lock)> = locks.iter().filter(|((c, _), l)| *c == "username" && l.addresses > 1).map(|((_, v), l)| (v, l)).collect();
        accounts.sort_by(|a, b| (b.1.level, b.1.last.as_str()).cmp(&(a.1.level, a.1.last.as_str())));
        let mut tries = attempts(&st, &f, "username", accounts.iter().map(|(v, _)| (*v).clone()).collect()).await?;
        for (v, l) in accounts {
            if let Some(t) = tries.remove(v) {
                rows.push(row("name", v, Some(l), l.count, &l.last, std::slice::from_ref(v), t));
            }
        }
    }
    for r in &list {
        let (value, subnet) = (r.string("value"), r.string("subnet"));
        let names: Vec<String> = serde_json::from_value(r.val("names").clone()).unwrap_or_default();
        let lock = if f.subnets { None } else { locks.get(&("ip_hash", value.clone())) };
        let t = tries.remove(&value).unwrap_or_default();
        let mut row = row(if f.subnets { "net" } else { "ip" }, &value, lock, r.i64("count").unwrap_or(0), r.val("last"), &names, t);
        row["addresses"] = json!(r.i64("addresses"));
        row["ban"] = json!(if f.subnets { None } else { bans.get(&value) });
        row["subnet_ban"] = json!(bans.get(&subnet));
        row["subnet"] = json!(subnet);
        rows.push(row);
    }
    if !f.most {
        // (stable: accounts before addresses, each newest first)
        rows.sort_by_key(|r| -r["level"].as_i64().unwrap_or(0).max(1));
    }

    let data = json!({
        "session": req.session_value(),
        "here": f.href(page),
        "filter": { "q": f.q, "kind": f.kind, "subnets": f.subnets, "most": f.most },
        "filter_active": !(f.q.is_empty() && f.kind.is_empty()),
        "kinds": KINDS.iter().map(|(k, l)| json!({ "key": k, "label": l })).collect::<Vec<_>>(),
        "rows": rows,
        "locked": locks.values().filter(|l| l.level == 3).count(),
        "total": sum.i64("total").unwrap_or(0),
        "found": found,
        "page": page,
        "pages": pages,
        "prev_href": (page > 1).then(|| f.href(page - 1)),
        "next_href": (page < pages).then(|| f.href(page + 1)),
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/logins", data)))
}

/// Lifts everything in force for an address (`by=ip`) or an account (`by=name`), by deleting the
/// attempts it counts.
async fn unlock(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let fail = |msg: &str| Ok(json_resp(&json!({ "success": false, "msg": msg }), 200));
    let column = if body_str(&body, "by").as_deref() == Some("name") { "username" } else { "ip_hash" };
    let Some(value) = body_str(&body, "value").filter(|v| !v.is_empty()) else { return fail("Missing value") };
    let mut lift: Vec<LockRule> = Vec::new();
    for rule in security::lock_rules(&st.cfg()).into_iter().filter(|r| r.column == column) {
        let mut q = sql!("SELECT count(*) FROM login_attempts");
        q.append(&counted(&rule)).push(" AND ").push(column).push(" = ").bind(value.clone());
        if q.fetch_scalar::<i64, _>(&st.db).await?.unwrap_or(0) >= rule.from {
            lift.push(rule);
        }
    }
    if lift.is_empty() {
        return fail("Nothing is locked here any more.");
    }
    // Whoever has an admin's open session must not get endless guesses at the password by lifting this
    if lift.iter().any(|r| r.kind == "admin_confirm")
        && let Some(ask) = crate::admin_confirm::fresh(&st, &mut req).await?
    {
        return Ok(ask);
    }
    let mut n = 0;
    for rule in &lift {
        let mut q = sql!("DELETE FROM login_attempts");
        q.append(&counted(rule)).push(" AND ").push(column).push(" = ").bind(value.clone());
        match q.execute(&st.db).await {
            Ok(k) => n += k,
            Err(e) => {
                tracing::error!("[ADMIN] removing a login lock failed: {e:#}");
                return fail(&format!("Unlocking failed: {}", err_msg(&e)));
            }
        }
    }
    let kinds = lift.iter().map(|r| kind_label(r.kind)).collect::<Vec<_>>().join(", ");
    let mut details = json!({ "kind": kinds, "attempts": n });
    details[if column == "username" { "target_login" } else { "address_hash" }] = json!(value);
    crate::audit::log(&st, req.session().map(|s| s.id).unwrap_or(0), "admin_remove_login_lock", "login", None, details).await;
    Ok(json_resp(&json!({ "success": true, "msg": "Unlocked." }), 200))
}
