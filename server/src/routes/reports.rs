//! User reports (port of src/inc/routes/reports.mjs).

use crate::cap::Captcha;
use crate::db::RowExt;
use crate::http::{Req, Res, Router, json_resp};
use crate::social::helpers::{audit_log, js_number, js_str};
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.post(r"^\/api\/v2\/report\/?$", submit);
    r.get_g(r"^\/api\/v2\/mod\/reports\/?$", crate::http::Guard::Perm(crate::perms::P::ModReports), list);
    r.post_g(r"^\/api\/v2\/mod\/reports\/(?<id>\d+)\/resolve\/?$", crate::http::Guard::Perm(crate::perms::P::ModReports), resolve);
    r.post_g(r"^\/api\/v2\/mod\/reports\/(?<id>\d+)\/apply-rating\/?$", crate::http::Guard::Perm(crate::perms::P::ModReports), apply_rating);
}

/// Reasons offered when reporting a post (or a user).
const ITEM_CATEGORIES: [&str; 6] = ["wrong_rating", "spam", "duplicate", "copyright", "illegal", "other"];
/// Reasons offered when reporting a comment: its own dialog with its own list.
const COMMENT_CATEGORIES: [&str; 10] =
    ["harassment", "hate_speech", "threats", "private_info", "spam", "off_topic", "impersonation", "misinformation", "illegal", "other"];

fn j(v: Value, code: u16) -> Res {
    Ok(json_resp(&v, code))
}

fn err500(e: impl std::fmt::Display) -> Res {
    j(json!({ "success": false, "msg": crate::util::log_error(&e, "reports") }), 500)
}

/// `x ? +x : null` — `Err` for a set value that isn't a usable integer id.
fn opt_id(v: Option<&Value>) -> Result<Option<i32>, ()> {
    if !v.map(crate::config::truthy).unwrap_or(false) {
        return Ok(None);
    }
    let f = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => js_number(s),
        Some(Value::Bool(true)) => Some(1.0),
        _ => None,
    };
    match f {
        Some(f) if f.fract() == 0.0 && f.abs() <= i32::MAX as f64 => Ok(Some(f as i32)),
        _ => Err(()),
    }
}

// ── POST /api/v2/report ─────────────────────────────────────────────────────

