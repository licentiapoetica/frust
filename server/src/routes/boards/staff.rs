//! For moderators: a thread's state, and who wrote a post. Nobody sees an author but on
//! `/mod/boards/post/<board>/<no>`, and opening it is written to the audit log.

use super::{fail, post::thread_by_no};
use crate::boards::{self, lifetime, numbers};
use crate::db::RowExt;
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::perms::P;
use crate::routes::admin::bans;
use crate::routes::halls::error_page;
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/mod\/boards\/post\/(?<board>[a-z0-9]{1,16})\/(?<no>\d{1,10})$", Guard::Perm(P::ModBan), author);
    r.post_g(r"^\/api\/v2\/boards\/mod$", Guard::Perm(P::ModComments), thread_state);
    r.post_g(r"^\/api\/v2\/boards\/ban$", Guard::Perm(P::ModBan), ban_poster);
    r.post_g(r"^\/api\/v2\/boards\/unban$", Guard::Perm(P::ModBan), unban_poster);
    r.get_g(r"^\/api\/v2\/boards\/ban$", Guard::Perm(P::ModBan), ban_info);
    r.post_g(r"^\/api\/v2\/boards\/note$", Guard::Perm(P::ModBan), note);
    r.post_g(r"^\/api\/v2\/boards\/delete-by$", Guard::Perm(P::ModDeleteItems), delete_by);
}

