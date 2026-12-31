//! The boards' pages (chan frontend). See the module's documentation for the addresses.

use super::view::{self, Order, Viewer, Which};
use crate::boards::{self, Board, Page};
use crate::cap::Kind;
use crate::db::RowExt;
use crate::http::{Req, Res, html, redirect, redirect_code};
use crate::routes::halls::error_page;
use crate::state::AppState;
use serde_json::{Value, json};

/// Whether this visitor gets the board pages: their frontend has them, or they are open in every one.
pub(crate) fn has_boards(st: &AppState, req: &Req) -> bool {
    boards::apart(&st.cfg()) || crate::tpl::frontend_has_view(st, Some(req), "board")
}

/// `/boards`: all of them, while they are apart from the site (in chan that is the homepage).
pub async fn overview(st: AppState, mut req: Req) -> Res {
    if !boards::apart(&st.cfg()) {
        return Ok(redirect("/"));
    }
    req.extensions.insert(crate::tpl::BoardsPage);
    let data = json!({ "boards_home": home(&st, &req).await?, "page_meta": { "title": "Boards" }, "tmp": null });
    Ok(html(crate::tpl::render(&st, Some(&req), "boards", data)))
}

pub async fn page(st: AppState, mut req: Req, board: Board, page: Page) -> Res {
    if boards::apart(&st.cfg()) {
        req.extensions.insert(crate::tpl::BoardsPage);
    }
    let chan = has_boards(&st, &req);
    if let Page::Thread(no) = page {
        return thread(st, req, board, no, chan).await;
    }
    if !chan {
        return Ok(redirect("/"));
    }
    let v = Viewer::new(&st, &req);
    if !boards::may_view(&v.cfg, req.session(), &board) {
        return Ok(error_page(&st, &req, "This board is only for members. Please log in.", 403));
    }
    let mut data = base(&st, &req, &v, &board);
    ban_dialog(&st, &req, &board, &mut data).await?;
    match page {
        Page::Index(n) => {
            let per = board.threads_per_page;
            let order = Order::parse(req.query("sort"));
            let rows = view::threads(&st, &v, Some(&board), Which::Live, order, "", Some((per, (n - 1) * per))).await?;
            // (pinned threads don't count for the board's limit, so there can be more pages than it has)
            if n > board.pages() && rows.is_empty() {
                return Ok(error_page(&st, &req, "Not found", 404));
            }
            let total = rows.first().and_then(|r| r.i64("total")).unwrap_or(0);
            data["threads"] = json!(view::with_posts(&st, &v, &rows, true).await?);
            data["ch_view"] = json!("index");
            data["order"] = json!(order.key());
            data["page"] = json!(n);
            data["pages"] = json!(((total + per - 1) / per).max(n));
        }
        Page::Catalog => {
            let search = req.query("q").unwrap_or("").chars().take(100).collect::<String>();
            let order = Order::parse(req.query("sort"));
            let rows = view::threads(&st, &v, Some(&board), Which::Live, order, &search, None).await?;
            data["threads"] = json!(view::with_posts(&st, &v, &rows, false).await?);
            data["ch_view"] = json!("catalog");
            data["order"] = json!(order.key());
            data["search"] = json!(search);
        }
        Page::Archive(n) => {
            const PER: i64 = 200;
            let rows = view::threads(&st, &v, Some(&board), Which::Archived, Order::Bump, "", Some((PER, (n - 1) * PER))).await?;
            let total = rows.first().and_then(|r| r.i64("total")).unwrap_or(0);
            data["threads"] = json!(view::threads_json(&st, &rows));
            data["ch_view"] = json!("archive");
            data["page"] = json!(n);
            data["pages"] = json!(((total + PER - 1) / PER).max(1));
        }
        Page::Thread(_) => {}
    }
    Ok(html(crate::tpl::render(&st, Some(&req), "board", data)))
}

fn base(st: &AppState, req: &Req, v: &Viewer, board: &Board) -> Value {
    let mut b = serde_json::to_value(board).unwrap_or(Value::Null);
    b["nsfw"] = json!(board.is_nsfw());
    b["mimes"] = json!(board.mimes(&v.cfg));
    // the name this visitor's posts get, when they can't choose one
    b["account_name"] = json!(board.account_names().then(|| req.session().and_then(boards::account_name).unwrap_or_else(|| boards::ANON_NAME.into())));
    // another one on every visit (chanx.js: the next one on a click)
    let banner = match board.banners.len() {
        0 => None,
        n => board.banners.get(u32::from_le_bytes(crate::util::random_bytes(4).try_into().unwrap_or_default()) as usize % n),
    };
    let mut data = json!({
        "board": b,
        "ch_banner": banner,
        "boards": boards::grouped(st, &v.cfg, req.session()),
        "ch_staff": v.staff,
        "ch_lookup": crate::perms::can(st, req.session(), crate::perms::P::ModBan),
        "ban_note": super::staff::BAN_NOTE,
        "post_problem": boards::post_problem(st, &v.cfg, req.session(), board),
        "board_captcha": board_captcha(st, req, v, board),
        "page_meta": { "title": format!("/{}/ - {}", board.slug, board.name), "description": board.description },
        "tmp": null,
    });
    if board.wants_letters() {
        // its own, also with the site's captcha off
        data["captcha_board"] = json!(crate::cap::Kind::Letters.name());
        data["nojs_captcha_id"] = json!(crate::cap_image::new_id());
    }
    data
}

