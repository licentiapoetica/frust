//! What the chan frontend's script asks for, and deleting posts.
//!
//! * `GET /api/v2/boards`: the boards
//! * `GET /api/v2/boards/<board>/thread/<no>?after=<no>`: new posts (as HTML), the numbers that are there, the
//!   thread's state
//! * `GET /api/v2/boards/<board>/post/<no>`: one post, for the preview of a quote from another thread
//! * `GET /api/v2/boards/watch?t=<board>/<no>:<last seen>,…`: what is new in watched threads
//! * `GET /api/v2/boards/watched`: the live threads the account follows
//! * `POST /api/v2/boards/subscribe`: `board`, `no`, `watch` (`1` / `0`): the account follows a thread, and gets a
//!   notification for every reply in it, or doesn't any more
//! * `POST /api/v2/boards/delete`: `board`, `no` (repeatable), `file_only`, `password`: an account's own posts, a
//!   guest's with the password they were posted with, or anyone's for staff. Not while banned

use super::view::{self, Order, Viewer, Which};
use super::{fail, post::thread_by_no};
use crate::boards::{self, numbers};
use crate::db::RowExt;
use crate::http::{Req, Res, Router, json_resp};
use crate::perms::{self, P};
use crate::security::{self, Settle};
use crate::sql;
use crate::state::AppState;
use axum::http::Method;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.exact(Method::GET, "/api/v2/boards", None, list);
    r.exact(Method::GET, "/api/v2/boards/watch", None, watch);
    r.get(r"^\/api\/v2\/boards\/(?<board>[a-z0-9]{1,16})\/thread\/(?<no>\d{1,10})$", updates);
    r.get(r"^\/api\/v2\/boards\/(?<board>[a-z0-9]{1,16})\/post\/(?<no>\d{1,10})$", one);
    r.exact(Method::GET, "/api/v2/boards/watched", None, watched);
    r.exact(Method::POST, "/api/v2/boards/subscribe", None, subscribe);
    r.exact(Method::POST, "/api/v2/boards/delete", None, delete);
    // what a page asks that was opened before every board had its own numbers
    r.get(r"^\/api\/v2\/boards\/(?:thread|post)\/\d{1,10}$", before_an_update);
}

/// Not a 404, which such a page takes for a deleted thread.
async fn before_an_update(_: AppState, _: Req) -> Res {
    fail(409, "The site was updated. Please reload the page.")
}

/// `gone`: the thread is deleted, and it isn't the address that is unknown (the page and the server can be
/// of different versions while the site is updated).
fn thread_gone() -> Res {
    Ok(json_resp(&json!({ "success": false, "gone": true, "msg": "This thread doesn't exist any more." }), 404))
}

async fn list(st: AppState, req: Req) -> Res {
    Ok(json_resp(&json!({ "success": true, "categories": boards::grouped(&st, &st.cfg(), req.session()) }), 200))
}

/// The board and number in the address.
fn asked(req: &Req) -> (&str, i64) {
    (req.param("board").unwrap_or(""), req.param("no").and_then(|n| n.parse().ok()).unwrap_or(0))
}

/// Posts as the thread page shows them.
fn posts_html(st: &AppState, req: &Req, v: &Viewer, board: &boards::Board, posts: &[Value]) -> String {
    let data = json!({ "posts": posts, "board": board, "ch_staff": v.staff, "tmp": null });
    crate::tpl::render(st, Some(req), "frontends/chan/snippets/posts", data)
}

async fn updates(st: AppState, req: Req) -> Res {
    let (board, no) = asked(&req);
    let Some((t, _)) = thread_by_no(&st, board, no).await?.filter(|(t, _)| t.live) else { return thread_gone() };
    let v = Viewer::new(&st, &req);
    let rows = view::threads(&st, &v, None, Which::One(t.item_id), Order::Bump, "", None).await?;
    let info = view::threads_json(&st, &rows).into_iter().next().filter(|_| boards::may_view(&v.cfg, req.session(), &t.board));
    let Some(mut info) = info else { return thread_gone() };
    let after = req.query("after").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    let mut posts = view::posts(&st, &v, t.item_id, after.into()).await?;
    view::add_backlinks(&mut posts);
    info["page"] = json!(if t.archived { 0 } else { view::page_of(&st, &t.board, t.item_id).await? });
    info["pages"] = json!(t.board.pages());
    let nos = if v.replies { view::live_numbers(&st, t.item_id).await? } else { vec![t.no as i32] };
    let notes = view::ban_notes(&st, t.item_id).await?;
    let new: Vec<Value> = posts.iter().map(|p| json!({ "no": p["no"], "quotes": p["quotes"], "you": p["you"] })).collect();
    Ok(json_resp(
        &json!({ "success": true, "html": posts_html(&st, &req, &v, &t.board, &posts), "new": new, "live": nos, "notes": notes, "thread": info }),
        200,
    ))
}