async fn submit(st: AppState, mut req: Req) -> Res {
    // Visitors without an account may report (with a captcha); accounts need the permission
    if req.session().is_some_and(|s| !s.user.is_empty()) && !crate::perms::can(&st, req.session(), crate::perms::P::Report) {
        return Ok(crate::perms::denied(crate::perms::P::Report));
    }
    let body = req.post().await?.clone();
    let reason = js_str(body.get("reason")).unwrap_or_default();
    let (Ok(item_id), Ok(comment_id), Ok(user_id)) = (opt_id(body.get("item_id")), opt_id(body.get("comment_id")), opt_id(body.get("reported_user_id"))) else {
        return j(json!({ "success": false, "msg": "Invalid id." }), 400);
    };
    if item_id.is_none() && comment_id.is_none() && user_id.is_none() {
        return j(json!({ "success": false, "msg": "Must specify an item, comment, or user to report." }), 400);
    }

    // Urlencoded repeated `categories[]` keys arrive joined with ","; JSON may send an array.
    let raw = body.get("categories[]").filter(|v| crate::config::truthy(v)).or_else(|| body.get("categories")).cloned().unwrap_or(Value::Null);
    let cats: Vec<String> = match raw {
        Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        Value::String(s) if !s.is_empty() => s.split(',').map(|c| c.trim().to_string()).collect(),
        _ => vec![],
    };
    let valid: &[&str] = if comment_id.is_some() { &COMMENT_CATEGORIES } else { &ITEM_CATEGORIES };
    let mut categories: Vec<String> = cats.into_iter().filter(|c| valid.contains(&c.as_str())).collect();

    // A rating proposal (visitors who may not rate the item themselves): the rating the reporter
    // thinks is right, applied by a moderator from the reports page (apply_rating)
    let cfg = st.cfg();
    let proposed = js_str(body.get("proposed_rating")).map(|r| r.trim().to_lowercase()).filter(|r| !r.is_empty());
    if let Some(r) = &proposed {
        // Guests and anonymous accounts only report a wrong rating; proposing one takes an account
        if crate::settings::is_anon_session(req.session()) {
            return j(json!({ "success": false, "msg": "Sign in to propose a rating." }), 403);
        }
        let Some(item) = item_id.filter(|_| comment_id.is_none()) else {
            return j(json!({ "success": false, "msg": "A rating can only be proposed for a post." }), 400);
        };
        if !["sfw", "nsfw"].contains(&r.as_str()) && !(r == "nsfl" && cfg.enable_nsfl()) {
            return j(json!({ "success": false, "msg": "Invalid rating." }), 400);
        }
        if !crate::boards::threads_among(&st, &[item]).await?.is_empty() {
            return j(json!({ "success": false, "msg": crate::boards::RATED_BY_BOARD }), 400);
        }
        if current_rating(&st, item).await.as_deref() == Some(r.as_str()) {
            return j(json!({ "success": false, "msg": format!("The post is already rated {}.", r.to_uppercase()) }), 400);
        }
        if !categories.iter().any(|c| c == "wrong_rating") {
            categories.insert(0, "wrong_rating".into());
        }
    }

    if reason.trim().is_empty() && categories.is_empty() {
        return j(json!({ "success": false, "msg": "Please select at least one reason or provide a description." }), 400);
    }

    let ip = req.real_ip();
    let kind = crate::cap::kind(&cfg, crate::cap::Place::Report, req.session());
    if kind != crate::cap::Kind::Off && !crate::cap::exempt(&cfg, req.session()) {
        let token = js_str(body.get("cap-token"));
        // Without JavaScript: the image captcha (cap_image.rs)
        let (image_id, image_answer) = (js_str(body.get("cap-image-id")), js_str(body.get("cap-image-answer")));
        match crate::cap::verify_form(&st, &req, kind, token.as_deref(), image_id.as_deref(), image_answer.as_deref(), false).await {
            Captcha::Ok => {}
            Captcha::Missing => return j(json!({ "success": false, "msg": "Please complete the captcha." }), 400),
            Captcha::Failed => return j(json!({ "success": false, "msg": "Captcha expired or invalid. Please try again." }), 400),
        }
    }

    let reporter = req.session().map(|s| s.id as i32).filter(|id| *id > 0);
    // A second proposal for the same post replaces the reporter's pending one (no new notification)
    if let (Some(r), Some(uid), Some(item)) = (&proposed, reporter, item_id) {
        let updated = sql!(
            "UPDATE reports SET proposed_rating = ",
            r.as_str(),
            ", categories = ",
            categories.clone(),
            ", reason = ",
            reason.trim(),
            ", created_at = now() WHERE id = (SELECT id FROM reports WHERE status = 'pending' AND reporter_id = ",
            uid,
            " AND item_id = ",
            item,
            " AND proposed_rating IS NOT NULL ORDER BY id DESC LIMIT 1) RETURNING id"
        )
        .fetch_scalar::<i32, _>(&st.db)
        .await;
        match updated {
            Ok(Some(_)) => return j(json!({ "success": true, "msg": "Rating proposal updated." }), 200),
            Ok(None) => {}
            Err(e) => return err500(e),
        }
    }
    let ins = sql!(
        "INSERT INTO reports (reporter_id, reporter_ip, item_id, comment_id, user_id, reason, categories, proposed_rating) VALUES (",
        reporter,
        ", ",
        crate::security::storable_ip(&cfg, &ip),
        ", ",
        item_id,
        ", ",
        comment_id,
        ", ",
        user_id,
        ", ",
        reason.trim(),
        ", ",
        categories,
        ", ",
        proposed.clone(),
        ") RETURNING id"
    )
    .fetch_scalar::<i32, _>(&st.db)
    .await;
    let report_id = match ins {
        Ok(Some(id)) => id,
        Ok(None) => return err500("insert returned no id"),
        Err(e) => return err500(e),
    };

    // Notify all mods and admins
    let notify = async {
        let mut resolved_item = item_id;
        if resolved_item.is_none() {
            if let Some(cid) = comment_id {
                resolved_item = sql!("SELECT item_id FROM comments WHERE id = ", cid).fetch_scalar::<i32, _>(&st.db).await?;
            }
        }
        sql!(
            r#"INSERT INTO notifications (user_id, type, reference_id, item_id) SELECT id, 'report', "#,
            report_id,
            ", ",
            resolved_item,
            r#" FROM "user" WHERE admin = true OR is_moderator = true"#
        )
        .execute(&st.db)
        .await?;
        anyhow::Ok(())
    };
    if let Err(e) = notify.await {
        tracing::error!("[REPORT] Failed to send notifications: {e:#}");
    }
    let msg = if proposed.is_some() { "Rating proposal sent to the moderators." } else { "Report submitted successfully." };
    j(json!({ "success": true, "msg": msg }), 200)
}

