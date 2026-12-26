//! `/admin/boards`: making, changing and deleting boards. Plain forms that also work without
//! JavaScript; the page's script sends them with fetch.

use super::fail;
use crate::boards::{self, ACCESS, Board, CAPTCHA, lifetime};
use crate::db::RowExt;
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/boards\/?$", Guard::AdminAuth, page);
    r.post_g(r"^\/api\/v2\/admin\/boards$", Guard::AdminAuth, save);
    r.post_g(r"^\/api\/v2\/admin\/boards\/delete$", Guard::AdminAuth, delete);
}

const TYPES: [(&str, &str); 5] = [("image", "Images"), ("video", "Videos"), ("audio", "Audio"), ("flash", "Flash"), ("pdf", "PDF")];

/// The number fields: column, label, default, least, most, what it does.
const NUMBERS: [(&str, &str, i64, i64, i64, &str); 11] = [
    ("sort_order", "Order", 0, -1000, 1000, "Boards of a category are listed by this number, then by address."),
    ("max_threads", "Live threads", 150, 5, 2000, "When a new thread doesn't fit, the one without a bump for the longest time is archived."),
    ("threads_per_page", "Threads per page", 15, 1, 50, "Pages = live threads ÷ this."),
    ("bump_limit", "Bump limit", 300, 1, 100_000, "After this many replies a thread isn't moved to the top any more."),
    ("image_limit", "File limit", 150, 0, 100_000, "Files a thread takes, its first one included."),
    ("archive_hours", "Archive after hours", 0, 0, 87_600, "Archive a thread after this many hours without a bump. 0: only when it falls off the last page."),
    ("purge_days", "Delete archive after days", 0, 0, 36_500, "Delete archived threads and their files for good after this many days. 0: keep them."),
    ("max_file_mb", "Largest file (MB)", 0, 0, 100_000, "0: the site's own limit, which always applies."),
    ("thread_cooldown", "Seconds between threads", 120, 0, 86_400, "Per poster. Staff don't wait."),
    ("reply_cooldown", "Seconds between replies", 15, 0, 86_400, "Per poster. Staff don't wait."),
    ("id", "", 0, 0, i32::MAX as i64, ""),
];

async fn page(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let counts = sql!(
        "SELECT t.board_id, count(*) FILTER (WHERE t.archived_at IS NULL) AS live, count(*) FILTER (WHERE t.archived_at IS NOT NULL) AS archived
           FROM board_threads t JOIN items i ON i.id = t.item_id WHERE i.active AND NOT i.is_deleted GROUP BY t.board_id"
    )
    .fetch_all(&st.db)
    .await?;
    let list: Vec<Value> = boards::list(&st)
        .iter()
        .map(|b| {
            let mut v = json!(b);
            let c = counts.iter().find(|c| c.i64("board_id") == Some(b.id));
            v["live"] = json!(c.and_then(|c| c.i64("live")).unwrap_or(0));
            v["archived"] = json!(c.and_then(|c| c.i64("archived")).unwrap_or(0));
            v
        })
        .collect();
    let mut blank = json!({
        "id": 0, "slug": "", "name": "", "description": "", "category": "", "rating": "sfw", "post_access": "accounts", "captcha": "site",
        "names": true, "poster_ids": false, "closed": false, "file_types": []
    });
    for (k, _, default, ..) in NUMBERS {
        blank[k] = json!(default);
    }
    let numbers: Vec<Value> = NUMBERS
        .iter()
        .filter(|n| n.0 != "id")
        .map(|(k, label, _, min, max, help)| json!({ "key": k, "label": label, "min": min, "max": max, "help": help }))
        .collect();
    let names = crate::tpl::frontend_names(&st, &cfg);
    let data = json!({
        "session": req.session_value(),
        "boardsList": list,
        "blank": blank,
        "numbers": numbers,
        "access": ACCESS.iter().map(|(k, l)| json!([k, l])).collect::<Vec<_>>(),
        "captchas": CAPTCHA.iter().map(|(k, l)| json!([k, l])).collect::<Vec<_>>(),
        "types": TYPES.iter().map(|(k, l)| json!([k, l])).collect::<Vec<_>>(),
        "chan_offered": names.iter().any(|n| n == "chan"),
        "chan_default": crate::tpl::frontend_for(&st, &cfg, None) == "chan",
        "captcha_on": crate::cap::enabled(&cfg),
        "approval_on": st.settings.manual_approval() || st.settings.trusted_uploads() > 0,
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/boards", data)))
}

/// One text field, `None` when the form didn't send it.
fn text(body: &Value, key: &str) -> Option<String> {
    match &body[key] {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "1" } else { "" }.to_string()),
        _ => None,
    }
}

