//! Where an account is signed in: how long a login lasts, the device list of the settings page, and
//! the notification about a sign-in from a browser the account hasn't used before.
//!
//! A browser is recognised by its own cookie ([`COOKIE`], random, set at every sign-in), not by its
//! User-Agent or address, which others share or copy. `known_devices` holds only a hash of the
//! account and the cookie, so it doesn't show which accounts share a browser. `user_sessions.device`
//! says which one a session belongs to.
//!
//! - **Maximum age** (site settings [`MAX_DAYS`], [`MAX_DAYS_STAFF`]; 0 = none): checked with every
//!   page and API request (app.rs), and [`purge`] deletes what is left over.
//! - **Signing out a device** also forgets it, so its next sign-in is announced again.

use crate::anon_auth::NewSession;
use crate::config::Config;
use crate::db::{Row, RowExt};
use crate::http::{CookieExpiry, Guard, Req, Res, Router, cookie_options, json_resp};
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

pub const MAX_DAYS: &str = "websrv.session_max_days";
pub const MAX_DAYS_STAFF: &str = "websrv.session_max_days_staff";
const COOKIE: &str = "device";
/// Browsers keep no cookie longer than 400 days; every sign-in starts them again.
const KEEP_DAYS: i64 = 400;
pub const NOTIFICATION: &str = "new_login";
/// Site setting: also mail the owner about a sign-in from a new browser.
pub const MAIL: &str = "websrv.new_login_mail";
/// The mails sent, counted in `login_attempts` by address: nobody has to confirm an address, so an
/// account with somebody else's must not become a way to flood them.
pub const MAIL_KIND: &str = "new_login_mail";
pub const MAILS_PER_DAY: i64 = 5;

pub fn register(r: &mut Router) {
    r.post_g(r"^\/api\/v2\/settings\/sessions\/revoke$", Guard::RegisteredUser, revoke);
    r.post_g(r"^\/api\/v2\/settings\/sessions\/revoke-all$", Guard::RegisteredUser, revoke_all);
}

// ── Maximum age ─────────────────────────────────────────────────────────────

fn max_days(cfg: &Config, staff: bool) -> i64 {
    cfg.int_or(if staff { MAX_DAYS_STAFF } else { MAX_DAYS }, 0).max(0)
}

/// Is this session (a [`crate::session::SESSION_COLUMNS`] row) older than a login may get?
pub fn expired(cfg: &Config, row: &Row) -> bool {
    let days = max_days(cfg, row.bool("admin") || row.bool("is_moderator"));
    days > 0 && row.i64("sess_created").is_some_and(|c| c < crate::util::now_secs() - days * 86400)
}

/// Delete the sessions that are too old, and the browsers whose cookie is gone by now.
pub async fn purge(st: &AppState) -> anyhow::Result<u64> {
    let cfg = st.cfg();
    let now = crate::util::now_secs();
    // (0 = no limit: nothing is older than the beginning)
    let before = |staff: bool| match max_days(&cfg, staff) {
        0 => 0,
        d => (now - d * 86400).max(0) as i32,
    };
    let n = sql!(
        r#"DELETE FROM user_sessions s USING "user" u WHERE u.id = s.user_id AND s.created_at <
             CASE WHEN COALESCE(u.admin, false) OR COALESCE(u.is_moderator, false) THEN "#,
        before(true),
        "::int ELSE ",
        before(false),
        "::int END"
    )
    .execute(&st.db)
    .await?;
    sql!("DELETE FROM known_devices WHERE last_seen < now() - make_interval(days => ", KEEP_DAYS as i32, ")").execute(&st.db).await?;
    Ok(n)
}

// ── Signing in ──────────────────────────────────────────────────────────────

/// After a sign-in to an account: remember the browser, end the session it had before (its cookie was
/// just replaced), and tell the account when the browser is new. `new_account`: just made in this
/// browser, nothing to tell. Never fails a login.
pub async fn signed_in(st: &AppState, req: &Req, user_id: i64, session: &NewSession, new_account: bool) {
    if let Err(e) = remember(st, req, user_id as i32, session, new_account).await {
        tracing::error!("[DEVICES] Sign-in of user {user_id} not recorded: {e:#}");
    }
}

