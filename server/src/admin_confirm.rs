//! The admin dashboard's extra lock: a stolen session cookie alone doesn't open it.
//!
//! The site setting `websrv.admin_confirm` (Site settings → Admin dashboard) says what an admin has
//! to confirm with before the dashboard opens ([`Level`]): nothing, the password or a passkey, a
//! passkey, or a passkey that can't leave its device (a hardware key). A confirmation sets the
//! `admin_confirm` cookie for [`MINUTES`]; only its SHA-256 is stored (`admin_confirmations`), tied
//! to the session and to the passkey it was made with, so it ends with either of them. It lives in
//! Postgres: every server knows it.
//!
//! - **What is locked:** [`is_dashboard`] decides per route, when it is registered, not per address
//!   (some old routes also match with something in front of their path). Admin-only routes and
//!   everything under /admin; not the moderation APIs that moderators use too.
//! - **Sensitive actions** (passwords, roles, impersonation, this setting) need a confirmation made
//!   just for them: [`fresh`], used up by the action.
//! - **The passkey levels** count only with [`MIN_KEYS`] usable passkeys on the account, so losing
//!   one doesn't lock an admin out. Passkeys are then added and removed with a passkey
//!   ([`passkey_change`]), never with the password alone.
//! - **Lost them all:** `f0ckm admin-passkey-reset <user>` on the server.
//!
//! The refusal of a script's request says what is needed (`reauth: "admin"`, the `x-admin-confirm`
//! header); public/s/js/admin-confirm.js asks in place and sends the request again. A page shows
//! views/admin/confirm.html; a plain form goes there (the password works without JavaScript).

use crate::config::Config;
use crate::db::{Row, RowExt};
use crate::http::{CookieExpiry, Guard, Req, Res, Router, cookie_options, html_code, json_resp};
use crate::sql;
use crate::state::AppState;
use crate::webauthn as wa;
use axum::http::{HeaderValue, Method, header};
use axum::response::Response;
use serde_json::{Value, json};

pub const SETTING: &str = "websrv.admin_confirm";
const COOKIE: &str = "admin_confirm";
/// How long a confirmation opens the dashboard.
const MINUTES: i64 = 10;
/// How long a confirmation made for a sensitive action waits for it.
const FRESH_MINUTES: i32 = 2;
/// Usable passkeys an account needs on the passkey levels.
pub const MIN_KEYS: usize = 2;
const KIND: &str = "admin-confirm";
/// `"user".password` of an account without password login
const PASSWORD_DISABLED: &str = "!";
const HEADER: &str = "x-admin-confirm";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Off,
    /// the password or any passkey
    Confirm,
    /// any passkey
    Passkey,
    /// a passkey that stays on its device
    Hardware,
}

impl Level {
    pub fn key(self) -> &'static str {
        match self {
            Level::Off => "off",
            Level::Confirm => "confirm",
            Level::Passkey => "passkey",
            Level::Hardware => "hardware",
        }
    }

    /// Anything unknown (a setting that couldn't be loaded) asks instead of opening.
    pub fn parse(s: &str) -> Level {
        match s {
            "off" => Level::Off,
            "passkey" => Level::Passkey,
            "hardware" => Level::Hardware,
            _ => Level::Confirm,
        }
    }

    fn what(self) -> &'static str {
        if self == Level::Hardware { "hardware keys" } else { "passkeys" }
    }
}

pub fn level(cfg: &Config) -> Level {
    Level::parse(cfg.str(SETTING).unwrap_or(""))
}

/// The choices of the site setting.
pub fn pick_levels(_: &AppState) -> Vec<(String, String)> {
    [
        ("off", "Nothing extra"),
        ("confirm", "Password, passkey or hardware key"),
        ("passkey", "Passkey or hardware key (no password)"),
        ("hardware", "Hardware key only"),
    ]
    .iter()
    .map(|(v, l)| (v.to_string(), l.to_string()))
    .collect()
}

// ── What is locked ──────────────────────────────────────────────────────────

/// Is this route (its regex source or path, and its guard) part of the dashboard?
pub fn is_dashboard(key: &str, guard: Option<Guard>) -> bool {
    let path = key.replace("\\/", "/").replace('^', "");
    const OPEN: [&str; 3] = ["/admin/confirm", "/api/v2/admin/confirm", "/api/v2/admin/stop-impersonate"];
    if OPEN.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    match guard {
        Some(Guard::Auth | Guard::AdminAuth) => true,
        // what moderators (or members with the permission) do too: bans, deleting posts, share links.
        // (No guard at all: the route checks for an admin itself.)
        Some(_) if path.starts_with("/api/") => false,
        _ => path.starts_with("/admin") || path.contains("/admin/"),
    }
}

/// The lock itself, for a dashboard route: `Some` is the answer to an admin who has to confirm
/// first. Anyone else is the route's guard's business.
pub async fn check(st: &AppState, req: &mut Req) -> anyhow::Result<Option<Response>> {
    let level = level(&st.cfg());
    let Some(s) = req.session().filter(|s| s.admin) else { return Ok(None) };
    let (uid, sess) = (s.id, s.sess_id);
    if level == Level::Off || opens(st, req, level, uid, sess).await? {
        return Ok(None);
    }
    Ok(Some(refuse(st, req, Ask::new(level)).await?))
}

/// Does this browser hold a confirmation that opens the dashboard for the session `sess` of `uid`?
pub async fn opens(st: &AppState, req: &Req, level: Level, uid: i64, sess: i64) -> anyhow::Result<bool> {
    let Some(token) = token(req) else { return Ok(false) };
    let Some(row) = sql!("SELECT credential_id FROM admin_confirmations WHERE token = ", token, " AND session_id = ", sess as i32, " AND expires_at > now()")
        .fetch_optional(&st.db)
        .await?
    else {
        return Ok(false);
    };
    if level <= Level::Confirm {
        return Ok(true);
    }
    let keys = usable(&keys(st, uid).await?, level);
    Ok(keys.len() >= MIN_KEYS && row.i64("credential_id").is_some_and(|c| keys.iter().any(|k| k.id == c)))
}

