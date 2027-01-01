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
    // the YouTube account of the link downloads
    r.post_g(r"^\/api\/v2\/admin\/settings\/youtube\/?$", Guard::Auth, youtube);
    // the note about config.yaml's lines that no longer do anything
    r.post_g(r"^\/api\/v2\/admin\/settings\/config-cleanup\/?$", Guard::Auth, config_cleanup);
}

async fn page(st: AppState, req: Req) -> Res {
    let mut data = site_config::page(&st, &req);
    if let Value::Object(m) = &mut data {
        m.insert("session".into(), req.session_value());
        m.insert("tmp".into(), Value::Null);
        m.insert("settings_page".into(), json!("/admin/settings"));
        m.insert("tor".into(), crate::tor_service::status(&st).await);
        m.insert("youtube_cookies".into(), json!(crate::media::youtube_cookies::saved(&st.cfg())));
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
    // the dashboard's own lock: not without confirming, and not before it works for this admin
    let lock = changes.iter().find(|(k, _)| *k == crate::admin_confirm::SETTING).map(|(_, v)| crate::admin_confirm::Level::parse(v.as_str().unwrap_or("")));
    let Some(level) = lock else { return store(&st, &req, &changes).await };
    if let Some(r) = crate::admin_confirm::level_change(&st, &mut req, level).await? {
        return Ok(r);
    }
    let me = req.session().map(|s| s.id).unwrap_or(0);
    let without = crate::admin_confirm::admins_without(&st, level, me).await?;
    let saved = store(&st, &req, &changes).await?;
    if without.is_empty() || st.cfg().str(crate::admin_confirm::SETTING) != Some(level.key()) {
        return Ok(saved);
    }
    let msg = format!("Saved. Until they have two such passkeys, these admins can't open the dashboard: {}.", without.join(", "));
    Ok(json_resp(&json!({ "success": true, "msg": msg }), 200))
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
    if changes.iter().any(|(k, _)| matches!(*k, crate::tor_service::ENABLED | crate::tor_service::ADDRESS)) {
        // the .onion address right away, not with the next look
        crate::tor_service::fill(st).await?;
    }
    let n = changes.len();
    Ok(json_resp(&json!({ "success": true, "msg": if n == 1 { "Saved.".to_string() } else { format!("{n} settings saved.") } }), 200))
}

/// Removes the lines of config.yaml that no longer do anything (site_config::ignored_keys, the note
/// above the settings), keeping the rest of the file as written (crate::config_write::remove_keys),
/// and reloads it. Only this server's file: every server reads its own config.yaml. Where it can't be
/// written (Docker mounts it read-only) the answer names the lines to delete by hand.
async fn config_cleanup(st: AppState, req: Req) -> Res {
    let reply = |ok: bool, msg: String| Ok(json_resp(&json!({ "success": ok, "msg": msg }), 200));
    let keys = st.features.ignored();
    if keys.is_empty() {
        return reply(true, "config.yaml has no such lines any more.".into());
    }
    let link = st.cfg().base.join("config.yaml");
    // a symlinked config.yaml stays a symlink
    let path = std::fs::canonicalize(&link).unwrap_or(link);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => return reply(false, format!("config.yaml can't be read: {e}")),
    };
    let r = match crate::config_write::remove_keys(&text, &keys) {
        Ok(r) => r,
        Err(e) => return reply(false, format!("{}.", super::err_msg(&e))),
    };
    if r.removed.is_empty() {
        return reply(false, "None of them is a line of config.yaml (set by an environment variable?), so there is nothing to delete.".into());
    }
    let lines = crate::config_write::line_list(&r.lines);
    if let Err(e) = crate::config_write::replace_file(&path, &r.text) {
        tracing::warn!("[SETTINGS] removing the ignored lines from config.yaml: {e:#}");
        return reply(false, format!("config.yaml can't be written on this server ({}). Delete line(s) {lines} from it by hand.", e.root_cause()));
    }
    if let Err(e) = site_config::reload_file(&st).await {
        tracing::error!("[SETTINGS] config.yaml reload after removing the ignored lines failed: {e:#}");
    }
    let me = req.session().map(|s| s.id).unwrap_or(0);
    crate::audit::log(&st, me, "config_cleanup", "system", None, json!({ "removed": r.removed })).await;
    let n = r.removed.len();
    tracing::info!("[SETTINGS] removed {} from config.yaml (lines {lines})", r.removed.join(", "));
    reply(true, format!("Removed {n} {} from config.yaml (line(s) {lines}).", if n == 1 { "setting" } else { "settings" }))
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

/// `cookies`: an exported cookies.txt of a YouTube account; `clear`: forget the saved one.
async fn youtube(st: AppState, mut req: Req) -> Res {
    use crate::media::youtube_cookies as yt;
    let clear = req.post_str("clear").await.is_some_and(|v| v == "on");
    let text = req.post_str("cookies").await.unwrap_or_default();
    let refuse = |msg: &str| Ok(json_resp(&json!({ "success": false, "msg": msg, "field": "cookies" }), 200));
    let (value, msg) = if clear {
        (String::new(), "The cookies are removed.")
    } else if text.trim().is_empty() {
        return refuse("Paste the cookies first.");
    } else {
        match yt::parse(&text) {
            Ok(c) => (c, "The cookies are saved."),
            Err(why) => return refuse(why),
        }
    };
    if let Err(e) = crate::site_config::save(&st, &[(yt::KEY, json!(value))]).await {
        tracing::error!("[YOUTUBE] saving the cookies failed: {e:#}");
        return refuse("Saving failed. The server log says why.");
    }
    let me = req.session().map(|s| s.id).unwrap_or(0);
    crate::audit::log(&st, me, "update_settings", "system", None, json!({ "youtube_cookies": if clear { "removed" } else { "saved" } })).await;
    Ok(json_resp(&json!({ "success": true, "msg": msg }), 200))
}