async fn one(st: AppState, req: Req) -> Res {
    let (board, no) = asked(&req);
    let v = Viewer::new(&st, &req);
    let Some((t, post)) = thread_by_no(&st, board, no).await?.filter(|(t, _)| t.live && boards::may_view(&v.cfg, req.session(), &t.board)) else {
        return fail(404, "This post doesn't exist any more.");
    };
    // (the visitor may see the thread, not only its board)
    if view::threads(&st, &v, None, Which::One(t.item_id), Order::Bump, "", None).await?.is_empty() {
        return fail(404, "This post doesn't exist any more.");
    }
    let Some(p) = view::post(&st, &v, post.id).await? else { return fail(404, "This post doesn't exist any more.") };
    let html = posts_html(&st, &req, &v, &t.board, std::slice::from_ref(&p));
    Ok(json_resp(&json!({ "success": true, "html": html, "board": t.board.slug, "thread": t.no, "url": p["url"] }), 200))
}

async fn watch(st: AppState, req: Req) -> Res {
    let v = Viewer::new(&st, &req);
    let mut out = serde_json::Map::new();
    for part in req.query("t").unwrap_or("").split(',').take(60) {
        let (key, seen) = part.split_once(':').unwrap_or((part, "0"));
        let Some((slug, n)) = key.split_once('/') else { continue };
        let (Ok(n), Ok(mut seen)) = (n.parse::<i64>(), seen.parse::<i32>()) else { continue };
        let row = match thread_by_no(&st, slug, n).await?.filter(|(t, _)| t.live && boards::may_view(&v.cfg, req.session(), &t.board)) {
            Some((t, _)) => view::threads(&st, &v, None, Which::One(t.item_id), Order::Bump, "", None).await?.into_iter().next().map(|r| (t, r)),
            None => None,
        };
        let Some((t, row)) = row else {
            out.insert(key.to_string(), json!({ "gone": true }));
            continue;
        };
        // (moved to another board: other numbers, what was seen of it doesn't say anything there)
        if t.board.slug != slug {
            seen = row.i64("last_no").unwrap_or(0) as i32;
        }
        // new posts, and how many of them quote one of the visitor's
        let new = sql!(
            "SELECT c.content, p.author_id, p.guest_key FROM comments c JOIN board_posts p ON p.comment_id = c.id WHERE c.item_id = ",
            t.item_id as i32,
            " AND NOT COALESCE(c.is_deleted, false) AND p.no > ",
            seen
        )
        .fetch_all(&st.db)
        .await?;
        let others: Vec<_> = new.iter().filter(|r| !v.author.as_ref().is_some_and(|a| a.wrote(r))).collect();
        let mut quoted: Vec<i32> = others.iter().flat_map(|r| numbers::quoted(r.str("content").unwrap_or(""))).collect();
        quoted.sort_unstable();
        quoted.dedup();
        let mine: std::collections::HashSet<i32> = match (&v.author, quoted.is_empty()) {
            (Some(a), false) => {
                let mut q = sql!("SELECT comment_id FROM board_posts WHERE comment_id = ANY(", quoted, "::int[]) AND ");
                match a {
                    boards::Author::User(id) => q.push("author_id = ").bind(*id as i32),
                    boards::Author::Guest(k) => q.push("guest_key = ").bind(k.clone()),
                };
                q.fetch_scalar_list::<i32, _>(&st.db).await?.into_iter().collect()
            }
            _ => Default::default(),
        };
        let quotes = others.iter().filter(|r| numbers::quoted(r.str("content").unwrap_or("")).iter().any(|n| mine.contains(n))).count();
        let info = view::threads_json(&st, &[row]).into_iter().next().unwrap_or(Value::Null);
        let page = if t.archived { 0 } else { view::page_of(&st, &t.board, t.item_id).await? };
        out.insert(
            key.to_string(),
            json!({ "key": format!("{}/{}", t.board.slug, t.no), "new": if v.replies { others.len() } else { 0 }, "quotes": if v.replies { quotes } else { 0 }, "archived": t.archived, "last": info["last_no"], "board": info["board"], "url": info["url"], "title": info["title"], "teaser": info["teaser"], "page": page, "pages": t.board.pages() }),
        );
    }
    Ok(json_resp(&json!({ "success": true, "threads": out }), 200))
}