/// SHA-256 of the cookie, as stored.
fn token(req: &Req) -> Option<String> {
    req.cookie(COOKIE).filter(|c| !c.is_empty()).map(crate::util::sha256)
}

// ── The account's passkeys ──────────────────────────────────────────────────

#[derive(Clone)]
struct Key {
    id: i64,
    cred_id: String,
    synced: bool,
}

async fn keys(st: &AppState, uid: i64) -> anyhow::Result<Vec<Key>> {
    let rows: Vec<Row> = sql!("SELECT id, cred_id, passkey, aaguid FROM webauthn_credentials WHERE user_id = ", uid as i32).fetch_all(&st.db).await?;
    Ok(rows
        .iter()
        .map(|r| Key { id: r.i64("id").unwrap_or(0), cred_id: r.string("cred_id"), synced: wa::can_sync(r.val("passkey"), r.str("aaguid")) })
        .collect())
}

fn usable(keys: &[Key], level: Level) -> Vec<Key> {
    keys.iter().filter(|k| level != Level::Hardware || !k.synced).cloned().collect()
}

// ── Asking ──────────────────────────────────────────────────────────────────

/// What has to be confirmed, and with what.
#[derive(Debug, Clone, Copy)]
struct Ask {
    level: Level,
    /// made for the action that asks, not just for the dashboard
    fresh: bool,
    /// another passkey than the ones this session confirmed with already
    second: bool,
    /// any passkey of the account will do, however many there are (to add or remove one)
    any: bool,
}

impl Ask {
    fn new(level: Level) -> Ask {
        Ask { level, fresh: false, second: false, any: false }
    }

    /// From the fields a page or script sends back; only picks what the browser offers.
    fn from_body(body: &Value, current: Level) -> Ask {
        let on = |k: &str| body.get(k).is_some_and(|v| matches!(v.as_str(), Some("1" | "true")) || v.as_bool() == Some(true));
        let level = body.get("level").and_then(Value::as_str).map(Level::parse).unwrap_or(current);
        Ask { level, fresh: on("fresh"), second: on("second"), any: on("any") }
    }
}

async fn has_password(st: &AppState, uid: i64) -> anyhow::Result<bool> {
    let hash = password_hash(st, uid).await?;
    Ok(!hash.is_empty() && hash != PASSWORD_DISABLED)
}

