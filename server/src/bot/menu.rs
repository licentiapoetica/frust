//! Discord: the menu that asks for what an upload still needs. `<link> !w` gets 👀 and an answer
//! with buttons for the rating, one that opens a window to type the tags in, and "Upload", which
//! works once the site's rules are met. The menu then turns into the outcome.
//!
//! - Switched on or off per bot ([`super::config::MENU`]); a command that already carries a rating
//!   and enough tags uploads right away either way.
//! - Only the person who sent the command can use its menu.
//! - Open menus are kept by the process that holds the bot's connection, the only one Discord sends
//!   the clicks to. After a restart, or [`LIFETIME`], one says that it is over.

use super::discord::Discord;
use super::events::Runtime;
use super::parser::{self, Rating, Rules};
use super::{Client, Message};
use crate::state::AppState;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const EYES: &str = "👀";
const LIFETIME: Duration = Duration::from_secs(30 * 60);
const MAX_OPEN: usize = 500;
/// Most characters of the tags shown in the menu, and typed in the window
const MAX_SHOWN: usize = 1200;
const MAX_TYPED: usize = 2000;
/// `custom_id` of everything here: `up:<menu>:<what>`
const PREFIX: &str = "up";
const EPHEMERAL: u64 = 64;

static OPEN: Lazy<Mutex<HashMap<String, Menu>>> = Lazy::new(Default::default);

struct Menu {
    /// the message with the command
    e: Message,
    links: Vec<String>,
    rating: Option<Rating>,
    tags: Vec<String>,
}

/// Marks a message as seen.
pub async fn seen(e: &Message) {
    if let (Client::Discord(d), Some(id)) = (&e.client, e.raw["id"].as_str()) {
        d.react(&e.channelid, id, EYES, true).await;
    }
}

async fn unseen(d: &Discord, e: &Message) {
    if let Some(id) = e.raw["id"].as_str() {
        d.react(&e.channelid, id, EYES, false).await;
    }
}

fn rules(st: &AppState) -> Rules {
    Rules::from_site(&st.cfg(), st.settings.min_tags(), true)
}

/// Answers the command with a menu, filled in with what it already said.
pub async fn open(st: &AppState, e: &Message, links: Vec<String>, rating: Option<Rating>, tags: Vec<String>) {
    let Client::Discord(d) = &e.client else { return };
    let key = crate::util::random_hex(8);
    let menu = Menu { e: e.clone(), links, rating, tags };
    let body = menu.render(&key, rules(st));
    {
        let mut open = OPEN.lock();
        if open.len() >= MAX_OPEN {
            let any = open.keys().next().cloned();
            any.and_then(|k| open.remove(&k));
        }
        // before it is sent: a click can't come too early
        open.insert(key.clone(), menu);
    }
    let Some(sent) = d.send_with(&e.channelid, body, e.raw["id"].as_str()).await else {
        OPEN.lock().remove(&key);
        return;
    };
    let d = d.clone();
    tokio::spawn(async move {
        tokio::time::sleep(LIFETIME).await;
        let over = OPEN.lock().remove(&key);
        if let Some(m) = over {
            d.edit(&sent, "Nothing uploaded: this took too long. Send the command again.").await;
            unseen(&d, &m.e).await;
        }
    });
}

fn over(text: &str) -> Value {
    json!({ "type": 7, "data": { "content": text, "components": [], "allowed_mentions": { "parse": [] } } })
}