async fn watched(st: AppState, req: Req) -> Res {
    let Some(s) = req.session() else { return fail(401, "Please log in.") };
    let v = Viewer::new(&st, &req);
    let rows = view::threads(&st, &v, None, Which::Watched(s.id), Order::Bump, "", None).await?;
    let threads: Vec<Value> = view::threads_json(&st, &rows)
        .into_iter()
        .map(|t| json!({ "board": t["board"], "no": t["no"], "url": t["url"], "title": t["title"], "teaser": t["teaser"], "last_no": t["last_no"] }))
        .collect();
    Ok(json_resp(&json!({ "success": true, "threads": threads }), 200))
}

async fn subscribe(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some(me) = req.session().map(|s| s.id as i32) else { return fail(401, "Please log in.") };
    let text = |k: &str| super::staff::str_of(&body, k);
    let on = text("watch") == "1";
    let cfg = st.cfg();
    let found = thread_by_no(&st, &text("board"), text("no").parse().unwrap_or(0)).await?;
    // stopping works always, also for a thread one can't open any more
    let Some((t, _)) = found.filter(|(t, _)| !on || (t.live && boards::may_view(&cfg, req.session(), &t.board))) else {
        return fail(404, "This thread doesn't exist any more.");
    };
    if on {
        if !perms::can(&st, req.session(), P::Subscribe) {
            return Ok(perms::denied(P::Subscribe));
        }
        sql!(
            "INSERT INTO comment_subscriptions (user_id, item_id, is_subscribed) VALUES (",
            me,
            ", ",
            t.item_id as i32,
            ", true) ON CONFLICT (user_id, item_id) DO UPDATE SET is_subscribed = true"
        )
        .execute(&st.db)
        .await?;
    } else {
        sql!("UPDATE comment_subscriptions SET is_subscribed = false WHERE user_id = ", me, " AND item_id = ", t.item_id as i32).execute(&st.db).await?;
    }
    let msg = if on { "You get a notification for every reply in this thread." } else { "You don't watch this thread any more." };
    Ok(json_resp(&json!({ "success": true, "watched": on, "msg": msg }), 200))
}

/// Trash a thread: gone for everyone, restorable from the moderators' trash like any upload.
pub(crate) async fn delete_thread(st: &AppState, item_id: i64, by: Option<i32>) -> anyhow::Result<()> {
    let id = item_id as i32;
    let Some(dest) = sql!("SELECT dest FROM items WHERE id = ", id, " AND NOT is_deleted").fetch_optional(&st.db).await?.map(|r| r.string("dest")) else {
        return Ok(());
    };
    crate::media::delete::trash_item(st, item_id, &dest).await?;
    sql!("UPDATE items SET is_deleted = true, active = false WHERE id = ", id).execute(&st.db).await?;
    crate::hidden_items::invalidate();
    crate::routes::reports::resolve_for_deleted_items(st, vec![id], by).await;
    Ok(())
}

/// Whether `password` is the one a post was written with. `None`: too many wrong ones from this address.
async fn password_fits(st: &AppState, req: &Req, password: &str, hash: &str) -> Option<bool> {
    const KIND: &str = "board_delete";
    let ip = req.real_ip();
    let attempt = security::begin_attempt(st, &ip, None, KIND).await;
    if attempt.is_none() || security::is_rate_limited(st, &ip, None, KIND).await {
        security::settle_attempt(st, attempt, Settle::Withdraw).await;
        return None;
    }
    let fits = crate::util::verify_password(password.to_string(), hash.to_string()).await;
    if fits {
        security::settle_attempt(st, attempt, Settle::Withdraw).await;
    }
    Some(fits)
}

