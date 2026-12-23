//! Discord and Telegram: the menu that asks for what an upload still needs. `<link> !w` gets 👀 and an
//! answer with buttons for the rating, one to type the tags, and "Upload", which works once the
//! site's rules are met. The menu then turns into the outcome (card.rs, card_tg.rs).
//!
//! - Tags are typed in a window on Discord. Telegram has none: the bot asks, and takes the reply.
//! - Switched on or off per bot ([`super::config::MENU`]); a command that already carries a rating
//!   and enough tags uploads right away either way.
//! - Only the person who sent the command can use its menu.
//! - Open menus are kept by the process that holds the bot's connection, the only one the clicks
//!   come to. After a restart, or [`LIFETIME`], one says that it is over.

use super::discord::Discord;
use super::events::Runtime;
use super::parser::{self, Rating, Rules};
use super::telegram::Telegram;
use super::{Client, Message, card, card_tg};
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
/// Most characters typed in the window
const MAX_TYPED: usize = 2000;
/// `custom_id` of everything here: `up:<menu>:<what>`
const PREFIX: &str = "up";
const EPHEMERAL: u64 = 64;
/// Telegram sends the files of an album one by one: how long to wait for the others
const ALBUM: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1500 });
const MAX_ALBUMS: usize = 1000;
const TOO_LATE: &str = "This took too long. Send the command again.";
const OVER: &str = "This menu is over. Send the command again.";
const NOT_YOURS: &str = "Only the person who sent the command can use this.";

static OPEN: Lazy<Mutex<HashMap<String, Menu>>> = Lazy::new(Default::default);
/// Telegram albums a menu was opened for, with the files that came after the first
static ALBUMS: Lazy<Mutex<HashMap<String, Vec<String>>>> = Lazy::new(Default::default);

#[derive(Clone)]
struct Menu {
    /// the message with the command
    e: Message,
    links: Vec<String>,
    rating: Option<Rating>,
    tags: Vec<String>,
    /// Telegram: the menu's own message, and the one that asks for tags
    sent: Value,
    asked: Option<i64>,
}

/// From now on the other files of this album belong to the menu of this one. False when it has a
/// menu already: then these are added to it. (In one step: the files come at the same time.)
pub fn album(group: &str, links: &[String]) -> bool {
    let mut a = ALBUMS.lock();
    if let Some(others) = a.get_mut(group) {
        others.extend_from_slice(links);
        return false;
    }
    if a.len() >= MAX_ALBUMS {
        a.clear();
    }
    a.insert(group.to_string(), vec![]);
    true
}

/// Adds a file of an album to its menu; false when it has none.
pub fn join(group: &str, links: &[String]) -> bool {
    ALBUMS.lock().get_mut(group).map(|a| a.extend_from_slice(links)).is_some()
}

/// Marks a message as seen.
pub async fn seen(e: &Message) {
    react(e, true).await;
}

async fn react(e: &Message, on: bool) {
    match &e.client {
        Client::Discord(d) => {
            if let Some(id) = e.raw["id"].as_str() {
                d.react(&e.channelid, id, EYES, on).await;
            }
        }
        Client::Tg(t) => {
            if let Some(id) = e.raw["message_id"].as_i64() {
                t.react(&e.channelid, id, on.then_some(EYES)).await;
            }
        }
        _ => {}
    }
}

fn rules(st: &AppState) -> Rules {
    Rules::from_site(&st.cfg(), st.settings.min_tags(), true)
}

