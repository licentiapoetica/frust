//! Notifications and the live event stream (port of src/inc/routes/notifications.mjs).
//!
//! `GET /api/notifications/ws` is a WebSocket carrying the live events as JSON text frames
//! (`{"type": ..., "data": ...}`); the server only sends, apart from ping/pong. Live events come
//! from Postgres `NOTIFY` (triggers and `pg_notify` calls across the app) via one `PgListener` task
//! ([`spawn_listener`]) and are fanned out to the connected clients held in [`HUB`].
//!
//! The old JSON handlers answered through `res.reply({ headers, body })`, which ignores `headers`,
//! so their JSON went out as `text/html`; they are sent as `application/json` now.

use crate::db::{Row, RowExt};
use crate::http::{Req, Res, Router, html, json_resp};
use crate::session::Session;
use crate::settings::{enable_item_slugs, hw_fingerprint_enabled, is_anonymize_session, session_owner_name};
use crate::sql;
use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::Method;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use once_cell::sync::Lazy;
use parking_lot::{Mutex, RwLock};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc};

pub fn register(r: &mut Router) {
    r.exact(Method::GET, "/api/notifications", None, unread);
    r.exact(Method::POST, "/api/notifications/read", None, read_all);
    r.post(r"\/api\/notifications\/(?<id>\d+)\/read", read_one);
    r.post(r"\/api\/notifications\/item\/(?<itemId>[a-zA-Z0-9_-]{11}|\d+)\/read", read_item);
    r.exact(Method::GET, "/api/notifications/ws", None, socket);
    r.exact(Method::GET, "/api/notifications/active", None, active);
    r.exact(Method::GET, "/notifications", None, page);
    r.exact(Method::GET, "/ajax/notifications", None, ajax_history);
}

const USER_TYPES: [&str; 4] = ["comment_reply", "subscription", "mention", "upload_comment"];
const SYSTEM_TYPES: [&str; 11] = [
    "approve",
    "deny",
    "item_deleted",
    "upload_success",
    "upload_error",
    "admin_pending",
    "report",
    "warning",
    "invite_approved",
    "invite_denied",
    crate::devices::NOTIFICATION,
];
const ADMIN_TYPES: [&str; 3] = ["invite_request", "account_application", "server_error"];

fn type_filter(tab: Option<&str>) -> Option<Vec<String>> {
    let l: &[&str] = match tab? {
        "admin" => &ADMIN_TYPES,
        "system" => &SYSTEM_TYPES,
        "user" => &USER_TYPES,
        _ => return None,
    };
    Some(l.iter().map(|s| s.to_string()).collect())
}

fn j(v: Value, code: u16) -> Res {
    Ok(json_resp(&v, code))
}

