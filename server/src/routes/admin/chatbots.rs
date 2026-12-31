//! The chat bots (`/admin/chatbots`, admins): which networks they are on, with their logins and
//! channels, how uploads from chat work, and who may use the bots' admin commands. Stored and
//! checked by crate::bot::config; a saved change reaches the running bots at once. Plain forms with
//! `back` (crate::nojs); public/s/js/views/admin/chatbots.js sends them in place and keeps each
//! bot's status current.

use crate::bot::config as bots;
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/chatbots\/?$", Guard::Auth, page);
    r.get_g(r"^\/api\/v2\/admin\/chatbots\/status\/?$", Guard::Auth, status);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/add\/?$", Guard::Auth, add);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/save\/?$", Guard::Auth, save);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/remove\/?$", Guard::Auth, remove);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/say\/?$", Guard::Auth, say);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/admins\/set\/?$", Guard::Auth, admin_set);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/admins\/remove\/?$", Guard::Auth, admin_remove);
    r.post_g(r"^\/api\/v2\/admin\/chatbots\/youtube\/?$", Guard::Auth, youtube);
}

async fn page(st: AppState, req: Req) -> Res {
    let mut data = bots::page(&st);
    if let Value::Object(m) = &mut data {
        m.insert("session".into(), req.session_value());
        m.insert("tmp".into(), Value::Null);
        m.insert("sections".into(), json!(crate::site_config::sections(&st, &req, |id| id == crate::site_config::BOTS)));
        m.insert("settings_page".into(), json!("/admin/chatbots"));
    }
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/chatbots", data)))
}

async fn status(st: AppState, _req: Req) -> Res {
    Ok(json_resp(&json!({ "success": true, "bots": bots::statuses(&st), "console": bots::console(&st) }), 200))
}

