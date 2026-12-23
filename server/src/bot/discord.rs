//! Discord bot: the Gateway (v10, a WebSocket that delivers messages and what servers and channels
//! there are) and the REST API (sending, editing, direct messages).
//!
//! - Only ordinary messages and replies of people are delivered: none of bots or webhooks, none
//!   older than 60 s (a resumed connection replays what was missed).
//! - Reading what people write in servers needs the privileged "Message Content Intent" of the
//!   bot's application; without it Discord refuses the connection and the status says what to do.
//! - Nothing the bot sends pings anyone (`allowed_mentions`).
//! - The upload notices through a webhook ([`webhook`]) work without the bot.

use super::{Backoff, Client, Emitter, Event, Kind, Message, User, net};
use anyhow::{Context, Result, bail};
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};

const API: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = concat!("DiscordBot (https://github.com/licentiapoetica/frust, ", env!("CARGO_PKG_VERSION"), ")");
/// GUILDS, GUILD_MESSAGES, DIRECT_MESSAGES, MESSAGE_CONTENT
const INTENTS: u64 = 1 | 1 << 9 | 1 << 12 | 1 << 15;
/// Add reactions, see channels, write there and in threads, attach files (the cards' previews), read
/// the history (needed for replies)
const PERMISSIONS: u64 = 1 << 6 | 1 << 10 | 1 << 11 | 1 << 15 | 1 << 16 | 1 << 38;
const MAX_AGE_SECS: i64 = 60;
/// Discord's limit of a message, in UTF-16 units
const MAX_LEN: usize = 2000;
/// A longer text is sent as several messages, at most this many
const MAX_PARTS: usize = 5;
const MAX_USERS: usize = 5000;
const MAX_CHATS: usize = 50;
/// Most channels offered in the console
const MAX_TARGETS: usize = 500;
/// A connection that held this long was fine: the next one is made at once.
const STABLE: Duration = Duration::from_secs(60);
/// Wait for what only the bot's owner can change on Discord's side.
const SLOW: Duration = Duration::from_secs(300);
const REST_TIMEOUT: Duration = Duration::from_secs(30);

type Sink = SplitSink<WebSocketStream<net::BoxStream>, Frame>;

#[derive(Default)]
struct Guild {
    name: String,
    channels: HashMap<String, Channel>,
}

#[derive(Clone)]
struct Channel {
    name: String,
    /// a thread's channel, a channel's category
    parent: Option<String>,
    writable: bool,
}

impl Channel {
    fn read(c: &Value) -> Channel {
        Channel {
            name: c["name"].as_str().unwrap_or("").to_string(),
            parent: c["parent_id"].as_str().map(str::to_string),
            // text, voice, announcements, the three kinds of thread, stage
            writable: matches!(c["type"].as_i64(), Some(0 | 2 | 5 | 10 | 11 | 12 | 13)),
        }
    }
}

/// What a dropped connection is taken up again with.
#[derive(Clone)]
struct Session {
    id: String,
    url: String,
}

/// Why a connection ended, and what comes next.
#[derive(Debug, PartialEq)]
enum End {
    /// Resume the session
    Lost(String),
    /// The session is over: log in again
    New(String),
    /// Something has to be changed on Discord's side: try again now and then
    Slow(String, Duration),
    /// Never works with these settings
    Stop(String),
}

pub struct Discord {
    token: String,
    api: String,
    http: reqwest::Client,
    events: Emitter,
    me: Mutex<Value>,
    guilds: Mutex<HashMap<String, Guild>>,
    /// people who wrote, by user name
    users: Mutex<HashMap<String, Value>>,
    /// direct messages since the start (channel, name), the last one first
    chats: Mutex<Vec<(String, String)>>,
    session: Mutex<Option<Session>>,
    seq: Mutex<Option<i64>>,
    /// logged in on the current connection
    ready: AtomicBool,
    sink: tokio::sync::Mutex<Option<Sink>>,
    stop: tokio::sync::Notify,
    this: std::sync::Weak<Discord>,
}

/// `[b]`/`[i]`/`[pre]` → Markdown, `[color]` stripped. A title or name with `[text](address)` in it
/// doesn't become a link that hides where it goes.
pub fn format(msg: &str) -> String {
    use once_cell::sync::Lazy;
    use regex::Regex;
    static C: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)\[color=(.*?)\](.*?)\[/color\]").unwrap());
    let s = C.replace_all(msg, "${2}");
    let s = s.replace("](", "]\\(");
    s.replace("[b]", "**").replace("[/b]", "**").replace("[i]", "*").replace("[/i]", "*").replace("[pre]", "```\n").replace("[/pre]", "\n```")
}