/// Answers the command with a menu, filled in with what it already said.
pub async fn open(st: &AppState, e: &Message, links: Vec<String>, rating: Option<Rating>, tags: Vec<String>) {
    let key = crate::util::random_hex(8);
    let mut menu = Menu { e: e.clone(), links, rating, tags, sent: Value::Null, asked: None };
    if e.raw["media_group_id"].is_string() {
        tokio::time::sleep(ALBUM).await;
        menu.whole_album();
    }
    let shown = menu.clone();
    {
        let mut open = OPEN.lock();
        if open.len() >= MAX_OPEN {
            let any = open.keys().next().cloned();
            any.and_then(|k| open.remove(&k));
        }
        // before it is sent: a click can't come too early
        open.insert(key.clone(), menu);
    }
    let sent = match &e.client {
        Client::Discord(d) => d.send_with(&e.channelid, shown.render(&key, rules(st)), e.raw["id"].as_str()).await,
        Client::Tg(t) => t.send_card(&e.channelid, e.raw["message_id"].as_i64(), shown.render_tg(&key, rules(st))).await,
        _ => None,
    };
    let Some(sent) = sent else {
        OPEN.lock().remove(&key);
        return;
    };
    if let Some(m) = OPEN.lock().get_mut(&key) {
        m.sent = sent.clone();
    }
    tokio::spawn(async move {
        tokio::time::sleep(LIFETIME).await;
        let over = OPEN.lock().remove(&key);
        if let Some(m) = over {
            match &m.e.client {
                Client::Discord(d) => {
                    d.edit_with(&sent, &card::closed(TOO_LATE), None).await;
                }
                Client::Tg(t) => {
                    t.edit_card(&sent, card_tg::closed(TOO_LATE)).await;
                    m.stop_asking(t).await;
                }
                _ => {}
            }
            react(&m.e, false).await;
        }
    });
}

/// The menu's message becomes this.
fn becomes(card: Value) -> Value {
    json!({ "type": 7, "data": card })
}

fn over() -> Value {
    becomes(card::closed(OVER))
}

impl Menu {
    fn render(&self, key: &str, rules: Rules) -> Value {
        let source = card::Source::of(&self.links);
        card::menu(|what| format!("{PREFIX}:{key}:{what}"), &source, self.rating, &self.tags, rules)
    }

    fn render_tg(&self, key: &str, rules: Rules) -> Value {
        let source = card::Source::of(&self.links);
        card_tg::menu(|what| format!("{PREFIX}:{key}:{what}"), &source, self.rating, &self.tags, rules)
    }

    /// Takes in what came of its album meanwhile.
    fn whole_album(&mut self) {
        if let Some(a) = self.e.raw["media_group_id"].as_str().and_then(|g| ALBUMS.lock().get_mut(g).map(std::mem::take)) {
            self.links.extend(a);
        }
    }