pub(super) fn str_of(body: &Value, key: &str) -> String {
    match &body[key] {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// The post a form is about: `board` and `no`.
async fn post_of(st: &AppState, body: &Value) -> anyhow::Result<Option<(boards::Thread, numbers::Found)>> {
    thread_by_no(st, &str_of(body, "board"), str_of(body, "no").parse().unwrap_or(0)).await
}

/// How the audit log names a post.
fn target(t: &boards::Thread, no: i64) -> String {
    format!("{}/{no}", t.board.slug)
}

/// What a post says when its author was banned for it and nobody typed anything else.
pub(super) const BAN_NOTE: &str = "(User was banned for this post)";

/// The note a ban form asks for (`note`: a ticked box, `note_text`), if it does.
fn note_of(body: &Value) -> Option<String> {
    if matches!(str_of(body, "note").as_str(), "" | "0") {
        return None;
    }
    Some(note_text(body).unwrap_or_else(|| BAN_NOTE.to_string()))
}

fn note_text(body: &Value) -> Option<String> {
    let t: String = str_of(body, "note_text").chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
    Some(t.trim().to_string()).filter(|t| !t.is_empty())
}

/// Write a note under a post, or take it away. Open threads show it at once.
async fn set_note(st: &AppState, found: &numbers::Found, note: Option<&str>) -> anyhow::Result<()> {
    sql!("UPDATE board_posts SET ban_note = ", note, " WHERE comment_id = ", found.id as i32).execute(&st.db).await?;
    crate::social::helpers::notify(st, "comments", &json!({ "type": "note", "item_id": found.item_id, "comment_id": found.id.to_string() })).await;
    Ok(())
}

/// The note for a ban of the account `user` (routes/admin/bans.rs): the form names the post (`board`, `no`), which
/// has to be theirs.
pub(crate) async fn note_after_ban(st: &AppState, body: &Value, user: i32) -> anyhow::Result<()> {
    let Some(note) = note_of(body) else { return Ok(()) };
    let Some((_, found)) = post_of(st, body).await? else { return Ok(()) };
    let author: Option<i32> = sql!("SELECT author_id FROM board_posts WHERE comment_id = ", found.id as i32).fetch_scalar(&st.db).await?;
    if author == Some(user) {
        set_note(st, &found, Some(&note)).await?;
    }
    Ok(())
}

/// Change the note under a post (`board`, `no`): `note_text`, empty to remove it.
async fn note(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some((t, found)) = post_of(&st, &body).await? else { return fail(404, GONE) };
    let text = note_text(&body);
    set_note(&st, &found, text.as_deref()).await?;
    let by = req.session().map(|s| s.id).unwrap_or(0);
    crate::audit::log(&st, by, "board_post_note", "board_post", target(&t, found.no), json!({ "note": text })).await;
    Ok(json_resp(&json!({ "success": true, "msg": if text.is_some() { "The post has the note." } else { "The note is gone." } }), 200))
}

const GONE: &str = "This post doesn't exist any more.";

/// `board` and `no` (the thread's), `action`: sticky, unsticky, lock, unlock, archive, unarchive, spoiler,
/// unspoiler, move (`to`: another board).
async fn thread_state(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some((t, _)) = post_of(&st, &body).await? else { return fail(404, "This thread doesn't exist any more.") };
    let item = t.item_id as i32;
    let by = req.session().map(|s| s.id).unwrap_or(0);
    let action = str_of(&body, "action");
    let mut url = t.path();
    let msg = match action.as_str() {
        "sticky" | "unsticky" => {
            if t.archived {
                return fail(400, "An archived thread can't be pinned.");
            }
            sql!("UPDATE board_threads SET sticky = ", action == "sticky", " WHERE item_id = ", item).execute(&st.db).await?;
            if action == "sticky" { "Thread pinned." } else { "Thread unpinned." }
        }
        "lock" | "unlock" => {
            if t.archived {
                return fail(400, "An archived thread is closed anyway.");
            }
            sql!("UPDATE items SET is_comments_locked = ", action == "lock", " WHERE id = ", item).execute(&st.db).await?;
            if action == "lock" { "Thread closed." } else { "Thread open." }
        }
        "archive" => {
            lifetime::set_archived(&st, &t.board, t.item_id, true).await?;
            "Thread archived."
        }
        "unarchive" => {
            lifetime::set_archived(&st, &t.board, t.item_id, false).await?;
            lifetime::enforce(&st, &t.board).await?;
            "Thread is back on its board."
        }
        "spoiler" | "unspoiler" => {
            sql!("UPDATE board_threads SET spoiler = ", action == "spoiler", " WHERE item_id = ", item).execute(&st.db).await?;
            if action == "spoiler" { "File marked as spoiler." } else { "File shown." }
        }
        "move" => {
            let Some(to) = boards::find(&st, str_of(&body, "to").trim_matches('/')) else { return fail(404, "There is no such board.") };
            if to.id == t.board.id {
                return fail(400, "The thread is on this board already.");
            }
            sql!("UPDATE board_threads SET board_id = ", to.id as i32, " WHERE item_id = ", item).execute(&st.db).await?;
            lifetime::sync_ratings(&st).await?;
            lifetime::enforce(&st, &to).await?;
            // (its posts have new numbers there)
            if let Some(moved) = boards::thread_of(&st, t.item_id).await? {
                url = moved.path();
            }
            crate::audit::log(&st, by, "board_thread_move", "board_post", target(&t, t.no), json!({ "from": t.board.slug, "to": to.slug })).await;
            "Thread moved."
        }
        _ => return fail(400, "Unknown action."),
    };
    if action != "move" {
        crate::audit::log(&st, by, "board_thread_state", "board_post", target(&t, t.no), json!({ "board": t.board.slug, "state": action })).await;
    }
    Ok(json_resp(&json!({ "success": true, "msg": msg, "url": url }), 200))
}

async fn author(st: AppState, req: Req) -> Res {
    let no = req.param("no").and_then(|n| n.parse().ok()).unwrap_or(0);
    let Some((t, found)) = thread_by_no(&st, req.param("board").unwrap_or(""), no).await? else {
        return Ok(error_page(&st, &req, "Not found", 404));
    };
    let Some(mut post) = sql!(
        r#"SELECT p.*, c.content, c.is_deleted, u."user" AS username, u.banned, u.ban_reason, (u.login LIKE 'anon\_%') AS anon_account
             FROM board_posts p JOIN comments c ON c.id = p.comment_id LEFT JOIN "user" u ON u.id = p.author_id WHERE p.comment_id = "#,
        found.id as i32
    )
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(error_page(&st, &req, "Not found", 404));
    };
    let (user, key) = (post.i64("author_id").map(|i| i as i32), post.str("guest_key").map(str::to_string));
    let mut others = sql!(
        "SELECT p.no, p.is_op, p.created_at, c.content, c.is_deleted, b.id AS board_id, b.slug,
                (SELECT o.no FROM board_posts o WHERE o.item_id = p.item_id AND o.is_op) AS thread_no
           FROM board_posts p JOIN comments c ON c.id = p.comment_id JOIN board_threads t ON t.item_id = p.item_id JOIN boards b ON b.id = t.board_id
          WHERE p.author_id = ",
        user,
        " OR p.guest_key = ",
        key.clone(),
        " ORDER BY p.comment_id DESC LIMIT 100"
    )
    .fetch_all(&st.db)
    .await?;
    // quotes with the numbers one reads on the board
    let quotes = numbers::targets(&st, others.iter().chain([&post]).filter_map(|r| r.str("content"))).await?;
    let text = |r: &crate::db::Row, b: &boards::Board, max: usize| {
        Value::String(numbers::shown(r.str("content").unwrap_or(""), b, &quotes).chars().take(max).collect())
    };
    let content = text(&post, &t.board, usize::MAX);
    post.insert("content".into(), content);
    for o in &mut others {
        let b = o.i64("board_id").and_then(|id| boards::by_id(&st, id));
        let content = text(o, b.as_ref().unwrap_or(&t.board), 200);
        o.insert("content".into(), content);
    }
    let ban =
        sql!("SELECT b.reason, b.created_at, b.expires_at FROM board_bans b WHERE b.guest_key = ", key, " AND (b.expires_at IS NULL OR b.expires_at > now())")
            .fetch_optional(&st.db)
            .await?;
    let by = req.session().map(|s| s.id).unwrap_or(0);
    let own = user.is_some_and(|u| i64::from(u) == by) || post.str("guest_key").is_some_and(|k| boards::guest_of(&req).as_deref() == Some(k));
    crate::audit::log(&st, by, "board_post_author", "board_post", target(&t, found.no), json!({})).await;
    let data = json!({
        "session": req.session_value(),
        "own": own,
        "post": post,
        "ban_note": BAN_NOTE,
        "ban": ban,
        "others": others,
        "board": t.board.slug,
        "post_url": t.board.post_path(t.no, found.no),
        "is_admin_viewer": req.session().is_some_and(|s| s.admin),
        "page_meta": { "title": format!("Post /{}/ No.{}", t.board.slug, found.no) },
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "mod/board-post", data)))
}