/// Shared SELECT list/joins of the notification queries. `reference_id` is a comment only for the
/// comment notifications; a report's is the report, a server error's its error_log row, most others 0.
fn select_head(nsfl: i32) -> crate::db::Sql {
    sql!(
        r#"SELECT n.id, n.type, n.item_id, i.slug as item_slug, n.reference_id, n.created_at, n.is_read, n.data,
               COALESCE(u.user, 'System') as from_user,
               COALESCE(c.guest_name, uo.display_name, '') as from_display_name,
               COALESCE(u.id, 0) as from_user_id,
               uo.username_color,
               CASE WHEN c.is_deleted THEN NULL ELSE c.content END as comment_content,
               i.dest, i.mime, COALESCE(i.visibility, 0)::int as item_visibility, lower(i.username) as item_owner,
               CASE (SELECT ta.tag_id FROM tags_assign ta WHERE ta.item_id = n.item_id AND ta.tag_id IN (1, 2, "#,
        nsfl,
        ") LIMIT 1) WHEN 1 THEN 'sfw' WHEN 2 THEN 'nsfw' WHEN ",
        nsfl,
        r#" THEN 'nsfl' ELSE NULL END as item_mode
        FROM notifications n
        LEFT JOIN comments c ON n.reference_id = c.id AND n.type IN ('comment', 'comment_reply', 'mention', 'subscription', 'upload_comment')
        LEFT JOIN "user" u ON c.user_id = u.id
        LEFT JOIN user_options uo ON u.id = uo.user_id
        LEFT JOIN items i ON n.item_id = i.id"#
    )
}

async fn hide_names(st: &AppState, s: &Session, rows: &mut [Row]) {
    if is_anonymize_session(&st.cfg(), Some(s)) {
        crate::social::comments::hide_names_in(st, rows, "comment_content").await;
    }
}

/// `reason` from `data.reason`, slugs hidden when item slugs are off.
fn process(st: &AppState, s: &Session, mut n: Row) -> Value {
    // About an item its reader can't open any more (made private since): no link, nothing of it
    let hidden = match n.val("item_visibility").as_i64() {
        Some(3) => !s.admin,
        Some(2) => !s.is_admin_or_mod() && session_owner_name(Some(s)).map(|o| o.to_lowercase()) != n.val("item_owner").as_str().map(str::to_string),
        _ => false,
    };
    if is_anonymize_session(&st.cfg(), Some(s)) && n.val("from_user_id").as_i64().is_some_and(|i| i != 0) {
        n.insert("from_user".into(), json!("anonymous"));
        n.insert("from_display_name".into(), json!("Anonymous"));
        n.insert("from_user_id".into(), json!(0));
        n.insert("username_color".into(), Value::Null);
    }
    n.shift_remove("item_visibility");
    n.shift_remove("item_owner");
    if hidden && matches!(n.val("type").as_str(), Some("comment" | "comment_reply" | "mention" | "subscription" | "upload_comment")) {
        for k in ["item_id", "item_slug", "reference_id", "comment_content", "dest", "mime", "item_mode"] {
            n.insert(k.into(), Value::Null);
        }
        n.insert("unavailable".into(), json!(true));
    }
    let data = match n.val("data") {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
        v => v.clone(),
    };
    let reason = data.get("reason").filter(|r| crate::config::truthy(r)).cloned().unwrap_or(json!("No reason provided"));
    if !enable_item_slugs(&st.cfg()) {
        n.insert("item_slug".into(), Value::Null);
    }
    n.insert("reason".into(), reason);
    // (the pictures of pending and deleted items have addresses of their own, by the item's id)
    if let Some(id) = n.i64("item_id") {
        n.insert("thumb".into(), json!(crate::thumbs::url(id)));
    }
    Value::Object(n)
}

// ── GET /api/notifications ──────────────────────────────────────────────────

/// Joins and WHERE of "unread notifications" (`n` notifications, `i` items must already be joined):
/// the bell's count and the per-tab counts of the notifications page use the same rules.
fn unread_filter(s: &Session) -> crate::db::Sql {
    let dnd = s.do_not_disturb == Some(true);
    let sys = s.receive_system_notifications != Some(false);
    let usr = s.receive_user_notifications != Some(false);
    sql!(
        r#" LEFT JOIN reports r ON n.type = 'report' AND n.reference_id = r.id
        WHERE n.user_id = "#,
        s.id as i32,
        r#" AND n.is_read = false
        AND (n.type IN ('admin_pending', 'deny', 'item_deleted', 'report', 'approve', 'warning', 'invite_request', 'account_application', 'invite_approved', 'invite_denied', 'new_login')
             OR ("#,
        !dnd,
        r#" AND (
                 (n.type IN ('upload_success', 'upload_error', 'server_error') AND "#,
        sys,
        r#") OR (n.type IN ('comment', 'comment_reply', 'mention', 'subscription', 'upload_comment') AND "#,
        usr,
        r#")
             ))
        )
        AND (n.item_id IS NULL OR (i.active = true AND i.is_deleted = false) OR n.type IN ('admin_pending', 'deny', 'item_deleted', 'report', 'warning', 'invite_request', 'account_application', 'invite_approved', 'invite_denied'))
        AND (n.type != 'report' OR r.status = 'pending')
        AND (n.type != 'admin_pending' OR (i.active = false AND i.is_deleted = false))"#
    )
}

/// Unread notifications per tab of the notifications page (`user`, `system`, `admin`), plus the
/// unread direct messages (`dm`) when they are on.
async fn unread_by_tab(st: &AppState, s: &Session) -> anyhow::Result<Value> {
    let rows = sql!("SELECT n.type, COUNT(*)::int8 AS cnt FROM notifications n LEFT JOIN items i ON n.item_id = i.id", @unread_filter(s), " GROUP BY n.type")
        .fetch_all(&st.db)
        .await?;
    let (mut user, mut system, mut admin) = (0i64, 0i64, 0i64);
    for r in &rows {
        let t = r.str("type").unwrap_or("");
        let c = r.i64("cnt").unwrap_or(0);
        if USER_TYPES.contains(&t) {
            user += c;
        } else if SYSTEM_TYPES.contains(&t) {
            system += c;
        } else if ADMIN_TYPES.contains(&t) {
            admin += c;
        }
    }
    let dm = if st.settings.private_messages() {
        sql!("SELECT COUNT(*) FROM private_messages WHERE recipient_id = ", s.id as i32, " AND is_read = false")
            .fetch_scalar::<i64, _>(&st.db)
            .await?
            .unwrap_or(0)
    } else {
        0
    };
    Ok(json!({ "user": user, "system": system, "admin": admin, "dm": dm }))
}

async fn unread(st: AppState, req: Req) -> Res {
    let Some(s) = req.session() else { return j(json!({ "success": false }), 401) };
    let nsfl = st.cfg().nsfl_tag_id() as i32;
    let q = sql!(@select_head(nsfl), @unread_filter(s), " ORDER BY n.created_at DESC LIMIT 1000");
    match q.fetch_all(&st.db).await {
        Ok(mut rows) => {
            hide_names(&st, s, &mut rows).await;
            let list: Vec<Value> = rows.into_iter().map(|n| process(&st, s, n)).collect();
            j(json!({ "success": true, "notifications": list }), 200)
        }
        Err(e) => {
            tracing::error!("{e:#}");
            j(json!({ "success": false }), 500)
        }
    }
}

// ── Mark read ───────────────────────────────────────────────────────────────

async fn read_all(st: AppState, req: Req) -> Res {
    let Some(s) = req.session() else { return j(json!({ "success": false }), 401) };
    let tab = req.query("tab").filter(|t| !t.is_empty()).map(str::to_string);
    let r = match type_filter(tab.as_deref()) {
        Some(types) => sql!("UPDATE notifications SET is_read = true WHERE user_id = ", s.id as i32, " AND type = ANY(", types, ")").execute(&st.db).await,
        None => sql!("UPDATE notifications SET is_read = true WHERE user_id = ", s.id as i32).execute(&st.db).await,
    };
    match r {
        Ok(_) => j(json!({ "success": true, "tab": tab }), 200),
        Err(_) => j(json!({ "success": false }), 500),
    }
}

async fn read_one(st: AppState, req: Req) -> Res {
    let Some(s) = req.session() else { return j(json!({ "success": false }), 401) };
    let Some(id) = req.param("id").and_then(|i| i.parse::<i32>().ok()) else { return j(json!({ "success": false }), 500) };
    match sql!("UPDATE notifications SET is_read = true WHERE id = ", id, " AND user_id = ", s.id as i32).execute(&st.db).await {
        Ok(_) => j(json!({ "success": true }), 200),
        Err(_) => j(json!({ "success": false }), 500),
    }
}

async fn read_item(st: AppState, req: Req) -> Res {
    let Some(s) = req.session().filter(|s| s.id != 0) else { return j(json!({ "success": false }), 401) };
    let raw = req.param("itemId").unwrap_or("").to_string();
    let Some(item_id) = crate::social::helpers::resolve_numeric_item_id(&st, &raw).await.and_then(|i| i32::try_from(i).ok()) else {
        return j(json!({ "success": false }), 404);
    };
    // System notifications need an explicit acknowledgement
    let system: Vec<String> = ["item_deleted", "deny", "admin_pending", "report", "warning"].iter().map(|s| s.to_string()).collect();
    match sql!("UPDATE notifications SET is_read = true WHERE user_id = ", s.id as i32, " AND item_id = ", item_id, " AND NOT (type = ANY(", system, "))")
        .execute(&st.db)
        .await
    {
        Ok(_) => j(json!({ "success": true }), 200),
        Err(_) => j(json!({ "success": false }), 500),
    }
}

// ── History ─────────────────────────────────────────────────────────────────

async fn history(st: &AppState, s: &Session, page: i64, limit: i64, tab: Option<&str>) -> anyhow::Result<(Vec<Value>, bool)> {
    let nsfl = st.cfg().nsfl_tag_id() as i32;
    let mut q = select_head(nsfl);
    q.push(" WHERE n.user_id = ").bind(s.id as i32);
    if let Some(types) = type_filter(tab) {
        q.push(" AND n.type = ANY(").bind(types).push(")");
    }
    q.push(" AND (n.type IN ('admin_pending', 'deny', 'item_deleted', 'report', 'warning') OR i.id IS NULL OR (i.active = true AND i.is_deleted = false))");
    q.push(" ORDER BY n.created_at DESC LIMIT ").bind(limit + 1).push(" OFFSET ").bind((page - 1) * limit);
    let mut rows = q.fetch_all(&st.db).await?;
    let has_more = rows.len() as i64 > limit;
    if has_more {
        rows.pop();
    }
    hide_names(st, s, &mut rows).await;
    Ok((rows.into_iter().map(|n| process(st, s, n)).collect(), has_more))
}

fn comments_disabled(st: &AppState) -> bool {
    st.cfg().get("enable_comments") == &Value::Bool(false)
}

async fn page(st: AppState, req: Req) -> Res {
    let Some(s) = req.session() else { return Ok(crate::http::redirect("/login")) };
    let tab = if comments_disabled(&st) { "system".to_string() } else { req.query("tab").filter(|t| !t.is_empty()).unwrap_or("user").to_string() };
    // Older pages by address, for the links without JavaScript; always with the tab: f0ckm's endless
    // list writes a bare ?page=N into the address and starts from the first page again
    let page = match req.query("tab").filter(|t| !t.is_empty()) {
        Some(_) => req.query("page").and_then(crate::social::helpers::js_parse_int).unwrap_or(1).clamp(1, 1_000_000),
        None => 1,
    };
    let (list, has_more) = history(&st, s, page, 50, Some(&tab)).await?;
    let cfg = st.cfg();
    let data = json!({
        "notifications": list,
        "hasMore": has_more,
        "page": page,
        "hidePagination": true,
        "pagination": { "page": page, "next": if has_more { json!(page + 1) } else { Value::Null } },
        "link": { "main": "/notifications", "path": "/" },
        "activeTab": tab,
        "tabUnread": unread_by_tab(&st, s).await?,
        "domain": cfg.str_or("main.url.domain", ""),
        "active_mode": s.mode.unwrap_or(0),
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "notifications", data)))
}

async fn ajax_history(st: AppState, req: Req) -> Res {
    let Some(s) = req.session() else { return j(json!({ "success": false }), 401) };
    let page = req.query("page").and_then(crate::social::helpers::js_parse_int).filter(|p| *p != 0).unwrap_or(1).clamp(1, 1_000_000);
    let tab = if comments_disabled(&st) { Some("system".to_string()) } else { req.query("tab").filter(|t| !t.is_empty()).map(str::to_string) };
    let (list, has_more) = history(&st, s, page, 50, tab.as_deref()).await?;
    let data = json!({ "notifications": list, "hasMore": has_more, "page": page, "active_mode": s.mode.unwrap_or(0) });
    let body = crate::tpl::render(&st, Some(&req), "snippets/notifications-list", data);
    j(
        json!({
            "success": true,
            "html": body,
            "hasMore": has_more,
            "currentPage": page,
            "nextPage": if has_more { json!(page + 1) } else { Value::Null },
        }),
        200,
    )
}

async fn active(_st: AppState, _req: Req) -> Res {
    // The old code recorded the focused tab per session, but never read it back.
    j(json!({ "success": true }), 200)
}

// ── Live clients ────────────────────────────────────────────────────────────

/// Per-tab limit for one session cookie; the oldest connection is closed beyond it.
/// Guest connections per IPv4 address / IPv6 /64 (households and NATs share one).
const MAX_GUEST_CONNECTIONS_PER_CLIENT: usize = 50;
const MAX_TABS_PER_SESSION: usize = 10;
/// Queued events per client; a client that falls this far behind loses events.
const CLIENT_QUEUE: usize = 512;
/// Ping interval; a client that answers nothing (no pong, no frame) for `IDLE_LIMIT` is dropped.
const PING_EVERY: Duration = Duration::from_secs(30);
const IDLE_LIMIT: Duration = Duration::from_secs(75);
/// A client whose socket doesn't take a frame within this time is dropped.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
/// A guest stays in the chat's guest count this long after their socket closes, so following a
/// link (socket closes, the next page opens a new one) doesn't drop them out and back in.
const GUEST_GRACE: Duration = Duration::from_secs(45);
/// Connects and disconnects within this window go out as one presence update.
const PRESENCE_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
struct Prefs {
    receive_system: bool,
    receive_user: bool,
    do_not_disturb: bool,
}

/// Whose session a socket belongs to and what that account may do.
#[derive(Debug, Clone, PartialEq)]
struct Rights {
    id: i64,
    admin: bool,
    moderator: bool,
}

impl Rights {
    fn from_row(r: &Row) -> Rights {
        Rights { id: r.i64("id").unwrap_or(0), admin: r.bool("admin"), moderator: r.bool("is_moderator") }
    }
}

pub struct Client {
    id: u64,
    user_id: Option<i64>,
    session: Option<Session>,
    /// The session's own account when it connected (not the one an admin views the site as).
    /// None: a guest, or not checked yet.
    real: Mutex<Option<Rights>>,
    fingerprint: Option<String>,
    hw_fingerprint: Option<String>,
    username: Option<String>,
    display_name: Option<String>,
    avatar_file: Option<String>,
    avatar: Option<i64>,
    username_color: Option<String>,
    admin: bool,
    is_moderator: bool,
    prefs: Mutex<Prefs>,
    /// sha256 of the session cookie, or `guest-<tabId>`.
    session_key: String,
    is_guest: bool,
    /// Bot/crawler user agent (`util::is_bot_ua`): left out of the guest count.
    bot: bool,
    tab_id: String,
    ip: String,
    ip_hash: String,
    /// Serialized events waiting for the socket.
    tx: mpsc::Sender<String>,
    close: Notify,
}

impl Client {
    fn send(&self, v: &Value) {
        let _ = self.tx.try_send(crate::util::json_for_page(v));
    }

    fn close(&self) {
        self.close.notify_one();
    }

    fn close_later(self: &Arc<Self>) {
        let c = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            c.close();
        });
    }
}