/// The item's rating tag (sfw/nsfw/nsfl), if it has one.
async fn current_rating(st: &AppState, item_id: i32) -> Option<String> {
    sql!(
        "SELECT t.normalized FROM tags_assign ta JOIN tags t ON t.id = ta.tag_id WHERE ta.item_id = ",
        item_id,
        " AND t.normalized IN ('sfw', 'nsfw', 'nsfl') ORDER BY ta.tag_id DESC LIMIT 1"
    )
    .fetch_scalar::<String, _>(&st.db)
    .await
    .ok()
    .flatten()
}

// ── GET /api/v2/mod/reports ─────────────────────────────────────────────────

async fn list(st: AppState, req: Req) -> Res {
    let status = req.query("status").filter(|s| !s.is_empty()).unwrap_or("pending").to_string();
    let page = req.query("page").filter(|s| !s.is_empty()).map(|p| js_number(p).unwrap_or(f64::NAN)).unwrap_or(1.0);
    let page = if page.is_finite() && page >= 1.0 { (page.floor() as i64).min(1_000_000) } else { 1 };
    let limit = 20i64;
    let offset = (page - 1) * limit;

    let r: anyhow::Result<Value> = async {
        let reports = sql!(
            r#"SELECT r.*,
                rep.user AS reporter_name,
                COALESCE(tgt_u.user, tgt_auth.user, comm_auth.user) AS reported_user_name,
                COALESCE(NULLIF(r.user_id, 0), tgt_auth.id, comm_auth.id) AS reported_user_id,
                COALESCE(tgt_u.admin, tgt_auth.admin, comm_auth.admin) AS reported_user_is_admin,
                resolver.user AS resolver_name,
                i.dest AS item_dest,
                tgt_auth.id AS item_user_id,
                tgt_auth.user AS item_user_name,
                (SELECT coalesce(json_agg(json_build_object('id', t.id, 'tag', t.tag, 'normalized', t.normalized)), '[]')
                 FROM tags_assign ta
                 JOIN tags t ON ta.tag_id = t.id
                 WHERE ta.item_id = COALESCE(r.item_id, c.item_id)) as item_tags,
                c.content AS comment_body,
                COALESCE(r.item_id, c.item_id) AS resolved_item_id,
                COALESCE(i.dest, ci.dest) AS resolved_item_dest,
                COALESCE(i.mime, ci.mime) AS resolved_item_mime,
                COALESCE(i.visibility, ci.visibility, 0) AS resolved_item_visibility
            FROM reports r
            LEFT JOIN "user" rep ON r.reporter_id = rep.id
            LEFT JOIN "user" tgt_u ON r.user_id = tgt_u.id
            LEFT JOIN "user" resolver ON r.resolved_by = resolver.id
            LEFT JOIN items i ON r.item_id = i.id
            LEFT JOIN "user" tgt_auth ON i.username = tgt_auth.user
            LEFT JOIN comments c ON r.comment_id = c.id
            LEFT JOIN items ci ON c.item_id = ci.id
            LEFT JOIN "user" comm_auth ON c.user_id = comm_auth.id
            WHERE r.status = "#,
            &status,
            " ORDER BY r.created_at DESC LIMIT ",
            limit,
            " OFFSET ",
            offset
        )
        .fetch_all(&st.db)
        .await?;

        let reports: Vec<Value> = reports
            .into_iter()
            .map(|mut r| {
                if let Some(Value::Array(tags)) = r.get_mut("item_tags") {
                    for t in tags.iter_mut() {
                        let b = super::mod_panel::tag_badge(t["tag"].as_str().unwrap_or(""), t["normalized"].as_str().unwrap_or(""));
                        t["badge"] = json!(b);
                    }
                }
                Value::Object(r)
            })
            .collect();

        let total = sql!("SELECT count(*) as c FROM reports WHERE status = ", &status).fetch_optional(&st.db).await?.unwrap_or_default();
        let total_n = total.i64("c").unwrap_or(0);
        let emojis: Vec<Value> = sql!("SELECT name, url FROM custom_emojis").fetch_all(&st.db).await?.into_iter().map(Value::Object).collect();
        Ok(json!({
            "success": true,
            "reports": reports,
            "emojis": emojis,
            "page": page,
            "pages": (total_n + limit - 1) / limit,
            "total": total.val("c"),
        }))
    }
    .await;
    match r {
        Ok(v) => j(v, 200),
        Err(e) => err500(format!("{e:#}")),
    }
}

