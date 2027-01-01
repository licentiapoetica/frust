//! /admin/thumbnails: new thumbnails for many items, done in the background (crate::media::regen).
//! Start one with the form; pause, resume or stop it. Plain forms (`back`, see crate::nojs);
//! public/s/js/views/admin/thumbnails.js sends them with fetch and keeps the numbers fresh.

use super::{body_id, body_str, body_truthy, fail_json};
use crate::db::RowExt;
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::media::regen;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/thumbnails\/?$", Guard::Auth, page);
    r.post_g(r"^\/api\/v2\/admin\/thumbnails\/(?<action>start|pause|resume|stop)\/?$", Guard::Auth, act);
}

/// "about 3 h 20 min", from the time the items so far took.
fn time_left(busy_ms: i64, gone: i64, left: i64) -> Option<String> {
    if gone < 5 || left <= 0 {
        return None;
    }
    let min = (busy_ms as f64 / gone as f64 * left as f64 / 60_000.0).ceil() as i64;
    Some(match min {
        ..=1 => "about a minute".into(),
        2..60 => format!("about {min} min"),
        60..2880 => format!("about {} h {} min", min / 60, min % 60),
        _ => format!("about {} days", (min as f64 / 1440.0).round()),
    })
}

async fn page(st: AppState, req: Req) -> Res {
    let run = regen::latest(&st).await?.map(|r| {
        let n = |k: &str| r.i64(k).unwrap_or(0);
        let gone = n("made") + n("failed") + n("skipped");
        // (items deleted meanwhile are never reached, new ones aren't in it)
        let total = n("total").max(gone);
        let kind = r.string("kind");
        let mut v = Value::Object(r.clone());
        v["on"] = matches!(r.string("status").as_str(), "running" | "paused").into();
        v["gone"] = gone.into();
        v["total"] = total.into();
        v["percent"] = (gone * 100).checked_div(total).unwrap_or(0).into();
        v["left"] = json!(time_left(n("busy_ms"), gone, total - gone));
        v["kind_label"] = json!(regen::KINDS.iter().find(|k| k.0 == kind).map_or(kind.as_str(), |k| k.1));
        v
    });
    let data = json!({
        "session": req.session_value(),
        "run": run,
        "kinds": regen::KINDS.map(|(key, label)| json!({ "key": key, "label": label })),
        "at_once": regen::AT_ONCE,
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/thumbnails", data)))
}

async fn act(st: AppState, mut req: Req) -> Res {
    let action = req.param("action").unwrap_or_default().to_string();
    let body = req.post().await?.clone();
    let me = req.session().map(|s| s.id).unwrap_or(0);
    let mut details = json!({});
    let done = if action == "start" {
        let kind = body_str(&body, "kind").unwrap_or_else(|| "all".into());
        let at_once = body_id(&body, "at_once").unwrap_or(1) as i16;
        if !regen::KINDS.iter().any(|k| k.0 == kind) || !regen::AT_ONCE.contains(&at_once) {
            return Ok(json_resp(&json!({ "success": false, "msg": "Unknown choice" }), 400));
        }
        // (empty: from the newest one; 0 is an item too)
        let start_id = match body_str(&body, "start_id").filter(|s| !s.trim().is_empty()) {
            Some(_) => match body_id(&body, "start_id").filter(|n| *n >= 0) {
                Some(n) => Some(n as i32),
                None => return Ok(json_resp(&json!({ "success": false, "msg": "The item to start at has to be a number" }), 400)),
            },
            None => None,
        };
        let w = regen::Wanted { kind, blur_only: body_truthy(&body, "blur"), missing_only: body_truthy(&body, "missing"), at_once, start_id };
        details = json!({ "kind": w.kind, "blur_only": w.blur_only, "missing_only": w.missing_only, "at_once": w.at_once, "start_id": w.start_id });
        regen::start(&st, &w, me).await
    } else {
        regen::change(&st, &action).await
    };
    let (ok, no) = match action.as_str() {
        "start" => ("Started.", "There is a run already: stop it first."),
        "pause" => ("Paused.", "Nothing is running."),
        "resume" => ("Goes on.", "Nothing is paused."),
        _ => ("Stopped.", "Nothing is running."),
    };
    match done {
        Ok(true) => {
            crate::audit::log(&st, me, &format!("thumbs_{action}"), "system", None, details).await;
            Ok(json_resp(&json!({ "success": true, "msg": ok }), 200))
        }
        Ok(false) => Ok(json_resp(&json!({ "success": false, "msg": no }), 409)),
        Err(e) => {
            tracing::error!("[ADMIN] Thumbnails, {action}: {e:#}");
            Ok(json_resp(&fail_json(&e), 500))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::time_left;

    #[test]
    fn the_time_left() {
        assert_eq!(time_left(1000, 2, 50), None);
        assert_eq!(time_left(10_000, 10, 0), None);
        assert_eq!(time_left(10_000, 10, 30).as_deref(), Some("about a minute"));
        assert_eq!(time_left(10_000, 10, 600).as_deref(), Some("about 10 min"));
        assert_eq!(time_left(10_000, 10, 12_000).as_deref(), Some("about 3 h 20 min"));
        assert_eq!(time_left(10_000, 10, 300_000).as_deref(), Some("about 3 days"));
    }
}