/// Ban whoever wrote a post (`board`, `no`): a guest from the boards, an account from the whole site. `ip` bans
/// the address too. The answer doesn't say which of them it was: that is only on the page that logs the look.
async fn ban_poster(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some((t, found)) = post_of(&st, &body).await? else { return fail(404, GONE) };
    let Some(p) = sql!("SELECT guest_key, author_id, ip FROM board_posts WHERE comment_id = ", found.id as i32).fetch_optional(&st.db).await? else {
        return fail(404, GONE);
    };
    let session = req.session().cloned().unwrap_or_default();
    let account = p.i64("author_id").map(|a| a as i32);
    let key = p.str("guest_key");
    if account.is_some_and(|a| i64::from(a) == session.id) || key.is_some_and(|k| boards::guest_of(&req).as_deref() == Some(k)) {
        return fail(400, "This is your own post, you can't ban yourself.");
    }
    let ip = p.str("ip").filter(|_| !matches!(str_of(&body, "ip").as_str(), "" | "0"));
    if ip.is_some_and(|ip| crate::security::is_own_ip(&st.cfg(), &req, ip)) {
        return fail(400, "This post came from your own IP address. Untick the IP address to ban without it.");
    }
    let duration = bans::requested_duration(&body);
    if duration.as_deref().unwrap_or("").is_empty() {
        return fail(400, "Pick how long.");
    }
    if let Some(why) = bans::mod_duration_error(session.admin, duration.as_deref()) {
        return fail(403, why);
    }
    let expires = match bans::ban_expiry(duration.as_deref()) {
        Ok(e) => e,
        Err(e) => return fail(400, &e.to_string()),
    };
    let reason: String = str_of(&body, "reason").chars().take(300).collect();
    let until: crate::db::Bind = expires.into();
    match (account, key) {
        (Some(user), _) => {
            // (with its own entry in the audit log, and the note)
            if bans::ban_account(&st, &session, &body, user).await?.is_err() {
                return fail(403, "You can't ban the author of this post.");
            }
        }
        (None, Some(key)) => {
            sql!(
                "INSERT INTO board_bans (guest_key, reason, banned_by, expires_at) VALUES (",
                key,
                ", ",
                reason.as_str(),
                ", ",
                session.id as i32,
                ", ",
                until.clone(),
                ") ON CONFLICT (guest_key) DO UPDATE SET reason = EXCLUDED.reason, banned_by = EXCLUDED.banned_by, expires_at = EXCLUDED.expires_at, created_at = now()"
            )
            .execute(&st.db)
            .await?;
            let note = note_of(&body);
            if let Some(n) = &note {
                set_note(&st, &found, Some(n)).await?;
            }
            let details = json!({ "reason": reason, "duration": duration, "ip": ip.is_some(), "note": note });
            crate::audit::log(&st, session.id, "board_ban_guest", "board_post", target(&t, found.no), details).await;
        }
        (None, None) => return fail(400, "The account that wrote this post is deleted."),
    }
    if let Some(ip) = ip {
        // as it was stored: an address, or its hash (bans.rs ip_ban)
        let hashed = ip.len() == 64 && ip.bytes().all(|b| b.is_ascii_hexdigit());
        let hash = if hashed { ip.to_string() } else { crate::security::hash_ip(&st.cfg(), ip) };
        sql!(
            "INSERT INTO banned_ips (ip, ip_hash, banned_by, reason, expires_at) VALUES (",
            crate::security::kept_ip(&st.cfg(), ip),
            ", ",
            hash,
            ", ",
            session.id as i32,
            ", ",
            if reason.is_empty() { "Banned by moderator" } else { reason.as_str() },
            ", ",
            until,
            ") ON CONFLICT (ip) DO UPDATE SET reason = EXCLUDED.reason, expires_at = EXCLUDED.expires_at, banned_by = EXCLUDED.banned_by"
        )
        .execute(&st.db)
        .await?;
    }
    Ok(json_resp(&json!({ "success": true, "msg": "Banned." }), 200))
}

