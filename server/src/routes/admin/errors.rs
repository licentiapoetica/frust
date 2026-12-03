//! Server errors (errlog.rs): the kinds of error the server logged in the last 30 days, newest
//! first, for admins. Opening the page marks the admin's server_error notifications read. Clearing a kind (or all) removes it from the list; it comes back, with a new
//! notification, when it happens again.
//!
//! Plain forms (`back`, see crate::nojs); public/s/js/views/admin/errors.js sends them with fetch
//! and refreshes the list in place, also every 30 s.

use super::{body_id, body_truthy, err_msg};
use crate::db::RowExt;
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/errors\/?$", Guard::Auth, page);
    r.post_g(r"^\/api\/v2\/admin\/errors\/clear\/?$", Guard::Auth, clear);
}

/// The tab: `?tab=warnings` lists the warnings, anything else the errors.
fn level(req: &Req) -> &'static str {
    if req.query("tab") == Some("warnings") { "warn" } else { "error" }
}

async fn page(st: AppState, req: Req) -> Res {
    super::mark_read(&st, &req, "server_error").await;
    let level = level(&req);
    let list = sql!(
        r#"SELECT id, target, location, sample, message, count, first_seen, last_seen, last_request, last_user_id, last_who,
                  last_seen > now() - interval '1 day' AS recent
           FROM error_log WHERE level = "#,
        level,
        " ORDER BY last_seen DESC LIMIT 300"
    )
    .fetch_all(&st.db)
    .await?;
    // kinds seen in the last 24 hours, per tab
    let counts = sql!("SELECT count(*) FILTER (WHERE level = 'error')::int AS errors, count(*) FILTER (WHERE level = 'warn')::int AS warnings FROM error_log WHERE last_seen > now() - interval '1 day'")
        .fetch_optional(&st.db)
        .await?
        .unwrap_or_default();
    let data = json!({
        "session": req.session_value(),
        "tab": if level == "warn" { "warnings" } else { "errors" },
        "errors": list.into_iter().map(Value::Object).collect::<Vec<_>>(),
        "recent_errors": counts.i64("errors").unwrap_or(0),
        "recent_warnings": counts.i64("warnings").unwrap_or(0),
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/errors", data)))
}

/// `id`: one kind; `all=1`: the whole list of a tab (`level`: `error` or `warn`).
async fn clear(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let q = if body_truthy(&body, "all") {
        let level = if body.get("level").and_then(Value::as_str) == Some("warn") { "warn" } else { "error" };
        sql!("DELETE FROM error_log WHERE level = ", level)
    } else {
        match body_id(&body, "id") {
            Some(id) => sql!("DELETE FROM error_log WHERE id = ", id as i32),
            None => return Ok(json_resp(&json!({ "success": false, "msg": "Missing id" }), 200)),
        }
    };
    match q.execute(&st.db).await {
        Ok(n) => Ok(json_resp(&json!({ "success": true, "msg": if n == 1 { "Cleared.".to_string() } else { format!("{n} cleared.") } }), 200)),
        Err(e) => Ok(json_resp(&json!({ "success": false, "msg": format!("Clearing failed: {}", err_msg(&e)) }), 200)),
    }
}