/// What a change of a list comes to: what the admin reads and what the audit log keeps, or the field
/// that doesn't fit and why.
type Change = Result<(String, Value), (&'static str, String)>;

async fn answer(st: &AppState, req: &Req, key: &'static str, edit: impl FnOnce(&mut Vec<Value>) -> Change) -> Res {
    let reply = match bots::change(st, key, edit).await {
        Ok(Ok((msg, details))) => {
            let me = req.session().map(|s| s.id).unwrap_or(0);
            crate::audit::log(st, me, "update_chatbots", "system", None, details).await;
            json!({ "success": true, "msg": msg })
        }
        Ok(Err((field, msg))) => json!({ "success": false, "msg": msg, "field": field }),
        Err(e) => {
            tracing::error!("[BOT] saving the settings failed: {e:#}");
            json!({ "success": false, "msg": "Saving failed. The server log says why." })
        }
    };
    Ok(json_resp(&reply, 200))
}

fn find(list: &[Value], id: &str) -> Result<usize, (&'static str, String)> {
    list.iter().position(|c| c["id"] == id).ok_or(("", "This bot is gone. Reload the page.".to_string()))
}

/// `type`: a new bot, switched off until its fields are filled in.
async fn add(st: AppState, mut req: Req) -> Res {
    let ty = req.post_str("type").await.unwrap_or_default();
    answer(&st, &req, bots::CLIENTS, |list| {
        let Some((_, name)) = bots::TYPES.iter().find(|(t, _)| *t == ty) else { return Err(("type", "Unknown kind of bot".into())) };
        if list.len() >= bots::MAX_BOTS {
            return Err(("type", format!("There can be at most {} bots.", bots::MAX_BOTS)));
        }
        // only one is used
        if ty == "discord" && list.iter().any(|c| c["type"] == "discord") {
            return Err(("type", "There is a Discord bot already. It can be in any number of servers.".into()));
        }
        list.push(bots::blank(&ty));
        Ok((format!("{name} added. Fill it in and switch it on."), json!({ "added": name })))
    })
    .await
}

/// `id` and the bot's fields.
async fn save(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let id = req.post_str("id").await.unwrap_or_default();
    answer(&st, &req, bots::CLIENTS, |list| {
        let i = find(list, &id)?;
        let new = bots::from_form(&list[i], &body)?;
        if new["type"] == "irc" && list.iter().enumerate().any(|(j, c)| j != i && c["type"] == "irc" && c["network"] == new["network"]) {
            return Err(("network", "Network name: another bot has this one already".into()));
        }
        let changed = bots::changed(&list[i], &new);
        let name = bots::name(&new);
        list[i] = new;
        Ok((if changed.is_empty() { "Nothing changed.".into() } else { format!("{name} saved.") }, json!({ "bot": name, "changed": changed })))
    })
    .await
}

/// `id`: the bot leaves and is deleted with its login.
async fn remove(st: AppState, mut req: Req) -> Res {
    let id = req.post_str("id").await.unwrap_or_default();
    answer(&st, &req, bots::CLIENTS, |list| {
        let gone = list.remove(find(list, &id)?);
        let name = bots::name(&gone);
        Ok((format!("{name} removed."), json!({ "removed": name })))
    })
    .await
}

/// `to` (`<bot id> <target>`), `other` (a nick or chat that isn't on the list, instead of the
/// target) and `text`: written as the bot. The audit log keeps who wrote what where; of a private
/// message on IRC only the receiver (it may be a password for NickServ).
async fn say(st: AppState, mut req: Req) -> Res {
    let to = req.post_str("to").await.unwrap_or_default();
    let other = req.post_str("other").await.unwrap_or_default();
    let text = req.post_str("text").await.unwrap_or_default();
    let (id, listed) = to.split_once(' ').unwrap_or((&to, ""));
    let (other, text) = (other.trim(), text.trim());
    let target = if other.is_empty() { listed } else { other };
    let refuse = |field: &str, msg: &str| Ok(json_resp(&json!({ "success": false, "msg": msg, "field": field }), 200));
    if text.is_empty() {
        return refuse("text", "Nothing to send.");
    }
    if text.chars().count() > bots::MAX_MESSAGE {
        return refuse("text", &format!("At most {} characters.", bots::MAX_MESSAGE));
    }
    let Some(bot) = st.bot.online(id) else { return refuse("to", "This bot isn't connected.") };
    if target.is_empty() {
        return refuse("other", "Where to? Pick a channel or enter one.");
    }
    if let Err(why) = bot.say(target, text).await {
        return refuse("text", &why);
    }
    let private = bot.kind() == crate::bot::Kind::Irc && !target.starts_with(['#', '&', '+', '!']);
    let mut details = json!({ "bot": bot.network(), "to": target });
    if !private {
        details["text"] = json!(text);
    }
    let me = req.session().map(|s| s.id).unwrap_or(0);
    crate::audit::log(&st, me, "chatbot_message", "system", None, details).await;
    Ok(json_resp(&json!({ "success": true, "msg": "Sent.", "to": target }), 200))
}

/// `prefix`, `level`: a new bot admin, or another level for one that is on the list.
async fn admin_set(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    answer(&st, &req, bots::ADMINS, |list| {
        let new = bots::admin_from_form(&body)?;
        let who = new["prefix"].as_str().unwrap_or("").to_string();
        let details = json!({ "bot_admin": new["prefix"], "level": new["level"] });
        match list.iter().position(|a| a["prefix"] == new["prefix"]) {
            Some(i) => list[i] = new,
            None if list.len() >= bots::MAX_ADMINS => return Err(("prefix", format!("There can be at most {} bot admins.", bots::MAX_ADMINS))),
            None => list.push(new),
        }
        Ok((format!("{who} saved."), details))
    })
    .await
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
    crate::audit::log(&st, me, "update_chatbots", "system", None, json!({ "youtube_cookies": if clear { "removed" } else { "saved" } })).await;
    Ok(json_resp(&json!({ "success": true, "msg": msg }), 200))
}

async fn admin_remove(st: AppState, mut req: Req) -> Res {
    let prefix = req.post_str("prefix").await.unwrap_or_default();
    answer(&st, &req, bots::ADMINS, |list| {
        list.retain(|a| a["prefix"] != prefix.as_str());
        Ok((format!("{prefix} removed."), json!({ "bot_admin_removed": prefix })))
    })
    .await
}