    async fn stop_asking(&self, t: &Telegram) {
        if let Some(id) = self.asked {
            t.delete_if_allowed(&self.e.channelid, id).await;
        }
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

    fn set_tags(&mut self, typed: &str) {
        self.tags = parser::tag_list(&typed.replace(['\n', '\r'], ","));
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
    /// changed or not: show it
    Show(Menu),
    /// the tags are to be typed
    Type(Menu),
    NotYours,
    Over,
    Upload(Menu),
    Cancel(Menu),
}

fn act(who: Option<&str>, key: &str, what: &str, typed: &str, rules: Rules) -> Next {
    let mut open = OPEN.lock();
    let Some(m) = open.get_mut(key) else { return Next::Over };
    if who.is_none() || who != m.e.user.account.as_deref() {
        return Next::NotYours;
    }
    match what {
        "sfw" => m.rate(Rating::Sfw, rules),
        "nsfw" => m.rate(Rating::Nsfw, rules),
        "nsfl" if rules.nsfl => m.rate(Rating::Nsfl, rules),
        "type" => return Next::Type(m.clone()),
        "typed" => m.set_tags(typed),
        "go" if rules.met(m.rating, &m.tags) => return open.remove(key).map_or(Next::Over, Next::Upload),
        "cancel" => return open.remove(key).map_or(Next::Over, Next::Cancel),
        _ => {}
    }
    Next::Show(m.clone())
}

/// The menu and button of a `custom_id` / `callback_data`.
fn button(id: &str) -> Option<(&str, &str)> {
    let mut parts = id.split(':');
    (parts.next() == Some(PREFIX)).then(|| Some((parts.next()?, parts.next()?)))?
}

/// A click in one of the menus on Discord, or its window sent (`INTERACTION_CREATE`).
pub async fn on_click(rt: Arc<Runtime>, d: Arc<Discord>, v: Value) {
    let Some((key, what)) = button(v["data"]["custom_id"].as_str().unwrap_or("")) else { return };
    // in a server, in a direct message
    let who = v["member"]["user"]["id"].as_str().or(v["user"]["id"].as_str());
    let rules = rules(&rt.st);
    let answer = match act(who, key, what, typed(&v), rules) {
        Next::Show(m) => becomes(m.render(key, rules)),
        Next::Type(m) => m.window(key),
        Next::NotYours => json!({ "type": 4, "data": { "content": NOT_YOURS, "flags": EPHEMERAL } }),
        Next::Over => over(),
        Next::Cancel(m) => {
            // 6: got it, nothing to show
            d.answer(&v, &json!({ "type": 6 })).await;
            d.delete(&v["message"]).await;
            react(&m.e, false).await;
            return;
        }
        Next::Upload(mut m) => {
            let source = card::Source::of(&m.links);
            d.answer(&v, &becomes(card::working(&source, m.rating))).await;
            // (the bot may have logged in anew since)
            m.e.client = Client::Discord(d);
            parser::from_menu(rt, m.e, v["message"].clone(), source, m.links, m.rating, m.tags).await;
            return;
        }
    };
    d.answer(&v, &answer).await;
}

/// A tap in one of the menus on Telegram (`callback_query`).
pub async fn on_tap(rt: Arc<Runtime>, t: Arc<Telegram>, q: Value) {
    let Some((key, what)) = button(q["data"].as_str().unwrap_or("")) else { return };
    let who = q["from"]["id"].as_i64().map(|i| i.to_string());
    let rules = rules(&rt.st);
    let sent = &q["message"];
    match act(who.as_deref(), key, what, "", rules) {
        Next::Show(m) => {
            let missing = card::missing(m.rating, &m.tags, rules).filter(|_| what == "go");
            t.answer(&q, missing.map(|m| format!("To upload, {m}.")).as_deref()).await;
            t.edit_card(sent, m.render_tg(key, rules)).await;
        }
        Next::Type(m) => {
            t.answer(&q, None).await;
            m.stop_asking(&t).await;
            let asks = t.send_card(&m.e.channelid, m.e.raw["message_id"].as_i64(), card_tg::ask_tags(&m.tags)).await;
            if let (Some(a), Some(m)) = (asks, OPEN.lock().get_mut(key)) {
                m.asked = a["message_id"].as_i64();
            }
        }
        Next::NotYours => t.answer(&q, Some(NOT_YOURS)).await,
        Next::Over => {
            t.answer(&q, Some(OVER)).await;
            t.edit_card(sent, card_tg::closed(OVER)).await;
        }
        Next::Cancel(m) => {
            t.answer(&q, None).await;
            t.delete_message(&sent["chat"]["id"], sent["message_id"].as_i64().unwrap_or(0)).await;
            m.stop_asking(&t).await;
            react(&m.e, false).await;
        }
        Next::Upload(mut m) => {
            m.whole_album();
            let source = card::Source::of(&m.links);
            t.answer(&q, None).await;
            t.edit_card(sent, card_tg::working(&source, 0)).await;
            m.stop_asking(&t).await;
            m.e.client = Client::Tg(t);
            parser::from_menu(rt, m.e, sent.clone(), source, m.links, m.rating, m.tags).await;
        }
    }
}

/// The animation of an upload on Telegram: edits its message until [`Busy::end`].
pub struct Busy {
    /// fire?
    stop: tokio::sync::oneshot::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

/// How long a picture stays at least
const FRAME: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 700 });
/// So many follow each other that fast. After that slower: Telegram takes about one message a second
/// in a chat, 20 a minute in a group, but bears short bursts
const FAST: usize = 6;

impl Busy {
    pub fn start(t: Arc<Telegram>, sent: Value, source: card::Source) -> Busy {
        let slow = if sent["chat"]["type"] == "private" { FRAME * 2 } else { FRAME * 6 };
        let (stop, mut over) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            // too many, or the message was deleted: it stands still
            let show = async |charged: usize| t.try_edit(&sent, card_tg::working(&source, charged)).await.is_ok();
            let mut charged = 0;
            for frame in 1.. {
                let fire = tokio::select! {
                    // (an upload that is gone without a word drops the other end)
                    fire = &mut over => fire.unwrap_or(false),
                    () = tokio::time::sleep(if frame <= FAST { FRAME } else { slow }) => {
                        charged = frame % (card_tg::CHARGE + 1);
                        if !show(charged).await {
                            return;
                        }
                        continue;
                    }
                };
                // the rest of the charge in big steps, then the shot: also seen when it was quick
                if fire {
                    for next in [card_tg::CHARGE / 2, card_tg::CHARGE, card_tg::CHARGE + 1] {
                        if next > charged {
                            tokio::time::sleep(FRAME).await;
                            if !show(next).await {
                                return;
                            }
                        }
                    }
                    tokio::time::sleep(FRAME).await;
                }
                return;
            }
        });
        Busy { stop, task }
    }

    /// Fires if it went well, and waits for that: no edit may come after the outcome.
    pub async fn end(self, fire: bool) {
        let _ = self.stop.send(fire);
        let _ = self.task.await;
    }
}