async fn password_hash(st: &AppState, uid: i64) -> anyhow::Result<String> {
    Ok(sql!(r#"SELECT password FROM "user" WHERE id = "#, uid as i32).fetch_optional(&st.db).await?.map(|r| r.string("password")).unwrap_or_default())
}

/// Too few usable passkeys for this level: what to do about it.
fn too_few(level: Level, have: usize) -> String {
    let what = level.what();
    let n = if have == 0 { "none".to_string() } else { format!("only {have}") };
    format!("The admin dashboard needs {MIN_KEYS} {what} on your account (one is the spare), and it has {n}. Add them under Settings → Passkeys.")
}

/// What the dialog and the page show.
async fn describe(st: &AppState, uid: i64, ask: Ask) -> anyhow::Result<Value> {
    let all = keys(st, uid).await?;
    let keys = if ask.any { all } else { usable(&all, ask.level) };
    let password = ask.level <= Level::Confirm && !ask.second && has_password(st, uid).await?;
    let blocked = (ask.level >= Level::Passkey && !ask.any && keys.len() < MIN_KEYS).then(|| too_few(ask.level, keys.len()));
    let key = if ask.level == Level::Hardware && !ask.any { "hardware key" } else { "passkey" };
    let text = match (&blocked, ask.second, password, ask.fresh) {
        (Some(b), ..) => b.clone(),
        (_, true, ..) => format!("That one works. Now confirm with another {key}, so you know your spare works too."),
        (_, _, true, true) => "This action asks again: confirm with your password or a passkey.".into(),
        (_, _, true, false) => format!("Confirm it's you with your password or a passkey. The dashboard stays open for {MINUTES} minutes."),
        (_, _, false, true) => format!("This action asks again: confirm with your {key}."),
        (_, _, false, false) => format!("Confirm it's you with your {key}. The dashboard stays open for {MINUTES} minutes."),
    };
    Ok(json!({
        "text": text,
        "blocked": blocked.is_some(),
        "password": password,
        "passkey": blocked.is_none() && !keys.is_empty(),
        "level": ask.level.key(),
        "fresh": ask.fresh,
        "second": ask.second,
        "any": ask.any,
    }))
}

/// The answer to a request that needs a confirmation first.
async fn refuse(st: &AppState, req: &mut Req, ask: Ask) -> anyhow::Result<Response> {
    let uid = req.session().map(|s| s.id).unwrap_or(0);
    let info = describe(st, uid, ask).await?;
    // (not for a hover prefetch: the frontends keep those pages for a moment)
    let page = req.method == Method::GET && !req.is_api() && !req.accepts_json() && !req.is_prefetch();
    let mut r = if page {
        let back = req.original_url.clone();
        html_code(render(st, req, &info, &back), 403)
    } else if is_plain_form(req) {
        // a plain form (no JavaScript): confirm, then do it again
        let back = req.post_str("back").await.and_then(|b| crate::nojs::safe_back(&b)).unwrap_or_else(|| "/admin".into());
        crate::http::redirect_code(&confirm_url(&back, ask), 303)
    } else {
        json_resp(&json!({ "success": false, "msg": info["text"], "message": info["text"], "reauth": "admin", "confirm": info }), 403)
    };
    r.headers_mut().insert(HEADER, HeaderValue::from_static("1"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(r)
}

/// A browser's own form post, not a script's request.
fn is_plain_form(req: &Req) -> bool {
    let ct = req.content_type().to_ascii_lowercase();
    req.method == Method::POST
        && !crate::auth::is_ajax(req)
        && req.header("accept").is_some_and(|a| a.contains("text/html"))
        && (ct.starts_with("application/x-www-form-urlencoded") || ct.starts_with("multipart/form-data"))
}

fn confirm_url(back: &str, ask: Ask) -> String {
    let mut u = format!("/admin/confirm?back={}&level={}", crate::util::encode_uri_component(back), ask.level.key());
    for (on, k) in [(ask.fresh, "fresh"), (ask.second, "second"), (ask.any, "any")] {
        if on {
            u.push_str(&format!("&{k}=1"));
        }
    }
    u
}

fn render(st: &AppState, req: &Req, info: &Value, back: &str) -> String {
    let back = crate::nojs::safe_back(back).unwrap_or_else(|| "/admin".into());
    crate::tpl::render(st, Some(req), "admin/confirm", json!({ "session": req.session_value(), "tmp": null, "confirm": info, "back": back }))
}

// ── Sensitive actions ───────────────────────────────────────────────────────

/// For an action that needs a confirmation of its own: `Some` asks for it, `None` means it was made
/// just now (and is used up).
pub async fn fresh(st: &AppState, req: &mut Req) -> anyhow::Result<Option<Response>> {
    let level = level(&st.cfg());
    if level == Level::Off {
        return Ok(None);
    }
    take_fresh(st, req, Ask { fresh: true, ..Ask::new(level) }).await
}

async fn take_fresh(st: &AppState, req: &mut Req, ask: Ask) -> anyhow::Result<Option<Response>> {
    let (uid, sess) = req.session().map(|s| (s.id, s.sess_id)).unwrap_or((0, 0));
    let used = match token(req) {
        Some(t) => {
            sql!(
                "UPDATE admin_confirmations SET fresh = false WHERE token = ",
                t,
                " AND session_id = ",
                sess as i32,
                " AND fresh AND created_at > now() - make_interval(mins => ",
                FRESH_MINUTES,
                ") RETURNING credential_id"
            )
            .fetch_optional(&st.db)
            .await?
        }
        None => None,
    };
    let ok = match used {
        Some(_) if ask.level <= Level::Confirm => true,
        Some(row) => {
            let all = keys(st, uid).await?;
            let keys = if ask.any { all } else { usable(&all, ask.level) };
            (ask.any || keys.len() >= MIN_KEYS) && row.i64("credential_id").is_some_and(|c| keys.iter().any(|k| k.id == c))
        }
        None => false,
    };
    if ok { Ok(None) } else { Ok(Some(refuse(st, req, ask).await?)) }
}

/// What has to happen before an admin's passkeys change ([`passkey_change`]).
pub enum PasskeyChange {
    /// as for any account
    AsUsual,
    /// confirmed with a passkey just now
    Confirmed,
    Refused(Response),
}

/// An admin adds (`remove` = None) or removes a passkey. On the passkey levels that needs another
/// passkey of the account, and never leaves fewer than [`MIN_KEYS`] usable ones. Only the very first
/// passkey is added with the password.
pub async fn passkey_change(st: &AppState, req: &mut Req, remove: Option<&str>) -> anyhow::Result<PasskeyChange> {
    let level = level(&st.cfg());
    let Some(uid) = req.session().filter(|s| s.admin).map(|s| s.id) else { return Ok(PasskeyChange::AsUsual) };
    if level < Level::Passkey {
        return Ok(PasskeyChange::AsUsual);
    }
    let all = keys(st, uid).await?;
    if let Some(cred) = remove {
        let usable = usable(&all, level);
        if usable.iter().any(|k| k.cred_id == cred) && usable.len() <= MIN_KEYS {
            let msg = format!("The admin dashboard needs {MIN_KEYS} {} on your account. Add another one before you remove this one.", level.what());
            return Ok(PasskeyChange::Refused(json_resp(&json!({ "success": false, "msg": msg }), 400)));
        }
    }
    if all.is_empty() {
        return Ok(PasskeyChange::AsUsual);
    }
    let ask = Ask { level, fresh: true, second: false, any: true };
    Ok(match take_fresh(st, req, ask).await? {
        Some(r) => PasskeyChange::Refused(r),
        None => PasskeyChange::Confirmed,
    })
}

/// May this setting change from the current level to `to`? Both the old and the new level have to be
/// met, with a confirmation made for it; a passkey level is only switched on once two different
/// passkeys confirmed in this session, so nobody locks themselves out.
pub async fn level_change(st: &AppState, req: &mut Req, to: Level) -> anyhow::Result<Option<Response>> {
    let from = level(&st.cfg());
    if from == to {
        return Ok(None);
    }
    let need = from.max(to);
    let (uid, sess) = req.session().map(|s| (s.id, s.sess_id)).unwrap_or((0, 0));
    let mut ask = Ask { level: need, fresh: true, second: false, any: false };
    if need >= Level::Passkey {
        let keys = usable(&keys(st, uid).await?, need);
        if keys.len() < MIN_KEYS {
            return Ok(Some(json_resp(&json!({ "success": false, "msg": too_few(need, keys.len()), "field": SETTING }), 200)));
        }
        if to > from {
            let used = confirmed_with(st, sess).await?;
            let n = keys.iter().filter(|k| used.contains(&k.id)).count();
            if n < MIN_KEYS {
                ask.second = n > 0;
                return Ok(Some(refuse(st, req, ask).await?));
            }
        }
    }
    take_fresh(st, req, ask).await
}

/// The other admins who can't open the dashboard on this level yet.
pub async fn admins_without(st: &AppState, level: Level, me: i64) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    if level < Level::Passkey {
        return Ok(out);
    }
    let rows = sql!(r#"SELECT id, "user" AS name FROM "user" WHERE admin = true AND id <> "#, me as i32, " ORDER BY id").fetch_all(&st.db).await?;
    for r in rows {
        if usable(&keys(st, r.i64("id").unwrap_or(0)).await?, level).len() < MIN_KEYS {
            out.push(r.string("name"));
        }
    }
    Ok(out)
}

/// The passkeys this session confirmed with in the last [`MINUTES`].
async fn confirmed_with(st: &AppState, sess: i64) -> anyhow::Result<Vec<i64>> {
    let rows = sql!(
        "SELECT DISTINCT credential_id FROM admin_confirmations WHERE session_id = ",
        sess as i32,
        " AND credential_id IS NOT NULL AND expires_at > now()"
    )
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().filter_map(|r| r.i64("credential_id")).collect())
}

// ── Confirming ──────────────────────────────────────────────────────────────

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/confirm\/?$", Guard::Auth, page);
    r.post_g(r"^\/api\/v2\/admin\/confirm\/?$", Guard::Auth, with_password);
    r.post_g(r"^\/api\/v2\/admin\/confirm\/begin\/?$", Guard::Auth, begin);
    r.post_g(r"^\/api\/v2\/admin\/confirm\/finish\/?$", Guard::Auth, finish);
}

fn fail(msg: &str, code: u16) -> Res {
    Ok(json_resp(&json!({ "success": false, "msg": msg }), code))
}

/// Stores the confirmation and hands its cookie to this browser.
async fn grant(st: &AppState, req: &Req, credential: Option<i64>, fresh: bool) -> anyhow::Result<()> {
    let sess = req.session().map(|s| s.sess_id).unwrap_or(0);
    let value = crate::util::random_hex(32);
    sql!("DELETE FROM admin_confirmations WHERE expires_at <= now()").execute(&st.db).await?;
    sql!(
        "INSERT INTO admin_confirmations (token, session_id, credential_id, expires_at, fresh) VALUES (",
        crate::util::sha256(&value),
        ", ",
        sess as i32,
        ", ",
        credential.map(|c| c as i32),
        ", now() + make_interval(mins => ",
        MINUTES as i32,
        "), ",
        fresh,
        ")"
    )
    .execute(&st.db)
    .await?;
    // never sent along from another site's pages
    let attrs = cookie_options(&st.cfg(), CookieExpiry::MaxAge(MINUTES * 60), true).replace("SameSite=Lax", "SameSite=Strict");
    req.set_cookie(format!("{COOKIE}={value}; {attrs}"));
    Ok(())
}

async fn page(st: AppState, req: Req) -> Res {
    let q = Value::Object(["level", "fresh", "second", "any"].iter().filter_map(|k| req.query(k).map(|v| (k.to_string(), json!(v)))).collect());
    let ask = Ask::from_body(&q, level(&st.cfg()));
    let info = describe(&st, req.session().map(|s| s.id).unwrap_or(0), ask).await?;
    let back = req.query("back").unwrap_or("/admin").to_string();
    Ok(html_code(render(&st, &req, &info, &back), 200))
}

/// The password, unless only passkeys count. Guesses are limited like logins.
async fn with_password(st: AppState, mut req: Req) -> Res {
    let level = level(&st.cfg());
    let body = req.post_value().await;
    let ask = Ask::from_body(&body, level);
    if level >= Level::Passkey {
        return fail("This site's dashboard only opens with a passkey.", 403);
    }
    let (uid, login) = req.session().map(|s| (s.id, s.login.clone())).unwrap_or_default();
    let hash = password_hash(&st, uid).await?;
    if hash.is_empty() || hash == PASSWORD_DISABLED {
        return fail("Your account has no password. Confirm with a passkey.", 400);
    }
    let Some(password) = body.get("current_password").and_then(Value::as_str).filter(|p| !p.is_empty()) else {
        return fail("Enter your password.", 400);
    };
    let ip = req.real_ip();
    if crate::security::is_rate_limited(&st, &ip, Some(&login), "admin_confirm").await {
        return fail("Too many wrong passwords. Try again later, or confirm with a passkey.", 429);
    }
    let ok = crate::util::verify_password(password.to_string(), hash).await;
    crate::security::record_attempt(&st, &ip, Some(&login), "admin_confirm", ok).await;
    if !ok {
        return fail("Wrong password.", 401);
    }
    grant(&st, &req, None, ask.fresh).await?;
    Ok(json_resp(&json!({ "success": true }), 200))
}

async fn begin(st: AppState, mut req: Req) -> Res {
    let cfg = st.cfg();
    let body = req.post_value().await;
    let ask = Ask::from_body(&body, level(&cfg));
    let (uid, sess) = req.session().map(|s| (s.id, s.sess_id)).unwrap_or((0, 0));
    let all = keys(&st, uid).await?;
    let mut keys = if ask.any { all } else { usable(&all, ask.level) };
    if ask.second {
        let used = confirmed_with(&st, sess).await?;
        keys.retain(|k| !used.contains(&k.id));
    }
    if keys.is_empty() {
        return fail("Your account has no passkey for this. Add one under Settings → Passkeys.", 400);
    }
    // the browser offers only these; what counts is checked when the confirmation is used
    let allow: Vec<Value> = keys.iter().map(|k| json!({ "type": "public-key", "id": k.cred_id })).collect();
    let mut options = match wa::start_authentication_for(&cfg, &req, KIND, uid, json!({ "sess": sess, "fresh": ask.fresh })) {
        Ok(o) => o,
        // too many in a minute, or this address can't have passkeys
        Err(e) => return fail(&format!("{e}."), 429),
    };
    options["allowCredentials"] = json!(allow);
    Ok(json_resp(&json!({ "success": true, "options": options }), 200))
}

async fn finish(st: AppState, mut req: Req) -> Res {
    let body = req.post_value().await;
    let field = |k: &str| body.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    if ["challenge", "clientDataJSON", "authenticatorData", "signature", "credentialId"].iter().any(|k| field(k).is_none()) {
        return fail("Missing required WebAuthn fields", 400);
    }
    let cred_id = field("credentialId").unwrap_or_default().to_string();
    let Ok(pending) = wa::take_for(&body) else { return fail("Challenge expired or invalid. Try again.", 400) };
    let (uid, sess) = req.session().map(|s| (s.id, s.sess_id)).unwrap_or((0, 0));
    let extra = pending.extra.clone().unwrap_or(Value::Null);
    // started by this very session, for this
    if pending.kind != KIND || pending.user_id != Some(uid) || extra["sess"].as_i64() != Some(sess) || sess == 0 {
        return fail("Challenge mismatch", 400);
    }
    let Some(row) = sql!(
        "SELECT id, passkey, user_handle::text AS user_handle FROM webauthn_credentials WHERE cred_id = ",
        cred_id.clone(),
        " AND user_id = ",
        uid as i32,
        " LIMIT 1"
    )
    .fetch_optional(&st.db)
    .await?
    else {
        return fail("This passkey doesn't belong to your account.", 401);
    };
    let stored = wa::Stored { passkey: row.val("passkey"), user_handle: row.str("user_handle") };
    let updated = match wa::finish_authentication(&st.cfg(), &req, pending, &body, stored) {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("[ADMIN CONFIRM] passkey verification failed: {e}");
            return fail(&format!("The passkey was not accepted: {e}"), 401);
        }
    };
    wa::touch(&st, &cred_id, updated).await?;
    grant(&st, &req, row.i64("id"), extra["fresh"].as_bool() == Some(true)).await?;
    Ok(json_resp(&json!({ "success": true }), 200))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdb::{Page, TestDb};
    use crate::webauthn::tests::{Authenticator, UP_UV, UP_UV_AT};
    use uuid::Uuid;

    const PASSWORD: &str = "correct horse battery staple";
    const ORIGIN: &str = "http://localhost";
    /// backup eligible + backed up: a password manager's passkey
    const SYNCED: u8 = 0x08 | 0x10;

    #[test]
    fn levels() {
        assert!(Level::Off < Level::Confirm && Level::Confirm < Level::Passkey && Level::Passkey < Level::Hardware);
        for l in [Level::Off, Level::Confirm, Level::Passkey, Level::Hardware] {
            assert_eq!(Level::parse(l.key()), l);
        }
        assert_eq!(Level::parse(""), Level::Confirm, "a setting that isn't there asks");
        let mut cfg = Config { raw: json!({}), paths: crate::config::resolve_paths(std::path::Path::new(".")), base: ".".into() };
        assert_eq!(level(&cfg), Level::Confirm);
        cfg.raw = json!({ "websrv": { "admin_confirm": "off" } });
        assert_eq!(level(&cfg), Level::Off);
    }

    #[test]
    fn dashboard_routes() {
        let perm = Some(Guard::Perm(crate::perms::P::ModBan));
        for (key, guard) in [
            (r"^\/admin(\/)?$", Some(Guard::Auth)),
            (r"^\/admin\/bans(\/)?$", perm),
            (r"^\/api\/v2\/admin\/users\/set-role\/?$", Some(Guard::Auth)),
            (r"^\/api\/v2\/admin\/impersonate\/?$", Some(Guard::AdminAuth)),
            (r"\/api\/v2\/admin\/emojis\/(?<id>\d+)\/delete", None),
            ("/api/v2/admin/sticker-packs", None),
            ("/admin/fonts/upload", None),
            (r"^\/mod\/trash\/purge\/?$", Some(Guard::Auth)),
            (r"^\/mod\/audit\/export\/?$", Some(Guard::Auth)),
        ] {
            assert!(is_dashboard(key, guard), "{key}");
        }
        for (key, guard) in [
            (r"^\/mod(\/)?$", Some(Guard::ModAuth)),
            (r"^\/api\/v2\/admin\/ban\/?$", perm),
            (r"^\/api\/v2\/admin\/deletepost$", perm),
            (r"^\/api\/v2\/admin\/delete-album-item$", Some(Guard::LoggedIn)),
            (r"^\/api\/v2\/admin\/stop-impersonate\/?$", None),
            (r"^\/admin\/confirm\/?$", Some(Guard::Auth)),
            (r"^\/api\/v2\/admin\/confirm\/finish\/?$", Some(Guard::Auth)),
            (r"^\/settings(\/)?$", Some(Guard::LoggedIn)),
        ] {
            assert!(!is_dashboard(key, guard), "{key}");
        }
    }

    /// An admin's browser: the session cookie, and the confirmation's once there is one.
    struct Browser<'a> {
        t: &'a TestDb,
        session: String,
        confirmed: Option<String>,
    }

    impl Browser<'_> {
        fn cookies(&self) -> String {
            let c = self.confirmed.as_ref().map(|c| format!("; {COOKIE}={c}")).unwrap_or_default();
            format!("session={}{c}", self.session)
        }

        async fn get(&self, path: &str) -> Page {
            self.t.get(path, Some(&self.cookies())).await
        }

        async fn post(&mut self, path: &str, fields: &[(&str, &str)]) -> Value {
            self.send(path, fields, true).await.1
        }

        async fn send(&mut self, path: &str, fields: &[(&str, &str)], json: bool) -> (Page, Value) {
            // (every test comes from the same address)
            crate::webauthn::tests::forget_starts();
            let mut f = vec![("csrf_token", "testcsrf")];
            f.extend_from_slice(fields);
            let p = self.t.post(path, &f, &self.cookies(), json).await;
            if let Some(c) = p.cookies.iter().find_map(|c| c.strip_prefix("admin_confirm=")) {
                assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.contains("Max-Age=600"), "{c}");
                self.confirmed = c.split(';').next().map(str::to_string);
            }
            let v = serde_json::from_str(&p.body).unwrap_or(Value::Null);
            (p, v)
        }

        async fn finish(&mut self, path: &str, body: &Value) -> Value {
            let f: Vec<(&str, &str)> = body.as_object().unwrap().iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap())).collect();
            self.post(path, &f).await
        }

        /// Settings → Passkeys → Add
        async fn add_key(&mut self, flags: u8) -> Result<(Authenticator, Uuid), Value> {
            let a = Authenticator::new();
            let b = self.post("/api/v2/settings/passkeys/register/begin", &[("current_password", PASSWORD)]).await;
            if b["success"] != true {
                return Err(b);
            }
            use base64::Engine;
            let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b["options"]["user"]["id"].as_str().unwrap()).unwrap();
            let r = self.finish("/api/v2/settings/passkeys/register/finish", &a.create(&b["options"], ORIGIN, UP_UV_AT | flags)).await;
            assert_eq!(r["success"], true, "{r}");
            Ok((a, Uuid::from_slice(&id).unwrap()))
        }

        /// Confirms with a passkey as the dialog does, for what the refusal `asked`.
        async fn tap(&mut self, key: &mut (Authenticator, Uuid), flags: u8, asked: &Value) -> Value {
            let on = |k: &str| if asked["confirm"][k] == true { "1" } else { "" };
            let level = asked["confirm"]["level"].as_str().unwrap_or("passkey").to_string();
            let f = [("level", level.as_str()), ("fresh", on("fresh")), ("second", on("second")), ("any", on("any"))];
            let b = self.post("/api/v2/admin/confirm/begin", &f).await;
            if b["success"] != true {
                return b;
            }
            let offered = b["options"]["allowCredentials"].as_array().unwrap().iter().any(|c| c["id"] == key.0.id().as_str());
            let body = key.0.get(&b["options"], ORIGIN, UP_UV | flags, &key.1);
            let mut r = self.finish("/api/v2/admin/confirm/finish", &body).await;
            r["offered"] = json!(offered);
            r
        }

        async fn set_level(&mut self, level: &str) -> Value {
            self.post("/api/v2/admin/settings", &[("section", "admin"), ("set:websrv.admin_confirm", level)]).await
        }
    }

    async fn root(t: &TestDb) -> Browser<'_> {
        let hash = crate::util::hash_password(PASSWORD.to_string()).await;
        sqlx::query(r#"UPDATE "user" SET password = $1 WHERE id = 12"#).bind(hash).execute(t.db()).await.unwrap();
        Browser { t, session: t.login(12).await, confirmed: None }
    }

    /// The password level: switched on with the password, then the dashboard asks for it.
    #[tokio::test]
    async fn the_password_opens_the_dashboard() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let mut b = root(&t).await;
        assert_eq!(b.get("/admin").await.status, 200, "off by default");

        let asked = b.set_level("confirm").await;
        assert_eq!((&asked["reauth"], &asked["confirm"]["password"], &asked["confirm"]["fresh"]), (&json!("admin"), &json!(true), &json!(true)), "{asked}");
        assert_eq!(b.post("/api/v2/admin/confirm", &[("current_password", "wrong")]).await["success"], false);
        assert!(b.confirmed.is_none());
        assert_eq!(b.post("/api/v2/admin/confirm", &[("current_password", PASSWORD), ("fresh", "1")]).await["success"], true);
        assert_eq!(b.set_level("confirm").await["success"], true);
        assert_eq!(b.get("/admin").await.status, 200);

        // the session cookie alone, or with another session's confirmation, opens nothing
        let stolen = Browser { t: &t, session: b.session.clone(), confirmed: None };
        let p = stolen.get("/admin").await;
        assert_eq!(p.status, 403);
        assert!(p.body.contains(r#"action="/api/v2/admin/confirm""#) && p.body.contains(r#"data-back="/admin""#), "{}", p.body);
        assert!(!p.body.contains("adm-stats"));
        let other = Browser { t: &t, session: t.login(12).await, confirmed: b.confirmed.clone() };
        assert_eq!(other.get("/admin").await.status, 403);
        // the rest of the site stays as it is
        assert_eq!(stolen.get("/mod").await.status, 200);
        assert_eq!(stolen.get("/settings").await.status, 200);

        // without JavaScript: a refused form goes to the confirm page, the password back to where it was
        let mut plain = Browser { t: &t, session: b.session.clone(), confirmed: None };
        let (p, _) = plain.send("/api/v2/admin/settings", &[("section", "admin"), ("back", "/admin/settings")], false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/admin/confirm?back=%2Fadmin%2Fsettings&level=confirm")));
        let (p, _) = plain.send("/api/v2/admin/confirm", &[("current_password", PASSWORD), ("back", "/admin/settings")], false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/admin/settings")));
        assert_eq!(plain.get("/admin/settings").await.status, 200);

        // a moderator's and a stranger's answers don't change
        let alice = format!("session={}", t.login(10).await);
        assert_eq!(t.get("/admin", Some(&alice)).await.status, 401);
        assert_eq!(t.get("/admin", None).await.status, 401);

        // it runs out, and ends with the session
        sqlx::query("UPDATE admin_confirmations SET expires_at = now()").execute(t.db()).await.unwrap();
        assert_eq!(b.get("/admin").await.status, 403);
        crate::auth::destroy_user_sessions(&t.st, 12).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM admin_confirmations").fetch_one(t.db()).await.unwrap();
        assert_eq!(n, 0);
        t.finish().await;
    }

    /// Guessing the password is limited, also from a stolen session.
    #[tokio::test]
    async fn password_guesses_are_limited() {
        let Some(t) = crate::testdb::open(|c| c["websrv"]["admin_confirm"] = "confirm".into()).await else { return };
        let mut b = root(&t).await;
        assert_eq!(b.post("/api/v2/admin/confirm", &[("current_password", PASSWORD)]).await["success"], true);
        let mut last = Value::Null;
        for _ in 0..30 {
            last = b.post("/api/v2/admin/confirm", &[("current_password", "wrong")]).await;
            if last["msg"].as_str().unwrap().starts_with("Too many") {
                break;
            }
        }
        assert!(last["msg"].as_str().unwrap().starts_with("Too many"), "{last}");
        assert_eq!(b.post("/api/v2/admin/confirm", &[("current_password", PASSWORD)]).await["success"], false);
        // an open dashboard isn't enough to lift that limit and guess on (/admin/logins)
        let asked = b.post("/api/v2/admin/logins/unlock", &[("by", "name"), ("value", "root")]).await;
        assert_eq!((&asked["reauth"], &asked["confirm"]["fresh"]), (&json!("admin"), &json!(true)), "{asked}");
        t.finish().await;
    }

    /// The passkey level, from switching it on to what a thief with the cookie and the password gets.
    #[tokio::test]
    async fn passkeys_only() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let mut b = root(&t).await;
        let r = b.set_level("passkey").await;
        assert!(r["msg"].as_str().unwrap().contains("needs 2 passkeys") && r["reauth"].is_null(), "{r}");
        let mut one = b.add_key(0).await.unwrap();
        assert!(b.set_level("passkey").await["msg"].as_str().unwrap().contains("only 1"));
        let mut two = b.add_key(SYNCED).await.unwrap();

        // both have to work before it is on; the same one twice doesn't do
        let asked = b.set_level("passkey").await;
        assert_eq!((&asked["confirm"]["passkey"], &asked["confirm"]["password"], &asked["confirm"]["second"]), (&json!(true), &json!(false), &json!(false)));
        assert_eq!(b.tap(&mut one, 0, &asked).await["success"], true);
        let asked = b.set_level("passkey").await;
        assert_eq!(asked["confirm"]["second"], true, "{asked}");
        assert_eq!(b.tap(&mut one, 0, &asked).await["offered"], false);
        assert_eq!(b.set_level("passkey").await["confirm"]["second"], true);
        assert_eq!(b.tap(&mut two, SYNCED, &asked).await["success"], true);
        let r = b.set_level("passkey").await;
        assert_eq!(r["success"], true, "{r}");
        assert_eq!(b.get("/admin").await.status, 200);

        // a thief with the session and the password
        let mut thief = Browser { t: &t, session: b.session.clone(), confirmed: None };
        for path in ["/admin", "/admin/users", "/admin/bans", "/admin/settings"] {
            assert_eq!(thief.get(path).await.status, 403, "{path}");
        }
        for path in
            ["/api/v2/admin/users/set-role", "/api/v2/admin/emojis/1/delete", "/mod/trash/purge-all", "/api/v2/admin/settings", "/admin/brand_image/delete"]
        {
            let (p, v) = thief.send(path, &[], true).await;
            assert_eq!((p.status, &v["reauth"]), (403, &json!("admin")), "{path}: {}", p.body);
        }
        assert_eq!(thief.send("/x/api/v2/admin/emojis/1/delete", &[], true).await.0.status, 404, "no route in the middle of a path");
        assert_eq!(thief.post("/api/v2/admin/confirm", &[("current_password", PASSWORD)]).await["success"], false);
        assert_eq!(thief.add_key(0).await.err().unwrap()["reauth"], "admin", "no passkey of their own");
        let r = thief.post("/api/v2/settings/passkeys/delete", &[("credential_id", &one.0.id())]).await;
        assert!(r["msg"].as_str().unwrap().contains("Add another one"), "{r}");
        // someone else's passkey
        let mut foreign = (Authenticator::new(), one.1);
        assert_eq!(thief.tap(&mut foreign, 0, &Value::Null).await["success"], false);
        assert!(thief.confirmed.is_none());

        // sensitive actions ask again, once each
        let role = [("user_id", "10"), ("role", "mod")];
        let asked = b.post("/api/v2/admin/users/set-role", &role).await;
        assert_eq!(asked["confirm"]["fresh"], true, "{asked}");
        b.tap(&mut one, 0, &asked).await;
        assert_eq!(b.post("/api/v2/admin/users/set-role", &role).await["success"], true);
        assert_eq!(b.post("/api/v2/admin/users/set-role", &role).await["reauth"], "admin", "used up");
        assert_eq!(b.get("/admin").await.status, 200, "the dashboard stays open");

        // a third passkey: confirmed with one of the others; then one may go
        let asked = b.add_key(0).await.err().unwrap();
        assert_eq!(asked["confirm"]["any"], true);
        b.tap(&mut two, SYNCED, &asked).await;
        let mut three = b.add_key(0).await.unwrap();
        let gone = [("credential_id", two.0.id())];
        let gone = [(gone[0].0, gone[0].1.as_str())];
        let asked = b.post("/api/v2/settings/passkeys/delete", &gone).await;
        assert_eq!(asked["reauth"], "admin");
        b.tap(&mut three, 0, &asked).await;
        assert_eq!(b.post("/api/v2/settings/passkeys/delete", &gone).await["success"], true);

        // lowering it asks too; the password doesn't do
        let asked = b.set_level("off").await;
        assert_eq!((&asked["confirm"]["level"], &asked["confirm"]["password"]), (&json!("passkey"), &json!(false)));
        b.tap(&mut one, 0, &asked).await;
        assert_eq!(b.set_level("off").await["success"], true);
        assert_eq!(thief.get("/admin").await.status, 200);
        t.finish().await;
    }

    /// Any account: a passkey it has confirms the next one, the password still does when typed.
    #[tokio::test]
    async fn a_passkey_confirms_the_next_one() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let mut b = root(&t).await;
        const BEGIN: &str = "/api/v2/settings/passkeys/register/begin";
        let r = b.post(BEGIN, &[]).await;
        assert!(r["success"] == false && r["reauth"].is_null(), "the first one takes the password: {r}");
        let mut one = b.add_key(0).await.unwrap();
        assert_eq!(b.post(BEGIN, &[]).await["reauth"], "passkey");
        assert_eq!(b.post(BEGIN, &[("current_password", "wrong")]).await["success"], false);
        assert_eq!(b.post(BEGIN, &[("current_password", PASSWORD)]).await["success"], true);
        let c = b.post("/api/v2/settings/passkeys/confirm/begin", &[]).await;
        let body = one.0.get(&c["options"], ORIGIN, UP_UV, &one.1);
        assert_eq!(b.finish("/api/v2/settings/passkeys/confirm/finish", &body).await["success"], true);
        assert_eq!(b.post(BEGIN, &[]).await["success"], true);
        t.finish().await;
    }

    /// Hardware keys only: a password manager's passkeys don't count.
    #[tokio::test]
    async fn hardware_keys_only() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let mut b = root(&t).await;
        let mut soft = b.add_key(SYNCED).await.unwrap();
        let mut one = b.add_key(0).await.unwrap();
        assert!(b.set_level("hardware").await["msg"].as_str().unwrap().contains("needs 2 hardware keys"));
        let mut two = b.add_key(0).await.unwrap();
        for key in [&mut one, &mut two] {
            let asked = b.set_level("hardware").await;
            assert_eq!(b.tap(key, 0, &asked).await["offered"], true);
        }
        assert_eq!(b.set_level("hardware").await["success"], true);
        assert_eq!(b.get("/admin").await.status, 200);

        // confirming with the password manager's works as a ceremony, but opens nothing
        let mut c = Browser { t: &t, session: b.session.clone(), confirmed: None };
        let r = c.tap(&mut soft, SYNCED, &json!({ "confirm": { "level": "hardware" } })).await;
        assert_eq!((&r["success"], &r["offered"]), (&json!(true), &json!(false)));
        assert_eq!(c.get("/admin").await.status, 403);
        // the list says which is which
        let list = serde_json::from_str::<Value>(&b.get("/api/v2/settings/passkeys").await.body).unwrap();
        let synced: Vec<bool> = list["passkeys"].as_array().unwrap().iter().map(|p| p["synced"].as_bool().unwrap()).collect();
        assert_eq!(synced.iter().filter(|s| **s).count(), 1);
        assert!(list["passkeys"][0].get("passkey").is_none(), "{list}");

        // easing it to every passkey
        let asked = b.set_level("passkey").await;
        assert_eq!(asked["confirm"]["level"], "hardware");
        b.tap(&mut one, 0, &asked).await;
        assert_eq!(b.set_level("passkey").await["success"], true);
        assert_eq!(c.get("/admin").await.status, 200, "now it counts");

        // all lost: the server's command removes them, the password gets the next ones in
        let args = crate::cli::Args::parse(&["root".into(), "--yes".into()], &["--yes"], &[]).unwrap();
        assert_eq!(crate::cli::admin_passkey_reset(&t.st, &args).await.unwrap(), 0);
        let mut b = Browser { t: &t, session: t.login(12).await, confirmed: None };
        assert!(b.get("/admin").await.body.contains("needs 2 passkeys"));
        let mut one = b.add_key(0).await.unwrap();
        let asked = b.add_key(0).await.err().unwrap();
        b.tap(&mut one, 0, &asked).await;
        b.add_key(0).await.unwrap();
        assert_eq!(b.get("/admin").await.status, 200);
        t.finish().await;
    }

    /// Viewing as another user ends with the confirmation, and never turns into acting as the admin.
    #[tokio::test]
    async fn impersonation_ends_with_the_confirmation() {
        let Some(t) = crate::testdb::open(|c| c["websrv"]["admin_confirm"] = "confirm".into()).await else { return };
        let mut b = root(&t).await;
        assert_eq!(b.post("/api/v2/admin/impersonate", &[("username", "alice")]).await["reauth"], "admin");
        b.post("/api/v2/admin/confirm", &[("current_password", PASSWORD), ("fresh", "1")]).await;
        let (p, v) = b.send("/api/v2/admin/impersonate", &[("username", "alice")], true).await;
        assert_eq!(v["success"], true, "{v}");
        let imp = p.cookies.iter().find(|c| c.starts_with("impersonate=")).unwrap().split(';').next().unwrap().to_string();
        let ck = format!("{}; {imp}", b.cookies());
        assert_eq!(t.get("/admin", Some(&ck)).await.status, 401, "alice is no admin");
        sqlx::query("UPDATE admin_confirmations SET expires_at = now()").execute(t.db()).await.unwrap();
        let p = t.post("/api/v2/settings/display_name", &[("csrf_token", "testcsrf"), ("display_name", "x")], &ck, true).await;
        assert!(p.status == 403 && p.body.contains("has ended"), "{}", p.body);
        let p = t.get("/admin", Some(&ck)).await;
        assert!(p.status == 403 && p.cookies.iter().any(|c| c.starts_with("impersonate=;")), "{:?}", p.cookies);
        t.finish().await;
    }
}
