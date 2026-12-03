//! Server errors (errlog.rs): the kinds of error the server logged in the last 30 days, newest
//! first, for admins. Opening the page marks the admin's server_error notifications read. Clearing a kind (or all) removes it from the list; it comes back, with a new
//! notification, when it happens again.
//!
//! Two tabs (errors, `?tab=warnings`) and the audit log's kind of filters: text, file, who, last
//! seen from / to, with a summary of what matches.
//!
//! Plain links and forms (`back`, see crate::nojs); public/s/js/views/admin/errors.js filters and
//! switches tabs in place, sends the clear forms with fetch and refreshes the list, also every 30 s.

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

/// The filters (like the audit log's): text, file, who, last seen from / to.
#[derive(Default)]
struct Filter {
    q: String,
    file: String,
    who: String,
    from: String,
    to: String,
}

/// `Some(s)` with at most `max` characters, `None` for empty.
fn short(v: Option<&str>, max: usize) -> String {
    v.map(str::trim).unwrap_or("").chars().take(max).collect()
}

/// A date as `YYYY-MM-DD`, or empty when it isn't one.
fn date(v: Option<&str>) -> String {
    let v = v.map(str::trim).unwrap_or("");
    if chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok() { v.to_string() } else { String::new() }
}

impl Filter {
    fn of(req: &Req) -> Filter {
        Filter {
            q: short(req.query("q"), 200),
            file: short(req.query("file"), 300),
            who: short(req.query("who"), 255),
            from: date(req.query("from")),
            to: date(req.query("to")),
        }
    }

    fn active(&self) -> bool {
        !(self.q.is_empty() && self.file.is_empty() && self.who.is_empty() && self.from.is_empty() && self.to.is_empty())
    }

    /// `WHERE` for one tab and these filters.
    fn sql(&self, level: &str) -> crate::db::Sql {
        let mut w = sql!(" WHERE level = ", level);
        if !self.q.is_empty() {
            let like = format!("%{}%", crate::util::escape_like(&self.q));
            w.push(" AND (sample ILIKE ")
                .bind(like.clone())
                .push(" OR message ILIKE ")
                .bind(like.clone())
                .push(" OR target ILIKE ")
                .bind(like.clone())
                .push(" OR location ILIKE ")
                .bind(like.clone())
                .push(" OR last_request ILIKE ")
                .bind(like.clone())
                .push(" OR last_who ILIKE ")
                .bind(like)
                .push(")");
        }
        if !self.file.is_empty() {
            w.push(" AND split_part(coalesce(location, target), ':', 1) = ").bind(self.file.clone());
        }
        if !self.who.is_empty() {
            w.push(" AND coalesce(last_who, 'background') = ").bind(self.who.clone());
        }
        if !self.from.is_empty() {
            w.push(" AND last_seen >= ").bind(self.from.clone()).push("::date");
        }
        if !self.to.is_empty() {
            w.push(" AND last_seen < ").bind(self.to.clone()).push("::date + 1");
        }
        w
    }

    /// The page's address with these filters, one of them replaced (`key` = `value`).
    fn href(&self, tab: &str, key: &str, value: &str) -> String {
        let pairs = [
            ("tab", if tab == "warnings" { "warnings" } else { "" }),
            ("q", &self.q),
            ("file", &self.file),
            ("who", &self.who),
            ("from", &self.from),
            ("to", &self.to),
        ];
        let qs: Vec<String> = pairs
            .iter()
            .map(|(k, v)| (*k, if *k == key { value } else { *v }))
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}={}", crate::util::encode_uri_component(v)))
            .collect();
        if qs.is_empty() { "/admin/errors".to_string() } else { format!("/admin/errors?{}", qs.join("&")) }
    }
}

async fn page(st: AppState, req: Req) -> Res {
    super::mark_read(&st, &req, "server_error").await;
    let level = level(&req);
    let tab = if level == "warn" { "warnings" } else { "errors" };
    let f = Filter::of(&req);
    let mut q = sql!(
        r#"SELECT id, target, location, sample, message, count, first_seen, last_seen, last_request, last_user_id, last_who,
                  last_seen > now() - interval '1 day' AS recent
           FROM error_log"#
    );
    q.append(&f.sql(level)).push(" ORDER BY last_seen DESC LIMIT 300");
    let list = q.fetch_all(&st.db).await?;

    // what the filters offer (this tab, unfiltered): files and who, with their number of kinds
    let files = sql!(
        "SELECT split_part(coalesce(location, target), ':', 1) AS key, count(*)::int AS count FROM error_log WHERE level = ",
        level,
        " GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 200"
    )
    .fetch_all(&st.db)
    .await?;
    let people = sql!(
        "SELECT coalesce(last_who, 'background') AS key, count(*)::int AS count FROM error_log WHERE level = ",
        level,
        " GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 200"
    )
    .fetch_all(&st.db)
    .await?;
    // the summary of what matches: kinds, occurrences, the busiest files as chips
    let mut sq = sql!("SELECT count(*)::int AS kinds, coalesce(sum(count), 0)::bigint AS times FROM error_log");
    sq.append(&f.sql(level));
    let sum = sq.fetch_optional(&st.db).await?.unwrap_or_default();
    let mut cq = sql!("SELECT split_part(coalesce(location, target), ':', 1) AS key, count(*)::int AS count FROM error_log");
    cq.append(&f.sql(level)).push(" GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 8");
    let chips: Vec<Value> = cq
        .fetch_all(&st.db)
        .await?
        .into_iter()
        .map(|r| {
            let key = r.string("key");
            let active = key == f.file;
            json!({ "key": key, "count": r.val("count"), "active": active, "href": f.href(tab, "file", if active { "" } else { &key }) })
        })
        .collect();
    // kinds seen in the last 24 hours, per tab
    let counts = sql!("SELECT count(*) FILTER (WHERE level = 'error')::int AS errors, count(*) FILTER (WHERE level = 'warn')::int AS warnings FROM error_log WHERE last_seen > now() - interval '1 day'")
        .fetch_optional(&st.db)
        .await?
        .unwrap_or_default();
    let data = json!({
        "session": req.session_value(),
        "tab": tab,
        "here": f.href(tab, "", ""),
        "filter": { "q": f.q, "file": f.file, "who": f.who, "from": f.from, "to": f.to },
        "filter_active": f.active(),
        "files": files.into_iter().map(Value::Object).collect::<Vec<_>>(),
        "people": people.into_iter().map(Value::Object).collect::<Vec<_>>(),
        "summary": { "kinds": sum.i64("kinds").unwrap_or(0), "times": sum.i64("times").unwrap_or(0), "files": chips },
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