async fn remember(st: &AppState, req: &Req, uid: i32, session: &NewSession, new_account: bool) -> anyhow::Result<()> {
    let cookie = req
        .cookie(COOKIE)
        .filter(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
        .unwrap_or_else(|| crate::util::random_hex(32));
    req.set_cookie(format!("{COOKIE}={cookie}; {}", cookie_options(&st.cfg(), CookieExpiry::MaxAge(KEEP_DAYS * 86400), true)));
    let device = crate::util::sha256(&format!("{uid}:{cookie}"));
    let hash = crate::util::sha256(&session.session);

    sql!("UPDATE user_sessions SET device = ", device.clone(), " WHERE session = ", hash.clone()).execute(&st.db).await?;
    let old = sql!("DELETE FROM user_sessions WHERE user_id = ", uid, " AND device = ", device.clone(), " AND session <> ", hash, " RETURNING session")
        .fetch_all(&st.db)
        .await?;
    forget_cached(st, &old);

    let new = sql!(
        "INSERT INTO known_devices (user_id, token) VALUES (",
        uid,
        ", ",
        device,
        ") ON CONFLICT (user_id, token) DO UPDATE SET last_seen = now() RETURNING (xmax = 0) AS new"
    )
    .fetch_optional(&st.db)
    .await?
    .is_some_and(|r| r.bool("new"));
    // (last_seen 0: nobody was ever signed in to the account, so this is its first login)
    let used = sql!(r#"SELECT last_seen FROM "user" WHERE id = "#, uid).fetch_optional(&st.db).await?.and_then(|r| r.i64("last_seen")).unwrap_or(0) > 0;
    if new && !new_account && used {
        let name = device_name(req.user_agent());
        // one unread notification per kind of device, the newest: a program that keeps no cookies
        // and signs in every hour doesn't fill the list
        sql!("DELETE FROM notifications WHERE user_id = ", uid, " AND type = ", NOTIFICATION, " AND is_read = false AND data->>'device' = ", name.clone())
            .execute(&st.db)
            .await?;
        sql!("INSERT INTO notifications (user_id, type, reference_id, data) VALUES (", uid, ", ", NOTIFICATION, ", 0, ", json!({ "device": name }), ")")
            .execute(&st.db)
            .await?;
        mail_owner(st, req, uid, &name).await?;
    }
    Ok(())
}

/// Are owners mailed about new sign-ins? (Switched on, and there is a mail server.)
pub fn mails(cfg: &Config) -> bool {
    cfg.truthy(MAIL) && cfg.truthy("smtp.enabled") && cfg.truthy("smtp.host")
}

/// In the owner's language, without the IP: mail passes through other people's servers.
async fn mail_owner(st: &AppState, req: &Req, uid: i32, device: &str) -> anyhow::Result<()> {
    let cfg = st.cfg();
    if !mails(&cfg) {
        return Ok(());
    }
    let owner = sql!(r#"SELECT u.email, u."user", o.language FROM "user" u LEFT JOIN user_options o ON o.user_id = u.id WHERE u.id = "#, uid)
        .fetch_optional(&st.db)
        .await?
        .unwrap_or_default();
    let to = owner.string("email").trim().to_lowercase();
    if !to.contains('@') || crate::security::failed_attempts_for_user(st, &to, MAIL_KIND).await >= MAILS_PER_DAY {
        return Ok(());
    }
    crate::security::record_attempt(st, &req.real_ip(), Some(&to), MAIL_KIND, true).await;

    let lang = owner.str("language").filter(|l| !l.is_empty()).unwrap_or_else(|| cfg.str_or("websrv.language", "en"));
    let tr = st.i18n.translator(lang);
    let device = if device == "?" { tr.t("settings.devices_unknown") } else { device.to_string() };
    let subject = tr.t("notifications.new_login_mail_subject").replace("{site}", cfg.domain());
    let body = tr
        .t("notifications.new_login_mail")
        .replace("{site}", cfg.domain())
        .replace("{device}", &device)
        .replace("{time}", &chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string())
        .replace("{link}", &format!("{}/settings#sessions", cfg.url_full().trim_end_matches('/')))
        .replace("{user}", owner.str("user").unwrap_or(""));
    // in the background: the login doesn't wait for the mail server
    tokio::spawn(async move {
        if let Err(e) = crate::smtp::send_mail(&cfg, crate::smtp::Mail { to: &to, subject: &subject, body: &body }).await {
            tracing::error!("[SMTP] Mail about a new sign-in not sent: {e}");
        }
    });
    Ok(())
}

fn forget_cached(st: &AppState, sessions: &[Row]) {
    for h in sessions.iter().filter_map(|r| r.str("session")) {
        st.invalidate_session_cache(h);
    }
}

/// "Firefox, Windows": what a User-Agent says, in words that fit every language.
fn device_name(ua: &str) -> String {
    // (in this order: Edge and Opera also say Chrome, Chrome also says Safari)
    const BROWSERS: &[(&str, &str)] = &[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("OPT/", "Opera"),
        ("SamsungBrowser/", "Samsung Internet"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("CriOS/", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ];
    const SYSTEMS: &[(&str, &str)] = &[
        ("Windows", "Windows"),
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Macintosh", "macOS"),
        ("Android", "Android"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ];
    let find = |list: &[(&str, &'static str)]| list.iter().find(|(part, _)| ua.contains(part)).map(|(_, name)| *name);
    let known: Vec<&str> = [find(BROWSERS), find(SYSTEMS)].into_iter().flatten().collect();
    if known.is_empty() { "?".into() } else { known.join(", ") }
}

// ── The list in the settings ────────────────────────────────────────────────

/// The sessions of an account for views/settings.html, the one asking first. No addresses: who holds
/// a stolen session would read the owner's there.
pub async fn list(st: &AppState, user_id: i64, current: i64) -> anyhow::Result<Vec<Value>> {
    let rows = sql!(
        "SELECT id, browser, created_at, last_used, passkey_credential_id FROM user_sessions WHERE user_id = ",
        user_id as i32,
        " ORDER BY (id = ",
        current as i32,
        ") DESC, last_used DESC LIMIT 100"
    )
    .fetch_all(&st.db)
    .await?;
    let time = |r: &Row, k: &str| r.i64(k).and_then(|s| chrono::DateTime::from_timestamp(s, 0)).map(|d| d.to_rfc3339());
    Ok(rows
        .iter()
        .map(|r| {
            let ua = r.str("browser").unwrap_or("");
            let phone = ["Android", "iPhone", "iPad", "Mobile"].iter().any(|p| ua.contains(p));
            json!({
                "id": r.i64("id"),
                "name": device_name(ua),
                "phone": phone,
                "passkey": r.str("passkey_credential_id").is_some_and(|c| !c.is_empty()),
                "created_at": time(r, "created_at"),
                "last_used": time(r, "last_used"),
                "current": r.i64("id") == Some(current),
            })
        })
        .collect())
}

fn answer(v: Value, code: u16) -> Res {
    Ok(json_resp(&v, code))
}

fn fail(msg: &str, code: u16) -> Res {
    answer(json!({ "success": false, "msg": msg }), code)
}

/// The account and session asking; not an admin who looks at the site as somebody else.
fn owner(req: &Req) -> Option<(i32, i64)> {
    req.session().filter(|s| !s.is_impersonating && s.sess_id != 0).map(|s| (s.id as i32, s.sess_id))
}

const IMPERSONATING: &str = "You are viewing the site as another user.";

/// Sign out one device. No password: whoever finds a stranger in the list has to be quick.
async fn revoke(st: AppState, mut req: Req) -> Res {
    let Some((uid, current)) = owner(&req) else { return fail(IMPERSONATING, 403) };
    let body = req.post_value().await;
    let id = body.get("id").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok())).and_then(|i| i32::try_from(i).ok());
    let Some(id) = id else { return fail("Missing id", 400) };
    if i64::from(id) == current {
        return fail("This is the device you are using. Log out instead.", 400);
    }
    let gone = sql!("DELETE FROM user_sessions WHERE id = ", id, " AND user_id = ", uid, " RETURNING session, device").fetch_all(&st.db).await?;
    forget_cached(&st, &gone);
    if let Some(device) = gone.first().and_then(|r| r.str("device")) {
        sql!("DELETE FROM known_devices WHERE user_id = ", uid, " AND token = ", device).execute(&st.db).await?;
    }
    // (already gone is fine too: it isn't signed in any more)
    answer(json!({ "success": true }), 200)
}

/// Sign out everywhere, this browser included: a copied cookie is the same session as the one it was
/// copied from, so sparing this one could spare the thief.
async fn revoke_all(st: AppState, req: Req) -> Res {
    let Some((uid, _)) = owner(&req) else { return fail(IMPERSONATING, 403) };
    crate::auth::destroy_user_sessions(&st, i64::from(uid)).await?;
    sql!("DELETE FROM known_devices WHERE user_id = ", uid).execute(&st.db).await?;
    req.set_cookie(crate::auth::clear_session_cookie(&st.cfg()));
    answer(json!({ "success": true, "redirect": "/login" }), 200)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdb::{TestDb, open};

    const LOGIN: &str = "/login";
    const PW: &str = "correct horse battery";

    async fn with_password(t: &TestDb, uid: i32) {
        let hash = crate::util::hash_password(PW.to_string()).await;
        sqlx::query(r#"UPDATE "user" SET password = $1, last_seen = 1 WHERE id = $2"#).bind(hash).bind(uid).execute(t.db()).await.unwrap();
    }

    async fn count(t: &TestDb, q: &'static str) -> i64 {
        sqlx::query_scalar(q).fetch_one(t.db()).await.unwrap()
    }

    /// Sign in as alice; the session and device cookies that came back ("a=…; b=…").
    async fn sign_in(t: &TestDb, name: &str, cookies: &str) -> String {
        let p = t.post(LOGIN, &[("username", name), ("password", PW), ("kmsi", "1")], cookies, false).await;
        let of = |k: &str| p.cookies.iter().find(|c| c.starts_with(&format!("{k}="))).map(|c| c.split(';').next().unwrap().to_string());
        let (session, device) = (of("session"), of(COOKIE));
        assert!(session.is_some() && device.is_some(), "{} {:?} {}", p.status, p.cookies, p.body);
        assert!(p.cookies.iter().any(|c| c.starts_with("device=") && c.contains("HttpOnly")));
        format!("{}; {}", session.unwrap(), device.unwrap())
    }

    const ALERTS: &str = "SELECT count(*) FROM notifications WHERE user_id = 10 AND type = 'new_login'";
    const SESSIONS: &str = "SELECT count(*) FROM user_sessions WHERE user_id = 10";

    #[test]
    fn names() {
        assert_eq!(device_name("Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0"), "Firefox, Windows");
        let android = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36";
        assert_eq!(device_name(android), "Chrome, Android");
        assert_eq!(device_name("curl/8.9.1"), "?");
    }

    /// A browser is announced once; signing it out forgets it, so it is announced again.
    #[tokio::test]
    async fn a_new_browser_is_announced() {
        let Some(t) = open(|c| c["websrv"]["captcha"] = json!({ "login": "off" })).await else { return };
        let name: String = sqlx::query_scalar(r#"SELECT login FROM "user" WHERE id = 10"#).fetch_one(t.db()).await.unwrap();
        with_password(&t, 10).await;
        let first = sign_in(&t, &name, "").await;
        assert_eq!((count(&t, ALERTS).await, count(&t, SESSIONS).await), (1, 1));
        // the same browser again: known, and its old session is replaced
        let first = sign_in(&t, &name, first.split("; ").nth(1).unwrap()).await;
        assert_eq!((count(&t, ALERTS).await, count(&t, SESSIONS).await), (1, 1));
        // another one: the unread notification about the same kind of device is renewed
        sqlx::query("UPDATE notifications SET is_read = true WHERE user_id = 10").execute(t.db()).await.unwrap();
        let second = sign_in(&t, &name, "").await;
        sign_in(&t, &name, "").await;
        assert_eq!((count(&t, ALERTS).await, count(&t, SESSIONS).await), (2, 3));

        let page = t.get("/settings", Some(&first)).await;
        assert_eq!(page.body.matches("class=\"pk-card settings-session\"").count(), 3, "{}", page.body);
        assert!(page.body.contains("Firefox, Linux"));
        let id: i32 = sqlx::query_scalar("SELECT id FROM user_sessions WHERE session = $1")
            .bind(crate::util::sha256(second.split("; ").next().unwrap().trim_start_matches("session=")))
            .fetch_one(t.db())
            .await
            .unwrap();
        let csrf: String = sqlx::query_scalar("SELECT csrf_token FROM user_sessions WHERE session = $1")
            .bind(crate::util::sha256(first.split("; ").next().unwrap().trim_start_matches("session=")))
            .fetch_one(t.db())
            .await
            .unwrap();
        let id = id.to_string();
        // without JavaScript: back to the list
        let form = [("csrf_token", csrf.as_str()), ("id", id.as_str()), ("back", "/settings#sessions")];
        let p = t.post("/api/v2/settings/sessions/revoke", &form, &first, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/settings#sessions")));
        assert_eq!(count(&t, SESSIONS).await, 2);
        assert!(t.get("/settings", Some(&second)).await.status == 307, "signed out");
        sqlx::query("UPDATE notifications SET is_read = true WHERE user_id = 10").execute(t.db()).await.unwrap();
        sign_in(&t, &name, second.split("; ").nth(1).unwrap()).await;
        assert_eq!(count(&t, ALERTS).await, 3, "a browser that was signed out counts as new");

        // someone else's session isn't theirs to end, and everywhere is everywhere
        t.login(11).await;
        let other: i32 = sqlx::query_scalar("SELECT id FROM user_sessions WHERE user_id = 11").fetch_one(t.db()).await.unwrap();
        t.post("/api/v2/settings/sessions/revoke", &[("csrf_token", &csrf), ("id", &other.to_string())], &first, true).await;
        assert_eq!(count(&t, "SELECT count(*) FROM user_sessions WHERE user_id = 11").await, 1);
        assert_eq!(t.post("/api/v2/settings/sessions/revoke-all", &[("csrf_token", "wrong")], &first, true).await.status, 403);
        let p = t.post("/api/v2/settings/sessions/revoke-all", &[("csrf_token", &csrf)], &first, true).await;
        assert!(p.body.contains("\"success\":true") && p.cookies.iter().any(|c| c.starts_with("session=;")), "{} {:?}", p.body, p.cookies);
        assert_eq!((count(&t, SESSIONS).await, count(&t, "SELECT count(*) FROM known_devices WHERE user_id = 10").await), (0, 0));
        assert_eq!(count(&t, "SELECT count(*) FROM user_sessions WHERE user_id = 11").await, 1);
        t.finish().await;
    }

    /// A mail server that takes everything: what it got, one entry per mail.
    async fn mail_server() -> (u16, std::sync::Arc<parking_lot::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (port, got) = (l.local_addr().unwrap().port(), std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())));
        let box_ = got.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let (r, mut w) = s.into_split();
                let (mut lines, mut mail, mut data) = (BufReader::new(r).lines(), String::new(), false);
                w.write_all(b"220 test\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    if data && line != "." {
                        mail.push_str(&line);
                        mail.push('\n');
                        continue;
                    }
                    let reply = match line.as_str() {
                        "." => {
                            data = false;
                            box_.lock().push(std::mem::take(&mut mail));
                            "250 ok\r\n"
                        }
                        "DATA" => {
                            data = true;
                            "354 go\r\n"
                        }
                        _ => "250 ok\r\n",
                    };
                    if w.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        });
        (port, got)
    }

    /// The owner is mailed when the setting is on, never more than a few times a day.
    #[tokio::test]
    async fn new_browsers_are_mailed() {
        for on in [true, false] {
            let (port, got) = mail_server().await;
            let Some(t) = open(|c| {
                c["websrv"]["captcha"] = json!({ "login": "off" });
                c["websrv"]["new_login_mail"] = on.into();
                c["smtp"] = json!({ "enabled": true, "host": "127.0.0.1", "port": port, "secure": false, "from": "site@example.com" });
            })
            .await
            else {
                return;
            };
            with_password(&t, 10).await;
            let name: String =
                sqlx::query_scalar(r#"UPDATE "user" SET email = 'Alice@example.com' WHERE id = 10 RETURNING login"#).fetch_one(t.db()).await.unwrap();
            let first = sign_in(&t, &name, "").await;
            sign_in(&t, &name, first.split("; ").nth(1).unwrap()).await;
            for _ in 0..MAILS_PER_DAY + 2 {
                sign_in(&t, &name, "").await;
            }
            let want = if on { MAILS_PER_DAY as usize } else { 0 };
            for _ in 0..50 {
                if got.lock().len() >= want.max(1) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let mails = got.lock().clone();
            assert_eq!(mails.len(), want, "on: {on}");
            if let Some(m) = mails.first() {
                assert!(m.contains("To: alice@example.com") && m.contains("Firefox, Linux") && m.contains("/settings#sessions"), "{m}");
                assert!(!m.contains("127.0.0.1") && !m.contains("{"), "no address, nothing left to fill in: {m}");
            }
            t.finish().await;
        }
    }

    /// Too old is over, however much it is used; staff have a limit of their own, 0 is none.
    #[tokio::test]
    async fn logins_end_by_age() {
        for (days, staff, alive) in [(30, 7, [true, false]), (10, 0, [false, true]), (0, 0, [true, true])] {
            let Some(t) = open(|c| {
                c["websrv"]["session_max_days"] = days.into();
                c["websrv"]["session_max_days_staff"] = staff.into();
            })
            .await
            else {
                return;
            };
            for (uid, alive) in [10, 12].into_iter().zip(alive) {
                let cookie = format!("session={}", t.login(uid).await);
                assert_eq!(t.get("/settings", Some(&cookie)).await.status, 200);
                sqlx::query("UPDATE user_sessions SET created_at = created_at - 20 * 86400").execute(t.db()).await.unwrap();
                t.st.invalidate_session_cache(&crate::util::sha256(cookie.trim_start_matches("session=")));
                let p = t.get("/settings", Some(&cookie)).await;
                assert_eq!(p.status == 200, alive, "{days}/{staff} user {uid}: {}", p.status);
                sqlx::query("DELETE FROM user_sessions").execute(t.db()).await.unwrap();
                t.login(uid).await;
                sqlx::query("UPDATE user_sessions SET created_at = created_at - 20 * 86400").execute(t.db()).await.unwrap();
                assert_eq!(purge(&t.st).await.unwrap(), u64::from(!alive), "{days}/{staff} user {uid}");
                sqlx::query("DELETE FROM user_sessions").execute(t.db()).await.unwrap();
            }
            t.finish().await;
        }
    }

    /// Removing a passkey needs its owner, not just the session.
    #[tokio::test]
    async fn removing_a_passkey_is_confirmed() {
        let Some(t) = open(|_| {}).await else { return };
        with_password(&t, 10).await;
        sqlx::query("INSERT INTO webauthn_credentials (user_id, cred_id, name, passkey, user_handle) VALUES (10, 'k1', 'Key', '{}', gen_random_uuid())")
            .execute(t.db())
            .await
            .unwrap();
        let cookie = format!("session={}", t.login(10).await);
        let del = async |pw: &str| {
            let f = [("csrf_token", "testcsrf"), ("credential_id", "k1"), ("current_password", pw)];
            t.post("/api/v2/settings/passkeys/delete", &f, &cookie, true).await.body
        };
        assert!(del("").await.contains("\"reauth\":\"passkey\""));
        assert!(del("wrong").await.contains("\"success\":false"));
        assert_eq!(count(&t, "SELECT count(*) FROM webauthn_credentials").await, 1);
        assert!(del(PW).await.contains("\"success\":true"));
        assert_eq!(count(&t, "SELECT count(*) FROM webauthn_credentials").await, 0);
        t.finish().await;
    }
}
