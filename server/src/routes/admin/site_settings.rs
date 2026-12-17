//! Site settings (`/admin/settings`, admins): everything config.yaml used to set about how the site
//! behaves, in sections (crate::site_config). Each section is one plain form (`back`, see
//! crate::nojs) with a Save button; public/s/js/views/admin/site-settings.js saves a change the
//! moment it is made, finds settings as you type, and keeps the "changed" marks current.

use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::site_config;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/settings\/?$", Guard::Auth, page);
    r.post_g(r"^\/api\/v2\/admin\/settings\/?$", Guard::Auth, save);
    // the Cloudflare gate page's editor
    r.get_g(r"^\/admin\/settings\/gate-preview\/?$", Guard::Auth, gate_saved);
    r.post_g(r"^\/api\/v2\/admin\/settings\/gate-preview\/?$", Guard::Auth, gate_typed);
    r.post_g(r"^\/api\/v2\/admin\/settings\/gate-preset\/?$", Guard::Auth, gate_preset);
}

async fn page(st: AppState, req: Req) -> Res {
    let mut data = site_config::page(&st);
    if let Value::Object(m) = &mut data {
        m.insert("session".into(), req.session_value());
        m.insert("tmp".into(), Value::Null);
    }
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/site-settings", data)))
}

/// `section` and its `set:<path>` fields: the values that changed are saved (audited); a value that
/// doesn't fit names the setting and what it has to be.
async fn save(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let section = body.get("section").and_then(Value::as_str).unwrap_or("").to_string();
    if !site_config::SECTIONS.iter().any(|s| s.id == section) {
        return Ok(json_resp(&json!({ "success": false, "msg": "Unknown section" }), 200));
    }
    let changes = match site_config::changes_from_form(&st, &section, &body) {
        Ok(c) => c,
        Err((s, must)) => {
            return Ok(json_resp(&json!({ "success": false, "msg": format!("{}: has to be {must}", s.label), "field": s.key }), 200));
        }
    };
    store(&st, &req, &changes).await
}

/// Saves checked values, audited, and answers.
async fn store(st: &AppState, req: &Req, changes: &[(&'static str, Value)]) -> Res {
    if changes.is_empty() {
        return Ok(json_resp(&json!({ "success": true, "msg": "Nothing changed." }), 200));
    }
    if let Err(e) = site_config::save(st, changes).await {
        tracing::error!("[SETTINGS] saving failed: {e:#}");
        return Ok(json_resp(&json!({ "success": false, "msg": format!("Saving failed: {}", super::err_msg(&e)) }), 200));
    }
    let details: serde_json::Map<String, Value> = changes.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    let me = req.session().map(|s| s.id).unwrap_or(0);
    crate::audit::log(st, me, "update_settings", "system", None, Value::Object(details)).await;
    let n = changes.len();
    Ok(json_resp(&json!({ "success": true, "msg": if n == 1 { "Saved.".to_string() } else { format!("{n} settings saved.") } }), 200))
}

/// The gate page as it is saved, for the editor's preview (also while the gate is off).
async fn gate_saved(st: AppState, req: Req) -> Res {
    Ok(html(crate::gate::gate_page(&st, &st.cfg(), &req, true)))
}

/// The gate page with the section's fields as they are typed, nothing saved: the same checks as on
/// save (JSON naming the field when one doesn't fit).
async fn gate_typed(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    match site_config::changes_from_form(&st, "gate", &body) {
        Ok(c) => {
            let cfg = site_config::overlay((*st.cfg()).clone(), &c.into_iter().collect());
            Ok(html(crate::gate::gate_page(&st, &cfg, &req, true)))
        }
        Err((s, must)) => Ok(json_resp(&json!({ "success": false, "msg": format!("{}: has to be {must}", s.label), "field": s.key }), 200)),
    }
}

/// `preset`: all of the gate page's settings at once.
async fn gate_preset(st: AppState, mut req: Req) -> Res {
    let id = req.post_str("preset").await.unwrap_or_default();
    let Some(values) = crate::gate::preset_values(&id) else {
        return Ok(json_resp(&json!({ "success": false, "msg": "Unknown preset" }), 200));
    };
    let changes: Vec<_> = values.into_iter().filter(|(k, v)| site_config::value(&st, k) != *v).collect();
    store(&st, &req, &changes).await
}