impl Menu {
    fn render(&self, key: &str, rules: Rules) -> Value {
        let id = |what: &str| format!("{PREFIX}:{key}:{what}");
        let button = |what: &str, label: &str, style: u8| json!({ "type": 2, "custom_id": id(what), "label": label, "style": style });
        let row = |c: Vec<Value>| json!({ "type": 1, "components": c });

        // the picked one keeps its colour, the others turn grey
        let rate = |r: Rating, what: &str, label: &str, style: u8| match self.rating {
            Some(x) if x == r => button(what, &format!("✓ {label}"), style),
            Some(_) => button(what, label, 2),
            None => button(what, label, style),
        };
        let mut ratings = vec![rate(Rating::Sfw, "sfw", "SFW", 3), rate(Rating::Nsfw, "nsfw", "NSFW", 4)];
        if rules.nsfl {
            ratings.push(rate(Rating::Nsfl, "nsfl", "NSFL", 4));
        }
        let mut rows = vec![row(ratings)];
        let mut upload = button("go", "Upload", 1);
        upload["disabled"] = json!(!rules.met(self.rating, &self.tags));
        rows.push(row(vec![button("type", if self.tags.is_empty() { "Add tags" } else { "Edit tags" }, 2), upload, button("cancel", "Cancel", 2)]));

        let rating = match self.rating {
            Some(Rating::Sfw) => "SFW",
            Some(Rating::Nsfw) => "NSFW",
            Some(Rating::Nsfl) => "NSFL",
            None if rules.rating_required => "pick one",
            None => "none (optional)",
        };
        let tags = match self.tags.join(", ") {
            t if t.is_empty() => "none yet".to_string(),
            t if t.chars().count() > MAX_SHOWN => t.chars().take(MAX_SHOWN).chain(['…']).collect(),
            t => t,
        };
        let missing = match rules.min_tags.saturating_sub(self.tags.len()) {
            0 => String::new(),
            n => format!(" ({n} more needed)"),
        };
        let content = super::discord::format(&format!("[b]Rating:[/b] {rating}\n[b]Tags:[/b] {tags}{missing}"));
        json!({ "content": content, "components": rows, "allowed_mentions": { "parse": [] } })
    }

    /// The window to type tags in, with those there are.
    fn window(&self, key: &str) -> Value {
        // as many as fit in it
        let mut now = String::new();
        for t in &self.tags {
            let next = if now.is_empty() { t.clone() } else { format!("{now}, {t}") };
            if next.encode_utf16().count() > MAX_TYPED {
                break;
            }
            now = next;
        }
        json!({ "type": 9, "data": { "custom_id": format!("{PREFIX}:{key}:typed"), "title": "Tags", "components": [{
            "type": 18, "label": "Tags, separated by commas",
            "component": { "type": 4, "custom_id": "tags", "style": 2, "required": false, "max_length": MAX_TYPED, "value": now, "placeholder": "cats, funny, loop" }
        }] } })
    }

    fn rate(&mut self, r: Rating, rules: Rules) {
        // clicked again: none, where that is allowed
        self.rating = if self.rating == Some(r) && !rules.rating_required { None } else { Some(r) };
    }
}

/// The text typed in the window.
fn typed(d: &Value) -> &str {
    d["data"]["components"].as_array().into_iter().flatten().find_map(|c| c["component"]["value"].as_str()).unwrap_or("")
}

/// What a click comes to.
enum Next {
    Answer(Value),
    Upload(Menu),
    Cancel(Menu),
}

fn click(d: &Value, key: &str, what: &str, rules: Rules) -> Next {
    // in a server, in a direct message
    let who = d["member"]["user"]["id"].as_str().or(d["user"]["id"].as_str());
    let mut open = OPEN.lock();
    let Some(m) = open.get_mut(key) else { return Next::Answer(over("This menu is over. Send the command again.")) };
    if who.is_none() || who != m.e.user.account.as_deref() {
        let text = "Only the person who sent the command can use this.";
        return Next::Answer(json!({ "type": 4, "data": { "content": text, "flags": EPHEMERAL } }));
    }
    match what {
        "sfw" => m.rate(Rating::Sfw, rules),
        "nsfw" => m.rate(Rating::Nsfw, rules),
        "nsfl" if rules.nsfl => m.rate(Rating::Nsfl, rules),
        "type" => return Next::Answer(m.window(key)),
        "typed" => m.tags = parser::tag_list(&typed(d).replace(['\n', '\r'], ",")),
        "go" if rules.met(m.rating, &m.tags) => {
            if let Some(m) = open.remove(key) {
                return Next::Upload(m);
            }
        }
        "cancel" => {
            if let Some(m) = open.remove(key) {
                return Next::Cancel(m);
            }
        }
        _ => {}
    }
    match open.get(key) {
        Some(m) => Next::Answer(json!({ "type": 7, "data": m.render(key, rules) })),
        None => Next::Answer(over("This menu is over. Send the command again.")),
    }
}