async fn delete(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some(board) = body["board"].as_str().and_then(|b| boards::find(&st, b)) else { return fail(404, "There is no such board.") };
    let numbers: Vec<i32> = match &body["no"] {
        Value::Array(a) => a.iter().filter_map(crate::config::as_int).filter_map(|n| n.try_into().ok()).collect(),
        Value::String(s) => s.split(',').filter_map(|n| n.trim().parse().ok()).collect(),
        v => crate::config::as_int(v).and_then(|n| n.try_into().ok()).into_iter().collect(),
    };
    if numbers.is_empty() || numbers.len() > 100 {
        return fail(400, "No post selected.");
    }
    let file_only = crate::config::truthy(&body["file_only"]) && crate::config::as_int(&body["file_only"]) != Some(0) && body["file_only"] != "false";
    let who = boards::Author::of(&req);
    let session = req.session();
    if session.is_none() {
        let key = boards::guest_of(&req);
        if let Some(resp) = super::post::guest_banned(&st, &req, key.as_deref()).await? {
            return Ok(resp);
        }
    }
    let password = body["password"].as_str().filter(|p| !p.is_empty() && p.len() <= super::post::PASSWORD_MAX);
    let mut deleted = Vec::new();
    let mut why = if password.is_some() { "Wrong password, or not your post." } else { "Type the password you wrote the post with." };
    for no in numbers {
        let Some(post) = numbers::find(&st, &board, no.into()).await? else { continue };
        let id = post.id as i32;
        let row = sql!("SELECT p.*, c.is_deleted FROM board_posts p JOIN comments c ON c.id = p.comment_id WHERE p.comment_id = ", id);
        let Some(row) = row.fetch_optional(&st.db).await? else { continue };
        if row.bool("is_deleted") {
            continue;
        }
        let Some(t) = boards::thread_of(&st, post.item_id).await? else { continue };
        let is_op = row.bool("is_op");
        // (a guest's cookie alone isn't enough: only the password says that a post is theirs to delete)
        let wrote = who.as_ref().is_some_and(|w| w.wrote(&row));
        let mut own = wrote && session.is_some();
        let staff = perms::can(&st, session, if is_op { P::ModDeleteItems } else { P::ModComments });
        if let (false, false, Some(p), Some(hash)) = (own, staff, password, row.str("password_hash")) {
            match password_fits(&st, &req, p, hash).await {
                Some(fits) => own = fits,
                None => {
                    why = "Too many wrong passwords. Try again later.";
                    continue;
                }
            }
            // (a banned guest without their cookie)
            let key = row.str("guest_key").unwrap_or("");
            if own && super::post::key_banned(&st, key).await?.is_some() {
                own = false;
                why = "Whoever wrote this post is banned.";
            }
        }
        if !own && !staff {
            if wrote && row.str("password_hash").is_none() {
                why = "This post was written without a password: only moderators can delete it.";
            } else if session.is_some() && password.is_none() {
                why = "You can only delete your own posts.";
            }
            continue;
        }
        if !staff && (t.archived || !t.live) {
            why = "Posts in an archived thread can't be deleted any more.";
            continue;
        }
        if is_op && file_only {
            why = "A thread's first file can't be deleted alone.";
            continue;
        }
        let by = session.map(|s| s.id as i32);
        if is_op {
            delete_thread(&st, t.item_id, by).await?;
        } else {
            crate::routes::comments::delete_files(&st, id, None).await?;
            let empty = sql!("SELECT trim(content) = '' AS empty FROM comments WHERE id = ", id).fetch_optional(&st.db).await?.is_some_and(|r| r.bool("empty"));
            if !file_only || empty {
                sql!("UPDATE comments SET is_deleted = true, content = '[deleted]' WHERE id = ", id).execute(&st.db).await?;
            }
            crate::social::helpers::notify(&st, "comments", &json!({ "type": "delete", "item_id": t.item_id, "comment_id": id.to_string() })).await;
        }
        if !own {
            if let Some(s) = session {
                crate::audit::log(
                    &st,
                    s.id,
                    "board_post_delete",
                    "board_post",
                    format!("{}/{}", t.board.slug, post.no),
                    json!({ "board": t.board.slug, "thread": t.no, "file_only": file_only }),
                )
                .await;
            }
        }
        deleted.push(no);
    }
    if deleted.is_empty() {
        return fail(403, why);
    }
    Ok(json_resp(&json!({ "success": true, "deleted": deleted, "msg": if file_only { "File deleted." } else { "Post deleted." } }), 200))
}
