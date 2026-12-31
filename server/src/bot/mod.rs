//! Chat bots (IRC, Telegram, Matrix, Discord) — native replacement for the `cuffeo` package plus the
//! bot runtime of `src/index.mjs` (`self._trigger`, event registration), `src/inc/events/*` and
//! `src/inc/trigger/*`.
//!
//! Layout:
//! * `irc.rs`, `telegram.rs`, `matrix.rs` — protocol clients (`cuffeo/src/clients/*`), and `discord.rs`.
//!   Each client runs its own reconnect loop with backoff and never blocks or crashes the web server.
//! * `config.rs` — the bots' settings, set at /admin/chatbots; [`sync`] makes the running bots follow
//!   them without a restart of the server.
//! * `net.rs` (TCP/TLS for IRC and Discord's gateway).
//! * `events.rs` — `src/inc/events/*` (message dispatch, CTCP, logging).
//! * `triggers.rs` — `src/inc/trigger/*` except the link parser; `parser.rs` — `trigger/parser.mjs`.
//! * `pipeline.rs` — the parts of the upload pipeline (`queue.mjs`, `lib_delete.mjs`, …) the
//!   triggers need; the heavy ones are `TODO(port)` stubs until `port/uploads` lands.
//!
//! [`BotHandle`] is the interface the web side uses (`st.bot.send(..)`, `st.bot.announce(..)`).

pub mod card;
pub mod card_tg;
pub mod config;
pub mod discord;
pub mod events;
pub mod irc;
pub mod matrix;
pub mod menu;
pub mod net;
pub mod parser;
pub mod pipeline;
pub mod telegram;
pub mod triggers;

use crate::config::Config;
use crate::state::AppState;
use parking_lot::RwLock;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Client type (`clients[].type` in the settings, `e.type` in the old triggers).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Irc,
    Tg,
    Matrix,
    Discord,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Irc => "irc",
            Kind::Tg => "tg",
            Kind::Matrix => "matrix",
            Kind::Discord => "discord",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "irc" => Some(Kind::Irc),
            "tg" => Some(Kind::Tg),
            "matrix" => Some(Kind::Matrix),
            "discord" => Some(Kind::Discord),
            _ => None,
        }
    }

    /// Default `clients` of a trigger (every network).
    pub const ALL: &'static [Kind] = &[Kind::Irc, Kind::Tg, Kind::Matrix, Kind::Discord];
}

/// `e.user` of the old message objects.
#[derive(Clone, Debug, Default, Serialize)]
pub struct User {
    /// Used for admin matching (`cfg.admins[].prefix`), e.g. `nick!user@host@network`,
    /// `username!123@Telegram`, `@a:b!@a:b`, `username!123@Discord`.
    pub prefix: String,
    pub nick: String,
    pub username: Option<String>,
    /// IRC services account / Telegram or Discord numeric id / Matrix id.
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

/// Message delivery mode (`msgmodes` of the IRC client; the other clients map them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Action,
    Notice,
}

/// A running protocol client.
#[derive(Clone)]
pub enum Client {
    Irc(Arc<irc::Irc>),
    Tg(Arc<telegram::Telegram>),
    Matrix(Arc<matrix::Matrix>),
    Discord(Arc<discord::Discord>),
}

impl Client {
    pub fn kind(&self) -> Kind {
        match self {
            Client::Irc(_) => Kind::Irc,
            Client::Tg(_) => Kind::Tg,
            Client::Matrix(_) => Kind::Matrix,
            Client::Discord(_) => Kind::Discord,
        }
    }