/// A checkbox: absent is off.
fn on(body: &Value, key: &str) -> bool {
    text(body, key).is_some_and(|v| !matches!(v.as_str(), "" | "0" | "false" | "off"))
}

fn read(st: &AppState, body: &Value, old: Option<&Board>) -> Result<Board, String> {
    let slug = text(body, "slug").unwrap_or_default().trim_matches('/').to_lowercase();
    if old.is_none_or(|o| o.slug != slug) {
        if let Some(why) = boards::slug_problem(st, &slug) {
            return Err(why);
        }
        if boards::find(st, &slug).is_some() {
            return Err(format!("There is a board at /{slug} already."));
        }
    }
    let short = |k: &str, max: usize| text(body, k).unwrap_or_default().chars().filter(|c| !c.is_control()).take(max).collect::<String>();
    let name = short("name", 80);
    if name.is_empty() {
        return Err("The board needs a name.".into());
    }
    let mut n = std::collections::HashMap::new();
    for (k, label, default, min, max, _) in NUMBERS {
        let v = match text(body, k).filter(|v| !v.is_empty()) {
            None => default,
            Some(v) => v.parse::<i64>().map_err(|_| format!("{label}: a whole number, please."))?,
        };
        if !(min..=max).contains(&v) {
            return Err(format!("{label}: from {min} to {max}."));
        }
        n.insert(k, v);
    }
    let rating = text(body, "rating").unwrap_or_else(|| "sfw".into());
    if !["sfw", "nsfw"].contains(&rating.as_str()) && !(rating == "nsfl" && st.cfg().enable_nsfl()) {
        return Err("Invalid rating.".into());
    }
    let post_access = text(body, "post_access").unwrap_or_else(|| "accounts".into());
    if !ACCESS.iter().any(|(k, _)| *k == post_access) {
        return Err("Invalid choice of who may post.".into());
    }
    let captcha = text(body, "captcha").unwrap_or_else(|| old.map_or("site".into(), |o| o.captcha.clone()));
    if !CAPTCHA.iter().any(|(k, _)| *k == captcha) {
        return Err("Invalid choice of the captcha.".into());
    }
    Ok(Board {
        id: old.map_or(0, |o| o.id),
        slug,
        name,
        description: short("description", 500),
        category: short("category", 60),
        sort_order: n["sort_order"],
        rating,
        post_access,
        captcha,
        names: on(body, "names"),
        poster_ids: on(body, "poster_ids"),
        closed: on(body, "closed"),
        file_types: TYPES.iter().filter(|(k, _)| on(body, &format!("type_{k}"))).map(|(k, _)| k.to_string()).collect(),
        max_file_mb: n["max_file_mb"],
        threads_per_page: n["threads_per_page"],
        max_threads: n["max_threads"],
        bump_limit: n["bump_limit"],
        image_limit: n["image_limit"],
        thread_cooldown: n["thread_cooldown"],
        reply_cooldown: n["reply_cooldown"],
        archive_hours: n["archive_hours"],
        purge_days: n["purge_days"],
    })
}