/// The ban of a post's author, as the ban dialog shows it; `None`: not banned. It doesn't say who that is, nor
/// whether it is an account.
pub(super) async fn ban_state(st: &AppState, comment: i64) -> anyhow::Result<Option<Value>> {
    let Some(p) = sql!(
        r#"SELECT p.guest_key, p.ip, p.ban_note, u.banned, u.ban_reason, u.ban_expires FROM board_posts p
             LEFT JOIN "user" u ON u.id = p.author_id AND u.banned AND (u.ban_expires IS NULL OR u.ban_expires > now())
            WHERE p.comment_id = "#,
        comment as i32
    )
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(None);
    };
    let guest = match p.str("guest_key") {
        Some(k) => super::post::key_banned(st, k).await?,
        None => None,
    };
    let ip = match p.str("ip") {
        Some(ip) => {
            let hash = crate::security::hash_ip(&st.cfg(), ip);
            sql!(
                "SELECT reason, expires_at FROM banned_ips WHERE (ip = ",
                ip,
                " OR ip_hash = ",
                ip,
                " OR ip_hash = ",
                hash,
                ") AND (expires_at IS NULL OR expires_at > now()) LIMIT 1"
            )
            .fetch_optional(&st.db)
            .await?
        }
        None => None,
    };
    let (reason, until) = if p.bool("banned") {
        (p.str("ban_reason"), p.str("ban_expires"))
    } else if let Some(b) = guest.as_ref().or(ip.as_ref()) {
        (b.str("reason"), b.str("expires_at"))
    } else {
        return Ok(None);
    };
    let left = until
        .and_then(|u| chrono::DateTime::parse_from_rfc3339(u).ok())
        .map(|u| crate::routes::banned::left(u.with_timezone(&chrono::Utc), chrono::Utc::now()));
    let mut text = left.map_or("Banned forever".to_string(), |l| format!("Banned for another {l}"));
    if ip.is_some() {
        text += ", with the IP address";
    }
    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        text += &format!(": {r}");
    }
    Ok(Some(json!({ "text": text, "note": p.str("ban_note").is_some() })))
}