/// A text as messages of at most [`MAX_LEN`], split at line breaks or spaces where there are any.
fn parts(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = text.trim();
    while !rest.is_empty() && out.len() < MAX_PARTS {
        let mut len = 0;
        let end = rest.char_indices().find(|(_, c)| {
            len += c.len_utf16();
            len > MAX_LEN
        });
        let Some((end, _)) = end else {
            out.push(rest.to_string());
            break;
        };
        let head = &rest[..end];
        let cut = head.rfind('\n').or_else(|| head.rfind(' ')).filter(|i| *i > end / 2).unwrap_or(end);
        out.push(rest[..cut].trim_end().to_string());
        rest = rest[cut..].trim_start();
    }
    out
}

/// An id of a channel, server or user.
pub fn is_id(s: &str) -> bool {
    (15..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// A file attached to a message, on Discord's own file server. Its address stops working after a
/// while, so it is never kept as an item's source.
pub fn is_file(link: &str) -> bool {
    let Ok(u) = url::Url::parse(link) else { return false };
    let host = u.host_str().unwrap_or("");
    let ours = u.scheme() == "https" && u.port().is_none() && ["cdn.discordapp.com", "media.discordapp.net"].contains(&host);
    (ours || cfg!(test) && host == "127.0.0.1") && (u.path().starts_with("/attachments/") || u.path().starts_with("/ephemeral-attachments/"))
}

/// The address without its signature, to be shown.
pub fn shown(link: &str) -> String {
    link.split('?').next().unwrap_or("").to_string()
}

/// The message and the messages forwarded in it.
fn bodies(m: &Value) -> impl Iterator<Item = &Value> {
    std::iter::once(m).chain(m["message_snapshots"].as_array().into_iter().flatten().map(|s| &s["message"]))
}

/// The files attached to a message, those of a forwarded one included.
pub fn files(m: &Value) -> Vec<String> {
    bodies(m).flat_map(|b| b["attachments"].as_array().into_iter().flatten()).filter_map(|a| a["url"].as_str()).map(str::to_string).collect()
}

/// A message's text, that of a forwarded one included.
pub fn text(m: &Value) -> String {
    bodies(m).filter_map(|b| b["content"].as_str()).collect::<Vec<_>>().join("\n")
}

/// Ordinary messages of people, written just now.
fn is_deliverable(m: &Value, now: i64) -> bool {
    let sent = m["timestamp"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map_or(0, |t| t.timestamp());
    matches!(m["type"].as_i64(), Some(0 | 19))
        && m["author"]["bot"].as_bool() != Some(true)
        && m.get("webhook_id").is_none_or(Value::is_null)
        && m["author"]["id"].is_string()
        && now - sent <= MAX_AGE_SECS
}

fn user_of(a: &Value) -> User {
    let id = a["id"].as_str().unwrap_or("").to_string();
    let name = a["username"].as_str().unwrap_or("").to_string();
    User {
        prefix: format!("{name}!{id}@Discord"),
        nick: a["global_name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&name).to_string(),
        username: Some(name),
        account: Some(id),
        hostname: None,
    }
}

/// What to do after Discord closed the connection.
fn closed(code: Option<u16>, reason: &str) -> End {
    let why = match code {
        Some(c) => format!("Discord closed the connection ({c} {reason})"),
        None => "Discord closed the connection".into(),
    };
    match code {
        Some(4004) => End::Stop("Discord doesn't accept the bot token".into()),
        Some(4014) => End::Slow(
            "the bot may not read messages: switch on \"Message Content Intent\" in Discord's Developer Portal (the application → Bot → Privileged Gateway Intents)"
                .into(),
            SLOW,
        ),
        Some(4011) => End::Stop("the bot is in too many servers for one connection".into()),
        Some(4010 | 4012 | 4013) => End::Stop(why),
        Some(1000 | 1001 | 4003 | 4007 | 4009) => End::New(why),
        _ => End::Lost(why),
    }
}

/// A new public upload, through the webhook of the settings. It needs no bot.
pub async fn webhook(http: &reqwest::Client, hook: &str, text: &str) {
    let body = json!({ "content": parts(&format(text)).first(), "allowed_mentions": { "parse": [] } });
    match http.post(hook).json(&body).timeout(REST_TIMEOUT).send().await {
        Ok(r) if r.status().as_u16() >= 400 => tracing::error!("[Discord] the webhook answered {}", r.status().as_u16()),
        Ok(_) => {}
        Err(e) => tracing::error!("[Discord] the webhook failed: {}", e.without_url()),
    }
}

impl Discord {
    pub fn new(cfg: &Value, events: Emitter) -> Arc<Discord> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            // the token and the files are Discord's business only
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_default();
        // the tests' own server
        let api = cfg["api"].as_str().filter(|_| cfg!(test)).unwrap_or(API).to_string();
        Arc::new_cyclic(|this| Discord {
            token: cfg["token"].as_str().unwrap_or("").to_string(),
            api,
            http,
            events,
            me: Mutex::new(json!({})),
            guilds: Mutex::default(),
            users: Mutex::default(),
            chats: Mutex::default(),
            session: Mutex::default(),
            seq: Mutex::default(),
            ready: AtomicBool::new(false),
            sink: tokio::sync::Mutex::new(None),
            stop: tokio::sync::Notify::new(),
            this: this.clone(),
        })
    }

    // ── REST ────────────────────────────────────────────────────────────────

    /// An API request; waits when Discord says so. Errors are Discord's own words.
    async fn api(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<Value, (u16, String)> {
        self.api_with(method, path, body, None).await
    }

    /// The same with a picture (name, WebP) that the body speaks of as `attachment://<name>`.
    async fn api_with(&self, method: reqwest::Method, path: &str, body: Option<&Value>, picture: Option<(&str, &[u8])>) -> Result<Value, (u16, String)> {
        for _ in 0..3 {
            let mut req =
                self.http.request(method.clone(), format!("{}{path}", self.api)).header("Authorization", format!("Bot {}", self.token)).timeout(REST_TIMEOUT);
            req = match (body, picture) {
                (Some(b), Some((name, bytes))) => {
                    use reqwest::multipart::{Form, Part};
                    let mut b = b.clone();
                    b["attachments"] = json!([{ "id": 0, "filename": name }]);
                    let file = Part::bytes(bytes.to_vec()).file_name(name.to_string()).mime_str("image/webp").map_err(|e| (0, e.to_string()))?;
                    req.multipart(Form::new().text("payload_json", b.to_string()).part("files[0]", file))
                }
                (Some(b), None) => req.json(b),
                (None, _) => req,
            };
            let res = req.send().await.map_err(|e| (0, e.without_url().to_string()))?;
            let status = res.status();
            let v: Value = res.json().await.unwrap_or(Value::Null);
            if status.as_u16() == 429 {
                let secs = v["retry_after"].as_f64().unwrap_or(5.0).max(0.1);
                if secs > 60.0 {
                    return Err((429, format!("Discord allows no more requests for {secs:.0} s")));
                }
                tokio::time::sleep(Duration::from_secs_f64(secs)).await;
                continue;
            }
            if !status.is_success() {
                return Err((status.as_u16(), v["message"].as_str().map_or_else(|| format!("error {}", status.as_u16()), str::to_string)));
            }
            return Ok(v);
        }
        Err((429, "Discord allows no more requests right now".into()))
    }

    async fn post(&self, channel: &str, text: &str, reply_to: Option<&str>, mentions: &Value) -> Result<Value, (u16, String)> {
        if !is_id(channel) {
            return Err((0, "a channel or user is given by its id, a long number".into()));
        }
        let mut first = None;
        for (i, part) in parts(text).into_iter().enumerate() {
            let mut body = json!({ "content": part, "allowed_mentions": mentions });
            if let Some(id) = reply_to.filter(|_| i == 0) {
                // the message may be gone by now
                body["message_reference"] = json!({ "message_id": id, "fail_if_not_exists": false });
            }
            let sent = self.api(reqwest::Method::POST, &format!("/channels/{channel}/messages"), Some(&body)).await?;
            first.get_or_insert(sent);
        }
        first.ok_or((0, "nothing to send".into()))
    }

    /// Sends a message (as a reply to one) and returns it.
    pub async fn send(&self, channel: &str, text: &str, reply_to: Option<&str>) -> Option<Value> {
        match self.post(channel, &format(text), reply_to, &json!({ "parse": [] })).await {
            Ok(m) => Some(m),
            Err((_, e)) => {
                self.events.send(Event::Error(format!("[Discord] sending to {channel} failed: {e}")));
                None
            }
        }
    }

    /// Sends a message with buttons, as a reply to one, and returns it.
    pub async fn send_with(&self, channel: &str, mut body: Value, reply_to: Option<&str>) -> Option<Value> {
        if let Some(id) = reply_to {
            body["message_reference"] = json!({ "message_id": id, "fail_if_not_exists": false });
        }
        match self.api(reqwest::Method::POST, &format!("/channels/{channel}/messages"), Some(&body)).await {
            Ok(m) => Some(m),
            Err((_, e)) => {
                self.events.send(Event::Error(format!("[Discord] sending to {channel} failed: {e}")));
                None
            }
        }
    }

    /// Puts the bot's reaction on a message, or takes it off. A server may not allow it: no matter.
    pub async fn react(&self, channel: &str, message: &str, emoji: &str, on: bool) {
        let method = if on { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        let path = format!(
            "/channels/{channel}/messages/{message}/reactions/{}/@me",
            percent_encoding::utf8_percent_encode(emoji, percent_encoding::NON_ALPHANUMERIC)
        );
        if let Err((_, e)) = self.api(method, &path, None).await {
            self.events.send(Event::Debug(format!("[Discord] reacting in {channel} failed: {e}")));
        }
    }

    /// Answers a click (`INTERACTION_CREATE`); Discord waits 3 s for it.
    pub async fn answer(&self, click: &Value, body: &Value) {
        let (Some(id), Some(token)) = (click["id"].as_str(), click["token"].as_str()) else { return };
        if let Err((_, e)) = self.api(reqwest::Method::POST, &format!("/interactions/{id}/{token}/callback"), Some(body)).await {
            self.events.send(Event::Error(format!("[Discord] answering a click failed: {e}")));
        }
    }

    /// The channel of the direct messages with someone.
    async fn dm_channel(&self, user: &str) -> Result<String, (u16, String)> {
        let r = self.api(reqwest::Method::POST, "/users/@me/channels", Some(&json!({ "recipient_id": user }))).await?;
        r["id"].as_str().map(str::to_string).ok_or((0, "Discord named no channel".into()))
    }

    /// A direct message; false when the person takes none from the bot.
    pub async fn dm(&self, user: &str, text: &str) -> bool {
        match self.dm_channel(user).await {
            Ok(ch) => self.post(&ch, &format(text), None, &json!({ "parse": [] })).await.is_ok(),
            Err(_) => false,
        }
    }

    /// A message an admin writes (the console of /admin/chatbots): to a channel, or to someone by
    /// their user id. Only people named in it are pinged, never @everyone.
    pub async fn say(&self, target: &str, text: &str) -> Result<(), String> {
        let text = text.strip_prefix("/me ").map_or_else(|| text.to_string(), |t| format!("*{t}*"));
        let pings = json!({ "parse": ["users"] });
        let r = match self.post(target, &text, None, &pings).await {
            // no channel has this id: a user's?
            Err((404, _)) => match self.dm_channel(target).await {
                Ok(ch) => self.post(&ch, &text, None, &pings).await,
                Err(_) => return Err("Discord: there is no channel or user with this id.".into()),
            },
            r => r,
        };
        r.map(|_| ()).map_err(|(_, e)| format!("Discord: {e}"))
    }

    /// Changes a message of the bot's.
    pub async fn edit(&self, sent: &Value, text: &str) {
        let (Some(ch), Some(id)) = (sent["channel_id"].as_str(), sent["id"].as_str()) else { return };
        let body = json!({ "content": parts(&format(text)).first(), "allowed_mentions": { "parse": [] } });
        if let Err((_, e)) = self.api(reqwest::Method::PATCH, &format!("/channels/{ch}/messages/{id}"), Some(&body)).await {
            self.events.send(Event::Error(format!("[Discord] editing a message failed: {e}")));
        }
    }

    /// Makes a card of the bot's another one, with a picture for it ([`Discord::api_with`]); false
    /// when Discord doesn't take it.
    pub async fn edit_with(&self, sent: &Value, body: &Value, picture: Option<(&str, &[u8])>) -> bool {
        let (Some(ch), Some(id)) = (sent["channel_id"].as_str(), sent["id"].as_str()) else { return false };
        let r = self.api_with(reqwest::Method::PATCH, &format!("/channels/{ch}/messages/{id}"), Some(body), picture).await;
        if let Err((_, e)) = &r {
            self.events.send(Event::Error(format!("[Discord] editing a message failed: {e}")));
        }
        r.is_ok()
    }

    /// Deletes a message of the bot's.
    pub async fn delete(&self, sent: &Value) {
        let (Some(ch), Some(id)) = (sent["channel_id"].as_str(), sent["id"].as_str()) else { return };
        if let Err((_, e)) = self.api(reqwest::Method::DELETE, &format!("/channels/{ch}/messages/{id}"), None).await {
            self.events.send(Event::Error(format!("[Discord] deleting a message failed: {e}")));
        }
    }

    /// Downloads an attached file ([`is_file`]) to `dest`, at most `max` bytes.
    pub async fn download(&self, link: &str, dest: &Path, max: u64) -> Result<()> {
        let r = self.fetch(link, dest, max).await;
        if r.is_err() {
            let _ = tokio::fs::remove_file(dest).await;
        }
        r
    }

    async fn fetch(&self, link: &str, dest: &Path, max: u64) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        if !is_file(link) {
            bail!("not a file of Discord's");
        }
        // without the bot's token: the address is enough
        let res = self.http.get(link).timeout(Duration::from_secs(600)).send().await.map_err(|e| anyhow::anyhow!("{}", e.without_url()))?;
        if !res.status().is_success() {
            bail!("Discord answered {}", res.status().as_u16());
        }
        if res.content_length().is_some_and(|l| l > max) {
            bail!("too large lol");
        }
        let mut file = tokio::fs::File::create(dest).await?;
        let mut stream = res.bytes_stream();
        let mut got = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| anyhow::anyhow!("{}", e.without_url()))?;
            got += chunk.len() as u64;
            if got > max {
                bail!("too large lol");
            }
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(())
    }

    // ── what it knows ───────────────────────────────────────────────────────

    pub fn name(&self) -> String {
        self.me.lock()["username"].as_str().unwrap_or("").to_string()
    }

    pub fn servers(&self) -> usize {
        self.guilds.lock().len()
    }

    /// Where an admin of a server adds the bot to it.
    pub fn invite_url(&self) -> String {
        let me = self.me.lock();
        format!("https://discord.com/oauth2/authorize?client_id={}&scope=bot&permissions={PERMISSIONS}", me["application"].as_str().unwrap_or(""))
    }

    /// Channels and threads of the servers it is in, then the direct messages since the start.
    pub fn targets(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .guilds
            .lock()
            .values()
            .flat_map(|g| g.channels.iter().filter(|(_, c)| c.writable).map(|(id, c)| (id.clone(), format!("{} #{}", g.name, c.name))))
            .collect();
        out.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
        out.truncate(MAX_TARGETS);
        out.extend(self.chats.lock().iter().cloned());
        out
    }

    /// Is this the channel, or a thread in it?
    pub fn is_in(&self, channel: &str, wanted: &str) -> bool {
        channel == wanted || self.guilds.lock().values().any(|g| g.channels.get(channel).is_some_and(|c| c.parent.as_deref() == Some(wanted)))
    }

    pub fn cached_user(&self, name: &str) -> Option<Value> {
        self.users.lock().get(&name.trim_start_matches('@').to_lowercase()).cloned()
    }

    // ── Gateway ─────────────────────────────────────────────────────────────

    /// Ends [`Discord::run`], which then says goodbye.
    pub fn quit(&self) {
        self.stop.notify_one();
    }

    /// Connects and reconnects until [`Discord::quit`].
    pub async fn run(self: Arc<Self>) {
        tokio::select! {
            _ = self.stop.notified() => {}
            _ = self.keep_connected() => {}
        }
        // a proper close shows the bot as offline at once
        let bye = async {
            if let Some(mut s) = self.sink.lock().await.take() {
                let _ = s.send(Frame::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() }))).await;
                let _ = s.close().await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), bye).await;
    }

    async fn keep_connected(&self) {
        let mut backoff = Backoff::new();
        loop {
            let start = Instant::now();
            let end = self.connection().await;
            self.sink.lock().await.take();
            let stable = self.ready.swap(false, Ordering::Relaxed) && start.elapsed() >= STABLE;
            if stable {
                backoff.reset();
            }
            let (why, wait) = match end {
                // happens every few hours, and nothing is missed
                End::Lost(why) if stable && self.session.lock().is_some() => {
                    self.events.send(Event::Info(format!("[Discord] {why}, resuming")));
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                End::Lost(why) => (why, backoff.next()),
                End::New(why) => {
                    *self.session.lock() = None;
                    (why, backoff.next())
                }
                End::Slow(why, wait) => {
                    *self.session.lock() = None;
                    (why, wait)
                }
                End::Stop(why) => {
                    self.events.send(Event::Error(format!("[Discord] {why}")));
                    self.events.offline(why);
                    return;
                }
            };
            self.events.send(Event::Error(format!("[Discord] {why}; next try in {} s", wait.as_secs())));
            self.events.offline(why);
            tokio::time::sleep(wait).await;
        }
    }

    /// The address to log in at.
    async fn gateway(&self) -> Result<String, End> {
        if self.token.is_empty() {
            return Err(End::Stop("no token".into()));
        }
        let v = self.api(reqwest::Method::GET, "/gateway/bot", None).await.map_err(|(status, e)| match status {
            401 => End::Stop("Discord doesn't accept the bot token".into()),
            _ => End::New(e),
        })?;
        // Discord resets the token of a bot that logs in more often than it may
        if v["session_start_limit"]["remaining"].as_i64() == Some(0) {
            let ms = v["session_start_limit"]["reset_after"].as_u64().unwrap_or(0).max(60_000);
            return Err(End::Slow(format!("logged in too often, Discord allows it again in {} min", ms.div_ceil(60_000)), Duration::from_millis(ms)));
        }
        v["url"].as_str().map(str::to_string).ok_or_else(|| End::New("Discord named no gateway".into()))
    }

    async fn dial(&self, url: &str) -> Result<WebSocketStream<net::BoxStream>> {
        let mut u = url::Url::parse(url).context("gateway address")?;
        u.set_query(Some("v=10&encoding=json"));
        let tls = u.scheme() == "wss";
        if !tls && !cfg!(test) {
            bail!("the gateway isn't encrypted");
        }
        let host = u.host_str().context("gateway address")?.to_string();
        let stream = net::connect(&host, u.port().unwrap_or(443), tls, false).await?;
        // a large server comes as one frame of several MB
        let conf = WebSocketConfig::default().max_message_size(Some(64 << 20)).max_frame_size(Some(64 << 20));
        let shake = tokio_tungstenite::client_async_with_config(u.as_str(), stream, Some(conf));
        Ok(tokio::time::timeout(Duration::from_secs(30), shake).await.context("the gateway doesn't answer")??.0)
    }

    async fn write(&self, v: Value) -> Result<(), End> {
        let mut sink = self.sink.lock().await;
        let Some(s) = sink.as_mut() else { return Err(End::Lost("not connected".into())) };
        match tokio::time::timeout(REST_TIMEOUT, s.send(Frame::text(v.to_string()))).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(End::Lost(format!("connection lost: {e}"))),
            Err(_) => Err(End::Lost("connection lost".into())),
        }
    }

    async fn heartbeat(&self) -> Result<(), End> {
        let seq = *self.seq.lock();
        self.write(json!({ "op": 1, "d": seq })).await
    }

    /// One connection, from the greeting to its end.
    async fn connection(&self) -> End {
        match self.talk().await {
            Ok(never) => match never {},
            Err(end) => end,
        }
    }

    async fn talk(&self) -> Result<std::convert::Infallible, End> {
        let session = self.session.lock().clone();
        let url = match &session {
            Some(s) => s.url.clone(),
            None => self.gateway().await?,
        };
        let ws = self.dial(&url).await.map_err(|e| End::Lost(format!("{e:#}")))?;
        let (sink, mut stream) = ws.split();
        *self.sink.lock().await = Some(sink);
        // until the greeting: how long to wait for it; then: the next heartbeat
        let mut due = Instant::now() + Duration::from_secs(30);
        let mut every: Option<Duration> = None;
        let mut answered = true;
        loop {
            let frame = tokio::select! {
                _ = tokio::time::sleep_until(due) => {
                    let Some(every) = every else { return Err(End::Lost("the gateway doesn't greet".into())) };
                    if !answered {
                        return Err(End::Lost("the gateway stopped answering".into()));
                    }
                    answered = false;
                    self.heartbeat().await?;
                    due = Instant::now() + every;
                    continue;
                }
                f = stream.next() => f,
            };
            let text = match frame {
                None => return Err(closed(None, "")),
                Some(Err(e)) => return Err(End::Lost(format!("connection lost: {e}"))),
                Some(Ok(Frame::Close(c))) => {
                    return Err(match c {
                        Some(c) => closed(Some(c.code.into()), &c.reason),
                        None => closed(None, ""),
                    });
                }
                Some(Ok(Frame::Text(t))) => t,
                Some(Ok(_)) => continue,
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
            match v["op"].as_i64() {
                Some(0) => {
                    if let Some(s) = v["s"].as_i64() {
                        *self.seq.lock() = Some(s);
                    }
                    self.on_event(v["t"].as_str().unwrap_or(""), &v["d"]);
                }
                Some(1) => self.heartbeat().await?,
                Some(7) => return Err(End::Lost("Discord asks for a new connection".into())),
                Some(9) => {
                    let why = "Discord ended the session".to_string();
                    return Err(if v["d"] == true { End::Lost(why) } else { End::New(why) });
                }
                Some(10) => {
                    let e = Duration::from_millis(v["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250).max(100));
                    every = Some(e);
                    due = Instant::now() + e.mul_f64(rand::random::<f64>());
                    let hello = match &session {
                        Some(s) => json!({ "op": 6, "d": { "token": self.token, "session_id": s.id, "seq": *self.seq.lock() } }),
                        None => {
                            *self.seq.lock() = None;
                            let props = json!({ "os": "linux", "browser": "f0ckm", "device": "f0ckm" });
                            json!({ "op": 2, "d": { "token": self.token, "intents": INTENTS, "properties": props } })
                        }
                    };
                    self.write(hello).await?;
                }
                Some(11) => answered = true,
                _ => {}
            }
        }
    }

    fn on_event(&self, name: &str, d: &Value) {
        let id = |k: &str| d[k].as_str().unwrap_or("").to_string();
        match name {
            "READY" => {
                let mut me = d["user"].clone();
                me["application"] = d["application"]["id"].clone();
                *self.me.lock() = me;
                *self.session.lock() = Some(Session { id: id("session_id"), url: id("resume_gateway_url") }).filter(|s| !s.id.is_empty() && !s.url.is_empty());
                // their names and channels follow, each as a GUILD_CREATE
                *self.guilds.lock() =
                    d["guilds"].as_array().into_iter().flatten().filter_map(|g| Some((g["id"].as_str()?.to_string(), Guild::default()))).collect();
                self.ready.store(true, Ordering::Relaxed);
                self.events.connecting();
                self.events.send(Event::Ready("discord".into()));
            }
            "RESUMED" => {
                self.ready.store(true, Ordering::Relaxed);
                self.events.back();
            }
            "GUILD_CREATE" => {
                let channels = ["channels", "threads"].iter().flat_map(|k| d[*k].as_array().into_iter().flatten());
                let channels = channels.filter_map(|c| Some((c["id"].as_str()?.to_string(), Channel::read(c)))).collect();
                self.guilds.lock().insert(id("id"), Guild { name: id("name"), channels });
            }
            "GUILD_UPDATE" => {
                if let Some(g) = self.guilds.lock().get_mut(&id("id")) {
                    g.name = id("name");
                }
            }
            // `unavailable`: an outage, the bot is still in there
            "GUILD_DELETE" if d["unavailable"] != true => {
                self.guilds.lock().remove(&id("id"));
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                if let Some(g) = self.guilds.lock().get_mut(&id("guild_id")) {
                    g.channels.insert(id("id"), Channel::read(d));
                }
            }
            "CHANNEL_DELETE" | "THREAD_DELETE" => {
                if let Some(g) = self.guilds.lock().get_mut(&id("guild_id")) {
                    g.channels.remove(&id("id"));
                }
            }
            "MESSAGE_CREATE" if is_deliverable(d, crate::util::now_secs()) => {
                if let Some(m) = self.message(d) {
                    self.events.send(Event::Message(m));
                }
            }
            "INTERACTION_CREATE" => {
                if let Some(me) = self.this.upgrade() {
                    self.events.send(Event::Click(me, d.clone()));
                }
            }
            _ => {}
        }
    }

    pub(super) fn message(&self, d: &Value) -> Option<Message> {
        let user = user_of(&d["author"]);
        let channelid = d["channel_id"].as_str()?.to_string();
        let channel = match d["guild_id"].as_str() {
            Some(g) => self.guilds.lock().get(g).and_then(|g| g.channels.get(&channelid)).map_or_else(|| "channel".into(), |c| c.name.clone()),
            None => {
                let mut chats = self.chats.lock();
                chats.retain(|(id, _)| *id != channelid);
                chats.insert(0, (channelid.clone(), format!("@{}", user.username.as_deref().unwrap_or(""))));
                chats.truncate(MAX_CHATS);
                "DM".into()
            }
        };
        {
            let mut users = self.users.lock();
            if users.len() >= MAX_USERS {
                users.clear();
            }
            users
                .insert(user.username.clone().unwrap_or_default().to_lowercase(), json!({ "nick": user.nick, "account": user.account, "prefix": user.prefix }));
        }
        // "@bot !help" is "!help"
        let content = d["content"].as_str().unwrap_or("").trim();
        let me = self.me.lock()["id"].as_str().unwrap_or("").to_string();
        let message = [format!("<@{me}>"), format!("<@!{me}>")].iter().find_map(|m| content.strip_prefix(m.as_str())).unwrap_or(content).trim().to_string();
        Some(Message {
            kind: Kind::Discord,
            network: "Discord".into(),
            channel,
            channelid: channelid.clone(),
            user,
            message,
            time: crate::util::now_secs(),
            media: None,
            reply_to: None,
            raw: d.clone(),
            target: channelid,
            client: Client::Discord(self.this.upgrade()?),
            cmd: String::new(),
            args: vec![],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot() -> (Arc<Discord>, tokio::sync::mpsc::UnboundedReceiver<Event>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Discord::new(&json!({ "token": "t" }), tx.into()), rx)
    }

    #[test]
    fn formats_markdown() {
        assert_eq!(format("[b]x[/b] [i]y[/i] [color=red]r[/color]"), "**x** *y* r");
        assert_eq!(format("a [free stuff](https://evil.example)"), "a [free stuff]\\(https://evil.example)");
    }

    #[test]
    fn long_texts_are_split() {
        assert_eq!(parts("hi"), ["hi"]);
        assert!(parts(" \n").is_empty());
        let p = parts(&format!("{}\n{}", "a".repeat(1500), "b".repeat(1500)));
        assert_eq!(p.iter().map(String::len).collect::<Vec<_>>(), [1500, 1500]);
        // emojis count twice; a text without a break is cut
        let p = parts(&"😀".repeat(1500));
        assert_eq!(p.iter().map(|p| p.chars().count()).collect::<Vec<_>>(), [1000, 500]);
        assert_eq!(parts(&"x".repeat(50_000)).len(), MAX_PARTS);
    }

    #[test]
    fn only_discords_own_files() {
        assert!(is_file("https://cdn.discordapp.com/attachments/1/2/cat.mp4?ex=1&hm=2"));
        for l in [
            "http://cdn.discordapp.com/attachments/1/2/a.mp4",
            "https://cdn.discordapp.com.evil.example/attachments/1/2/a.mp4",
            "https://cdn.discordapp.com@evil.example/attachments/1/2/a.mp4",
            "https://cdn.discordapp.com:8443/attachments/1/2/a.mp4",
            "https://cdn.discordapp.com/emojis/1.png",
        ] {
            assert!(!is_file(l), "{l}");
        }
        assert_eq!(shown("https://cdn.discordapp.com/attachments/1/2/a.mp4?ex=1"), "https://cdn.discordapp.com/attachments/1/2/a.mp4");
    }

    #[test]
    fn a_closed_connection() {
        assert!(matches!(closed(Some(4004), ""), End::Stop(_)));
        assert!(matches!(closed(Some(4014), ""), End::Slow(w, _) if w.contains("Message Content Intent")));
        assert!(matches!(closed(Some(4009), ""), End::New(_)));
        assert!(matches!(closed(Some(4000), ""), End::Lost(_)));
        assert!(matches!(closed(None, ""), End::Lost(_)));
    }

    #[test]
    fn delivers_what_people_write() {
        let now = crate::util::now_secs();
        let at = |s: i64| chrono::DateTime::from_timestamp(s, 0).unwrap().to_rfc3339();
        let m = json!({ "type": 0, "author": { "id": "1" }, "timestamp": at(now) });
        assert!(is_deliverable(&m, now));
        for (k, v) in [("type", json!(7)), ("author", json!({ "id": "1", "bot": true })), ("webhook_id", json!("5")), ("timestamp", json!(at(now - 90)))] {
            let mut m = m.clone();
            m[k] = v;
            assert!(!is_deliverable(&m, now), "{k}");
        }
    }

    #[test]
    fn reads_messages() {
        let (d, _rx) = bot();
        d.on_event("READY", &json!({ "session_id": "s", "resume_gateway_url": "wss://x", "user": { "id": "99", "username": "f0ck" }, "application": { "id": "98" }, "guilds": [{ "id": "7", "unavailable": true }] }));
        d.on_event(
            "GUILD_CREATE",
            &json!({ "id": "7", "name": "Srv", "channels": [{ "id": "70", "name": "up", "type": 0 }, { "id": "71", "name": "cat", "type": 4 }],
                     "threads": [{ "id": "72", "name": "thr", "type": 11, "parent_id": "70" }] }),
        );
        assert_eq!(d.targets(), [("72".to_string(), "Srv #thr".to_string()), ("70".to_string(), "Srv #up".to_string())]);
        assert!(d.is_in("72", "70") && d.is_in("70", "70") && !d.is_in("70", "72"));
        assert_eq!(d.invite_url(), "https://discord.com/oauth2/authorize?client_id=98&scope=bot&permissions=274878008384");

        let raw = json!({ "id": "5", "channel_id": "70", "guild_id": "7", "content": "<@99> !w -sfw", "author": { "id": "42", "username": "al_", "global_name": "Al" } });
        let m = d.message(&raw).unwrap();
        assert_eq!((m.message.as_str(), m.channel.as_str(), m.user.nick.as_str()), ("!w -sfw", "up", "Al"));
        assert_eq!((m.user.prefix.as_str(), m.user.account.as_deref()), ("al_!42@Discord", Some("42")));
        assert_eq!(d.cached_user("@Al_").unwrap()["prefix"], "al_!42@Discord");
        assert_eq!(d.message(&json!({ "channel_id": "50", "author": raw["author"] })).unwrap().channel, "DM");
        assert_eq!(d.targets().last().unwrap(), &("50".to_string(), "@al_".to_string()));

        d.on_event("GUILD_DELETE", &json!({ "id": "7", "unavailable": true }));
        assert_eq!(d.servers(), 1);
        d.on_event("GUILD_DELETE", &json!({ "id": "7" }));
        assert_eq!(d.servers(), 0);
    }

    #[test]
    fn forwarded_messages_count() {
        let m = json!({ "content": "", "attachments": [{ "url": "a" }], "message_snapshots": [{ "message": { "content": "https://x.y/z", "attachments": [{ "url": "b" }] } }] });
        assert_eq!(files(&m), ["a", "b"]);
        assert_eq!(text(&m), "\nhttps://x.y/z");
    }
}