async fn save(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let id = text(&body, "id").and_then(|i| i.parse::<i64>().ok()).unwrap_or(0);
    let old = boards::by_id(&st, id);
    if id != 0 && old.is_none() {
        return fail(404, "This board doesn't exist any more.");
    }
    let b = match read(&st, &body, old.as_ref()) {
        Ok(b) => b,
        Err(why) => return fail(400, &why),
    };
    let types: Vec<String> = b.file_types.clone();
    let mut q = crate::db::Sql::new("");
    const COLUMNS: &str = "slug, name, description, category, sort_order, rating, post_access, captcha, names, poster_ids, closed, file_types, max_file_mb, threads_per_page, max_threads, bump_limit, image_limit, thread_cooldown, reply_cooldown, archive_hours, purge_days";
    if old.is_some() {
        q.push("UPDATE boards SET (").push(COLUMNS).push(") = ROW(");
    } else {
        q.push("INSERT INTO boards (").push(COLUMNS).push(") VALUES (");
    }
    q.bind(b.slug.as_str()).push(", ").bind(b.name.as_str()).push(", ").bind(b.description.as_str()).push(", ").bind(b.category.as_str());
    q.push(", ").bind(b.sort_order as i32).push(", ").bind(b.rating.as_str()).push(", ").bind(b.post_access.as_str()).push(", ").bind(b.captcha.as_str());
    q.push(", ").bind(b.names).push(", ").bind(b.poster_ids).push(", ").bind(b.closed).push(", ").bind(types).push("::text[]");
    for n in [b.max_file_mb, b.threads_per_page, b.max_threads, b.bump_limit, b.image_limit, b.thread_cooldown, b.reply_cooldown, b.archive_hours, b.purge_days]
    {
        q.push(", ").bind(n as i32);
    }
    q.push(")");
    if old.is_some() {
        q.push(" WHERE id = ").bind(id as i32);
    }
    q.execute(&st.db).await?;
    boards::changed(&st).await;
    // the new limits apply to the threads that are there
    if let Some(now) = boards::find(&st, &b.slug) {
        if old.as_ref().is_some_and(|o| o.rating != now.rating) {
            lifetime::sync_ratings(&st).await?;
        }
        lifetime::enforce(&st, &now).await?;
        if old.as_ref().is_some_and(|o| o.purge_days != now.purge_days) {
            lifetime::reschedule(&st, &now).await?;
        }
    }
    let by = req.session().map(|s| s.id).unwrap_or(0);
    let action = if old.is_some() { "board_update" } else { "board_create" };
    crate::audit::log(
        &st,
        by,
        action,
        "board",
        b.slug.clone(),
        json!({ "name": b.name, "rating": b.rating, "post_access": b.post_access, "captcha": b.captcha }),
    )
    .await;
    let msg = if old.is_some() { format!("/{} saved.", b.slug) } else { format!("/{} is open.", b.slug) };
    Ok(json_resp(&json!({ "success": true, "slug": b.slug, "msg": msg }), 200))
}

/// `threads`: `trash` them, or (default) keep them as normal uploads.
async fn delete(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let Some(b) = text(&body, "id").and_then(|i| i.parse().ok()).and_then(|id| boards::by_id(&st, id)) else {
        return fail(404, "This board doesn't exist any more.");
    };
    if text(&body, "confirm").unwrap_or_default().trim_matches('/') != b.slug {
        return fail(400, &format!("Type the board's address ({}) to delete it.", b.slug));
    }
    let by = req.session().map(|s| s.id).unwrap_or(0);
    let items: Vec<i32> = sql!("SELECT item_id FROM board_threads WHERE board_id = ", b.id as i32).fetch_scalar_list(&st.db).await?;
    let trash = text(&body, "threads").as_deref() == Some("trash");
    if trash {
        for id in &items {
            super::api::delete_thread(&st, (*id).into(), Some(by as i32)).await?;
        }
    } else {
        sql!("UPDATE items SET expires_at = NULL FROM board_threads t WHERE t.item_id = items.id AND t.archived_at IS NOT NULL AND t.board_id = ", b.id as i32)
            .execute(&st.db)
            .await?;
    }
    sql!("DELETE FROM boards WHERE id = ", b.id as i32).execute(&st.db).await?;
    boards::changed(&st).await;
    crate::audit::log(&st, by, "board_delete", "board", b.slug.clone(), json!({ "threads": items.len(), "trashed": trash })).await;
    Ok(json_resp(&json!({ "success": true, "msg": format!("/{} is gone.", b.slug) }), 200))
}