/// `GET /api/v2/boards/ban?board=&no=`: whether the author of a post is banned, for the dialog.
async fn ban_info(st: AppState, req: Req) -> Res {
    let no = req.query("no").and_then(|n| n.parse().ok()).unwrap_or(0);
    let Some((_, found)) = thread_by_no(&st, req.query("board").unwrap_or(""), no).await? else { return fail(404, GONE) };
    Ok(json_resp(&json!({ "success": true, "ban": ban_state(&st, found.id).await? }), 200))
}

/// Unban whoever wrote a post, the way [`ban_poster`] bans them: the guest or the account, and the address.
/// `clear_note` takes the text under the post away too.
async fn unban_poster(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some((t, found)) = post_of(&st, &body).await? else { return fail(404, GONE) };
    if ban_state(&st, found.id).await?.is_none() {
        return fail(404, "The author of this post isn't banned.");
    }
    let Some(p) = sql!(
        r#"SELECT p.guest_key, p.author_id, p.ip, u.banned FROM board_posts p LEFT JOIN "user" u ON u.id = p.author_id WHERE p.comment_id = "#,
        found.id as i32
    )
    .fetch_optional(&st.db)
    .await?
    else {
        return fail(404, GONE);
    };
    let by = req.session().map(|s| s.id).unwrap_or(0);
    if let (Some(user), true) = (p.i64("author_id"), p.bool("banned")) {
        bans::unban_account(&st, by, user as i32).await?;
    }
    if let Some(key) = p.str("guest_key") {
        sql!("DELETE FROM board_bans WHERE guest_key = ", key).execute(&st.db).await?;
        crate::audit::log(&st, by, "board_unban_guest", "board_post", target(&t, found.no), json!({})).await;
    }
    if let Some(ip) = p.str("ip") {
        let hash = crate::security::hash_ip(&st.cfg(), ip);
        let n = sql!("DELETE FROM banned_ips WHERE ip = ", ip, " OR ip_hash = ", ip, " OR ip_hash = ", hash).execute(&st.db).await?;
        if n > 0 {
            crate::audit::log(&st, by, "unban_ip", "ip", None, json!({ "ip": crate::security::kept_ip(&st.cfg(), ip) })).await;
        }
    }
    if !matches!(str_of(&body, "clear_note").as_str(), "" | "0") {
        set_note(&st, &found, None).await?;
    }
    Ok(json_resp(&json!({ "success": true, "msg": "Unbanned." }), 200))
}

/// Delete the posts of a post's (`board`, `no`) author on every board: a spammer's. `hours`: only the last ones.
async fn delete_by(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some((t, found)) = post_of(&st, &body).await? else { return fail(404, GONE) };
    let hours = str_of(&body, "hours").parse::<i32>().unwrap_or(24).clamp(1, 24 * 365);
    let rows = sql!(
        "SELECT p.comment_id, p.item_id, p.is_op FROM board_posts p JOIN comments c ON c.id = p.comment_id, board_posts me
          WHERE me.comment_id = ",
        found.id as i32,
        " AND (p.author_id = me.author_id OR p.guest_key = me.guest_key) AND NOT COALESCE(c.is_deleted, false) AND p.created_at > now() - ",
        hours,
        " * interval '1 hour' ORDER BY p.comment_id LIMIT 500"
    )
    .fetch_all(&st.db)
    .await?;
    let by = req.session().map(|s| s.id).unwrap_or(0);
    for r in &rows {
        let (id, item) = (r.i64("comment_id").unwrap_or(0), r.i64("item_id").unwrap_or(0));
        if r.bool("is_op") {
            super::api::delete_thread(&st, item, Some(by as i32)).await?;
        } else {
            crate::routes::comments::delete_files(&st, id as i32, None).await?;
            sql!("UPDATE comments SET is_deleted = true, content = '[deleted]' WHERE id = ", id as i32).execute(&st.db).await?;
            crate::social::helpers::notify(&st, "comments", &json!({ "type": "delete", "item_id": item, "comment_id": id.to_string() })).await;
        }
    }
    crate::audit::log(
        &st,
        by,
        "board_post_delete",
        "board_post",
        target(&t, found.no),
        json!({ "by_author_of": target(&t, found.no), "posts": rows.len(), "hours": hours }),
    )
    .await;
    Ok(json_resp(&json!({ "success": true, "msg": format!("{} post(s) deleted.", rows.len()) }), 200))
}