/// The ban dialog opened by its link (`?ban=<no>`, without JavaScript): whether the author is banned already.
async fn ban_dialog(st: &AppState, req: &Req, board: &Board, data: &mut Value) -> anyhow::Result<()> {
    let Some(no) = req.query("ban").and_then(|n| n.parse().ok()).filter(|_| data["ch_lookup"] == true) else { return Ok(()) };
    if let Some((_, found)) = super::post::thread_by_no(st, &board.slug, no).await? {
        data["ch_ban_state"] = json!(super::staff::ban_state(st, found.id).await?);
    }
    Ok(())
}

/// The visitor has to solve one with the form: guests, and on a board with its own captcha accounts too
/// (otherwise they get the popup, `captcha_scopes`).
fn board_captcha(st: &AppState, req: &Req, v: &Viewer, board: &Board) -> bool {
    let kind = board.captcha_kind(&v.cfg);
    let needed = if board.wants_letters() { board.letters_needed(&v.cfg, req.session()) } else { req.session().is_none() && kind != Kind::Off };
    needed && !v.author.as_ref().is_some_and(|a| boards::has_pass(st, req, a, kind == Kind::Letters))
}

async fn thread(st: AppState, req: Req, board: Board, no: i64, chan: bool) -> Res {
    let gone = || Ok(error_page(&st, &req, "This thread doesn't exist any more.", 404));
    let Some((t, post)) = super::post::thread_by_no(&st, &board.slug, no).await? else { return gone() };
    if !t.live {
        return gone();
    }
    if !chan {
        return Ok(redirect(&format!("/{}#c{}", t.item_id, post.id)));
    }
    // a reply's number, or the thread was moved to another board
    if t.no != no || t.board.id != board.id {
        return Ok(redirect_code(&if t.no == post.no { t.path() } else { t.board.post_path(t.no, post.no) }, 302));
    }
    let v = Viewer::new(&st, &req);
    if !boards::may_view(&v.cfg, req.session(), &board) {
        return Ok(error_page(&st, &req, "This board is only for members. Please log in.", 403));
    }
    let rows = view::threads(&st, &v, None, Which::One(t.item_id), Order::Bump, "", None).await?;
    let Some(mut info) = view::threads_json(&st, &rows).into_iter().next() else { return gone() };
    let mut posts = view::posts(&st, &v, t.item_id, 0).await?;
    view::add_backlinks(&mut posts);
    let page = if t.archived { 0 } else { view::page_of(&st, &board, t.item_id).await? };
    info["page"] = json!(page);
    let mut data = base(&st, &req, &v, &board);
    ban_dialog(&st, &req, &board, &mut data).await?;
    let subject = info["title"].as_str().filter(|s| !s.is_empty()).or(info["teaser"].as_str().filter(|s| !s.is_empty())).unwrap_or("Thread");
    let subject: String = subject.chars().take(60).collect();
    data["page_meta"] = json!({ "title": format!("/{}/ - {subject}", board.slug), "description": info["teaser"] });
    data["og_image"] = if board.is_nsfw() || info["text_only"] == true { Value::Null } else { json!(crate::thumbs::url(t.item_id)) };
    data["can_reply"] = json!(!t.archived && (!t.locked || v.staff) && data["post_problem"].is_null());
    if let Some(s) = req.session() {
        let row = crate::sql!("SELECT 1 FROM comment_subscriptions WHERE is_subscribed AND user_id = ", s.id as i32, " AND item_id = ", t.item_id as i32);
        info["watched"] = json!(row.fetch_optional(&st.db).await?.is_some());
    }
    data["thread"] = info;
    data["posts"] = json!(posts);
    data["ch_view"] = json!("thread");
    if let (Some(s), false) = (req.session(), posts_empty(&data)) {
        // the notifications of this thread are read now, as on an item's page
        let _ = crate::sql!("UPDATE notifications SET is_read = true WHERE is_read = false AND user_id = ", s.id as i32, " AND item_id = ", t.item_id as i32)
            .execute(&st.db)
            .await;
    }
    Ok(html(crate::tpl::render(&st, Some(&req), "board-thread", data)))
}

fn posts_empty(data: &Value) -> bool {
    data["posts"].as_array().is_none_or(Vec::is_empty)
}

/// What chan's homepage shows: the boards, and the threads that were answered last.
pub(crate) async fn home(st: &AppState, req: &Req) -> anyhow::Result<Value> {
    let v = Viewer::new(st, req);
    let rows = view::threads(st, &v, None, Which::Live, Order::LastReply, "", Some((40, 0))).await?;
    // two of a board at most, so a busy one doesn't fill the box
    let mut per_board = std::collections::HashMap::new();
    let picked: Vec<_> = rows
        .into_iter()
        .filter(|r| {
            let n = per_board.entry(r.i64("board_id")).or_insert(0);
            *n += 1;
            *n <= 2 && r.i64("board_id").and_then(|id| boards::by_id(st, id)).is_some_and(|b| boards::may_view(&v.cfg, req.session(), &b))
        })
        .take(8)
        .collect();
    use crate::sql;
    let stats = sql!(
        "SELECT (SELECT count(*)::int FROM board_posts) AS posts, (SELECT count(*)::int FROM board_threads WHERE archived_at IS NULL) AS threads, (SELECT count(DISTINCT COALESCE(author_id::text, guest_key))::int FROM board_posts WHERE created_at > now() - interval '1 day') AS users"
    )
    .fetch_optional(&st.db)
    .await?
    .unwrap_or_default();
    Ok(json!({
        "boards": boards::grouped(st, &v.cfg, req.session()),
        "popular": view::with_posts(st, &v, &picked, false).await?,
        "stats": stats,
    }))
}