pub struct Hub {
    clients: RwLock<HashMap<u64, Arc<Client>>>,
    next_id: AtomicU64,
    /// Guests whose last socket closed lately, by IP, with the time they stop counting ([`GUEST_GRACE`]).
    lingering_guests: Mutex<HashMap<String, Instant>>,
    /// A presence update is already scheduled ([`PRESENCE_DELAY`]).
    presence_pending: AtomicBool,
    /// The last presence event sent to everyone; an unchanged one isn't sent again.
    last_presence: Mutex<String>,
}

pub static HUB: Lazy<Hub> = Lazy::new(|| Hub {
    clients: RwLock::new(HashMap::new()),
    next_id: AtomicU64::new(1),
    lingering_guests: Mutex::new(HashMap::new()),
    presence_pending: AtomicBool::new(false),
    last_presence: Mutex::new(String::new()),
});

/// Guests in the count: the IPs with an open socket plus those still in their grace period.
/// Drops expired grace entries.
fn count_guests<'a>(connected: impl IntoIterator<Item = &'a str>, lingering: &mut HashMap<String, Instant>, now: Instant) -> usize {
    lingering.retain(|_, until| *until > now);
    let mut ips: std::collections::HashSet<&str> = connected.into_iter().filter(|ip| !ip.is_empty()).collect();
    ips.extend(lingering.keys().map(String::as_str));
    ips.len()
}

impl Hub {
    fn snapshot(&self) -> Vec<Arc<Client>> {
        let mut v: Vec<Arc<Client>> = self.clients.read().values().cloned().collect();
        v.sort_by_key(|c| c.id);
        v
    }

    pub fn len(&self) -> usize {
        self.clients.read().len()
    }

    /// Send an event to every connected client.
    pub fn broadcast(&self, v: &Value) {
        for c in self.snapshot() {
            c.send(v);
        }
    }

    /// The presence event: deduplicated online users and the guest count (bots left out,
    /// guests who just left still counted, see [`GUEST_GRACE`]).
    fn presence_event(&self, clients: &[Arc<Client>]) -> Value {
        let mut seen = std::collections::HashSet::new();
        let mut users = vec![];
        let mut guest_ips = vec![];
        for c in clients {
            match c.user_id {
                Some(uid) => {
                    if seen.insert(uid) {
                        users.push(json!({
                            "id": uid,
                            "username": c.username,
                            "display_name": c.display_name,
                            "avatar_file": c.avatar_file,
                            "avatar": c.avatar,
                            "username_color": c.username_color,
                        }));
                    }
                }
                None if !c.bot => guest_ips.push(c.ip.as_str()),
                None => {}
            }
        }
        let guests = count_guests(guest_ips, &mut self.lingering_guests.lock(), Instant::now());
        json!({ "type": "global_chat_presence", "data": { "users": users, "guestCount": guests } })
    }

    /// Send an event to every signed-in client (the chat is for them only, see routes/chat.rs).
    fn broadcast_signed_in(&self, v: &Value) {
        for c in self.snapshot().iter().filter(|c| c.session.is_some()) {
            c.send(v);
        }
    }

    /// Send the presence to everyone signed in, unless nothing changed since the last one.
    fn broadcast_presence(&self) {
        let clients = self.snapshot();
        let ev = self.presence_event(&clients);
        let text = crate::util::json_for_page(&ev);
        {
            let mut last = self.last_presence.lock();
            if *last == text {
                return;
            }
            *last = text;
        }
        for c in clients.iter().filter(|c| c.session.is_some()) {
            c.send(&ev);
        }
    }

    /// Send the presence after [`PRESENCE_DELAY`], once for all changes in that window.
    fn schedule_presence(&'static self) {
        if self.presence_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        tokio::spawn(async move {
            tokio::time::sleep(PRESENCE_DELAY).await;
            // Cleared before reading the state, so a change from here on schedules another update
            self.presence_pending.store(false, Ordering::Release);
            self.broadcast_presence();
        });
    }
}

/// `new Date(x).toLocaleString()` for ban expiry, `'Permanent'` when unset.
fn fmt_expires(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => json!("Permanent"),
        Some(Value::String(s)) if s.is_empty() => json!("Permanent"),
        Some(Value::String(s)) => match chrono::DateTime::parse_from_rfc3339(s) {
            Ok(d) => json!(crate::tpl::locale_string_str(&d.with_timezone(&chrono::Local), None)),
            Err(_) => json!(s),
        },
        Some(Value::Number(n)) => match n.as_i64().and_then(chrono::DateTime::from_timestamp_millis) {
            Some(d) => json!(crate::tpl::locale_string_str(&d.with_timezone(&chrono::Local), None)),
            None => json!(n),
        },
        Some(v) => v.clone(),
    }
}

fn str_set(data: &Value, one: &str, many: &str) -> Vec<String> {
    let mut out = vec![];
    if let Some(s) = data.get(one).filter(|v| crate::config::truthy(v)).and_then(|v| crate::social::helpers::js_str(Some(v))) {
        out.push(s);
    }
    if let Some(a) = data.get(many).and_then(Value::as_array) {
        out.extend(a.iter().filter_map(|v| crate::social::helpers::js_str(Some(v))));
    }
    out
}

/// Send an event to every connected client whose session has the permission (e.g. new audit log
/// entries for the audit log page).
pub fn send_with_perm(st: &AppState, p: crate::perms::P, ev: &Value) {
    for c in HUB.snapshot() {
        if c.session.as_ref().is_some_and(|s| crate::perms::can(st, Some(s), p)) {
            c.send(ev);
        }
    }
}

/// Push a `banned` event to every client matching the ban (user, fingerprints, IP), then close them.
pub fn broadcast_ban(st: &AppState, data: &Value) {
    let mut user_ids: Vec<i64> = vec![];
    if let Some(u) = data.get("userId").filter(|v| crate::config::truthy(v)).and_then(crate::config::as_int) {
        user_ids.push(u);
    }
    if let Some(a) = data.get("userIds").and_then(Value::as_array) {
        user_ids.extend(a.iter().filter_map(crate::config::as_int));
    }
    let fps = str_set(data, "fingerprint", "fingerprints");
    let hws = str_set(data, "hwFingerprint", "hwFingerprints");
    let ips = str_set(data, "ip", "ips");
    let ip_hashes = str_set(data, "ipHash", "ipHashes");
    let subnet = data["subnet"].as_str().and_then(crate::security::Subnet::parse).and_then(Result::ok);

    // (hashed subnets and IPv6 networks, from the failed logins)
    let cfg = st.cfg();
    let by_hash = |ip: &str| !ips.is_empty() && !ip.is_empty() && crate::security::ban_hashes(&cfg, ip).iter().any(|h| ips.contains(h));

    let reason = data.get("reason").filter(|v| crate::config::truthy(v)).cloned().unwrap_or(json!("Violation of community rules"));
    let ev = json!({ "type": "banned", "data": { "reason": reason, "expires": fmt_expires(data.get("expires")), "until": data.get("expires"), "redirect": "/banned" } });
    for c in HUB.snapshot() {
        // only the ban of the account itself reaches an admin (as in app.rs)
        let hit = c.user_id.map(|u| user_ids.contains(&u)).unwrap_or(false)
            || (!c.admin
                && (c.fingerprint.as_ref().map(|f| fps.contains(f)).unwrap_or(false)
                    || c.hw_fingerprint.as_ref().map(|h| hws.contains(h)).unwrap_or(false)
                    || (!c.ip.is_empty() && ips.contains(&c.ip))
                    || subnet.is_some_and(|n| n.contains(&c.ip))
                    || by_hash(&c.ip)
                    || (!c.ip_hash.is_empty() && (ip_hashes.contains(&c.ip_hash) || ips.contains(&c.ip_hash)))));
        if hit {
            tracing::info!("[WS] Delivering instant ban to client (userId: {:?}, ip_hash: {}, tab: {})", c.user_id, c.ip_hash, c.tab_id);
            c.send(&ev);
            c.close_later();
        }
    }
}