/// Deleting an item is action taken on its reports: mark the pending ones `resolved` (by `by`,
/// when a site user did it) and their notifications read. Errors are logged, never returned —
/// the delete itself already succeeded.
pub async fn resolve_for_deleted_items(st: &AppState, ids: Vec<i32>, by: Option<i32>) {
    if ids.is_empty() {
        return;
    }
    let by = by.filter(|b| *b > 0); // no session → no resolver (0 would break the foreign key)
    let r = async {
        let resolved: Vec<i32> =
            sql!("UPDATE reports SET status = 'resolved', resolved_by = ", by, " WHERE status = 'pending' AND item_id = ANY(", ids, ") RETURNING id")
                .fetch_all(&st.db)
                .await?
                .iter()
                .filter_map(|r| r.i64("id").map(|i| i as i32))
                .collect();
        if !resolved.is_empty() {
            sql!("UPDATE notifications SET is_read = true WHERE type = 'report' AND reference_id = ANY(", resolved, ")").execute(&st.db).await?;
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        tracing::error!("[REPORT] Failed to resolve reports of deleted items: {e:#}");
    }
}

// ── POST /api/v2/mod/reports/:id/resolve ────────────────────────────────────

async fn resolve(st: AppState, mut req: Req) -> Res {
    let Some(id) = req.param("id").and_then(|s| s.parse::<i32>().ok()) else { return j(json!({ "success": false, "msg": "Report not found." }), 404) };
    let action = js_str(req.post().await?.get("action")).unwrap_or_default();
    if action != "resolved" && action != "rejected" {
        return j(json!({ "success": false, "msg": "Invalid action. Must be 'resolved' or 'rejected'." }), 400);
    }
    let uid = req.session().map(|s| s.id as i32);
    let r: anyhow::Result<Option<i32>> = async {
        let updated =
            sql!("UPDATE reports SET status = ", &action, ", resolved_by = ", uid, " WHERE id = ", id, " RETURNING id").fetch_scalar::<i32, _>(&st.db).await?;
        if updated.is_some() {
            // Mark the report's notifications read for every moderator
            sql!("UPDATE notifications SET is_read = true WHERE type = 'report' AND reference_id = ", id).execute(&st.db).await?;
        }
        Ok(updated)
    }
    .await;
    match r {
        Ok(None) => j(json!({ "success": false, "msg": "Report not found." }), 404),
        Ok(Some(_)) => {
            audit_log(&st, uid.unwrap_or(0) as i64, "resolve_report", "report", &id.to_string(), Some(json!({ "status": action }))).await;
            j(json!({ "success": true, "msg": format!("Report marked as {action}.") }), 200)
        }
        Err(e) => err500(format!("{e:#}")),
    }
}

// ── POST /api/v2/mod/reports/:id/apply-rating ───────────────────────────────

/// Accept a rating proposal: give the post the proposed rating and resolve this report together
/// with the other pending proposals for the post that are only about its rating.
async fn apply_rating(st: AppState, req: Req) -> Res {
    let Some(id) = req.param("id").and_then(|s| s.parse::<i32>().ok()) else { return j(json!({ "success": false, "msg": "Report not found." }), 404) };
    let Some(session) = req.session().cloned() else { return j(json!({ "success": false, "msg": "Unauthorized" }), 401) };
    if !crate::perms::may_rate_item(&st, Some(&session), false) {
        return Ok(crate::perms::denied(crate::perms::P::RateAny));
    }
    let Some(report) = sql!("SELECT item_id, proposed_rating, status FROM reports WHERE id = ", id).fetch_optional(&st.db).await? else {
        return j(json!({ "success": false, "msg": "Report not found." }), 404);
    };
    let (Some(item_id), Some(rating)) = (report.i64("item_id").map(|i| i as i32), report.str("proposed_rating").map(str::to_string)) else {
        return j(json!({ "success": false, "msg": "This report proposes no rating." }), 400);
    };
    if report.str("status") != Some("pending") {
        return j(json!({ "success": false, "msg": "This report was already handled." }), 409);
    }
    let live = sql!("SELECT 1 FROM items WHERE id = ", item_id, " AND active = true AND is_deleted = false").fetch_optional(&st.db).await?.is_some();
    if !live {
        return j(json!({ "success": false, "msg": "Item not found" }), 404);
    }
    if !crate::boards::threads_among(&st, &[item_id]).await?.is_empty() {
        return j(json!({ "success": false, "msg": crate::boards::RATED_BY_BOARD }), 400);
    }
    let set = crate::routes::apiv2::index::set_item_rating(&st, &session, item_id, None, Some(&rating), Value::Null, None).await?;
    let uid = session.id as i32;
    let resolved: Vec<i32> = sql!(
        "UPDATE reports SET status = 'resolved', resolved_by = ",
        uid,
        " WHERE status = 'pending' AND item_id = ",
        item_id,
        " AND (id = ",
        id,
        " OR (proposed_rating IS NOT NULL AND categories <@ ARRAY['wrong_rating']::text[])) RETURNING id"
    )
    .fetch_all(&st.db)
    .await?
    .iter()
    .filter_map(|r| r.i64("id").map(|i| i as i32))
    .collect();
    sql!("UPDATE notifications SET is_read = true WHERE type = 'report' AND reference_id = ANY(", resolved.clone(), ")").execute(&st.db).await?;
    audit_log(
        &st,
        uid as i64,
        "resolve_report",
        "report",
        &id.to_string(),
        Some(json!({ "status": "resolved", "applied_rating": set.rating, "item_id": item_id })),
    )
    .await;
    j(
        json!({ "success": true, "rating": set.rating, "resolved": resolved, "msg": format!("Post rated {} and report resolved.", set.rating.to_uppercase()) }),
        200,
    )
}