/// A click in one of the menus, or its window sent (`INTERACTION_CREATE`).
pub async fn on_click(rt: Arc<Runtime>, d: Arc<Discord>, v: Value) {
    let id = v["data"]["custom_id"].as_str().unwrap_or("");
    let mut parts = id.split(':');
    let (Some(PREFIX), Some(key), Some(what)) = (parts.next(), parts.next(), parts.next()) else { return };
    match click(&v, key, what, rules(&rt.st)) {
        Next::Answer(a) => {
            d.answer(&v, &a).await;
        }
        Next::Cancel(m) => {
            // 6: got it, nothing to show
            d.answer(&v, &json!({ "type": 6 })).await;
            d.delete(&v["message"]).await;
            unseen(&d, &m.e).await;
        }
        Next::Upload(mut m) => {
            d.answer(&v, &over("[charging my lazor] downloading")).await;
            // (the bot may have logged in anew since)
            m.e.client = Client::Discord(d);
            parser::from_menu(rt, m.e, v["message"].clone(), m.links, m.rating, m.tags).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules { rating_required: true, min_tags: 2, nsfl: false, bare_tags: true };

    fn menu(who: &str) -> Menu {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let d = Discord::new(&json!({ "token": "t" }), tx.into());
        let e = d.message(&json!({ "id": "5", "channel_id": "50", "author": { "id": who, "username": "al" } })).unwrap();
        Menu { e, links: vec!["https://x.y/z".into()], rating: None, tags: vec![] }
    }

    fn by(who: &str, data: Value) -> Value {
        json!({ "member": { "user": { "id": who } }, "data": data })
    }

    #[test]
    fn a_menu_is_filled_in() {
        OPEN.lock().insert("k1".into(), menu("42"));
        let answer = |v: Value, what: &str| match click(&v, "k1", what, RULES) {
            Next::Answer(a) => a,
            _ => panic!("no answer to {what}"),
        };
        let ready = |a: &Value| a["data"]["components"][1]["components"][1]["disabled"] == false;

        // someone else: told so alone, nothing changes
        let a = answer(by("43", json!({})), "sfw");
        assert_eq!((&a["type"], &a["data"]["flags"]), (&json!(4), &json!(64)));

        let a = answer(by("42", json!({})), "nsfw");
        assert_eq!(a["type"], 7);
        assert!(a["data"]["content"].as_str().unwrap().contains("NSFW") && !ready(&a), "{a}");
        let buttons = &a["data"]["components"][0]["components"];
        assert_eq!((&buttons[0]["style"], &buttons[1]["style"], buttons.as_array().unwrap().len()), (&json!(2), &json!(4), 2));

        // too early
        assert!(matches!(click(&by("42", json!({})), "k1", "go", RULES), Next::Answer(_)));

        // what is typed in the window becomes the tags; it has them when it is opened again
        let w = answer(by("42", json!({})), "type");
        assert_eq!((&w["type"], &w["data"]["components"][0]["component"]["value"]), (&json!(9), &json!("")));
        let sent = json!({ "components": [{ "type": 18, "component": { "type": 4, "custom_id": "tags", "value": "dogs, big city,\n sfw, dogs" } }] });
        let a = answer(by("42", sent), "typed");
        assert!(a["data"]["content"].as_str().unwrap().ends_with("dogs, big city") && ready(&a), "{a}");

        assert_eq!(answer(by("42", json!({})), "type")["data"]["components"][0]["component"]["value"], "dogs, big city");

        let Next::Upload(m) = click(&by("42", json!({})), "k1", "go", RULES) else { panic!("no upload") };
        assert_eq!((m.rating, m.tags.join("|").as_str()), (Some(Rating::Nsfw), "dogs|big city"));
        // a second click finds nothing to upload again
        assert_eq!(answer(by("42", json!({})), "go")["data"]["components"], json!([]));
    }

    #[test]
    fn fits_discords_limits() {
        let mut m = menu("42");
        m.tags = (0..900).map(|i| format!("tag number {i}")).collect();
        let body = m.render("0123456789abcdef", Rules { nsfl: true, ..RULES });
        assert!(body["content"].as_str().unwrap().encode_utf16().count() <= 2000);
        assert!(m.window("k")["data"]["components"][0]["component"]["value"].as_str().unwrap().encode_utf16().count() <= MAX_TYPED);
    }

    #[test]
    fn an_optional_rating_can_be_taken_back() {
        let free = Rules { rating_required: false, min_tags: 0, ..RULES };
        let mut m = menu("42");
        assert_eq!(m.render("k", free)["components"][1]["components"][1]["disabled"], false);
        m.rate(Rating::Sfw, free);
        m.rate(Rating::Sfw, free);
        assert_eq!(m.rating, None);
        m.rate(Rating::Sfw, RULES);
        m.rate(Rating::Sfw, RULES);
        assert_eq!(m.rating, Some(Rating::Sfw));
    }
}