/// Removes the client from the hub when its socket task ends (disconnect or close).
struct ClientGuard(u64);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        let Some(c) = HUB.clients.write().remove(&self.0) else { return };
        if c.user_id.is_none() && !c.bot && !c.ip.is_empty() {
            // Keep counting the guest for a while: most closes are just a page change
            HUB.lingering_guests.lock().insert(c.ip.clone(), Instant::now() + GUEST_GRACE);
            tokio::spawn(async {
                tokio::time::sleep(GUEST_GRACE + Duration::from_secs(1)).await;
                HUB.schedule_presence();
            });
        }
        HUB.schedule_presence();
    }
}

/// Turn the request into axum's WebSocket extractor (the router hands handlers a `Req`, not parts).
async fn ws_upgrade(req: &mut Req) -> Result<WebSocketUpgrade, Response> {
    let (mut parts, ()) = axum::http::Request::new(()).into_parts();
    parts.method = req.method.clone();
    parts.version = req.version;
    parts.headers = req.headers.clone();
    parts.extensions = std::mem::take(&mut req.extensions);
    WebSocketUpgrade::from_request_parts(&mut parts, &()).await.map_err(IntoResponse::into_response)
}

async fn socket(st: AppState, mut req: Req) -> Res {
    if !crate::app::origin_allowed(&st, &req) {
        tracing::warn!("[WS] Rejected handshake from foreign origin {:?}", req.header("origin"));
        return Ok(crate::http::reply(403, "text/plain", "Forbidden"));
    }
    let ws = match ws_upgrade(&mut req).await {
        Ok(ws) => ws,
        Err(r) => return Ok(r),
    };
    let cfg = st.cfg();
    let tab_id = req.query("tabId").filter(|t| !t.is_empty()).unwrap_or("unknown").chars().take(100).collect::<String>();
    let cookie = req.cookie("session").filter(|c| !c.is_empty());
    let is_guest = cookie.is_none();
    let session_key = match cookie {
        Some(c) => crate::util::sha256(c),
        None => format!("guest-{tab_id}"),
    };

    // Soft cap per session: close the oldest connection to free a slot
    if !is_guest {
        let same: Vec<Arc<Client>> = HUB.snapshot().into_iter().filter(|c| c.session_key == session_key).collect();
        if same.len() >= MAX_TABS_PER_SESSION {
            same[0].close();
        }
    } else {
        // Guests pick their own tabId, so cap them per client network instead (each connection costs
        // a task, ban lookups and a slot every broadcast walks); the oldest makes room
        let key = crate::security::rate_key(&req.real_ip());
        let same: Vec<Arc<Client>> = HUB.snapshot().into_iter().filter(|c| c.is_guest && crate::security::rate_key(&c.ip) == key).collect();
        if same.len() >= MAX_GUEST_CONNECTIONS_PER_CLIENT {
            same[0].close();
        }
    }

    let session = req.session().cloned();
    let bot = crate::util::is_bot_ua(req.user_agent());
    let ip = req.real_ip();
    let ip_hash = crate::security::hash_ip(&cfg, &ip);
    let fingerprint = session
        .as_ref()
        .and_then(|s| s.fingerprint.clone().filter(|f| !f.is_empty()).or_else(|| s.anon_fingerprint.clone().filter(|f| !f.is_empty())))
        .or_else(|| req.query("fp").filter(|f| !f.is_empty()).map(str::to_string));
    let hw_fingerprint = if hw_fingerprint_enabled(&cfg) { req.query("hw").filter(|h| !h.is_empty()).map(str::to_string) } else { None };
    let s = session.as_ref();
    let real = st.caches.session.get(&session_key).filter(|_| !is_guest).map(|r| Rights::from_row(&r));
    let (tx, rx) = mpsc::channel::<String>(CLIENT_QUEUE);
    let client = Arc::new(Client {
        id: HUB.next_id.fetch_add(1, Ordering::Relaxed),
        user_id: s.map(|s| s.id),
        fingerprint,
        hw_fingerprint,
        username: s.map(|s| s.user.clone()).filter(|u| !u.is_empty()),
        display_name: s.and_then(|s| s.display_name.clone()).filter(|d| !d.is_empty()),
        avatar_file: s.and_then(|s| s.avatar_file.clone()).filter(|d| !d.is_empty()),
        avatar: s.and_then(|s| s.avatar).filter(|a| *a != 0),
        username_color: s.and_then(|s| s.username_color.clone()).filter(|d| !d.is_empty()),
        admin: s.map(|s| s.admin).unwrap_or(false),
        is_moderator: s.map(|s| s.is_moderator).unwrap_or(false),
        prefs: Mutex::new(Prefs {
            receive_system: s.and_then(|s| s.receive_system_notifications) != Some(false),
            receive_user: s.and_then(|s| s.receive_user_notifications) != Some(false),
            do_not_disturb: s.and_then(|s| s.do_not_disturb) == Some(true),
        }),
        session: session.clone(),
        real: Mutex::new(real),
        session_key,
        is_guest,
        bot,
        tab_id,
        ip,
        ip_hash,
        tx,
        close: Notify::new(),
    });

    // Clients only send pongs and close frames
    Ok(ws.max_message_size(4 * 1024).on_upgrade(move |socket| run_socket(st, socket, client, rx)))
}

