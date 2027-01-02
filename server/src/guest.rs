//! Posting without an account (Site settings → Guests and anonymous accounts → "Posting without an
//! account"): visitors comment, add tags and upload with no login, passkey or cookie. All that is
//! kept about them is their address, as far as the site stores addresses at all
//! (`security::storable_ip`): with the comment, with the upload, and in the activity log of
//! /admin/bans, where it can be banned.
//!
//! A guest has no session: [`enter`] makes one that lives inside the one request that posts, for
//! the shared account [`LOGIN`] everything belongs to. So nothing a login opens (messages, favs,
//! deleting "their" comments, which would be everyone's) is open to them: `perms` gives such a
//! session only what the three switches say ([`on`]).
//!
//! What needs telling guests apart goes by address and lives in the database (`login_attempts`), so
//! it counts on every server: how fast they post ([`throttle`]) and solved captchas ([`has_pass`]).

use crate::cap::Scope;
use crate::config::Config;
use crate::http::Req;
use crate::perms::P;
use crate::session::Session;
use crate::sql;
use crate::state::AppState;
use axum::response::Response;
use serde_json::{Value, json};

/// The account all guests' posts belong to. Nobody can log in to it or register it
/// (`boards::is_system_login`). A site that was moved from elsewhere may have one by this name for
/// its old uploads without an account: that one is used then. Passkey accounts are `anon_` + hex
/// digits, but their sessions are called "anonymous" too: `Session::is_called` tells them apart.
pub const LOGIN: &str = "anonymous";
/// Its row in `anon_identities`, which is what hides an account's name everywhere. The part
/// behind the prefix is what the comments show as an anonymous account's short fingerprint.
pub const FINGERPRINT: &str = "SHA256:guest";
/// ... as the comments carry it (`anon_short_fingerprint`)
pub const SHORT_FINGERPRINT: &str = "guest";
/// No passkey has this id ("!" isn't base64url).
const CREDENTIAL: &str = "guest!";

/// Comments and tags per address and minute.
const COMMENTS_PER_MINUTE: i64 = 10;
const TAGS_PER_MINUTE: i64 = 30;

/// Guests may do this on this site.
pub fn on(cfg: &Config, p: P) -> bool {
    // the whole site is behind a login then
    if cfg.truthy("websrv.private_society") {
        return false;
    }
    match p {
        // (who can't read the comments doesn't write any)
        P::Comment => cfg.truthy("guest_posting.comment") && cfg.enabled("enable_comments") && !cfg.truthy("main.hide_comments_from_public"),
        P::Tag => cfg.truthy("guest_posting.tag"),
        P::Upload => cfg.truthy("guest_posting.upload"),
        _ => false,
    }
}

/// Guests may post something on this site.
pub fn any_on(cfg: &Config) -> bool {
    [P::Comment, P::Tag, P::Upload].iter().any(|p| on(cfg, *p))
}

/// Guests may give their uploads this rating: only what guests get to see (never NSFL).
pub fn may_rate_as(cfg: &Config, rating: &str) -> bool {
    match rating {
        "sfw" => true,
        "nsfw" => cfg.truthy("websrv.public_nsfw"),
        _ => false,
    }
}

/// `guest_can` of the templates and scripts: what this visitor may do as a guest (nothing with a
/// session, whose permissions count then).
pub fn can_json(cfg: &Config, session: Option<&Session>) -> Value {
    let may = |p| session.is_none() && on(cfg, p);
    json!({ "comment": may(P::Comment), "tag": may(P::Tag), "upload": may(P::Upload) })
}

fn scope_perm(scope: Scope) -> P {
    match scope {
        Scope::Upload => P::Upload,
        Scope::Comment => P::Comment,
        Scope::Tag => P::Tag,
    }
}

/// A guest as a session, without the shared account behind it: for permissions and settings.
pub fn blank() -> Session {
    Session {
        login: LOGIN.into(),
        user: "anonymous".into(),
        anon_login: Some(LOGIN.into()),
        display_name: Some("Anonymous".into()),
        fingerprint: Some(FINGERPRINT.into()),
        is_anon: true,
        guest: true,
        ..Default::default()
    }
}

/// This captcha is one guests may come across.
pub fn captcha_scope(cfg: &Config, scope: Scope) -> bool {
    on(cfg, scope_perm(scope)) && crate::cap::needed(cfg, &blank(), scope)
}