    fn is(&self, other: &Client) -> bool {
        match (self, other) {
            (Client::Irc(a), Client::Irc(b)) => Arc::ptr_eq(a, b),
            (Client::Tg(a), Client::Tg(b)) => Arc::ptr_eq(a, b),
            (Client::Matrix(a), Client::Matrix(b)) => Arc::ptr_eq(a, b),
            (Client::Discord(a), Client::Discord(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Network name (`clients[].network` for IRC, fixed names for the others).
    pub fn network(&self) -> String {
        match self {
            Client::Irc(c) => c.network.clone(),
            Client::Tg(_) => "Telegram".into(),
            Client::Matrix(_) => "Matrix".into(),
            Client::Discord(_) => "Discord".into(),
        }
    }

    /// Where the bot can write, as far as it knows: channels, rooms or chats (target, name).
    pub fn targets(&self) -> Vec<(String, String)> {
        match self {
            Client::Irc(c) => c.joined().into_iter().map(|n| (n.clone(), n)).collect(),
            Client::Tg(c) => c.chats(),
            Client::Matrix(c) => c.joined(),
            Client::Discord(c) => c.targets(),
        }
    }

    /// Sends a message an admin wrote, and says why when it didn't arrive.
    pub async fn say(&self, target: &str, text: &str) -> Result<(), String> {
        match self {
            Client::Irc(c) => c.say(target, text).await,
            Client::Tg(c) => c.say(target, text).await,
            Client::Matrix(c) => c.say(target, text).await,
            Client::Discord(c) => c.say(target, text).await,
        }
    }

    /// `client.sendmsg(mode, recipient, msg)` — errors are reported through the event channel.
    pub async fn sendmsg(&self, mode: Mode, target: &str, msg: &str) {
        match self {
            Client::Irc(c) => c.sendmsg(mode, target, msg),
            Client::Tg(c) => {
                c.send(target, msg, None, &json!({})).await;
            }
            Client::Matrix(c) => c.sendmsg(target, msg).await,
            Client::Discord(c) => {
                c.send(target, msg, None).await;
            }
        }
    }
}

/// Matrix: the event a message replies to (`e.replyTo`).
#[derive(Clone, Debug, Default, Serialize)]
pub struct ReplyTo {
    pub sender: String,
    pub message: Option<String>,
    pub url: Option<String>,
    #[serde(rename = "mxcUrl")]
    pub mxc_url: Option<String>,
    #[serde(rename = "type")]
    pub msgtype: Option<String>,
    pub filename: Option<String>,
    pub mimetype: Option<String>,
}

/// An incoming chat message (the object built by `client.reply(tmp)` in cuffeo, plus
/// `cmd`/`args` added by `events/message.mjs`).
#[derive(Clone)]
pub struct Message {
    pub kind: Kind,
    pub network: String,
    pub channel: String,
    pub channelid: String,
    pub user: User,
    pub message: String,
    pub time: i64,
    /// Telegram: URL of an attached file (`e.media`).
    pub media: Option<String>,
    pub reply_to: Option<ReplyTo>,
    /// Raw protocol data (Telegram or Discord message object, Matrix event, IRC `{prefix, command, params}`).
    pub raw: Value,
    /// Where replies go (channel / chat id / room id; the sender for IRC private messages).
    pub target: String,
    pub client: Client,
    pub cmd: String,
    pub args: Vec<String>,
}

impl Message {
    /// IRC: the services account the sender is identified to right now (fresh WHOIS: user mode +r
    /// / logged in), else `None`. Always `None` on the other networks, which authenticate senders.
    pub async fn irc_identified(&self) -> Option<String> {
        match &self.client {
            Client::Irc(c) => c.verify(&self.user.nick).await,
            _ => None,
        }
    }

    /// IRC: the bot's current nick (for `/msg <nick> ...` hints).
    pub fn irc_bot_nick(&self) -> String {
        match &self.client {
            Client::Irc(c) => c.nick(),
            _ => String::new(),
        }
    }

    /// IRC: a private message to the bot, not one in a channel.
    pub fn irc_private(&self) -> bool {
        self.kind == Kind::Irc && !self.channel.starts_with(['#', '&', '+', '!'])
    }

    /// `e.reply(msg)`. Telegram and Discord return the sent message.
    pub async fn reply(&self, text: &str) -> Option<Value> {
        self.reply_opts(text, json!({})).await
    }

    /// `e.reply(msg, opt)` — `opt` is merged into the Telegram sendMessage body; ignored elsewhere.
    pub async fn reply_opts(&self, text: &str, opts: Value) -> Option<Value> {
        match &self.client {
            Client::Irc(c) => {
                c.sendmsg(Mode::Normal, &self.target, text);
                None
            }
            Client::Tg(c) => c.send(&self.target, text, self.raw["message_id"].as_i64(), &opts).await,
            Client::Matrix(c) => {
                c.send(&self.target, &matrix::Outgoing::Text(matrix::format(text)), "text").await;
                None
            }
            Client::Discord(c) => c.send(&self.target, text, self.raw["id"].as_str()).await,
        }
    }

    /// `e.reply({ body, formatted_body })` — HTML for Matrix, plain body everywhere else.
    pub async fn reply_rich(&self, body: &str, html: &str) {
        match &self.client {
            Client::Matrix(c) => c.send(&self.target, &matrix::Outgoing::Rich { body: body.into(), html: html.into() }, "text").await,
            _ => {
                self.reply(body).await;
            }
        }
    }

    pub async fn reply_action(&self, text: &str) {
        match &self.client {
            Client::Irc(c) => c.sendmsg(Mode::Action, &self.target, text),
            Client::Tg(c) => {
                c.send(&self.target, &format!("Uwe {text}"), self.raw["message_id"].as_i64(), &json!({})).await;
            }
            Client::Matrix(c) => c.send(&self.target, &matrix::Outgoing::Text(matrix::format(text)), "emote").await,
            Client::Discord(_) => {
                self.reply(&format!("[i]{text}[/i]")).await;
            }
        }
    }

    pub async fn reply_notice(&self, text: &str) {
        match &self.client {
            Client::Irc(c) => c.sendmsg(Mode::Notice, &self.target, text),
            Client::Matrix(c) => c.send(&self.target, &matrix::Outgoing::Text(matrix::format(text)), "notice").await,
            _ => {
                self.reply(text).await;
            }
        }
    }

    /// IRC: `e.write(rawLine)`.
    pub fn write(&self, line: &str) {
        if let Client::Irc(c) = &self.client {
            c.send(line);
        }
    }

    /// Changes a message [`Message::reply`] returned (Telegram, Discord); false on networks that
    /// can't.
    pub async fn edit_reply(&self, sent: &Value, text: &str) -> bool {
        match &self.client {
            Client::Tg(c) if sent["message_id"].is_i64() => {
                c.edit_message_text(&sent["chat"]["id"], sent["message_id"].as_i64().unwrap_or(0), text, &json!({})).await;
                true
            }
            Client::Discord(c) => {
                c.edit(sent, text).await;
                true
            }
            _ => false,
        }
    }

    /// Deletes a message [`Message::reply`] returned (Telegram, Discord).
    pub async fn delete_reply(&self, sent: &Value) {
        match &self.client {
            Client::Tg(c) => c.delete_message(&sent["chat"]["id"], sent["message_id"].as_i64().unwrap_or(0)).await,
            Client::Discord(c) => c.delete(sent).await,
            _ => {}
        }
    }

    /// Discord: written in a server, where others read it, not in a direct message.
    pub fn discord_public(&self) -> bool {
        self.kind == Kind::Discord && self.raw["guild_id"].is_string()
    }

    /// The client's user cache entry for a nick (`e.self.user.get(nick)`), as JSON.
    pub fn cached_user(&self, name: &str) -> Option<Value> {
        match &self.client {
            Client::Irc(c) => c.cached_user(name),
            Client::Tg(c) => c.cached_user(name),
            Client::Matrix(_) => None,
            Client::Discord(c) => c.cached_user(name),
        }
    }
}

/// Events emitted by the clients (`client.emit("data", [type, data])`).
pub enum Event {
    Message(Message),
    /// Discord: a click on one of the bot's buttons
    Click(Arc<discord::Discord>, Value),
    /// Telegram: a tap on one of the bot's buttons
    Tap(Arc<telegram::Telegram>, Value),
    CtcpVersion(Message),
    CtcpPing(Message),
    Error(String),
    Info(String),
    Debug(String),
    Motd(String),
    Connected(String),
    Notice(String),
    Ready(String),
}

/// How a bot is doing, for /admin/chatbots.
#[derive(Clone, Debug, Default)]
struct Status {
    online: bool,
    /// why it isn't connected, or what went wrong while connecting
    problem: Option<String>,
}

/// A client's way to the event dispatcher; what it reports about its connection is remembered.
#[derive(Clone)]
pub struct Emitter {
    tx: mpsc::UnboundedSender<Event>,
    status: Arc<parking_lot::Mutex<Status>>,
}

impl From<mpsc::UnboundedSender<Event>> for Emitter {
    fn from(tx: mpsc::UnboundedSender<Event>) -> Emitter {
        Emitter { tx, status: Default::default() }
    }
}

impl Emitter {
    pub fn send(&self, ev: Event) {
        if matches!(ev, Event::Connected(_) | Event::Ready(_)) {
            self.status.lock().online = true;
        }
        let _ = self.tx.send(ev);
    }

    /// A new connection is being made: what was wrong with the last one no longer counts.
    pub fn connecting(&self) {
        *self.status.lock() = Status::default();
    }

    /// The connection is gone or couldn't be made.
    pub fn offline(&self, why: String) {
        *self.status.lock() = Status { online: false, problem: Some(why) };
    }

    /// Connected again after [`Emitter::offline`] (Matrix goes on where it was, without a new start).
    pub fn back(&self) {
        let mut s = self.status.lock();
        if !s.online {
            *s = Status { online: true, problem: None };
        }
    }

    /// Something that doesn't end the connection but has to be fixed (a login the server refused).
    pub fn problem(&self, what: String) {
        self.status.lock().problem = Some(what);
    }
}

/// `user_alias.alias` of a linked IRC account: the services account and the network
/// (`clients[].network`), as accounts of different networks are different people.
pub fn irc_alias(account: &str, network: &str) -> String {
    format!("{account}@{network}")
}

/// `getLevel(user)` from `src/inc/admin.mjs`: `(level, verified)` by exact prefix match against
/// `cfg.admins`.
pub fn get_level(cfg: &Config, user: &User) -> (i64, bool) {
    if user.prefix.is_empty() {
        return (0, false);
    }
    if let Some(admins) = cfg.get("admins").as_array() {
        if let Some(a) = admins.iter().find(|a| a["prefix"].as_str() == Some(user.prefix.as_str())) {
            return (crate::config::as_int(&a["level"]).unwrap_or(0), true);
        }
    }
    (0, false)
}

/// The address of an item someone uploaded again, for a chat others read: public items only.
pub async fn repost_url(st: &AppState, id: i64) -> String {
    match crate::f0cklib::openable_id(st, None, id).await {
        Ok(Some(id)) => item_url(st, id).await,
        _ => "not public".into(),
    }
}

/// Public link to an item as the site itself links it: `<main.url.full>/<slug>` when item slugs are
/// enabled (`enable_item_slugs`) and the item has one, else `<main.url.full>/<id>`. Used for every
/// link the bot posts (replies, upload notices, webhooks).
pub async fn item_url(st: &AppState, id: i64) -> String {
    let cfg = st.cfg();
    let path = if crate::settings::enable_item_slugs(&cfg) {
        crate::sql!("SELECT slug FROM items WHERE id = ", id as i32, " LIMIT 1")
            .fetch_scalar::<String, _>(&st.db)
            .await
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    format!("{}/{}", cfg.url_full(), path.unwrap_or_else(|| id.to_string()))
}

/// Longest title the bot prints, in characters (the site allows 500).
const CHAT_TITLE_MAX: usize = 200;

/// An item title as one chat line, or None when there is none: line breaks and other control
/// characters become spaces (a newline would be a second IRC line), runs of whitespace collapse,
/// long titles end in `…`, and `@room` is broken with a zero-width space so an uploader can't make
/// the bot ping a whole Matrix room.
pub fn chat_title(title: Option<&str>) -> Option<String> {
    let flat = title?.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    let mut out: String = flat.chars().take(CHAT_TITLE_MAX).collect();
    // `out` is a prefix of `flat`, so a shorter byte length means it was cut
    if out.len() < flat.len() {
        out.push('…');
    }
    static ROOM: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?i)@(room)").unwrap());
    Some(ROOM.replace_all(&out, "@\u{200B}${1}").into_owned())
}

/// An item's title from the database, ready for chat (see [`chat_title`]).
pub async fn item_title(st: &AppState, id: i64) -> Option<String> {
    let t = crate::sql!("SELECT title FROM items WHERE id = ", id as i32, " LIMIT 1").fetch_scalar::<String, _>(&st.db).await.ok().flatten();
    chat_title(t.as_deref())
}

/// The bot's new-upload notice: `<who> uploaded a new <what> <link>`, plus ` - title: <title>` when
/// the item has one.
pub async fn upload_notice(st: &AppState, who: &str, what: &str, id: i64) -> String {
    let msg = format!("{who} uploaded a new {what} {}", item_url(st, id).await);
    match item_title(st, id).await {
        Some(t) => format!("{msg} - title: {t}"),
        None => msg,
    }
}

/// Exponential reconnect backoff: 5 s, 10 s, … capped at 5 minutes.
pub(crate) struct Backoff(u32);

impl Backoff {
    pub fn new() -> Backoff {
        Backoff(0)
    }
    pub fn reset(&mut self) {
        self.0 = 0;
    }
    pub fn next(&mut self) -> Duration {
        let secs = (5u64 << self.0.min(6)).min(300);
        self.0 = self.0.saturating_add(1);
        Duration::from_secs(secs)
    }
}

/// A bot of the settings that is running here.
struct Running {
    id: Value,
    /// what it was started with ([`config::connection`])
    conf: Value,
    client: Client,
    events: Emitter,
    task: tokio::task::AbortHandle,
}

impl Running {
    fn stop(self) {
        match &self.client {
            Client::Irc(c) => c.quit(),
            // its task ends by itself, after the goodbye
            Client::Discord(c) => c.quit(),
            _ => {}
        }
        if self.client.kind() != Kind::Discord {
            self.task.abort();
        }
        tracing::info!("[BOT] stopped {} client ({})", self.client.kind().as_str(), self.client.network());
    }
}

/// Handle used by routes to push messages to chat networks.
#[derive(Clone, Default)]
pub struct BotHandle {
    clients: Arc<RwLock<Vec<Running>>>,
    /// where the clients report to, once [`start`] ran
    events: Arc<std::sync::OnceLock<mpsc::UnboundedSender<Event>>>,
}

impl BotHandle {
    pub fn new() -> BotHandle {
        BotHandle::default()
    }

    /// First running client of a type.
    pub fn client(&self, kind: Kind) -> Option<Client> {
        self.clients.read().iter().find(|r| r.client.kind() == kind).map(|r| r.client.clone())
    }

    pub fn clients(&self) -> Vec<Client> {
        self.clients.read().iter().map(|r| r.client.clone()).collect()
    }

    /// Does the bot a message came to take uploads from linked accounts only? As it is set now, not
    /// when the bot started.
    pub fn needs_link(&self, cfg: &Config, client: &Client) -> bool {
        self.settings(cfg, client).is_none_or(config::needs_link)
    }

    /// Discord and Telegram: does the bot ask for a missing rating and tags with a menu ([`menu`])?
    pub fn asks(&self, cfg: &Config, client: &Client) -> bool {
        matches!(client.kind(), Kind::Discord | Kind::Tg) && self.settings(cfg, client).is_none_or(|c| config::on_unless_off(c, config::MENU))
    }

    /// Do uploads without an account show the sender's display name (else the username)?
    pub fn display_names(&self, cfg: &Config, client: &Client) -> bool {
        self.settings(cfg, client).is_some_and(config::display_names)
    }

    /// The word that uploads with this bot: its own, else the one for all bots.
    pub fn trigger(&self, cfg: &Config, client: &Client) -> String {
        let own = self.settings(cfg, client).and_then(|c| c[config::TRIGGER].as_str()).map(str::trim).filter(|w| !w.is_empty());
        own.map_or_else(|| parser::trigger_word(cfg), str::to_string)
    }

    /// A running bot's entry of the settings, as it is now.
    fn settings<'a>(&self, cfg: &'a Config, client: &Client) -> Option<&'a Value> {
        let id = self.clients.read().iter().find(|r| r.client.is(client)).map(|r| r.id.clone())?;
        cfg.get(config::CLIENTS).as_array()?.iter().find(|c| c["id"] == id)
    }

    /// The running bot of an entry of the settings, once it is connected.
    pub fn online(&self, id: &str) -> Option<Client> {
        self.clients.read().iter().find(|r| r.id == id && r.events.status.lock().online).map(|r| r.client.clone())
    }

    /// Send a plain-text message to a channel/room on the given network
    /// (`"matrix"`, `"tg"`, `"irc"`, `"discord"`, or an IRC network name). Errors are logged, never returned.
    pub async fn send(&self, network: &str, target: &str, message: &str) {
        let client = {
            let clients = self.clients();
            clients.iter().find(|c| c.kind().as_str() == network).or_else(|| clients.iter().find(|c| c.network().eq_ignore_ascii_case(network))).cloned()
        };
        match client {
            // like matrixClient.send(room, msg) in the web routes (no DM handling)
            Some(Client::Matrix(m)) => m.send(target, &matrix::Outgoing::Text(message.to_string()), "text").await,
            Some(c) => c.sendmsg(Mode::Normal, target, message).await,
            None => tracing::info!("[BOT] ({network} not connected) {target}: {message}"),
        }
    }

    /// Announces a new public upload: in the notice room of Matrix, the notice channel of Discord
    /// (`notification_channel_id`) and through Discord's webhook, where they are set.
    pub async fn announce(&self, st: &AppState, message: &str) {
        let cfg = st.cfg();
        for kind in [Kind::Matrix, Kind::Discord] {
            let client = cfg.client(kind.as_str()).filter(|_| kind != Kind::Discord || cfg.discord_bot());
            if let Some(ch) = client.and_then(|c| c["notification_channel_id"].as_str()).filter(|c| !c.is_empty()) {
                self.send(kind.as_str(), ch, message).await;
            }
        }
        if let Some(hook) = cfg.discord_webhook() {
            discord::webhook(&st.http, hook, message).await;
        }
    }
}

/// Starts the event dispatcher and every bot that is switched on. Returns immediately; connecting
/// happens in background tasks with reconnect/backoff.
pub fn start(st: &AppState) {
    let (tx, rx) = mpsc::unbounded_channel::<Event>();
    if st.bot.events.set(tx).is_err() {
        return;
    }
    let rt = Arc::new(events::Runtime::new(st.clone()));
    for t in rt.triggers.iter() {
        tracing::debug!("[BOT] registering trigger > {}", t.name);
    }
    tokio::spawn(rt.dispatch(rx));
    sync(st);
    if st.bot.clients.read().is_empty() {
        tracing::info!("[BOT] no chat clients enabled");
    }
}

/// A replaced bot's connection gets this long to close before the new one is made: an IRC server
/// would still have the nick, Telegram the old poll.
const RESTART_PAUSE: Duration = Duration::from_secs(2);

/// Makes the running bots follow the settings (after every change, here or in another process):
/// those switched off or removed stop, new ones start, one whose connection changed starts again,
/// the others keep running. Does nothing before [`start`].
pub fn sync(st: &AppState) {
    let Some(tx) = st.bot.events.get() else { return };
    let mut running = st.bot.clients.write();
    let mut old: Vec<Running> = std::mem::take(&mut *running);
    // in the settings' order: `send` and `client` take the first of a kind
    let kept: Vec<(Kind, Value, Option<Running>)> = config::wanted(&st.cfg())
        .into_iter()
        .map(|(kind, c)| {
            let conf = config::connection(&c);
            let at = old.iter().position(|r| r.conf == conf);
            (kind, conf, at.map(|i| old.remove(i)))
        })
        .collect();
    let stopped: Vec<Value> = old.iter().map(|r| r.id.clone()).collect();
    old.into_iter().for_each(Running::stop);
    for (kind, conf, up) in kept {
        running.push(up.unwrap_or_else(|| {
            let pause = if stopped.contains(&conf["id"]) { RESTART_PAUSE } else { Duration::ZERO };
            run(st, kind, conf, tx.clone().into(), pause)
        }));
    }
}

fn run(st: &AppState, kind: Kind, conf: Value, events: Emitter, pause: Duration) -> Running {
    let (client, task) = match kind {
        Kind::Irc => {
            let c = irc::Irc::new(&conf, events.clone());
            (Client::Irc(c.clone()), tokio::spawn(async move { (tokio::time::sleep(pause).await, c.run().await).1 }))
        }
        Kind::Tg => {
            let c = telegram::Telegram::new(&conf, st.http.clone(), events.clone());
            (Client::Tg(c.clone()), tokio::spawn(async move { (tokio::time::sleep(pause).await, c.run().await).1 }))
        }
        Kind::Matrix => {
            let c = matrix::Matrix::new(&conf, events.clone());
            (Client::Matrix(c.clone()), tokio::spawn(async move { (tokio::time::sleep(pause).await, c.run().await).1 }))
        }
        Kind::Discord => {
            let c = discord::Discord::new(&conf, events.clone());
            (Client::Discord(c.clone()), tokio::spawn(async move { (tokio::time::sleep(pause).await, c.run().await).1 }))
        }
    };
    tracing::info!("[BOT] starting {} client ({})", kind.as_str(), client.network());
    Running { id: conf["id"].clone(), conf, client, events, task: task.abort_handle() }
}

/// How a bot of the settings is doing in this process: `state` (off, connecting, online, warning,
/// error) and `text`.
pub fn status(st: &AppState, c: &Value) -> Value {
    let say = |state: &str, text: String| json!({ "state": state, "text": text });
    if !crate::config::truthy(&c["enabled"]) {
        return say("off", "Off".into());
    }
    if c["type"] == "discord" && !config::connects(c) {
        return say("online", "On (webhook only, no bot)".into());
    }
    let running = st.bot.clients.read();
    let Some(r) = running.iter().find(|r| r.id == c["id"]) else { return say("off", "Not running on this server".into()) };
    let s = r.events.status.lock().clone();
    if !s.online {
        return match s.problem {
            Some(why) => say("error", format!("Not connected: {why}")),
            None => say("connecting", "Connecting".into()),
        };
    }
    let who = match &r.client {
        Client::Irc(c) => match c.joined() {
            ch if ch.is_empty() => c.nick(),
            ch => format!("{} in {}", c.nick(), ch.join(", ")),
        },
        Client::Tg(c) => format!("@{}", c.me()["username"].as_str().unwrap_or("")),
        Client::Matrix(c) => c.user_id(),
        Client::Discord(c) => match c.servers() {
            0 => return say("warning", format!("Connected as {}, but it is in no server yet. Add it with {}", c.name(), c.invite_url())),
            1 => format!("{} in 1 server", c.name()),
            n => format!("{} in {n} servers", c.name()),
        },
    };
    match s.problem {
        Some(what) => say("warning", format!("Connected as {who}, but: {what}")),
        None => say("online", format!("Connected as {who}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn chat_title_is_one_safe_line() {
        assert_eq!(chat_title(None), None);
        assert_eq!(chat_title(Some(" \n\t ")), None);
        assert_eq!(chat_title(Some("  cat\r\nPRIVMSG #x :hi\u{0}  dog ")).as_deref(), Some("cat PRIVMSG #x :hi dog"));
        assert_eq!(chat_title(Some("hey @room and @ROOM")).as_deref(), Some("hey @\u{200B}room and @\u{200B}ROOM"));
        let long = "ä".repeat(CHAT_TITLE_MAX + 5);
        let t = chat_title(Some(&long)).unwrap();
        assert_eq!(t.chars().count(), CHAT_TITLE_MAX + 1);
        assert!(t.ends_with('…'));
        assert_eq!(chat_title(Some(&"x".repeat(CHAT_TITLE_MAX))).unwrap().chars().count(), CHAT_TITLE_MAX);
    }

    pub(crate) fn test_cfg(raw: Value) -> Config {
        let p = std::path::PathBuf::from("/tmp/f0ckm-test");
        let paths = crate::config::Paths {
            a: p.clone(),
            b: p.clone(),
            c: p.clone(),
            t: p.clone(),
            ca: p.clone(),
            s: p.clone(),
            emojis: p.clone(),
            koepfe: p.clone(),
            fonts: p.clone(),
            files: p.clone(),
            memes: p.clone(),
            e: p.clone(),
            pending: p.clone(),
            deleted: p.clone(),
            logs: p.clone(),
            tmp: p.clone(),
            import: p.clone(),
        };
        Config { raw, paths, base: p }
    }

    #[test]
    fn backoff_grows_and_caps() {
        let mut b = Backoff::new();
        let v: Vec<u64> = (0..9).map(|_| b.next().as_secs()).collect();
        assert_eq!(v, vec![5, 10, 20, 40, 80, 160, 300, 300, 300]);
        b.reset();
        assert_eq!(b.next().as_secs(), 5);
    }

    #[test]
    fn level_by_prefix() {
        let cfg = test_cfg(json!({"admins": [{"prefix": "a!b@c@net", "level": 100}, {}]}));
        let u = User { prefix: "a!b@c@net".into(), ..Default::default() };
        assert_eq!(get_level(&cfg, &u), (100, true));
        let u = User { prefix: "x!b@c@net".into(), ..Default::default() };
        assert_eq!(get_level(&cfg, &u), (0, false));
        assert_eq!(get_level(&cfg, &User::default()), (0, false));
    }
}