/// Registers the client in the hub, sends it its queued events and keeps the connection alive.
async fn run_socket(st: AppState, socket: WebSocket, client: Arc<Client>, mut rx: mpsc::Receiver<String>) {
    // Already banned? Push the redirect right away.
    {
        let (st, c) = (st.clone(), client.clone());
        tokio::spawn(async move {
            let mut ban: Option<(Value, Value)> = None;
            if let Some(uid) = c.user_id {
                if let Ok(Some(u)) =
                    sql!(r#"SELECT banned, ban_reason, ban_expires FROM "user" WHERE id = "#, uid as i32, " LIMIT 1").fetch_optional(&st.db).await
                {
                    if u.bool("banned") {
                        ban = Some((u.val("ban_reason").clone(), u.val("ban_expires").clone()));
                    }
                }
            }
            // Bans of an address or a device don't apply to admins (as in app.rs)
            if ban.is_none() && c.admin {
                return;
            }
            if ban.is_none() {
                if let Some(r) = crate::security::is_ip_banned(&st, &c.ip).await {
                    ban = Some((r.val("reason").clone(), r.val("expires").clone()));
                }
            }
            if ban.is_none() {
                if let Some(fp) = &c.fingerprint {
                    if let Some(r) = crate::security::is_fingerprint_banned(&st, fp).await {
                        ban = Some((r.val("reason").clone(), r.val("expires").clone()));
                    }
                }
            }
            if ban.is_none() {
                if let Some(hw) = &c.hw_fingerprint {
                    if let Some(r) = crate::security::is_hardware_banned(&st, hw).await {
                        ban = Some((r.val("reason").clone(), r.val("expires").clone()));
                    }
                }
            }
            if let Some((reason, expires)) = ban {
                tracing::info!("[WS] Connecting client is already banned, pushing instant redirect to /banned");
                let reason = if crate::config::truthy(&reason) { reason } else { json!("Violation of community rules") };
                c.send(
                    &json!({ "type": "banned", "data": { "reason": reason, "expires": fmt_expires(Some(&expires)), "until": expires, "redirect": "/banned" } }),
                );
                c.close_later();
            }
        });
    }

    // Unacknowledged warnings on connect
    if let Some(uid) = client.user_id.filter(|_| !client.is_guest) {
        let (st, c) = (st.clone(), client.clone());
        tokio::spawn(async move {
            match sql!("SELECT id, reason FROM user_warnings WHERE user_id = ", uid as i32, " AND acknowledged = FALSE ORDER BY created_at ASC")
                .fetch_all(&st.db)
                .await
            {
                Ok(rows) => {
                    for w in rows {
                        c.send(&json!({ "type": "warning", "data": { "warning_id": w.val("id"), "reason": w.val("reason") } }));
                    }
                }
                Err(e) => tracing::error!("[WS] Failed to fetch initial warnings: {e}"),
            }
        });
    }

    HUB.clients.write().insert(client.id, client.clone());
    let _guard = ClientGuard(client.id);
    // The new client gets the presence right away; everyone else with the next batched update
    if client.session.is_some() {
        client.send(&HUB.presence_event(&HUB.snapshot()));
    }
    HUB.schedule_presence();

    let (mut sink, mut incoming) = socket.split();
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    let mut last_seen = tokio::time::Instant::now();
    loop {
        let out = tokio::select! {
            _ = client.close.notified() => {
                let _ = tokio::time::timeout(SEND_TIMEOUT, sink.send(Message::Close(None))).await;
                break;
            }
            m = rx.recv() => match m {
                Some(text) => Message::Text(text.into()),
                None => break,
            },
            _ = ping.tick() => {
                if last_seen.elapsed() > IDLE_LIMIT {
                    break;
                }
                Message::Ping(Bytes::new())
            }
            m = incoming.next() => match m {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {
                    last_seen = tokio::time::Instant::now();
                    continue;
                }
            },
        };
        if !matches!(tokio::time::timeout(SEND_TIMEOUT, sink.send(out)).await, Ok(Ok(()))) {
            break;
        }
    }
}

// ── Postgres LISTEN ─────────────────────────────────────────────────────────

const CHANNELS: [&str; 27] = [
    crate::temp_mail::KEY,
    crate::tor_exits::KEY,
    "boards",
    "notifications",
    "features",
    "warnings",
    "bans",
    "profile_update",
    "activity",
    "tags",
    "comments",
    "favorites",
    "motd",
    "maintenance",
    "brand_image",
    "fy_brand",
    "new_item",
    "delete_item",
    "emojis_updated",
    "private_message",
    "global_chat",
    "global_chat_clear",
    "global_chat_delete",
    "global_chat_background",
    "rethumb",
    "item_file",
    "global_chat_topic",
];

/// Startup cleanup of stale unread notifications, then the LISTEN loop (reconnects on failure).
/// How often the open sockets are checked against their sessions ([`check_sessions`]).
const SESSION_CHECK: Duration = Duration::from_secs(5);

/// Closes the sockets whose session is gone (logout, ban, password change) or whose account's rights
/// changed since they connected; the page connects again with what it has now. Reads the database, so
/// it holds for changes made on another server or from the command line too.
async fn check_sessions(st: &AppState) -> anyhow::Result<()> {
    let clients: Vec<Arc<Client>> = HUB.snapshot().into_iter().filter(|c| !c.is_guest && c.session.is_some()).collect();
    if clients.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = clients.iter().map(|c| c.session_key.clone()).collect::<std::collections::HashSet<_>>().into_iter().collect();
    let rows = sql!(
        r#"SELECT s.session, u.id, COALESCE(u.admin, false) AS admin, COALESCE(u.is_moderator, false) AS is_moderator
           FROM user_sessions s JOIN "user" u ON u.id = s.user_id WHERE s.session = ANY("#,
        keys,
        ")"
    )
    .fetch_all(&st.db)
    .await?;
    let now: HashMap<String, Rights> = rows.iter().map(|r| (r.string("session"), Rights::from_row(r))).collect();
    for c in clients {
        let is = now.get(&c.session_key);
        let mut was = c.real.lock();
        if was.is_none() {
            *was = is.cloned();
        }
        if is.is_none() || is != was.as_ref() {
            st.invalidate_session_cache(&c.session_key);
            c.close();
        }
    }
    Ok(())
}

pub fn spawn_listener(st: &AppState) {
    let s = st.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SESSION_CHECK).await;
            if let Err(e) = check_sessions(&s).await {
                tracing::warn!("[WS] Session check failed: {e:#}");
            }
        }
    });
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = sql!("UPDATE notifications SET is_read = true WHERE type = 'report' AND reference_id IN (SELECT id FROM reports WHERE status != 'pending') AND is_read = false")
            .execute(&st.db)
            .await
        {
            tracing::error!("[NOTIF CLEANUP] Failed to cleanup report notifications: {e}");
        }
        if let Err(e) = sql!("UPDATE notifications SET is_read = true WHERE type = 'admin_pending' AND item_id IN (SELECT id FROM items WHERE active = true OR is_deleted = true) AND is_read = false")
            .execute(&st.db)
            .await
        {
            tracing::error!("[NOTIF CLEANUP] Failed to cleanup admin_pending notifications: {e}");
        }

        let mut backoff = Duration::from_secs(1);
        loop {
            let mut listener = match sqlx::postgres::PgListener::connect_with(&st.db).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::error!("[WS] DB listen connect failed: {e}");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    continue;
                }
            };
            if let Err(e) = listener.listen_all(CHANNELS).await {
                tracing::error!("[WS] DB LISTEN failed: {e}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
            backoff = Duration::from_secs(1);
            loop {
                match listener.recv().await {
                    Ok(n) => dispatch(&st, n.channel(), n.payload()).await,
                    Err(e) => {
                        tracing::error!("[WS] DB listen error: {e}");
                        break;
                    }
                }
            }
            tokio::time::sleep(backoff).await;
        }
    });
}

fn parse(payload: &str) -> Option<Value> {
    serde_json::from_str(payload).ok()
}

fn same_user(c: &Client, v: &Value) -> bool {
    matches!((c.user_id, v.as_i64()), (Some(a), Some(b)) if a == b)
}

fn lower_eq(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() && a.to_lowercase() == b.to_lowercase())
}

async fn dispatch(st: &AppState, channel: &str, payload: &str) {
    match channel {
        "motd" => {
            let motd = payload.to_string();
            st.settings.update(|s| s.motd = motd.clone());
            HUB.broadcast(&json!({ "type": "motd", "data": { "motd": motd } }));
        }
        "maintenance" => {
            // Saved in the admin panel (by any process): take over the new setup, then tell the tabs
            crate::maintenance::reload(st).await;
            HUB.broadcast(&json!({ "type": "maintenance", "data": { "enabled": st.settings.maintenance_on() } }));
        }
        // settings changed in the admin panel (by any process): take them over
        "features" => {
            crate::site_config::reload(st).await;
            crate::remote::push::wake();
        }
        // a server fetched the list of Tor exits again
        crate::tor_exits::KEY => {
            if let Err(e) = crate::tor_exits::load(st).await {
                tracing::error!("[TOR] Loading the list of exits failed: {e:#}");
            }
        }
        // a server fetched the domains of temporary mail services again
        crate::temp_mail::KEY => {
            if let Err(e) = crate::temp_mail::load(st).await {
                tracing::error!("[TEMP MAIL] Loading the list failed: {e:#}");
            }
        }
        // a board was made, changed or deleted: this process reads them again
        "boards" => crate::boards::load(st).await,
        "emojis_updated" => HUB.broadcast(&json!({ "type": "emojis_updated" })),
        "global_chat_clear" => HUB.broadcast_signed_in(&json!({ "type": "global_chat_clear" })),
        _ => {
            let Some(data) = parse(payload) else {
                tracing::error!("[WS] {channel}: invalid payload");
                return;
            };
            if !data.is_object() {
                tracing::error!("[WS] {channel}: payload is not an object");
                return;
            }
            dispatch_json(st, channel, data).await;
        }
    }
}