/// The menu this Telegram message brings the tags for, with them filled in.
fn tags_for(e: &Message) -> Option<(String, Menu, i64)> {
    if e.media.is_some() || e.message.trim().is_empty() || parser::is_forward(e) {
        return None;
    }
    let reply = e.raw["reply_to_message"]["message_id"].as_i64();
    // in a private chat people just write; that isn't a command or a link
    let just_said = reply.is_none() && e.raw["chat"]["type"] == "private" && !e.message.starts_with(['!', '/', '.']) && !e.message.contains("://");
    let mut open = OPEN.lock();
    let (key, m) = open.iter_mut().find(|(_, m)| {
        let same = matches!(m.e.client, Client::Tg(_)) && m.e.channelid == e.channelid && m.e.user.account == e.user.account;
        same && m.asked.is_some() && (m.asked == reply || just_said)
    })?;
    let asked = m.asked.take()?;
    m.set_tags(if e.message.trim() == "-" { "" } else { &e.message });
    Some((key.clone(), m.clone(), asked))
}

/// Takes a Telegram message that answers the question for tags; false when it is another one.
pub async fn on_tags(st: &AppState, e: &Message) -> bool {
    let Client::Tg(t) = &e.client else { return false };
    let Some((key, m, asked)) = tags_for(e) else { return false };
    t.edit_card(&m.sent, m.render_tg(&key, rules(st))).await;
    // the question and the answer have done their part
    t.delete_if_allowed(&e.channelid, asked).await;
    if let Some(id) = e.raw["message_id"].as_i64() {
        t.delete_if_allowed(&e.channelid, id).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules { rating_required: true, min_tags: 2, nsfl: false, bare_tags: true };

    fn menu(who: &str) -> Menu {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let d = Discord::new(&json!({ "token": "t" }), tx.into());
        let e = d.message(&json!({ "id": "5", "channel_id": "50", "author": { "id": who, "username": "al" } })).unwrap();
        Menu { e, links: vec!["https://x.y/z".into()], rating: None, tags: vec![], sent: Value::Null, asked: None }
    }

    fn by(who: &str, data: Value) -> Value {
        json!({ "member": { "user": { "id": who } }, "data": data })
    }

    #[test]
    fn a_menu_is_filled_in() {
        OPEN.lock().insert("k1".into(), menu("42"));
        let click = |v: &Value, what: &str| act(v["member"]["user"]["id"].as_str(), "k1", what, typed(v), RULES);
        let answer = |v: Value, what: &str| match click(&v, what) {
            Next::Show(m) => becomes(m.render("k1", RULES)),
            Next::Type(m) => m.window("k1"),
            _ => panic!("no answer to {what}"),
        };
        let ready = |a: &Value| a["data"].to_string().contains(r#""disabled":false"#);

        // someone else: told so alone, nothing changes
        assert!(matches!(click(&by("43", json!({})), "sfw"), Next::NotYours));
        assert!(matches!(act(None, "k1", "go", "", RULES), Next::NotYours));

        let a = answer(by("42", json!({})), "nsfw");
        assert_eq!(a["type"], 7);
        assert!(a["data"].to_string().contains("✓ NSFW") && !ready(&a), "{a}");
        let buttons = &a["data"]["components"][0]["components"][3]["components"];
        assert_eq!((&buttons[0]["style"], &buttons[1]["style"], buttons.as_array().unwrap().len()), (&json!(2), &json!(4), 2));

        // too early
        assert!(matches!(click(&by("42", json!({})), "go"), Next::Show(_)));

        // what is typed in the window becomes the tags; it has them when it is opened again
        let w = answer(by("42", json!({})), "type");
        assert_eq!((&w["type"], &w["data"]["components"][0]["component"]["value"]), (&json!(9), &json!("")));
        let sent = json!({ "components": [{ "type": 18, "component": { "type": 4, "custom_id": "tags", "value": "dogs, big city,\n sfw, dogs" } }] });
        let a = answer(by("42", sent), "typed");
        assert!(a["data"].to_string().contains("`dogs` `big city`") && ready(&a), "{a}");

        assert_eq!(answer(by("42", json!({})), "type")["data"]["components"][0]["component"]["value"], "dogs, big city");

        let Next::Upload(m) = click(&by("42", json!({})), "go") else { panic!("no upload") };
        assert_eq!((m.rating, m.tags.join("|").as_str()), (Some(Rating::Nsfw), "dogs|big city"));
        // a second click finds nothing to upload again
        assert!(matches!(click(&by("42", json!({})), "go"), Next::Over));
    }

    #[test]
    fn the_window_fits_discords_limits() {
        let mut m = menu("42");
        m.tags = (0..900).map(|i| format!("tag number {i}")).collect();
        assert!(m.window("k")["data"]["components"][0]["component"]["value"].as_str().unwrap().encode_utf16().count() <= MAX_TYPED);
    }

    #[test]
    fn an_optional_rating_can_be_taken_back() {
        let free = Rules { rating_required: false, min_tags: 0, ..RULES };
        let mut m = menu("42");
        assert_eq!(m.render("k", free).to_string().matches(r#""disabled":false"#).count(), 1);
        m.rate(Rating::Sfw, free);
        m.rate(Rating::Sfw, free);
        assert_eq!(m.rating, None);
        m.rate(Rating::Sfw, RULES);
        m.rate(Rating::Sfw, RULES);
        assert_eq!(m.rating, Some(Rating::Sfw));
    }

    #[test]
    fn telegrams_tags_come_as_a_reply() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let t = Telegram::new(&json!({ "token": "t" }), Default::default(), tx.into());
        let said = |who: i64, chat: Value, text: &str, reply: Option<i64>| {
            let mut m = json!({ "message_id": 9, "from": { "id": who, "first_name": "Al" }, "chat": chat, "text": text });
            if let Some(r) = reply {
                m["reply_to_message"] = json!({ "message_id": r });
            }
            t.reply(&m)
        };
        let (group, private) = (json!({ "id": -77001, "type": "group" }), json!({ "id": 77002, "type": "private" }));
        for (k, chat) in [("tg1", &group), ("tg2", &private)] {
            let e = said(77002, chat.clone(), "!w", None);
            OPEN.lock().insert(k.into(), Menu { e, links: vec![], rating: None, tags: vec![], sent: Value::Null, asked: Some(50) });
        }
        // someone else, another message, and what isn't a reply in a group
        for e in [said(1, group.clone(), "a", Some(50)), said(77002, group.clone(), "a", Some(51)), said(77002, group.clone(), "a", None)] {
            assert!(tags_for(&e).is_none());
        }
        let (k, m, asked) = tags_for(&said(77002, group.clone(), "cats, big city\ncats", Some(50))).unwrap();
        assert_eq!((k.as_str(), m.tags.join("|").as_str(), asked), ("tg1", "cats|big city", 50));
        assert!(tags_for(&said(77002, group, "again", Some(50))).is_none(), "asked once, answered once");

        for t in ["!help", "https://x.y/z"] {
            assert!(tags_for(&said(77002, private.clone(), t, None)).is_none());
        }
        let mut forward = said(77002, private.clone(), "funny words", None);
        forward.raw["forward_origin"] = json!({ "type": "user" });
        assert!(tags_for(&forward).is_none());
        assert_eq!(tags_for(&said(77002, private.clone(), "dogs", None)).unwrap().1.tags, ["dogs"]);
        OPEN.lock().get_mut("tg2").unwrap().asked = Some(60);
        assert!(tags_for(&said(77002, private, "-", None)).unwrap().1.tags.is_empty());
    }

    #[test]
    fn an_album_is_one_menu() {
        assert!(!join("g-unknown", &["x".into()]));
        assert!(album("g1", &["https://x.y/z".into()]));
        assert!(join("g1", &["b".into()]) && !album("g1", &["c".into()]));
        let mut m = menu("42");
        m.e.raw["media_group_id"] = json!("g1");
        m.whole_album();
        assert_eq!(m.links, ["https://x.y/z", "b", "c"]);
        m.whole_album();
        assert_eq!(m.links.len(), 3, "each once");
    }
}