/// The shared account's id, if a guest has posted yet.
pub async fn account_id(st: &AppState) -> anyhow::Result<Option<i64>> {
    let q = sql!(r#"SELECT id FROM "user" WHERE login = "#, LOGIN, " AND password = '!' LIMIT 1");
    Ok(q.fetch_scalar::<i32, _>(&st.db).await?.map(i64::from))
}

/// The shared account, made with the first post.
async fn account(st: &AppState) -> anyhow::Result<i64> {
    let has_identity = || {
        sql!(
            r#"SELECT u.id FROM "user" u JOIN anon_identities ai ON ai.user_id = u.id WHERE u.login = "#,
            LOGIN,
            " AND u.password = '!' AND ai.fingerprint = ",
            FINGERPRINT,
            " LIMIT 1"
        )
    };
    if let Some(id) = has_identity().fetch_scalar::<i32, _>(&st.db).await? {
        return Ok(id.into());
    }
    // all three rows or none (without the identity, the name would show)
    let mut tx = st.db.begin().await?;
    sql!(
        r#"INSERT INTO "user" (login, "user", password, admin, is_moderator, activated, banned, created_at) VALUES ("#,
        LOGIN,
        ", ",
        LOGIN,
        ", '!', false, false, true, false, now()) ON CONFLICT (login) DO NOTHING"
    )
    .execute(&mut *tx)
    .await?;
    let id: i32 = sql!(
        r#"SELECT id FROM "user" WHERE login = "#,
        LOGIN,
        " AND password = '!' AND NOT EXISTS (SELECT 1 FROM webauthn_credentials w WHERE w.user_id = \"user\".id) LIMIT 1"
    )
    .fetch_scalar(&mut *tx)
    .await?
    .ok_or_else(|| anyhow::anyhow!("somebody's account is named {LOGIN}; rename it, posting without an account needs that name"))?;
    sql!(
        "INSERT INTO user_options (user_id, mode, theme, fullscreen, avatar, display_name) VALUES (",
        id,
        ", 0, 'amoled', 0, null, 'Anonymous') ON CONFLICT (user_id) DO UPDATE SET display_name = EXCLUDED.display_name \
         WHERE COALESCE(user_options.display_name, '') IN ('', 'anonymous')"
    )
    .execute(&mut *tx)
    .await?;
    // (an account that had it and was renamed gives it up)
    sql!(
        "INSERT INTO anon_identities (user_id, credential_id, fingerprint) VALUES (",
        id,
        ", ",
        CREDENTIAL,
        ", ",
        FINGERPRINT,
        ") ON CONFLICT (fingerprint) DO UPDATE SET user_id = EXCLUDED.user_id"
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id.into())
}

/// A visitor without a session wants to post: their session for this request, or why not. `token` is
/// the CSRF token they sent: one means the page was made for somebody logged in whose session is
/// over by now, and who must not find their words posted as nobody's.
pub async fn enter(st: &AppState, req: &Req, p: P, token: Option<&str>) -> anyhow::Result<Result<Session, Response>> {
    let refuse = |code: u16, msg: &str| Ok(Err(crate::http::json_resp(&json!({ "success": false, "msg": msg, "message": msg }), code)));
    if req.session().is_some() || !on(&st.cfg(), p) {
        return refuse(401, "Unauthorized");
    }
    // (the upload routes come before the CSRF check of app.rs)
    if !crate::app::origin_allowed(st, req) {
        return refuse(403, "Invalid origin");
    }
    if let Some(b) = crate::security::is_ip_banned(st, &req.real_ip()).await {
        return Ok(Err(crate::security::ban_response(req, b.get("reason").and_then(Value::as_str), b.get("expires").and_then(Value::as_str))));
    }
    // (scripts of a page without a token may send these)
    if token.is_some_and(|t| !matches!(t.trim(), "" | "undefined" | "null")) {
        return refuse(401, "You are no longer logged in. Reload the page.");
    }
    let cfg = st.cfg();
    let name = cfg.truthy("guest_posting.names").then(|| crate::guest_names::of(&cfg, &req.real_ip()));
    let shown = name.clone().or(blank().display_name);
    Ok(Ok(Session { id: account(st).await?, guest_name: name, display_name: shown, ..blank() }))
}

/// Counts a guest's post against their address; the attempt to take back when it comes to
/// nothing, or the refusal.
pub async fn throttle(st: &AppState, req: &Req, p: P) -> anyhow::Result<Result<i64, Response>> {
    let (kind, max, seconds) = match p {
        P::Upload => ("guest_upload", upload_quota(&st.cfg()), crate::routes::uploads::QUOTA_HOURS * 3600),
        P::Tag => ("guest_tag", TAGS_PER_MINUTE, 60),
        _ => ("guest_comment", COMMENTS_PER_MINUTE, 60),
    };
    Ok(crate::security::at_most(st, &req.real_ip(), kind, max, seconds).await?.ok_or_else(|| {
        let msg = match p {
            P::Upload => format!("Rate limit exceeded. You can only upload {max} files every {} hours.", crate::routes::uploads::QUOTA_HOURS),
            _ => "You're posting too fast. Please slow down.".to_string(),
        };
        crate::http::json_resp(&json!({ "success": false, "msg": msg, "message": msg }), 429)
    }))
}

fn upload_quota(cfg: &Config) -> i64 {
    crate::routes::uploads::upload_quota(cfg)
}

/// Uploads this address has left, for the upload page.
pub async fn uploads_remaining(st: &AppState, req: &Req) -> anyhow::Result<i64> {
    let used = crate::security::count_recent(st, &req.real_ip(), "guest_upload", crate::routes::uploads::QUOTA_HOURS * 3600).await?;
    Ok((upload_quota(&st.cfg()) - used).max(0))
}

/// A guest's address as it is kept with their posts: like everyone's (security::storable_ip), but of an
/// IPv6 one the /64, in which a visitor picks a new address at will. So their posts stay together, and
/// a ban of what is stored keeps them out.
pub fn stored_ip(cfg: &Config, req: &Req) -> Option<String> {
    crate::security::storable_ip(cfg, &crate::security::rate_key(&req.real_ip()))
}

/// A guest's post in the activity log, with their address, its subnet (hashed, to ban the range) and
/// whether it came through Tor.
pub async fn log(st: &AppState, req: &Req, me: &Session, action: &str, target_id: Option<i64>, details: Value) {
    let ip = stored_ip(&st.cfg(), req);
    let net = ip.as_ref().and_then(|_| crate::security::subnet_hash(&st.cfg(), &req.real_ip()));
    let tor = ip.as_ref().and_then(|_| crate::tor_exits::way(st, req));
    let q = sql!(
        "INSERT INTO anon_activity_log (user_id, fingerprint, ip, subnet, tor, action, target_id, details) VALUES (",
        me.id as i32,
        ", ",
        FINGERPRINT,
        ", ",
        ip,
        ", ",
        net,
        ", ",
        tor,
        ", ",
        action,
        ", ",
        target_id.and_then(|t| i32::try_from(t).ok()),
        ", ",
        details,
        ")"
    );
    if let Err(e) = q.execute(&st.db).await {
        tracing::error!("[GUEST] Failed to log activity: {e}");
    }
}

// ── captcha passes (crate::cap), per address ──

fn pass_kind(scope: Scope) -> String {
    format!("guest_cap_{}", scope.name())
}

pub async fn grant_pass(st: &AppState, req: &Req, scope: Scope) -> anyhow::Result<()> {
    crate::security::remember(st, &req.real_ip(), &pass_kind(scope)).await
}

pub async fn has_pass(st: &AppState, req: &Req, scope: Scope, seconds: i64) -> anyhow::Result<bool> {
    Ok(crate::security::count_recent(st, &req.real_ip(), &pass_kind(scope), seconds).await? > 0)
}

/// Uses one pass up; two requests can't share it.
pub async fn use_pass(st: &AppState, req: &Req, scope: Scope, seconds: i64) -> anyhow::Result<bool> {
    crate::security::take_one(st, &req.real_ip(), &pass_kind(scope), seconds).await
}

#[cfg(test)]
mod tests {
    use crate::testdb::{Page, TestDb, open};
    use serde_json::json;

    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

    async fn with_guests(more: impl FnOnce(&mut serde_json::Value)) -> Option<TestDb> {
        open(|c| {
            c["guest_posting"] = json!({ "comment": true, "tag": true, "upload": true });
            c["cap"] = json!({ "enabled": false });
            c["websrv"]["log_user_ips"] = true.into();
            c["websrv"]["hash_user_ips"] = false.into();
            c["main"]["hide_comments_from_public"] = false.into();
            c["enable_private_uploads"] = true.into();
            c["allow_user_upload_visibility"] = true.into();
            more(c);
        })
        .await
    }

    async fn comment(t: &TestDb, text: &str) -> Page {
        t.post("/api/comments", &[("item_id", "2"), ("content", text)], "", true).await
    }

    async fn tag(t: &TestDb, name: &str) -> Page {
        t.post("/api/v2/tags/2", &[("tagname", name)], "", true).await
    }

    async fn upload(t: &TestDb, file: &[u8], more: &[(&str, &str)]) -> Page {
        let mut f = vec![("tos", "1"), ("rating", "sfw"), ("tags", "one,two,three,four,five")];
        f.extend_from_slice(more);
        t.multipart("/api/v2/upload", &f, Some(("file", "a.gif", file)), "", true).await
    }

    /// A picture can be uploaded for real: needs the programs that read it and make thumbnails (not in CI).
    fn can_upload() -> bool {
        let all = ["ffmpeg", "magick", "file"].iter().all(|c| std::process::Command::new(c).arg("--version").output().is_ok());
        if !all {
            eprintln!("ffmpeg, ImageMagick or file missing: uploads skipped");
        }
        all
    }

    /// An upload of a guest who has commented; where that isn't possible, the row it leaves.
    async fn have_upload(t: &TestDb) {
        if can_upload() {
            let p = upload(t, GIF, &[]).await;
            assert_eq!(p.status, 200, "{}", p.body);
            return;
        }
        sqlx::query(
            "INSERT INTO items (src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug, chat_name, uploader_ip)
             SELECT '', 'guest.gif', 'image/gif', 1, 'guest', 'anonymous', 'web', 'web', extract(epoch FROM now())::int, true, 'guestItem00', guest_name, ip
               FROM comments WHERE user_id IN (SELECT id FROM \"user\" WHERE login = 'anonymous') ORDER BY id LIMIT 1",
        )
        .execute(t.db())
        .await
        .unwrap();
        sqlx::query("INSERT INTO tags_assign (item_id, tag_id) SELECT max(id), 1 FROM items").execute(t.db()).await.unwrap();
    }

    async fn one<T: Send + Unpin>(t: &TestDb, q: &'static str) -> T
    where
        (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    {
        sqlx::query_as::<_, (T,)>(q).fetch_one(t.db()).await.unwrap().0
    }

    /// Switched off (the default), nothing is open to visitors without an account.
    #[tokio::test]
    async fn off_by_default() {
        let Some(t) = open(|_| {}).await else { return };
        assert_eq!(comment(&t, "hi").await.status, 401);
        assert_eq!(upload(&t, GIF, &[]).await.status, 401);
        assert!(!tag(&t, "hi").await.body.contains("\"success\":true"));
        assert_eq!(t.get("/upload", None).await.location.as_deref(), Some("/login"));
        let p = t.get("/2", None).await.body;
        assert!(!p.contains("id=\"a_addtag\"") && p.contains("main-input is-guest"));
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM \"user\" WHERE login = 'anonymous'").await, 0);
        t.finish().await;
    }

    /// Switched on, a visitor comments, tags and uploads: nothing is kept but the address, no cookie
    /// is set, and the pages show no name.
    #[tokio::test]
    async fn guests_post() {
        let Some(t) = with_guests(|_| {}).await else { return };
        let dir = t.scratch_storage();

        let p = comment(&t, "hello from nobody").await;
        assert!(p.status == 200 && p.body.contains("\"success\":true"), "{}", p.body);
        // (which ratings are shown: every visitor has these)
        let own = |p: &Page| p.cookies.iter().filter(|c| !c.starts_with("mode=") && !c.starts_with("ratings=")).count();
        assert_eq!(own(&p), 0, "{:?}", p.cookies);
        assert_eq!(one::<String>(&t, "SELECT ip FROM comments WHERE content = 'hello from nobody'").await, "127.0.0.1");
        let p = tag(&t, "guesttag").await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        // the plain form
        let p = t.post("/api/comments", &[("item_id", "2"), ("content", "no script"), ("csrf_token", ""), ("back", "/2#comments-container")], "", false).await;
        assert!(matches!(p.status, 302 | 303) && p.location.is_some_and(|l| l.starts_with("/2")), "{}", p.body);

        let uploads = can_upload();
        if uploads {
            let p = upload(&t, GIF, &[("visibility", "2"), ("comment", "first")]).await;
            assert!(p.body.contains("\"success\":true"), "{}", p.body);
            assert_eq!(own(&p), 0, "{:?}", p.cookies);
            let (ip, visibility): (String, i32) =
                sqlx::query_as("SELECT uploader_ip, visibility::int FROM items WHERE username = 'anonymous' ORDER BY id DESC LIMIT 1")
                    .fetch_one(t.db())
                    .await
                    .unwrap();
            assert_eq!((ip.as_str(), visibility), ("127.0.0.1", 1), "never private");
            assert_eq!(one::<String>(&t, "SELECT ip FROM comments WHERE content = 'first'").await, "127.0.0.1");
        }

        // nothing else about them is kept
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM user_sessions").await, 0);
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM user_ips").await, 0);
        assert_eq!(
            one::<i64>(&t, "SELECT count(*) FROM anon_identities WHERE hw_fingerprint IS NOT NULL OR created_ip IS NOT NULL OR last_ip IS NOT NULL").await,
            0
        );
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM comment_subscriptions cs JOIN \"user\" u ON u.id = cs.user_id WHERE u.login = 'anonymous'").await, 0);
        let log: Vec<(String, String)> = sqlx::query_as("SELECT action, ip FROM anon_activity_log ORDER BY id").fetch_all(t.db()).await.unwrap();
        assert_eq!(log.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), &["comment", "tag", "comment", "upload"][..if uploads { 4 } else { 3 }]);
        assert!(log.iter().all(|(_, ip)| ip == "127.0.0.1"));

        // what others see
        let alice = format!("session={}", t.login(10).await);
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            let p = t.get("/2", Some(&format!("frontend={fe}; {alice}"))).await.body;
            assert!(p.contains("hello from nobody") && p.contains("guesttag"), "{fe}");
            assert!(!p.contains("127.0.0.1"), "{fe}");
        }
        // the log's rows can be banned by address; the shared account isn't an identity to ban
        let root = format!("session={}", t.login(12).await);
        let p = t.get("/admin/bans", Some(&root)).await.body;
        assert!(p.contains("Ban IP address") && !p.contains("SHA256:guest"));
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }

    /// A moved site's account for old uploads without an account is used, and none of its posts (nor
    /// the guests') belong to somebody with a passkey, whose session is called "anonymous" too.
    #[tokio::test]
    async fn an_imported_account_is_shared() {
        let Some(t) = with_guests(|_| {}).await else { return };
        sqlx::raw_sql(
            "INSERT INTO \"user\" (id, login, \"user\", password, admin, is_moderator, activated) VALUES (77, 'anonymous', 'anonymous', '!', false, false, true);
             INSERT INTO \"user\" (id, login, \"user\", password, admin, is_moderator, activated) VALUES (78, 'anon_guest', 'anon_guest', '!', false, false, true);
             INSERT INTO user_options (user_id, mode, theme, display_name) VALUES (77, 0, 'amoled', 'anonymous');
             INSERT INTO anon_identities (user_id, credential_id, fingerprint) VALUES (78, 'guest!', 'SHA256:guest');
             UPDATE items SET username = 'anonymous', visibility = 2 WHERE id = 3",
        )
        .execute(t.db())
        .await
        .unwrap();
        for text in ["one", "two"] {
            assert_eq!(comment(&t, text).await.status, 200);
        }
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM comments WHERE user_id = 77").await, 2);
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM anon_identities WHERE user_id = 77").await, 1);
        assert_eq!(one::<String>(&t, "SELECT display_name::text FROM user_options WHERE user_id = 77").await, "Anonymous");

        let anon = format!("session={}", t.login(13).await);
        assert_ne!(t.get("/3", Some(&anon)).await.status, 200, "somebody else's private item");
        sqlx::query("UPDATE items SET visibility = 0 WHERE id = 3").execute(t.db()).await.unwrap();
        assert!(!t.get("/3", Some(&anon)).await.body.contains("data-can-manage=\"true\""));
        let s = crate::session::Session { user: "anonymous".into(), is_anon: true, ..Default::default() };
        assert!(!s.is_called("anonymous"));
        assert!(crate::session::Session { user: "Bob".into(), ..Default::default() }.is_called("bob"));
        t.finish().await;
    }

    /// "Names for guests": one name per address, on comments and uploads; off, nobody has one. Who
    /// doesn't see names doesn't see these.
    #[tokio::test]
    async fn guests_have_names() {
        let Some(t) = with_guests(|c| c["guest_posting"]["names"] = true.into()).await else { return };
        let dir = t.scratch_storage();
        for text in ["one", "two"] {
            assert_eq!(comment(&t, text).await.status, 200);
        }
        assert_eq!(one::<i64>(&t, "SELECT count(DISTINCT guest_name) FROM comments WHERE guest_name IS NOT NULL").await, 1);
        let name = one::<String>(&t, "SELECT guest_name FROM comments WHERE guest_name IS NOT NULL LIMIT 1").await;
        have_upload(&t).await;
        let (id, kept): (i32, String) =
            sqlx::query_as("SELECT id, chat_name FROM items WHERE username = 'anonymous' ORDER BY id DESC LIMIT 1").fetch_one(t.db()).await.unwrap();
        assert_eq!(kept, name);
        sqlx::query("UPDATE items SET active = true WHERE id = $1").bind(id).execute(t.db()).await.unwrap();
        for f in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            let p = t.get("/2", Some(&format!("frontend={f}"))).await;
            assert!(p.body.contains(&name), "{f}: the comment");
            let p = t.get(&format!("/{id}"), Some(&format!("frontend={f}"))).await;
            assert!(p.body.contains(&name), "{f}: the upload");
        }
        for page in ["/api/comments/2", "/activity?json=true"] {
            let p = t.get(page, None).await;
            assert!(p.body.contains(&name), "{page}: {} {}", p.status, p.body);
        }
        std::fs::remove_dir_all(dir).ok();
        t.finish().await;

        let hidden = with_guests(|c| {
            c["guest_posting"]["names"] = true.into();
            c["main"]["guest_anonymize"] = true.into();
        });
        let Some(t) = hidden.await else { return };
        assert_eq!(comment(&t, "one").await.status, 200);
        for page in ["/2", "/api/comments/2", "/activity?json=true"] {
            assert!(!t.get(page, None).await.body.contains(&name), "{page}");
        }
        t.finish().await;

        let Some(t) = with_guests(|_| {}).await else { return };
        assert_eq!(comment(&t, "one").await.status, 200);
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM comments WHERE guest_name IS NOT NULL").await, 0);
        t.finish().await;
    }

    /// A rating guests don't see is none they can give: not in the form, not in the upload, and not
    /// written as a tag the database takes for it.
    #[tokio::test]
    async fn guests_rate_what_they_see() {
        for nsfw in [false, true] {
            let Some(t) = with_guests(|c| {
                c["websrv"]["public_nsfw"] = nsfw.into();
                c["enable_nsfl"] = true.into();
            })
            .await
            else {
                return;
            };
            let dir = t.scratch_storage();
            for f in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
                let p = t.get("/upload", Some(&format!("frontend={f}"))).await;
                let has = |r: &str| p.body.contains(&format!("name=\"rating\" value=\"{r}\""));
                assert!(has("sfw") && has("nsfw") == nsfw && !has("nsfl"), "{f} {nsfw}");
            }
            let tags = ("tags", "one,two,three,four,five,nsfw!");
            let p = t.multipart("/api/v2/upload", &[("tos", "1"), ("rating", "nsfl"), tags], Some(("file", "a.gif", GIF)), "", true).await;
            assert_eq!(p.status, 403, "{}", p.body);
            let p = t.multipart("/api/v2/upload", &[("tos", "1"), ("rating", "nsfw"), tags], Some(("file", "a.gif", GIF)), "", true).await;
            assert_eq!(p.status == 403, !nsfw, "{}", p.body);
            if !nsfw && can_upload() {
                let p = t.multipart("/api/v2/upload", &[("tos", "1"), ("rating", "sfw"), tags], Some(("file", "a.gif", GIF)), "", true).await;
                assert_eq!(p.status, 200, "{}", p.body);
                let rated = "SELECT count(*) FROM tags_assign a JOIN items i ON i.id = a.item_id WHERE i.username = 'anonymous' AND a.tag_id = 2";
                assert_eq!(one::<i64>(&t, rated).await, 0);
            }
            let before = one::<i64>(&t, "SELECT count(*) FROM tags_assign WHERE item_id = 2").await;
            for name in ["nsfw", "NSFW!", "#nsfw", "n.s.f.w", "\u{144}sfw"] {
                let p = tag(&t, name).await;
                assert!(p.body.contains("reserved"), "{name}: {}", p.body);
            }
            assert_eq!(one::<i64>(&t, "SELECT count(*) FROM tags_assign WHERE item_id = 2").await, before);
            std::fs::remove_dir_all(dir).ok();
            t.finish().await;
        }
    }

    /// f0ckm's item page has a plain form for tags in both layouts, for guests and accounts: it adds the
    /// tag and leads back to the tags. A wrong one says why.
    #[tokio::test]
    async fn f0ckm_tags_without_javascript() {
        for layout in ["modern", "legacy"] {
            let Some(t) = with_guests(|c| {
                c["websrv"]["default_layout"] = layout.into();
                c["cap"] = json!({ "enabled": true, "tags": "anon", "exempt": "none", "pass_minutes_anon": 0 });
            })
            .await
            else {
                return;
            };
            sqlx::query("UPDATE user_options SET use_new_layout = $1").bind(layout == "modern").execute(&t.st.db).await.unwrap();
            let form = |p: &str| {
                let at = p.find("class=\"tag-form-nojs\"").unwrap_or_else(|| panic!("{layout}: no form"));
                p[at..at + p[at..].find("</form>").unwrap()].to_string()
            };
            let guest = t.get("/2", Some("frontend=f0ckm")).await.body;
            assert!(guest.contains(&format!("layout-{layout}")), "{layout}");
            assert!(form(&guest).contains("name=\"cap-image-answer\""), "{layout}: a guest's captcha");

            let ck = format!("frontend=f0ckm; session={}", t.login(10).await);
            let page = t.get("/2", Some(&ck)).await.body;
            assert!(!form(&page).contains("cap-image-answer"), "{layout}: no captcha for accounts");
            assert!(form(&page).contains("name=\"back\" value=\"/2#tags\""), "{layout}: {}", form(&page));
            if let Ok(dir) = std::env::var("F0CKM_DUMP_TAG_FORM") {
                std::fs::write(format!("{dir}/{layout}-guest.html"), &guest).unwrap();
                std::fs::write(format!("{dir}/{layout}-user.html"), &page).unwrap();
            }
            let send = async |name: &str| t.post("/api/v2/tags/2", &[("csrf_token", "testcsrf"), ("back", "/2#tags"), ("tagname", name)], &ck, false).await;
            let p = send("nojs tag").await;
            assert_eq!((p.status, p.location.as_deref()), (303, Some("/2#tags")), "{layout}: {}", p.body);
            assert!(!p.cookies.iter().any(|c| c.starts_with("f0ck_flash=e")), "{layout}: {:?}", p.cookies);
            assert!(t.get("/2", Some(&ck)).await.body.contains("title=\"nojs tag\""), "{layout}: the tag is there");
            let p = send("nojs tag").await;
            assert!(p.status == 303 && p.cookies.iter().any(|c| c.starts_with("f0ck_flash=e")), "{layout}: twice: {:?}", p.cookies);
            t.finish().await;
        }
    }

    /// Every frontend has the controls for guests, and none of those that need an account.
    #[tokio::test]
    async fn pages_have_the_controls() {
        let Some(t) = with_guests(|c| {
            c["enable_comment_polls"] = true.into();
            c["allow_fileupload_comments"] = true.into();
        })
        .await
        else {
            return;
        };
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            let ck = format!("frontend={fe}");
            let p = t.get("/2", Some(&ck)).await.body;
            assert!(p.contains("action=\"/api/comments\"") && !p.contains("is-guest"), "{fe}: comment");
            assert!(p.contains("action=\"/api/v2/tags/2\""), "{fe}: tag (a form: it must work without JavaScript)");
            assert!(!p.contains("name=\"poll_question\"") && !p.contains("comment-attach-btn\""), "{fe}: poll, files");
            let p = t.get("/upload", Some(&ck)).await;
            assert_eq!(p.status, 200, "{fe}");
            assert!(p.body.contains("upload-form") || p.body.contains("type=\"file\""), "{fe}: upload form");
            assert!(!p.body.contains("name=\"visibility\" value=\"2\""), "{fe}: private");
            assert!(t.get("/", Some(&ck)).await.status == 200, "{fe}");
        }
        t.finish().await;
    }

    /// A guest gets only what the switches say.
    #[tokio::test]
    async fn guests_get_nothing_else() {
        let Some(t) = with_guests(|_| {}).await else { return };
        comment(&t, "mine?").await;
        let id: i32 = one(&t, "SELECT id FROM comments WHERE content = 'mine?'").await;
        for path in [format!("/api/comments/{id}/delete"), format!("/api/comments/{id}/edit"), "/api/v2/togglefav".into(), "/api/v2/upload-url".into()] {
            let p = t.post(&path, &[("postid", "2"), ("content", "x"), ("url", "https://example.com/a.png")], "", true).await;
            assert!(!p.body.contains("\"success\":true"), "{path}: {}", p.body);
        }
        assert!(!t.form("DELETE", "/api/v2/tags/2/cats", &[], "", true).await.body.contains("\"success\":true"));
        // private (6) and admin-only (7) items
        for item in ["6", "7"] {
            assert_eq!(t.post("/api/comments", &[("item_id", item), ("content", "x")], "", true).await.status, 404);
            assert!(!t.post(&format!("/api/v2/tags/{item}"), &[("tagname", "x")], "", true).await.body.contains("\"success\":true"));
        }
        // a page of somebody who was logged in doesn't post as nobody
        let p = t.post("/api/comments", &[("item_id", "2"), ("content", "x"), ("csrf_token", "testcsrf")], "", true).await;
        assert_eq!(p.status, 401, "{}", p.body);
        t.finish().await;

        // behind a login, or with the comments hidden from guests
        let Some(t) = with_guests(|c| c["websrv"]["private_society"] = true.into()).await else { return };
        assert_ne!(comment(&t, "x").await.status, 200);
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM comments WHERE content = 'x'").await, 0);
        t.finish().await;
        let Some(t) = with_guests(|c| c["main"]["hide_comments_from_public"] = true.into()).await else { return };
        assert_eq!(comment(&t, "x").await.status, 401);
        t.finish().await;
    }

    /// Limits and bans go by address.
    #[tokio::test]
    async fn limits_and_bans() {
        let Some(t) = with_guests(|c| {
            c["main"]["upload_limit"] = 1.into();
            c["test_ban_localhost"] = true.into();
        })
        .await
        else {
            return;
        };
        let dir = t.scratch_storage();
        for i in 0..super::COMMENTS_PER_MINUTE {
            assert_eq!(comment(&t, &format!("c{i}")).await.status, 200);
        }
        assert_eq!(comment(&t, "too many").await.status, 429);
        // (a refused file doesn't count)
        assert!(!upload(&t, b"not a picture", &[]).await.body.contains("\"success\":true"));
        if can_upload() {
            let p = upload(&t, GIF, &[]).await.body;
            assert!(p.contains("\"success\":true"), "{p}");
            let mut other = GIF.to_vec();
            other[13] = 9;
            let p = upload(&t, &other, &[]).await;
            assert_eq!(p.status, 429, "{}", p.body);
        }

        sqlx::query("INSERT INTO banned_ips (ip, ip_hash, banned_by, reason) VALUES ('127.0.0.1', $1, 12, 'spam')")
            .bind(crate::security::hash_ip(&t.st.cfg(), "127.0.0.1"))
            .execute(t.db())
            .await
            .unwrap();
        assert!(!tag(&t, "banned").await.body.contains("\"success\":true"));
        assert_eq!(one::<i64>(&t, "SELECT count(*) FROM tags WHERE tag = 'banned'").await, 0);
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }

    /// Guests can have their own size limit: in the forms of every frontend and for what they send.
    /// Accounts, the anonymous ones too, keep the members'.
    #[tokio::test]
    async fn own_size_limit() {
        for (mb, limit) in [(0, 5 << 20), (1, 1 << 20), (9, 9 << 20)] {
            let Some(t) = with_guests(|c| c["guest_posting"]["max_file_mb"] = mb.into()).await else { return };
            let dir = t.scratch_storage();
            t.st.settings.update(|s| s.max_file_size = 5 << 20);
            let (bob, anon) = (format!("session={}", t.login(11).await), format!("session={}", t.login(13).await));
            let text = crate::util::format_size_f(limit as f64);
            for f in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
                let p = t.get("/upload", Some(&format!("frontend={f}"))).await.body;
                assert!(p.contains(&text), "{f}: {text}");
                let p = t.get("/upload", Some(&format!("{bob}; frontend={f}"))).await.body;
                assert!(p.contains(&crate::util::format_size_f((5 << 20) as f64)), "{f}: a member");
            }
            // 2 MB: too much for guests with 1, not for the others (it is no picture, and refused as that)
            let file = vec![0u8; 2 << 20];
            let p = upload(&t, &file, &[]).await;
            assert_eq!(p.status == 413, mb == 1, "{mb}: {} {}", p.status, p.body);
            assert!(mb != 1 || p.body.contains(&format!("max {text}")), "{}", p.body);
            for ck in [&bob, &anon] {
                let p = t.multipart_files("/api/v2/upload", &[("rating", "sfw")], &[("file", "a.gif", &file)], ck).await;
                assert!(p.status != 413 && !p.body.contains("CSRF"), "{}", p.body);
            }
            let _ = std::fs::remove_dir_all(dir);
            t.finish().await;
        }
    }

    /// With a number of uploads before an uploader is trusted, a guest's always waits: they share one
    /// account, which would be trusted for all of them.
    #[tokio::test]
    async fn uploads_wait_for_approval() {
        if !can_upload() {
            return;
        }
        let Some(t) = with_guests(|_| {}).await else { return };
        let dir = t.scratch_storage();
        t.st.settings.set_trusted_uploads(&json!(1));
        for n in 0..2u8 {
            let mut f = GIF.to_vec();
            f[13] = n;
            let p = upload(&t, &f, &[]).await.body;
            assert!(p.contains("\"success\":true"), "{p}");
            sqlx::query("UPDATE items SET active = true WHERE username = 'anonymous' AND id < (SELECT max(id) FROM items)").execute(t.db()).await.unwrap();
        }
        assert!(!one::<bool>(&t, "SELECT active FROM items ORDER BY id DESC LIMIT 1").await);
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }

    /// An upload needs the rules and terms confirmed: every form a guest gets has the checkbox and the
    /// dialog they are read in, once; members aren't asked.
    #[tokio::test]
    async fn uploads_need_the_rules_confirmed() {
        let Some(t) = with_guests(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let f = [("rating", "sfw"), ("tags", "one,two,three,four,five")];
        for more in [&[][..], &[("tos", "0")][..]] {
            let p = t.multipart("/api/v2/upload", &[&f, more].concat(), Some(("file", "a.gif", GIF)), "", true).await;
            assert!(p.status == 403 && p.body.contains("rules and terms"), "{}", p.body);
        }
        // (without the programs for it the upload fails later on)
        let p = upload(&t, GIF, &[]).await;
        assert!(p.status == 200 || (!can_upload() && !p.body.contains("rules and terms")), "{}", p.body);
        // who has read them before isn't shown the (ticked) box, until one of the texts changes
        let ticked = async |version: &str| {
            let page = t.get("/upload", Some(&format!("tos_read={version}"))).await.body;
            let (hidden, checked) = (page.contains("class=\"upload-tos upload-await-file\" hidden>"), page.contains("name=\"tos\" value=\"1\" checked"));
            assert_eq!(hidden, checked);
            hidden
        };
        let version = t.st.settings.tos_version();
        assert!(t.get("/api/v2/tos", None).await.body.contains(&version));
        assert!(ticked(&version).await && !ticked("").await && !ticked("other").await);
        t.st.settings.update(|s| s.rules_text = "No cats.".into());
        assert!(!ticked(&version).await && ticked(&t.st.settings.tos_version()).await);
        let bob = format!("session={}", t.login(11).await);
        for f in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            for path in ["/", "/upload"] {
                if (f, path) == ("chan", "/") {
                    continue; // no quick upload there
                }
                let guest = t.get(path, Some(&format!("frontend={f}"))).await.body;
                assert!(guest.contains("class=\"upload-tos "), "{f} {path}: the checkbox");
                assert_eq!(guest.matches("id=\"tos-consent-modal\"").count(), 1, "{f} {path}: the dialog");
                let member = t.get(path, Some(&format!("{bob}; frontend={f}"))).await.body;
                assert!(!member.contains("class=\"upload-tos "), "{f} {path}: a member");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }

    /// "Guests and anonymous accounts" under Captcha asks guests; a solved one is a pass for their address.
    #[tokio::test]
    async fn captcha() {
        let Some(t) = with_guests(|c| {
            c["cap"] = json!({ "enabled": true, "comments": "anon", "uploads": "off", "kind_comment": "letters", "exempt": "none", "pass_minutes_anon": 0 });
        })
        .await
        else {
            return;
        };
        assert!(t.get("/2", None).await.body.contains("data-scopes=\"comment\""));
        assert!(comment(&t, "one").await.body.contains("captcha_required"));
        let token = crate::cap::issue(false, true).unwrap();
        let p = t.post("/api/cap/pass", &[("scope", "comment"), ("cap-token", &token)], "", true).await.body;
        assert!(p.contains("\"success\":true"), "{p}");
        assert!(comment(&t, "one").await.body.contains("\"success\":true"));
        assert!(comment(&t, "two").await.body.contains("captcha_required"), "one each");
        t.finish().await;
    }

    /// A moderator's arrow next to a guest's name: the page of the address, bans of it and its subnet,
    /// deleting what came from it. Nobody else sees any of it, and another address keeps its posts.
    #[tokio::test]
    async fn guests_are_banned_from_their_posts() {
        const HIS: &str = "203.0.113.7";
        for hashed in [false, true] {
            let Some(t) = with_guests(|c| c["websrv"]["hash_user_ips"] = hashed.into()).await else { return };
            let dir = t.scratch_storage();
            let cfg = t.st.cfg();
            assert_eq!(comment(&t, "his words").await.status, 200);
            assert!(tag(&t, "histag").await.body.contains("\"success\":true"));
            have_upload(&t).await;
            // (every request here comes from this machine: these get another address)
            let ip = if hashed { crate::security::hash_ip(&cfg, HIS) } else { HIS.to_string() };
            let net = crate::security::subnet_hash(&cfg, HIS).unwrap();
            for q in [
                "UPDATE comments SET ip = $1 WHERE user_id IN (SELECT id FROM \"user\" WHERE login = 'anonymous')",
                "UPDATE items SET uploader_ip = $1, active = true WHERE username = 'anonymous'",
            ] {
                sqlx::query(q).bind(&ip).execute(t.db()).await.unwrap();
            }
            sqlx::query("UPDATE anon_activity_log SET ip = $1, subnet = $2").bind(&ip).bind(&net).execute(t.db()).await.unwrap();
            assert_eq!(comment(&t, "my words").await.status, 200);
            let c = one::<i32>(&t, "SELECT id FROM comments WHERE content = 'his words'").await;
            let mine = one::<i32>(&t, "SELECT id FROM comments WHERE content = 'my words'").await;
            let item = one::<i32>(&t, "SELECT max(id) FROM items WHERE username = 'anonymous'").await;
            let log = one::<i32>(&t, "SELECT id FROM anon_activity_log WHERE action = 'tag'").await;
            let (root, alice) = (format!("session={}", t.login(12).await), format!("session={}", t.login(10).await));

            // the menu, for staff only
            for f in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
                for (path, page) in [("/2".to_string(), format!("/mod/history/comment/{c}")), (format!("/{item}"), format!("/mod/history/item/{item}"))] {
                    let see = |cookies: String| {
                        let (t, path, page) = (&t, path.clone(), page.clone());
                        async move { t.get(&path, Some(&cookies)).await.body.contains(&format!("href=\"{page}\"")) }
                    };
                    assert!(see(format!("{root}; frontend={f}")).await, "{f} {path}");
                    let p = t.get(&path, Some(&format!("{root}; frontend={f}"))).await.body;
                    assert!(p.contains(">Ban IP</a>") && !p.contains(&format!("{page}#delete\"")), "{f} {path}");
                    assert!(!see(format!("{alice}; frontend={f}")).await, "{f} {path}: a member");
                    assert!(!see(format!("frontend={f}")).await, "{f} {path}: a guest");
                }
            }
            assert_ne!(t.get(&format!("/mod/history/comment/{c}"), Some(&alice)).await.status, 200);

            for page in [format!("comment/{c}"), format!("item/{item}"), format!("log/{log}")] {
                let p = t.get(&format!("/mod/history/{page}"), Some(&root)).await;
                assert_eq!(p.status, 200, "{page}");
                for s in ["his words", "histag", &ip, &format!("value=\"i{item}\"")] {
                    assert!(p.body.contains(s), "{page}: {s}");
                }
                assert!(!p.body.contains("my words"));
            }
            assert_eq!(t.get("/mod/history/comment/999999", Some(&root)).await.status, 404);
            assert_eq!(one::<i64>(&t, "SELECT count(*) FROM audit_log WHERE action = 'post_history'").await, 3);

            let post = |what: &'static str, id: i32, more: &[(&'static str, String)], who: &str| {
                let mut f = vec![("csrf_token", "testcsrf".to_string()), ("kind", "comment".to_string()), ("id", id.to_string())];
                f.extend_from_slice(more);
                let (t, who) = (&t, who.to_string());
                async move {
                    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
                    t.post(&format!("/api/v2/posters/{what}"), &f, &who, true).await
                }
            };
            let day = || ("duration", "24h".to_string());
            let banned = |who: &'static str| {
                let st = t.st.clone();
                async move { crate::security::is_ip_banned(&st, who).await.is_some() }
            };
            assert_ne!(post("ban", c, &[day()], &alice).await.status, 200);
            let own = post("ban", mine, &[day()], &root).await;
            assert!(own.status == 400 && own.body.contains("your own address"), "{}", own.body);
            assert_eq!(post("ban", c, &[], &root).await.status, 400, "no length");
            assert!(!banned(HIS).await);

            let p = post("ban", c, &[day(), ("reason", "spam".into())], &root).await;
            assert!(p.body.contains("\"success\":true"), "{}", p.body);
            assert!(banned(HIS).await && !banned("203.0.113.8").await);
            let info = t.get(&format!("/api/v2/posters/ban?kind=comment&id={c}"), Some(&root)).await.body;
            assert!(info.contains("Banned for another 24 hours: spam"), "{info}");
            assert!(t.get(&format!("/mod/history/item/{item}"), Some(&root)).await.body.contains("Unban"));
            // the subnet too, and both are lifted
            assert_eq!(post("ban", c, &[day(), ("range", "1".into())], &root).await.status, 200);
            assert!(banned("203.0.113.8").await && !banned("203.0.114.8").await);
            assert_eq!(post("unban", c, &[], &root).await.status, 200);
            assert!(!banned(HIS).await && !banned("203.0.113.8").await);
            assert_eq!(post("unban", c, &[], &root).await.status, 404);

            // ticked ones, then a ban that takes the rest along
            let p = post("delete", c, &[("posts", format!("t{log},c{mine}"))], &root).await;
            assert!(p.body.contains("Deleted: 1 tag."), "{}", p.body);
            assert_eq!(
                one::<i64>(&t, "SELECT count(*) FROM tags_assign ta JOIN tags t ON t.id = ta.tag_id WHERE ta.item_id = 2 AND t.tag = 'histag'").await,
                0
            );
            let p = post("ban", c, &[day(), ("delete", "1".into())], &root).await;
            assert!(p.body.contains("Deleted: 1 comment, 1 upload."), "{}", p.body);
            assert!(one::<bool>(&t, "SELECT is_deleted FROM items WHERE username = 'anonymous'").await);
            assert_eq!(
                one::<String>(
                    &t,
                    "SELECT string_agg(content, ',' ORDER BY id) FROM comments WHERE user_id IN (SELECT id FROM \"user\" WHERE login = 'anonymous')"
                )
                .await,
                "[deleted],my words"
            );
            assert!(post("delete", c, &[("hours", "all".into())], &root).await.body.contains("Nothing to delete"));

            // an address forgotten since (retention.rs)
            sqlx::query("UPDATE comments SET ip = NULL WHERE id = $1").bind(c).execute(t.db()).await.unwrap();
            let p = post("ban", c, &[day()], &root).await;
            assert!(p.status == 400 && p.body.contains("No address"), "{}", p.body);
            std::fs::remove_dir_all(dir).ok();
            t.finish().await;
        }
    }

    /// Without stored addresses a moderator still has the arrow on a guest's posts, and it says why nothing
    /// can be done from there.
    #[tokio::test]
    async fn the_arrow_stays_without_addresses() {
        let Some(t) = with_guests(|c| c["websrv"]["log_user_ips"] = false.into()).await else { return };
        let dir = t.scratch_storage();
        assert_eq!(comment(&t, "untraceable").await.status, 200);
        have_upload(&t).await;
        sqlx::query("UPDATE items SET active = true WHERE username = 'anonymous'").execute(t.db()).await.unwrap();
        let c = one::<i32>(&t, "SELECT id FROM comments WHERE content = 'untraceable'").await;
        let item = one::<i32>(&t, "SELECT max(id) FROM items WHERE username = 'anonymous' AND uploader_ip IS NULL").await;
        let (root, alice) = (format!("session={}", t.login(12).await), format!("session={}", t.login(10).await));
        for (path, kind, id) in [("/2".to_string(), "comment", c), (format!("/{item}"), "item", item)] {
            let arrow = format!("data-kind=\"{kind}\" data-id=\"{id}\"");
            for f in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
                assert!(t.get(&path, Some(&format!("{root}; frontend={f}"))).await.body.contains(&arrow), "{f} {path}");
                assert!(!t.get(&path, Some(&format!("{alice}; frontend={f}"))).await.body.contains(&arrow), "{f} {path}: a member");
            }
            let info = t.get(&format!("/api/v2/posters/ban?kind={kind}&id={id}"), Some(&root)).await.body;
            assert!(info.contains("\"stored\":false") && info.contains("Store IP addresses"), "{info}");
        }
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }

    /// Of an IPv6 address the /64 is kept, so that a ban of it holds when the visitor picks another one.
    #[tokio::test]
    async fn ipv6_guests_stay_banned() {
        for hashed in [false, true] {
            let Some(t) = with_guests(|c| c["websrv"]["hash_user_ips"] = hashed.into()).await else { return };
            assert_eq!(comment(&t, "six").await.status, 200);
            let kept = crate::security::storable_ip(&t.st.cfg(), &crate::security::rate_key("2001:db8:0:5::1")).unwrap();
            sqlx::query("UPDATE comments SET ip = $1 WHERE content = 'six'").bind(&kept).execute(t.db()).await.unwrap();
            let id = one::<i32>(&t, "SELECT id FROM comments WHERE content = 'six'").await.to_string();
            let root = format!("session={}", t.login(12).await);
            let f = [("csrf_token", "testcsrf"), ("kind", "comment"), ("id", id.as_str()), ("duration", "1h")];
            let p = t.post("/api/v2/posters/ban", &f, &root, true).await;
            assert!(p.body.contains("\"success\":true"), "{}", p.body);
            assert!(crate::security::is_ip_banned(&t.st, "2001:db8:0:5:aaaa::9").await.is_some(), "hashed: {hashed}");
            assert!(crate::security::is_ip_banned(&t.st, "2001:db8:0:6::1").await.is_none());
            let info = t.get(&format!("/api/v2/posters/ban?kind=comment&id={id}"), Some(&root)).await.body;
            assert!(info.contains("\"can_lift\":true") && !info.contains("Range"), "{info}");
            assert_eq!(t.post("/api/v2/posters/unban", &f, &root, true).await.status, 200);
            assert!(crate::security::is_ip_banned(&t.st, "2001:db8:0:5:aaaa::9").await.is_none());
            t.finish().await;
        }
    }

    /// Without JavaScript: the plain form leads to the new item, or back with what was wrong; members'
    /// forms need their token.
    #[tokio::test]
    async fn plain_upload_forms() {
        let Some(t) = with_guests(|_| {}).await else { return };
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            let p = t.get("/upload", Some(&format!("frontend={fe}"))).await.body;
            let back = if fe == "f0ckm" { "?back=/upload" } else { "" };
            assert!(p.contains(&format!("method=\"post\" action=\"/api/v2/upload{back}\" enctype=\"multipart/form-data\"")), "{fe}");
        }
        let alice = format!("session={}", t.login(10).await);
        let file = Some(("file", "a.gif", GIF));
        let f = [("tos", "1"), ("rating", "sfw"), ("tags", "one, two, three")];
        let back = |p: &Page, msg: &str| {
            assert_eq!((p.status, p.location.as_deref()), (303, Some("/upload")), "{}", p.body);
            assert!(p.cookies.iter().any(|c| c.starts_with("f0ck_flash=u") && c.contains(&crate::util::encode_uri_component(msg))), "{msg}: {:?}", p.cookies);
        };
        back(&t.multipart("/api/v2/upload", &f[1..], file, "", false).await, "Confirm that you have read");
        back(&t.multipart("/api/v2/upload", &f, file, &alice, false).await, "Invalid CSRF token");
        back(&t.multipart("/api/v2/upload", &[f[0], f[1], ("csrf_token", "old")], file, "", false).await, "You are no longer logged in");
        if can_upload() {
            let dir = t.scratch_storage();
            for (who, token) in [("", ""), (alice.as_str(), "testcsrf")] {
                let gif = [GIF, token.as_bytes()].concat();
                let p = t.multipart("/api/v2/upload", &[f[0], f[1], f[2], ("csrf_token", token)], Some(("file", "a.gif", &gif)), who, false).await;
                let slug: String = one(&t, "SELECT slug FROM items ORDER BY id DESC LIMIT 1").await;
                assert_eq!((p.status, p.location), (303, Some(format!("/{slug}"))), "{} {:?}", p.body, p.cookies);
            }
            let _ = std::fs::remove_dir_all(dir);
        }
        crate::site_config::save(&t.st, &[("cap.enabled", json!(true)), ("cap.uploads", json!("all"))]).await.unwrap();
        assert!(t.get("/upload", None).await.body.contains("name=\"cap-image-answer\""));
        back(&t.multipart("/api/v2/upload", &f, file, "", false).await, "Please complete the captcha");
        // from the dropdown: back to the page it was on, where it is open again
        let p = t.multipart("/api/v2/upload?back=%2F%3Fq%3D1", &f, file, "", false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/?q=1")));
        let flash = p.cookies.iter().find(|c| c.starts_with("f0ck_flash=u")).unwrap().split(';').next().unwrap().to_string();
        let page = t.get("/", Some(&flash)).await.body;
        assert!(
            page.contains("id=\"nav-upload-open\" autocomplete=\"off\" checked")
                && page.contains("<div class=\"nojs-flash nojs-flash-error\" role=\"alert\">Please complete the captcha.")
        );
        assert!(!t.get("/", None).await.body.contains("autocomplete=\"off\" checked aria-label"));
        assert_eq!(t.multipart("/api/v2/upload?back=%2F%2Fevil.example", &f, file, "", false).await.location.as_deref(), Some("/upload"));
        t.finish().await;
    }
}