async fn dispatch_json(st: &AppState, channel: &str, mut data: Value) {
    if matches!(channel, "tags" | "new_item") {
        crate::remote::push::wake();
    }
    match channel {
        "notifications" => {
            let ty = data["type"].as_str().unwrap_or("").to_string();
            // the same as unread_filter: these follow "system notifications" (and do-not-disturb)
            const SYS: [&str; 3] = ["upload_success", "upload_error", "server_error"];
            const USR: [&str; 5] = ["comment", "comment_reply", "mention", "subscription", "upload_comment"];
            let ev = json!({ "type": "notify", "data": data });
            for c in HUB.snapshot() {
                if !same_user(&c, &ev["data"]["user_id"]) {
                    continue;
                }
                let p = *c.prefs.lock();
                if p.do_not_disturb {
                    continue;
                }
                if SYS.contains(&ty.as_str()) && !p.receive_system {
                    continue;
                }
                if ty != "warning" && USR.contains(&ty.as_str()) && !p.receive_user {
                    continue;
                }
                c.send(&ev);
            }
        }
        "warnings" => {
            let ev = json!({ "type": "warning", "data": data });
            for c in HUB.snapshot() {
                if same_user(&c, &ev["data"]["user_id"]) {
                    c.send(&ev);
                }
            }
        }
        "bans" => broadcast_ban(st, &data),
        "profile_update" => {
            const PUBLIC: [&str; 9] =
                ["user_id", "user", "display_name", "banner_file", "banner_position", "banner_size", "avatar_file", "username_color", "description"];
            let own = json!({ "type": "profile_update", "data": data });
            let mut public = Map::new();
            for k in PUBLIC {
                if let Some(v) = data.get(k) {
                    public.insert(k.into(), v.clone());
                }
            }
            let other = json!({ "type": "profile_update", "data": public });
            let cfg = st.cfg();
            for c in HUB.snapshot() {
                if same_user(&c, &data["user_id"]) {
                    let mut p = c.prefs.lock();
                    if let Some(b) = data.get("receive_system_notifications").filter(|v| !v.is_null()) {
                        p.receive_system = crate::config::truthy(b);
                    }
                    if let Some(b) = data.get("receive_user_notifications").filter(|v| !v.is_null()) {
                        p.receive_user = crate::config::truthy(b);
                    }
                    if let Some(b) = data.get("do_not_disturb").filter(|v| !v.is_null()) {
                        p.do_not_disturb = b == &Value::Bool(true);
                    }
                    drop(p);
                    c.send(&own);
                } else if !is_anonymize_session(&cfg, c.session.as_ref()) {
                    c.send(&other);
                }
            }
        }
        // Boards apart from the site: their posts aren't in its list of new comments
        "activity" if board_apart(st, &data["item_id"]).await => {}
        "activity" => {
            enrich_activity(st, &mut data).await;
            let to = Audience::load(st, &data["item_id"]).await;
            data["thumb"] = json!(crate::thumbs::url(crate::config::as_int(&data["item_id"]).unwrap_or(0)));
            let ev = CommentEvent::new(st, "activity", data).await;
            for c in HUB.snapshot() {
                // An unlisted item's comments don't show up in lists, only for its owner and staff
                let listed = to.as_ref().is_some_and(|a| a.may_see(&c) && (a.item.visibility != 1 || a.has_link(&c)));
                if listed || ev.is_author(&c) {
                    ev.send(&c);
                }
            }
        }
        "favorites" => {
            let cfg = st.cfg();
            let Some(to) = Audience::load(st, &data["item_id"]).await else { return };
            for c in HUB.snapshot() {
                if !to.may_see(&c) {
                    continue;
                }
                if !is_anonymize_session(&cfg, c.session.as_ref()) {
                    let mut own = data.clone();
                    for f in own["favs"].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
                        crate::f0cklib::mask_fav(f, c.user_id);
                    }
                    c.send(&json!({ "type": "favorites", "data": own }));
                    continue;
                }
                let favs: Vec<Value> = data["favs"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|f| {
                                let is_self = matches!((c.user_id, crate::config::as_int(&f["user_id"])), (Some(a), Some(b)) if a == b);
                                if is_self {
                                    return f.clone();
                                }
                                let mut m = Map::new();
                                m.insert("user_id".into(), Value::Null);
                                m.insert("user".into(), json!("anonymous"));
                                m.insert("login".into(), json!("anonymous"));
                                m.insert("display_name".into(), json!("Anonymous"));
                                m.insert("avatar".into(), Value::Null);
                                m.insert("avatar_file".into(), Value::Null);
                                m.insert("username_color".into(), Value::Null);
                                if let Some(h) = f.get("hide_fav_badge") {
                                    m.insert("hide_fav_badge".into(), h.clone());
                                }
                                m.insert("is_anon".into(), json!(true));
                                Value::Object(m)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let own = matches!((c.user_id, crate::config::as_int(&data["user_id"])), (Some(a), Some(b)) if a == b);
                let mut d = Map::new();
                d.insert("item_id".into(), data.get("item_id").cloned().unwrap_or(Value::Null));
                d.insert("user_id".into(), if own { data["user_id"].clone() } else { Value::Null });
                if let Some(f) = data.get("favorited") {
                    d.insert("favorited".into(), f.clone());
                }
                d.insert("favs".into(), Value::Array(favs));
                c.send(&json!({ "type": "favorites", "data": d }));
            }
        }
        // the f0ckyou frontend's own brand changed: its pages fetch their logo again
        "fy_brand" => {
            HUB.broadcast(&json!({ "type": "fy_brand", "data": {} }));
        }
        "brand_image" => {
            // `url` (image uploaded / removed) and/or `text` (navbar text saved): only what changed
            let mut d = serde_json::Map::new();
            if data.get("url").is_some() {
                d.insert("url".into(), data.get("url").filter(|u| crate::config::truthy(u)).cloned().unwrap_or(Value::Null));
            }
            for k in ["text", "case", "font", "font_css"] {
                if let Some(t) = data.get(k).and_then(Value::as_str) {
                    d.insert(k.into(), json!(t));
                }
            }
            HUB.broadcast(&json!({ "type": "brand_image", "data": d }));
        }
        "comments" => {
            // To those who may see the item, plus the comment's author
            let to = Audience::load(st, &data["item_id"]).await;
            let unlisted = to.as_ref().is_some_and(|a| a.item.visibility == 1);
            let ev = CommentEvent::new(st, "comments", data.clone()).await;
            // Its page is open to everyone with the link, but the event must not hand the link out
            data["item_slug"] = Value::Null;
            let without_link = CommentEvent::new(st, "comments", data).await;
            for c in HUB.snapshot() {
                if ev.is_author(&c) {
                    ev.send(&c);
                } else if let Some(a) = to.as_ref().filter(|a| a.may_see(&c)) {
                    if unlisted && !a.has_link(&c) { without_link.send(&c) } else { ev.send(&c) }
                }
            }
        }
        "new_item" => {
            let vis = data["visibility"].as_i64().unwrap_or(0);
            let cfg = st.cfg();
            let to = Audience::load(st, &data["id"]).await;
            data["thumb"] = json!(crate::thumbs::url(crate::config::as_int(&data["id"]).unwrap_or(0)));
            // a thread on a board that is apart isn't one of the site's uploads: only the boards' pages listen
            let kind = if board_apart(st, &data["id"]).await { "new_thread" } else { "new_item" };
            let ev = json!({ "type": kind, "data": data });
            let mut nameless = ev.clone();
            nameless["data"]["username"] = json!("anonymous");
            nameless["data"]["display_name"] = json!("Anonymous");
            for c in HUB.snapshot() {
                if lower_eq(c.username.as_deref(), ev["data"]["username"].as_str()) {
                    c.send(&ev);
                } else if vis == 0 && to.as_ref().is_some_and(|a| a.may_see(&c)) {
                    c.send(if is_anonymize_session(&cfg, c.session.as_ref()) { &nameless } else { &ev });
                }
            }
        }
        "private_message" => {
            // A new message (the insert trigger) is announced to its recipient. Everything else only
            // keeps open message pages up to date, on both sides and in every tab: `kind` is new
            // (do not disturb: no announcement), sent, edit, delete or read (messages.rs, `tell`)
            let kind = data["kind"].as_str();
            let ev = json!({ "type": "private_message", "data": { "id": data["id"], "sender_id": data["sender_id"], "created_at": data["created_at"] } });
            let update = |kind: &str, with: &Value| json!({ "type": "dm_update", "data": { "kind": kind, "id": data["id"], "with": with, "by": data["by"] } });
            for c in HUB.snapshot() {
                if same_user(&c, &data["recipient_id"]) {
                    if kind.is_none() && !c.prefs.lock().do_not_disturb {
                        c.send(&ev);
                    } else {
                        c.send(&update(kind.unwrap_or("new"), &data["sender_id"]));
                    }
                } else if same_user(&c, &data["sender_id"]) {
                    c.send(&update(kind.unwrap_or("sent"), &data["recipient_id"]));
                }
            }
        }
        "global_chat" => {
            if let Some(uid) = crate::config::as_int(&data["user_id"]).and_then(|u| i32::try_from(u).ok()) {
                let q = sql!(
                    r#"SELECT u.user as username, uo.avatar, uo.avatar_file, uo.username_color, uo.display_name
                       FROM "user" u LEFT JOIN user_options uo ON u.id = uo.user_id WHERE u.id = "#,
                    uid
                );
                match q.fetch_optional(&st.db).await {
                    Ok(Some(u)) => {
                        for k in ["username", "avatar", "avatar_file", "username_color"] {
                            data[k] = u.val(k).clone();
                        }
                        data["display_name"] = u.str("display_name").filter(|d| !d.is_empty()).map(Value::from).unwrap_or(Value::Null);
                    }
                    Ok(None) => {}
                    Err(e) => return tracing::error!("Global chat broadcast error: {e}"),
                }
            }
            HUB.broadcast_signed_in(&json!({ "type": "global_chat", "data": data }));
        }
        "global_chat_delete" | "global_chat_background" | "global_chat_topic" => HUB.broadcast_signed_in(&json!({ "type": channel, "data": data })),
        "tags" => {
            let Some(to) = Audience::load(st, &data["item_id"]).await else { return };
            let ev = json!({ "type": "tags", "data": data });
            for c in HUB.snapshot().iter().filter(|c| to.may_see(c)) {
                c.send(&ev);
            }
        }
        "rethumb" => {
            // Everyone gets the number (a page that shows the item knows its picture); the picture's
            // address only those who may have the item's link
            let to = Audience::load(st, &data["item_id"]).await;
            let bare = json!({ "type": "rethumb", "data": data });
            data["thumb"] = json!(crate::thumbs::url(crate::config::as_int(&data["item_id"]).unwrap_or(0)));
            let full = json!({ "type": "rethumb", "data": data });
            for c in HUB.snapshot() {
                let known = to.as_ref().is_some_and(|a| a.may_see(&c) && (a.item.visibility == 0 || a.has_link(&c)));
                c.send(if known { &full } else { &bare });
            }
        }
        "item_file" => {
            // The access checks know a private item by its file's name: this process learns the new one
            let id = &data["item_id"];
            if let Some(id) = crate::config::as_int(id) {
                crate::private_items::reload_item(st, id).await;
            }
            // Both addresses only go to those who may have the item's link
            let Some(to) = Audience::load(st, id).await else { return };
            let ev = json!({ "type": "item_file", "data": data });
            for c in HUB.snapshot().iter().filter(|c| to.may_see(c) && (to.item.visibility == 0 || to.has_link(c))) {
                c.send(&ev);
            }
        }
        // delete_item: only the item's number
        other => HUB.broadcast(&json!({ "type": other, "data": data })),
    }
}

/// The item is a thread, and the boards are apart from the site ([`crate::boards::apart`]).
async fn board_apart(st: &AppState, item_id: &Value) -> bool {
    let Some(id) = crate::config::as_int(item_id).and_then(|i| i32::try_from(i).ok()) else { return false };
    crate::boards::apart(&st.cfg()) && crate::boards::threads_among(st, &[id]).await.is_ok_and(|t| !t.is_empty())
}

/// Who a live event about an item goes to: the same visitors who may see the item itself.
struct Audience {
    item: crate::f0cklib::ItemAccess,
    /// Guests / anonymous accounts may see it, by its rating and tags (Site settings → Guests)
    guests: bool,
    anons: bool,
}

impl Audience {
    /// `None`: no such item (or the query failed, logged): nobody.
    async fn load(st: &AppState, item_id: &Value) -> Option<Audience> {
        use crate::f0cklib::{ItemAccess, global_filter_sql, rating_mode};
        let id = crate::config::as_int(item_id).and_then(|i| i32::try_from(i).ok())?;
        let cfg = st.cfg();
        let anon = Session { user: "anonymous".into(), is_anon: true, ..Default::default() };
        let mut q = crate::db::Sql::new("SELECT ");
        q.push(ItemAccess::COLUMNS);
        for (name, session, mode) in [("guests", None, None), ("anons", Some(&anon), Some(3))] {
            q.push(", (").push(&rating_mode(&cfg, mode, None, session)).push(" ").append(&global_filter_sql(st, &cfg, session)).push(") AS ").push(name);
        }
        q.push(" FROM items WHERE items.id = ").bind(id);
        match q.fetch_optional(&st.db).await {
            Ok(r) => r.map(|r| Audience { item: ItemAccess::from_row(&r), guests: r.bool("guests"), anons: r.bool("anons") }),
            Err(e) => {
                tracing::error!("[WS] Who may see item {id}: {e}");
                None
            }
        }
    }

    fn may_see(&self, c: &Client) -> bool {
        let s = c.session.as_ref();
        self.item.allows(s)
            && match s {
                _ if self.item.owned_by(s) => true,
                None => self.guests,
                Some(_) if crate::settings::is_anon_session(s) => self.anons,
                Some(_) => true,
            }
    }

    /// The item's link is theirs to know: its owner and staff (for a public item it doesn't matter).
    fn has_link(&self, c: &Client) -> bool {
        c.admin || c.is_moderator || self.item.owned_by(c.session.as_ref())
    }
}

/// A `comments` / `activity` event in the versions its receivers get.
struct CommentEvent {
    cfg: Arc<crate::config::Config>,
    /// Guests don't see comments at all (`main.hide_comments_from_public`)
    hidden_from_guests: bool,
    full: Value,
    /// For visitors who don't get to see names (`is_anonymize_session`)
    nameless: Value,
}

impl CommentEvent {
    async fn new(st: &AppState, kind: &str, data: Value) -> CommentEvent {
        let mut d = data.clone();
        // only where there is a name: an edit or a pin has none
        if let Some(m) = d.as_object_mut() {
            for (k, v) in m.iter_mut() {
                match k.as_str() {
                    "username" => *v = json!("anonymous"),
                    "display_name" | "guest_name" | "username_color" | "avatar" | "avatar_file" | "banner_file" | "item_username" | "user_id" => {
                        *v = Value::Null
                    }
                    _ => {}
                }
            }
        }
        if let Some(m) = d.as_object_mut() {
            let texts = m.iter_mut().filter(|(k, _)| matches!(k.as_str(), "body" | "content")).map(|(_, v)| v);
            crate::social::comments::hide_names(st, texts).await;
        }
        let cfg = st.cfg();
        CommentEvent {
            hidden_from_guests: cfg.truthy("main.hide_comments_from_public"),
            cfg,
            full: json!({ "type": kind, "data": data }),
            nameless: json!({ "type": kind, "data": d }),
        }
    }

    fn is_author(&self, c: &Client) -> bool {
        same_user(c, &self.full["data"]["user_id"])
    }

    fn send(&self, c: &Client) {
        if self.hidden_from_guests && c.session.is_none() {
            return;
        }
        let nameless = !self.is_author(c) && is_anonymize_session(&self.cfg, c.session.as_ref());
        c.send(if nameless { &self.nameless } else { &self.full });
    }
}

/// The `activity` trigger only carries ids: add user, item and rating details.
async fn enrich_activity(st: &AppState, data: &mut Value) {
    let uid = crate::config::as_int(&data["user_id"]).and_then(|u| i32::try_from(u).ok());
    let iid = crate::config::as_int(&data["item_id"]).and_then(|u| i32::try_from(u).ok());
    let cid = crate::config::as_int(&data["id"]).and_then(|u| i32::try_from(u).ok());
    let details = match uid {
        Some(uid) => sql!(
            r#"SELECT u.id as user_id, u.user as username, uo.avatar, uo.avatar_file, uo.username_color, COALESCE((SELECT c.guest_name FROM comments c WHERE c.user_id = u.id AND c.id = "#,
            cid,
            r#"), uo.display_name) as display_name, uo.banner_file, uo.banner_position, uo.banner_size, uo.banner_repeat, i.mime, i.slug as item_slug, COALESCE(i.visibility, 0) as visibility, LOWER(i.username) as item_username,
            (SELECT tag_id FROM tags_assign WHERE item_id = i.id AND tag_id IN (1, 2) LIMIT 1) as tag_id
            FROM "user" u
            LEFT JOIN user_options uo ON u.id = uo.user_id
            LEFT JOIN items i ON i.id = "#,
            iid,
            " WHERE u.id = ",
            uid
        )
        .fetch_optional(&st.db)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("Activity broadcast error: {e}");
            None
        }),
        None => None,
    };
    let Some(d) = details else {
        data["username"] = json!("System");
        data["visibility"] = json!(0);
        data["item_username"] = Value::Null;
        return;
    };
    let or_null = |v: &Value| if crate::config::truthy(v) { v.clone() } else { Value::Null };
    data["username"] = d.val("username").clone();
    data["avatar"] = d.val("avatar").clone();
    data["avatar_file"] = d.val("avatar_file").clone();
    for k in ["banner_file", "banner_position", "banner_size", "banner_repeat"] {
        let cur = or_null(&data[k]);
        data[k] = if cur.is_null() { or_null(d.val(k)) } else { cur };
    }
    data["mime"] = d.val("mime").clone();
    data["username_color"] = d.val("username_color").clone();
    data["display_name"] = or_null(d.val("display_name"));
    data["tag_id"] = d.val("tag_id").clone();
    data["item_slug"] = if enable_item_slugs(&st.cfg()) { d.val("item_slug").clone() } else { Value::Null };
    data["visibility"] = d.val("visibility").clone();
    data["item_username"] = d.val("item_username").clone();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A socket ends with its session, and when its account's rights change.
    #[tokio::test]
    async fn sockets_follow_their_session() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let mut clients = vec![];
        for uid in [10, 11, 12] {
            let key = crate::util::sha256(&t.login(uid).await);
            let (c, rx) = client(crate::app::user_session(&t.st, uid as i64).await);
            HUB.clients.write().remove(&c.id);
            let mut c = Arc::into_inner(c).unwrap();
            c.session_key = key;
            c.is_guest = false;
            let c = Arc::new(c);
            HUB.clients.write().insert(c.id, c.clone());
            clients.push((c, rx));
        }
        let closed = async |i: usize| tokio::time::timeout(Duration::from_millis(50), clients[i].0.close.notified()).await.is_ok();
        check_sessions(&t.st).await.unwrap();
        assert!(!closed(0).await && !closed(1).await && !closed(2).await);
        sqlx::query("DELETE FROM user_sessions WHERE user_id = 10").execute(t.db()).await.unwrap();
        sqlx::query(r#"UPDATE "user" SET admin = false WHERE id = 12"#).execute(t.db()).await.unwrap();
        check_sessions(&t.st).await.unwrap();
        assert!(closed(0).await && !closed(1).await && closed(2).await);
        for (c, _) in &clients {
            HUB.clients.write().remove(&c.id);
        }
        t.finish().await;
    }

    fn client(session: Option<Session>) -> (Arc<Client>, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel(64);
        let s = session.as_ref();
        let c = Arc::new(Client {
            id: HUB.next_id.fetch_add(1, Ordering::Relaxed),
            user_id: s.map(|s| s.id),
            username: s.map(|s| s.user.clone()),
            admin: s.is_some_and(|s| s.admin),
            is_moderator: s.is_some_and(|s| s.is_moderator),
            session,
            real: Mutex::new(None),
            fingerprint: None,
            hw_fingerprint: None,
            display_name: None,
            avatar_file: None,
            avatar: None,
            username_color: None,
            prefs: Mutex::new(Prefs { receive_system: true, receive_user: true, do_not_disturb: false }),
            session_key: String::new(),
            is_guest: false,
            bot: true,
            tab_id: String::new(),
            ip: String::new(),
            ip_hash: String::new(),
            tx,
            close: Notify::new(),
        });
        HUB.clients.write().insert(c.id, c.clone());
        (c, rx)
    }

    /// The hub is one for all tests: those that send events take turns.
    static HUB_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Threads of boards that are apart from the site (crate::boards::apart) reach the boards' pages only:
    /// not the site's grid ("new_item") and not its list of new comments ("activity").
    #[tokio::test]
    async fn board_threads_apart_are_not_uploads() {
        let _turn = HUB_TURN.lock().await;
        let Some(t) = crate::testdb::open(|c| c["websrv"]["boards_everywhere"] = json!(true)).await else { return };
        sqlx::raw_sql("INSERT INTO boards (id, slug, name) VALUES (1, 'b', 'B'); INSERT INTO board_threads (item_id, board_id) VALUES (2, 1)")
            .execute(t.db())
            .await
            .unwrap();
        crate::boards::load(&t.st).await;
        let (c, mut rx) = client(crate::app::user_session(&t.st, 11).await);
        let mut kinds = Vec::new();
        for (channel, data) in [
            ("new_item", json!({ "id": 2, "username": "x", "visibility": 0 })),
            ("new_item", json!({ "id": 3, "username": "x", "visibility": 0 })),
            ("activity", json!({ "type": "comment", "id": 1, "item_id": 2, "body": "hi", "user_id": 77, "username": "x" })),
            ("comments", json!({ "type": "comment", "id": 1, "item_id": 2, "body": "hi", "user_id": 77, "username": "x" })),
        ] {
            dispatch_json(&t.st, channel, data).await;
            while let Ok(m) = rx.try_recv() {
                let kind = serde_json::from_str::<Value>(&m).unwrap()["type"].as_str().unwrap().to_string();
                if ["new_item", "new_thread", "activity", "comments"].contains(&kind.as_str()) {
                    kinds.push(kind);
                }
            }
        }
        HUB.clients.write().remove(&c.id);
        assert_eq!(kinds, ["new_thread", "new_item", "comments"]);
        t.finish().await;
    }

    /// Everybody gets the events of what they may see on the site, and nothing else.
    #[tokio::test]
    async fn live_events_follow_the_item() {
        let _turn = HUB_TURN.lock().await;
        let Some(t) = crate::testdb::open(|c| c["main"]["guest_anonymize"] = json!(true)).await else { return };
        let mut clients = vec![("guest", client(None))];
        for (name, id) in [("alice", 10), ("bob", 11), ("root", 12)] {
            clients.push((name, client(crate::app::user_session(&t.st, id).await)));
        }
        // who got the event, and what
        macro_rules! got {
            ($channel:expr, $data:expr) => {{
                dispatch_json(&t.st, $channel, $data).await;
                let mut out: Vec<(&str, String)> = vec![];
                for (name, (_, rx)) in clients.iter_mut() {
                    while let Ok(m) = rx.try_recv() {
                        // the hub is shared with the tests running next to this one: their audit
                        // entries reach every admin
                        if !m.contains(r#""type":"audit_entry""#) {
                            out.push((*name, m));
                        }
                    }
                }
                out
            }};
        }
        let names = |g: &[(&'static str, String)]| g.iter().map(|(n, _)| *n).collect::<Vec<_>>();
        let comment = |item: i64| json!({ "type": "new", "id": 1, "item_id": item, "item_slug": format!("slug{item}"), "body": "hi", "user_id": 77, "username": "carol" });
        let everyone = ["guest", "alice", "bob", "root"];

        // 2 public, 4 unrated, 5 unlisted, 6 private to alice, 7 admin-only, 8 inactive
        let g = got!("comments", comment(2));
        assert_eq!(names(&g), everyone);
        assert!(!g[0].1.contains("carol") && g[2].1.contains("carol"), "guests see no names (guest_anonymize): {g:?}");
        for key in ["body", "content"] {
            let mut quoting = comment(2);
            quoting[key] = json!(">>1 \n>Carol\n>hi\nyes @Carol");
            for channel in ["comments", "activity"] {
                let g = got!(channel, quoting.clone());
                assert!(!g[0].1.contains("Carol") && g[2].1.contains("Carol"), "{channel} {key}, a quote: {g:?}");
            }
        }
        let g = got!("comments", comment(5));
        let link: Vec<_> = g.iter().filter(|(_, m)| m.contains("slug5")).map(|(n, _)| *n).collect();
        assert_eq!((names(&g), link), (everyone.to_vec(), vec!["alice", "root"]), "the link of an unlisted item");
        for channel in ["comments", "tags", "favorites", "activity"] {
            let data = |item| if channel == "favorites" { json!({ "item_id": item, "user_id": 77, "favs": [] }) } else { comment(item) };
            assert_eq!(names(&got!(channel, data(6))), ["alice", "root"], "{channel}: private");
            assert_eq!(names(&got!(channel, data(7))), ["root"], "{channel}: admin-only");
            assert!(names(&got!(channel, data(99999))).is_empty(), "{channel}: no such item");
            assert!(!names(&got!(channel, data(8))).contains(&"bob"), "{channel}: inactive");
        }
        assert_eq!(names(&got!("activity", comment(5))), ["alice", "root"], "unlisted items aren't in the activity list");
        // an nsfw item is nothing for guests
        sqlx::query("UPDATE tags_assign SET tag_id = 2 WHERE item_id = 3 AND tag_id = 1").execute(t.db()).await.unwrap();
        assert_eq!(names(&got!("comments", comment(3))), ["alice", "bob", "root"]);
        assert_eq!(names(&got!("new_item", json!({ "id": 3, "username": "carol" }))), ["alice", "bob", "root"]);
        let g = got!("new_item", json!({ "id": 2, "username": "carol", "visibility": 0 }));
        assert_eq!(names(&g), everyone);
        assert!(!g[0].1.contains("carol"));
        // a new picture: everyone hears of it, its address only goes to those who may have the link
        let told = |g: &[(&'static str, String)], id: i64| g.iter().filter(|(_, m)| m.contains(&crate::thumbs::stem(id))).map(|(n, _)| *n).collect::<Vec<_>>();
        for (id, who) in [(2, &everyone[..]), (5, &["alice", "root"][..]), (6, &["alice", "root"][..])] {
            let g = got!("rethumb", json!({ "item_id": id, "has_coverart": false }));
            assert_eq!((names(&g), told(&g, id)), (everyone.to_vec(), who.to_vec()), "{id}");
        }
        // another file: only those who may have the link hear of it
        for (id, who) in [(2, &everyone[..]), (5, &["alice", "root"][..]), (6, &["alice", "root"][..])] {
            assert_eq!(names(&got!("item_file", json!({ "item_id": id, "old": "a.mp4", "file": "b.mp4" }))), who, "{id}");
        }
        for channel in ["comments", "favorites", "tags"] {
            let g = got!(channel, if channel == "favorites" { json!({ "item_id": 5, "user_id": 77, "favs": [] }) } else { comment(5) });
            assert!(!told(&g, 5).contains(&"bob") && !told(&g, 5).contains(&"guest"), "{channel}");
        }
        // the chat is for members
        for channel in ["global_chat", "global_chat_delete", "global_chat_topic"] {
            assert_eq!(names(&got!(channel, json!({ "id": 1, "message": "x" }))), ["alice", "bob", "root"], "{channel}");
        }
        // comments hidden from guests
        let mut cfg = (*t.st.cfg()).clone();
        cfg.raw["main"]["hide_comments_from_public"] = json!(true);
        t.st.cfg.store(Arc::new(cfg));
        assert_eq!(names(&got!("comments", comment(2))), ["alice", "bob", "root"]);
        for (_, (c, _)) in &clients {
            HUB.clients.write().remove(&c.id);
        }
        t.finish().await;
    }

    #[test]
    fn guests_linger_after_leaving() {
        let now = Instant::now();
        let mut lingering = HashMap::new();
        // Two tabs from one IP and a second guest: two guests
        assert_eq!(count_guests(["1.1.1.1", "1.1.1.1", "2.2.2.2"], &mut lingering, now), 2);
        // 2.2.2.2 follows a link: its socket is gone, but it still counts
        lingering.insert("2.2.2.2".to_string(), now + GUEST_GRACE);
        assert_eq!(count_guests(["1.1.1.1"], &mut lingering, now), 2);
        // ...and isn't counted twice once the next page connects
        assert_eq!(count_guests(["1.1.1.1", "2.2.2.2"], &mut lingering, now), 2);
        // Gone for good after the grace period
        assert_eq!(count_guests(["1.1.1.1"], &mut lingering, now + GUEST_GRACE), 1);
        assert!(lingering.is_empty());
        // No IP: not counted
        assert_eq!(count_guests([""], &mut lingering, now), 0);
    }
}
