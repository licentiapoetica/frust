//! The chat bots' settings, set at /admin/chatbots (routes/admin/chatbots.rs).
//!
//! The bots (`clients`) and the people who may use their admin commands (`admins`) used to be
//! config.yaml lists. They are kept in `site_settings` now (`config:clients`, `config:admins`), next
//! to the settings of crate::site_config and by the same rules: imported once from config.yaml, laid
//! over the config from then on (so the code keeps asking `cfg.client("matrix")`), reloaded by every
//! process on `pg_notify('features')`. After each reload [`super::sync`] stops, starts or restarts
//! the bots whose connection changed.
//!
//! - **Bots** have an `id` (the page's handle for them) and the fields of [`fields`]; other keys of
//!   an imported entry stay as they were.
//! - **Tokens and passwords are write-only:** the page says whether one is saved, never what it is;
//!   the audit log and the server log name the fields only. A saved one is not sent to another
//!   server: changing where a bot connects needs it typed again ([`from_form`]).

use super::Kind;
use crate::config::{Config, truthy};
use crate::state::AppState;
use serde_json::{Map, Value, json};

pub const CLIENTS: &str = "clients";
pub const ADMINS: &str = "admins";
/// The config keys kept here (crate::site_config imports, loads and overlays them with its own).
pub const KEYS: [&str; 2] = [CLIENTS, ADMINS];

pub const MAX_BOTS: usize = 20;
pub const MAX_ADMINS: usize = 100;
/// Highest level of a bot admin (`!del` needs it).
pub const MAX_LEVEL: i64 = 100;

/// The kinds a bot can be added as (`type`, name). Discord can be a bot, a webhook for the upload notices, or both.
pub const TYPES: [(&str, &str); 4] = [("irc", "IRC"), ("tg", "Telegram"), ("matrix", "Matrix"), ("discord", "Discord")];

/// What a bot's field holds: its input on the page, and the check on save.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Switch,
    Port,
    /// a host name or address, no scheme
    Host,
    /// http(s) address of a server
    Server,
    /// one word (names on IRC)
    Word,
    /// one line of text
    Line,
    /// never shown again once saved
    Secret,
    /// a secret web address (Discord's webhook)
    SecretLink,
    /// IRC channels, one per line
    Channels,
    /// Matrix rooms (`!id` or `#alias:server`), one per line
    Rooms,
    /// one Matrix room by its id, or empty
    RoomId,
    /// the word that uploads, or empty
    Command,
    /// one Discord channel by its id, or empty
    ChannelId,
}

pub struct Info {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: Field,
}

const fn f(key: &'static str, label: &'static str, description: &'static str, kind: Field) -> Info {
    Info { key, label, description, kind }
}

/// A bot's switch: uploads only from people who linked their website account. Missing: on.
pub const NEEDS_LINK: &str = "require_link";

pub fn needs_link(c: &Value) -> bool {
    on_unless_off(c, NEEDS_LINK)
}

/// Discord's and Telegram's switch: ask for a missing rating and tags with buttons (crate::bot::menu). Missing: on.
pub const MENU: &str = "upload_menu";
/// A bot's switch: uploads without an account show the display name, else the username.
pub const DISPLAY_NAMES: &str = "display_names";

/// Is this switch on while nothing is saved for it? Matrix always showed display names.
fn on_by_default(ty: &str, key: &str) -> bool {
    [NEEDS_LINK, MENU].contains(&key) || (key == DISPLAY_NAMES && ty == "matrix")
}

pub fn display_names(c: &Value) -> bool {
    if on_by_default(text(c, "type"), DISPLAY_NAMES) { on_unless_off(c, DISPLAY_NAMES) } else { truthy(&c[DISPLAY_NAMES]) }
}

pub fn on_unless_off(c: &Value, key: &str) -> bool {
    c[key].is_null() || truthy(&c[key])
}

/// A bot's own upload command; empty: `main.trigger`, the one for all bots.
pub const TRIGGER: &str = "trigger";
const COMMAND: Info = f(
    TRIGGER,
    "Upload command",
    "This bot's own word for uploading: any word, like !w, .up or yoink. One that starts with a letter or number has to be the first word of the message. Empty: the command set below for all bots.",
    Field::Command,
);
/// The other commands of the bots (triggers.rs): an upload command can't be one of them.
const TAKEN: [&str; 12] = ["!level", "!self", "!del", "!rm", "!recover", "!f0ck", "!help", "!invite", "!link", "!tags", "!thumb", "!ignore"];

const IRC: &[Info] = &[
    f(
        "network",
        "Network name",
        "A name of your own for this network. Linked IRC accounts and bot admins belong to it: after a change they have to be set up again.",
        Field::Word,
    ),
    f("host", "Server", "Like irc.libera.chat.", Field::Host),
    f("port", "Port", "Usually 6697 with TLS, 6667 without.", Field::Port),
    f("ssl", "TLS", "Encrypted connection.", Field::Switch),
    f(
        "selfSigned",
        "Accept any certificate",
        "For servers with a self-signed or expired certificate. Anyone in between could pose as the server.",
        Field::Switch,
    ),
    f("nickname", "Nick", "The bot's name. When it is taken, _ is added.", Field::Word),
    f("username", "User name", "Also the account name for SASL. Empty: the nick.", Field::Word),
    f("realname", "Real name", "Shown in WHOIS. Empty: the nick.", Field::Line),
    f("sasl", "Log in with SASL", "Logs in to the bot's services account with the user name and password.", Field::Switch),
    f("password", "Password", "With SASL: the services account's. Without: the server's own password, mostly none.", Field::Secret),
    f("channels", "Channels", "Joined after connecting, one per line, like #f0ckm.", Field::Channels),
    COMMAND,
    f(
        NEEDS_LINK,
        "Only linked accounts upload",
        "On: uploading needs a website account linked with !link. Off: everyone can upload; without a linked account the upload carries the nick and belongs to no account. Nobody has to be logged in to NickServ then, and anyone can take a nick.",
        Field::Switch,
    ),
];

const TG: &[Info] = &[
    f("token", "Bot token", "From @BotFather, like 123456789:AA... Also used to import Telegram sticker packs.", Field::Secret),
    COMMAND,
    f(
        NEEDS_LINK,
        "Only linked accounts upload",
        "On: uploading needs a website account linked with !link. Off: everyone can upload; without a linked account the upload carries the chat name and belongs to no account. Forwarded messages have their own setting below.",
        Field::Switch,
    ),
    f(
        DISPLAY_NAMES,
        "Show display names",
        "For uploads without a linked account. On: the site shows the Telegram display name (first and last name, not unique). Off: the username, or the first name of someone without one. Counts for new uploads.",
        Field::Switch,
    ),
    f(
        MENU,
        "Ask with buttons",
        "On: the bot reacts with 👀 to an upload command or a forwarded message, and when rating or tags are missing it answers with buttons for the rating and asks for the tags. Off: they have to be written behind the command (-sfw -t tag1, tag2), and forwarded messages are uploaded right away without them.",
        Field::Switch,
    ),
];

const MATRIX: &[Info] = &[
    f("baseUrl", "Homeserver", "Like https://matrix.org.", Field::Server),
    f("token", "Access token", "Of the bot's own Matrix account.", Field::Secret),
    f(
        "channels",
        "Rooms",
        "Joined after connecting, one per line: #name:server or the room's id (starts with !). Encrypted rooms can't be read.",
        Field::Rooms,
    ),
    f("upload_channel_id", "Upload room", "The only room the bot takes uploads in, by its id (starts with !). Empty: every room it is in.", Field::RoomId),
    f("notification_channel_id", "Notice room", "New public uploads are announced here, by its id (starts with !). Empty: no notices.", Field::RoomId),
    COMMAND,
    f(
        NEEDS_LINK,
        "Only linked accounts upload",
        "On: uploading needs a website account linked with !link. Off: everyone can upload; without a linked account the upload carries the chat name and belongs to no account.",
        Field::Switch,
    ),
    f(
        DISPLAY_NAMES,
        "Show display names",
        "For uploads without a linked account. On: the site shows the Matrix display name, which anyone can choose freely. Off: the name from the Matrix id (al of @al:matrix.org). Counts for new uploads.",
        Field::Switch,
    ),
];

const DISCORD: &[Info] = &[
    f(
        "token",
        "Bot token",
        "From discord.com/developers/applications: your application → Bot. Switch on Message Content Intent there too. Empty: no bot, only the webhook.",
        Field::Secret,
    ),
    f(
        "upload_channel_id",
        "Upload channel",
        "The only channel (with its threads) the bot takes uploads in, by its id: Discord's settings → Advanced → Developer Mode, then right-click the channel. Direct messages always work. Empty: every channel.",
        Field::ChannelId,
    ),
    f(
        "notification_channel_id",
        "Notice channel",
        "New public uploads are announced here by the bot, by the channel's id. Empty: no notices from the bot.",
        Field::ChannelId,
    ),
    COMMAND,
    f(
        NEEDS_LINK,
        "Only linked accounts upload",
        "On: uploading needs a website account linked with !link. Off: everyone can upload; without a linked account the upload carries the chat name and belongs to no account.",
        Field::Switch,
    ),
    f(
        DISPLAY_NAMES,
        "Show display names",
        "For uploads without a linked account. On: the site shows the Discord display name, which anyone can choose freely. Off: the username. Counts for new uploads.",
        Field::Switch,
    ),
    f(
        MENU,
        "Ask with buttons",
        "On: the bot reacts with 👀 to an upload command, and when rating or tags are missing it answers with buttons for the rating and a field for the tags. Off: they have to be written behind the command (-sfw -t tag1, tag2).",
        Field::Switch,
    ),
    f(
        "webhook_url",
        "Webhook",
        "Announces new public uploads without a bot. Discord: channel settings → Integrations → Webhooks. Not needed with a notice channel.",
        Field::SecretLink,
    ),
];

pub fn fields(ty: &str) -> &'static [Info] {
    match ty {
        "irc" => IRC,
        "tg" => TG,
        "matrix" => MATRIX,
        "discord" => DISCORD,
        _ => &[],
    }
}

fn type_name(ty: &str) -> &'static str {
    TYPES.iter().find(|(t, _)| *t == ty).map(|(_, n)| *n).unwrap_or("")
}

fn text<'a>(c: &'a Value, key: &str) -> &'a str {
    c[key].as_str().unwrap_or("")
}

/// A bot as the page and the logs name it.
pub fn name(c: &Value) -> String {
    let ty = text(c, "type");
    match text(c, "network") {
        n if ty == "irc" && !n.is_empty() => format!("IRC: {n}"),
        _ => type_name(ty).to_string(),
    }
}

/// What its connection depends on: a change of anything else needs no reconnect.
pub fn connection(c: &Value) -> Value {
    let mut c = c.clone();
    if let Some(m) = c.as_object_mut() {
        for k in ["upload_channel_id", "notification_channel_id", "webhook_url", NEEDS_LINK, TRIGGER, MENU, DISPLAY_NAMES] {
            m.remove(k);
        }
    }
    c
}

/// config.yaml's value of one of [`KEYS`], as it is stored from then on.
pub fn import(cfg: &Config, key: &str) -> Value {
    let list = cfg.get(key).as_array().cloned().unwrap_or_default();
    if key == ADMINS {
        return list
            .iter()
            .filter(|a| !text(a, "prefix").is_empty())
            .map(|a| json!({ "prefix": a["prefix"], "level": crate::config::as_int(&a["level"]).unwrap_or(0) }))
            .collect();
    }
    let mut out = Vec::new();
    for mut c in list {
        let ty = text(&c, "type").to_string();
        if fields(&ty).is_empty() {
            tracing::warn!("[BOT] config.yaml's client of type \"{ty}\" is left out: there is no such bot");
            continue;
        }
        // the webhook was used whatever `enabled` said
        if ty == "discord" {
            c["enabled"] = json!(!text(&c, "webhook_url").is_empty() || truthy(&c["enabled"]) && connects(&c));
        }
        if !truthy(&c["enabled"]) && unused(&ty, &c) {
            continue;
        }
        c["enabled"] = json!(truthy(&c["enabled"]));
        c["id"] = json!(crate::util::random_hex(6));
        out.push(c);
    }
    Value::Array(out)
}

/// The example config's switched-off entries nobody filled in.
fn unused(ty: &str, c: &Value) -> bool {
    match ty {
        "irc" => ["", "irc.example.net"].contains(&text(c, "host")),
        "matrix" => text(c, "token").is_empty() && c["channels"].as_array().is_none_or(Vec::is_empty),
        "tg" => text(c, "token").is_empty(),
        _ => true,
    }
}

/// A new bot of a type: switched off, to be filled in.
pub fn blank(ty: &str) -> Value {
    let mut c = json!({ "id": crate::util::random_hex(6), "type": ty, "enabled": false, NEEDS_LINK: true });
    match ty {
        "irc" => {
            c["port"] = json!(6697);
            c["ssl"] = json!(true);
        }
        "matrix" => c["baseUrl"] = json!("https://matrix.org"),
        _ => {}
    }
    c
}

/// A form value as one text (a switch sends "off" and then "on": the last one counts).
fn sent(body: &Value, key: &str) -> Option<String> {
    match body.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a.last().and_then(Value::as_str).map(str::to_string),
        Value::Null => None,
        v => Some(v.to_string()),
    }
}

fn is_on(body: &Value, key: &str) -> bool {
    sent(body, key).is_some_and(|v| matches!(v.rsplit(',').next().map(str::trim), Some("on" | "true" | "1")))
}

/// What a field has to be, when the text isn't it.
fn check(kind: Field, raw: &str) -> Result<Value, &'static str> {
    let t = raw.trim();
    let plain = |t: &str, max: usize| t.chars().count() <= max && !t.chars().any(char::is_control);
    let word = |t: &str, max: usize| plain(t, max) && !t.chars().any(char::is_whitespace);
    let lines = |ok: &dyn Fn(&str) -> bool| -> Option<Value> {
        let l: Vec<&str> = t.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        (l.len() <= 100 && l.iter().all(|x| ok(x))).then(|| json!(l))
    };
    let some = |ok: bool, v: Value, must: &'static str| if ok { Ok(v) } else { Err(must) };
    match kind {
        Field::Switch => Ok(json!(t == "on")),
        Field::Port => t.parse::<u16>().ok().filter(|p| *p > 0).map(|p| json!(p)).ok_or("a number from 1 to 65535"),
        Field::Host => {
            some(word(t, 253) && !t.contains(['/', '@', '?', '#']), json!(t), "a host name like irc.libera.chat, without irc:// and without the port")
        }
        Field::Server => {
            let t = t.trim_end_matches('/');
            let ok = url::Url::parse(t).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https") && u.host_str().is_some() && u.query().is_none() && u.fragment().is_none() && u.username().is_empty()
            });
            some(ok && word(t, 300), json!(t), "a web address like https://matrix.org")
        }
        Field::Word => some(word(t, 60) && !t.starts_with(':'), json!(t), "one word, at most 60 characters"),
        Field::Line => some(plain(t, 100), json!(t), "one line, at most 100 characters"),
        Field::Secret => some(plain(t, 1000), json!(t), "one line, at most 1000 characters"),
        Field::SecretLink => {
            let ok = t.is_empty() || url::Url::parse(t).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some());
            some(ok && word(t, 1000), json!(t), "a web address starting with https://")
        }
        Field::Channels => {
            lines(&|c| word(c, 200) && c.starts_with(['#', '&', '+', '!']) && !c.contains(',')).ok_or("channel names starting with #, one per line")
        }
        Field::Rooms => {
            lines(&|c| word(c, 255) && (c.starts_with('!') || c.starts_with('#') && c.contains(':'))).ok_or("rooms like #name:server or !id, one per line")
        }
        Field::RoomId => some(t.is_empty() || word(t, 255) && t.starts_with('!'), json!(t), "the room's id, which starts with ! (not its #name)"),
        Field::Command => {
            let free = !TAKEN.contains(&t.to_lowercase().as_str()) && t != "!i";
            some(word(t, 20) && free, json!(t), "one word, at most 20 characters, and not one of the bot's other commands")
        }
        Field::ChannelId => some(t.is_empty() || super::discord::is_id(t), json!(t), "the channel's id, a long number (not its #name)"),
    }
}

/// The bot `old` with what a form sends, checked; the error names the field and what to do.
pub fn from_form(old: &Value, body: &Value) -> Result<Value, (&'static str, String)> {
    let ty = text(old, "type").to_string();
    let mut c = old.clone();
    c["enabled"] = json!(is_on(body, "enabled"));
    let mut secret: Option<(&'static Info, bool)> = None;
    for i in fields(&ty) {
        let is_secret = matches!(i.kind, Field::Secret | Field::SecretLink);
        // not sent: stays as it is, rather than letting everyone upload
        if (on_by_default(&ty, i.key) || i.key == DISPLAY_NAMES) && body.get(i.key).is_none() {
            continue;
        }
        if i.kind == Field::Switch {
            c[i.key] = json!(is_on(body, i.key));
            continue;
        }
        let Some(raw) = sent(body, i.key) else { continue };
        let v = check(i.kind, &raw).map_err(|must| (i.key, format!("{}: has to be {must}", i.label)))?;
        if is_secret {
            let clear = is_on(body, &format!("{}_clear", i.key));
            let typed = v != json!("");
            secret = Some((i, typed || clear));
            // left empty: the saved one stays
            if !typed && !clear {
                continue;
            }
        }
        c[i.key] = v;
    }
    if ty == "irc" {
        for k in ["username", "realname"] {
            if text(&c, k).is_empty() {
                c[k] = c["nickname"].clone();
            }
        }
    }
    if truthy(&c["enabled"]) {
        let needed: &[&str] = match ty.as_str() {
            "irc" if truthy(&c["sasl"]) => &["network", "host", "nickname", "password"],
            "irc" => &["network", "host", "nickname"],
            "matrix" => &["baseUrl", "token"],
            "tg" => &["token"],
            _ if text(&c, "webhook_url").is_empty() => &["token"],
            _ => &[],
        };
        if let Some(i) = fields(&ty).iter().find(|i| needed.contains(&i.key) && text(&c, i.key).is_empty()) {
            return Err((i.key, format!("{}: needed to switch the bot on", i.label)));
        }
        if ty == "discord" && !text(&c, "token").chars().all(|x| x.is_ascii_alphanumeric() || "._-".contains(x)) {
            return Err(("token", "Bot token: has to be the token alone, letters and numbers with two dots".into()));
        }
        // it ends up in the API's address
        if ty == "tg" && !text(&c, "token").chars().all(|x| x.is_ascii_alphanumeric() || ":_-".contains(x)) {
            return Err(("token", "Bot token: has to be a token like 123456789:AA...".into()));
        }
    }
    // a saved token or password only goes to the server it was typed for, and not unencrypted
    if let Some((i, new)) = secret {
        let moved = ["host", "port", "baseUrl"].iter().any(|k| old[*k] != c[*k]) || truthy(&old["ssl"]) && !truthy(&c["ssl"]);
        if moved && !new && !text(old, i.key).is_empty() {
            return Err((i.key, format!("{}: the server changed, so please enter it again (or remove the saved one)", i.label)));
        }
    }
    Ok(c)
}

/// The fields that differ, for the audit log (names only: some are secrets).
pub fn changed(old: &Value, new: &Value) -> Vec<&'static str> {
    // a field that is new in this version and left empty is no change
    let set = |c: &Value, k: &str| Some(c[k].clone()).filter(|v| !v.is_null() && *v != "");
    std::iter::once("enabled")
        .chain(fields(text(new, "type")).iter().map(|i| i.key))
        .filter(|k| if on_by_default(text(new, "type"), k) { on_unless_off(old, k) != on_unless_off(new, k) } else { set(old, k) != set(new, k) })
        .collect()
}

/// `prefix` and `level` of a bot admin, checked.
pub fn admin_from_form(body: &Value) -> Result<Value, (&'static str, String)> {
    let prefix = sent(body, "prefix").unwrap_or_default().trim().to_string();
    let fits = prefix.chars().count() <= 300 && !prefix.chars().any(|c| c.is_control() || c.is_whitespace());
    if !fits || !prefix.contains('!') {
        return Err(("prefix", "Identity: has to be the prefix the bot answers to !self with, like alice!123456789@Telegram".into()));
    }
    match sent(body, "level").and_then(|l| l.trim().parse::<i64>().ok()).filter(|l| (1..=MAX_LEVEL).contains(l)) {
        Some(level) => Ok(json!({ "prefix": prefix, "level": level })),
        None => Err(("level", format!("Level: has to be a whole number from 1 to {MAX_LEVEL}"))),
    }
}

/// Changes one of the lists: read and written in one go, so two admins (or servers) don't undo each
/// other's change; then every process loads it and its bots follow. `edit`'s refusal is returned.
pub async fn change<T, E>(st: &AppState, key: &'static str, edit: impl FnOnce(&mut Vec<Value>) -> Result<T, E>) -> anyhow::Result<Result<T, E>> {
    let db_key = crate::site_config::db_key(key);
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, '[]') ON CONFLICT (key) DO NOTHING").bind(&db_key).execute(&mut *tx).await?;
    let now: String = sqlx::query_scalar("SELECT value FROM site_settings WHERE key = $1 FOR UPDATE").bind(&db_key).fetch_one(&mut *tx).await?;
    let mut list = serde_json::from_str::<Vec<Value>>(&now)?;
    let done = match edit(&mut list) {
        Ok(d) => d,
        Err(e) => return Ok(Err(e)),
    };
    sqlx::query("UPDATE site_settings SET value = $2 WHERE key = $1").bind(&db_key).bind(Value::Array(list).to_string()).execute(&mut *tx).await?;
    sqlx::query("SELECT pg_notify('features', '')").execute(&mut *tx).await?;
    tx.commit().await?;
    crate::site_config::reload(st).await;
    Ok(Ok(done))
}

/// The page's data: the bots with their fields (secrets only as "saved"), and the bot admins.
pub fn page(st: &AppState) -> Value {
    let cfg = st.cfg();
    let list = |k: &str| cfg.get(k).as_array().cloned().unwrap_or_default();
    let bots: Vec<Value> = list(CLIENTS)
        .iter()
        .map(|c| {
            let rows: Vec<Value> = fields(text(c, "type"))
                .iter()
                .map(|i| {
                    let (kind, value) = match i.kind {
                        Field::Switch if on_by_default(text(c, "type"), i.key) => ("bool", json!(on_unless_off(c, i.key))),
                        Field::Switch => ("bool", json!(truthy(&c[i.key]))),
                        Field::Secret | Field::SecretLink => ("secret", json!(!text(c, i.key).is_empty())),
                        Field::Channels | Field::Rooms => ("lines", json!(lines_of(&c[i.key]))),
                        Field::Port => ("port", c[i.key].clone()),
                        _ => ("text", json!(text(c, i.key))),
                    };
                    json!({ "key": i.key, "label": i.label, "description": i.description, "kind": kind, "value": value })
                })
                .collect();
            json!({ "id": c["id"], "type": c["type"], "name": name(c), "enabled": truthy(&c["enabled"]), "fields": rows, "status": super::status(st, c) })
        })
        .collect();
    let types: Vec<Value> = TYPES.iter().map(|(t, n)| json!({ "type": t, "name": n })).collect();
    json!({ "console": console(st), "bots": bots, "types": types, "bot_admins": list(ADMINS), "youtube_cookies": crate::media::youtube_cookies::saved(&cfg), "max_level": MAX_LEVEL })
}

/// A list field as lines (config.yaml also took IRC channels as one comma-separated text).
fn lines_of(v: &Value) -> String {
    match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
        Value::String(s) => s.split(',').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Longest message of the console (Telegram's own limit is 4096).
pub const MAX_MESSAGE: usize = 2000;

/// The connected bots and where they can write, for the console.
pub fn console(st: &AppState) -> Value {
    st.cfg()
        .get(CLIENTS)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let targets: Vec<Value> = st.bot.online(text(c, "id"))?.targets().iter().map(|(t, n)| json!({ "target": t, "name": n })).collect();
            Some(json!({ "id": c["id"], "name": name(c), "targets": targets }))
        })
        .collect()
}

/// Every bot's status by id, for the page to follow live.
pub fn statuses(st: &AppState) -> Value {
    let cfg = st.cfg();
    let all: Map<String, Value> = cfg.get(CLIENTS).as_array().into_iter().flatten().map(|c| (text(c, "id").to_string(), super::status(st, c))).collect();
    Value::Object(all)
}

/// Is it a bot? Discord without a token is only a webhook.
pub fn connects(c: &Value) -> bool {
    c["type"] != "discord" || !text(c, "token").is_empty()
}

/// The bots of the config that connect somewhere and are switched on.
pub fn wanted(cfg: &Config) -> Vec<(Kind, Value)> {
    cfg.get(CLIENTS)
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| truthy(&c["enabled"]) && connects(c))
        .filter_map(|c| Some((Kind::parse(text(c, "type"))?, c.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_cfg;
    use super::*;

    #[test]
    fn import_keeps_bots_and_drops_the_examples() {
        let cfg = test_cfg(json!({
            "clients": [
                { "type": "tg", "enabled": false, "token": "", "pollrate": 1001 },
                { "type": "matrix", "enabled": false, "token": "", "channels": [] },
                { "type": "irc", "enabled": false, "host": "irc.example.net" },
                { "type": "irc", "enabled": true, "network": "n", "host": "irc.n.net", "password": "pw", "channels": "#a, #b" },
                { "type": "discord", "webhook_url": "https://discord.com/api/webhooks/1/x" },
                { "type": "icq", "enabled": true },
            ],
            "admins": [{}, { "prefix": "a!1@Telegram", "level": "100" }],
        }));
        let bots = import(&cfg, CLIENTS);
        let bots = bots.as_array().unwrap();
        assert_eq!(bots.iter().map(name).collect::<Vec<_>>(), ["IRC: n", "Discord"]);
        assert_eq!((bots[0]["password"].as_str(), lines_of(&bots[0]["channels"]).as_str()), (Some("pw"), "#a\n#b"));
        assert_eq!(bots[1]["enabled"], json!(true), "the webhook was used without a switch");
        assert_ne!(bots[0]["id"], bots[1]["id"]);
        assert_eq!(import(&cfg, ADMINS), json!([{ "prefix": "a!1@Telegram", "level": 100 }]));
        assert_eq!(import(&test_cfg(json!({})), CLIENTS), json!([]));
    }

    #[test]
    fn forms_are_checked() {
        let form = |extra: Value| {
            let mut b = json!({
                "enabled": ["off", "on"], "network": "n", "host": "irc.n.net", "port": "6697", "ssl": ["off", "on"], "selfSigned": "off",
                "nickname": "bot", "username": "", "realname": "", "sasl": "off", "password": "", "channels": "#a\r\n\r\n #b ",
            });
            b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            b
        };
        let irc = from_form(&blank("irc"), &form(json!({ "password": "pw" }))).unwrap();
        assert_eq!((&irc["enabled"], &irc["port"], &irc["channels"]), (&json!(true), &json!(6697), &json!(["#a", "#b"])));
        assert_eq!((&irc["username"], &irc["password"]), (&json!("bot"), &json!("pw")));
        let bad = |b: Value| from_form(&irc, &form(b)).unwrap_err().0;
        assert_eq!(bad(json!({ "port": "0" })), "port");
        assert_eq!(bad(json!({ "host": "irc://x" })), "host");
        assert_eq!(bad(json!({ "nickname": "a b" })), "nickname");
        assert_eq!(bad(json!({ "realname": "a\nQUIT" })), "realname");
        assert_eq!(bad(json!({ "channels": "#a,#b" })), "channels");
        assert_eq!(bad(json!({ "host": "" })), "host", "needed while it is on");
        assert!(from_form(&irc, &form(json!({ "host": "", "enabled": "off", "password_clear": "on" }))).is_ok());
        // the password: empty keeps it, the box removes it, another server needs it again
        assert_eq!(from_form(&irc, &form(json!({}))).unwrap()["password"], json!("pw"));
        assert_eq!(from_form(&irc, &form(json!({ "password_clear": "on" }))).unwrap()["password"], json!(""));
        for elsewhere in [json!({ "host": "evil.example" }), json!({ "port": "7000" }), json!({ "ssl": "off" })] {
            assert_eq!(bad(elsewhere), "password");
        }
        assert_eq!(from_form(&irc, &form(json!({ "host": "new.net", "password": "pw2" }))).unwrap()["password"], json!("pw2"));

        let mut m = blank("matrix");
        m["token"] = json!("secret");
        let e = from_form(&m, &json!({ "enabled": "on", "baseUrl": "https://evil.example", "token": "" })).unwrap_err();
        assert_eq!(e.0, "token");
        assert_eq!(from_form(&m, &json!({ "upload_channel_id": "#room:x" })).unwrap_err().0, "upload_channel_id");
        assert_eq!(from_form(&m, &json!({ "baseUrl": "javascript:x" })).unwrap_err().0, "baseUrl");
        assert_eq!(from_form(&blank("tg"), &json!({ "enabled": "on", "token": "" })).unwrap_err().0, "token");
        assert_eq!(from_form(&blank("tg"), &json!({ "enabled": "on", "token": "1:a/../x" })).unwrap_err().0, "token");
        assert_eq!(from_form(&blank("discord"), &json!({ "webhook_url": "http://x" })).unwrap_err().0, "webhook_url");
        // Discord: a webhook, a bot or both
        let d = |b: Value| from_form(&blank("discord"), &b);
        assert_eq!(d(json!({ "enabled": "on", "token": "", "webhook_url": "" })).unwrap_err().0, "token");
        assert!(!connects(&d(json!({ "enabled": "on", "webhook_url": "https://discord.com/api/webhooks/1/x" })).unwrap()));
        assert!(connects(&d(json!({ "enabled": "on", "token": "MTA.a-b.c_d", "upload_channel_id": "123456789012345678" })).unwrap()));
        assert_eq!(d(json!({ "enabled": "on", "token": "Bot MTA.x" })).unwrap_err().0, "token");
        assert_eq!(d(json!({ "upload_channel_id": "#uploads" })).unwrap_err().0, "upload_channel_id");
    }

    #[test]
    fn admins_are_checked() {
        assert_eq!(admin_from_form(&json!({ "prefix": " a!1@Telegram ", "level": "50" })), Ok(json!({ "prefix": "a!1@Telegram", "level": 50 })));
        assert_eq!(admin_from_form(&json!({ "prefix": "alice", "level": "50" })).unwrap_err().0, "prefix");
        for l in ["0", "101", "x", ""] {
            assert_eq!(admin_from_form(&json!({ "prefix": "a!b", "level": l })).unwrap_err().0, "level");
        }
    }

    #[test]
    fn only_the_connection_restarts_a_bot() {
        let a = json!({ "id": "1", "type": "matrix", "token": "t", "upload_channel_id": "!a" });
        let mut b = a.clone();
        b["upload_channel_id"] = json!("!b");
        b[NEEDS_LINK] = json!(false);
        b[TRIGGER] = json!("");
        assert_eq!(connection(&a), connection(&b));
        b["token"] = json!("u");
        assert_ne!(connection(&a), connection(&b));
        assert_eq!(changed(&a, &b), ["token", "upload_channel_id", NEEDS_LINK]);
        for (word, ok) in [("yoink", true), (".up", true), ("w!", true), ("", true), ("!LINK", false), ("two words", false), (&"x".repeat(21), false)] {
            assert_eq!(from_form(&a, &json!({ TRIGGER: word })).is_ok(), ok, "{word}");
        }
        // on unless it was switched off, also for bots saved before there was a switch
        assert!(needs_link(&a) && !needs_link(&b));
        assert!(!needs_link(&from_form(&b, &json!({})).unwrap()), "a form without it changes nothing");
        assert!(needs_link(&from_form(&b, &json!({ NEEDS_LINK: ["off", "on"] })).unwrap()));
        assert!(!display_names(&json!({ "type": "tg" })) && !display_names(&json!({ "type": "discord" })));
        assert!(display_names(&json!({ "type": "matrix" })) && !display_names(&json!({ "type": "matrix", DISPLAY_NAMES: false })));
        let on = from_form(&b, &json!({ DISPLAY_NAMES: ["off", "on"] })).unwrap();
        assert!(display_names(&on) && display_names(&from_form(&on, &json!({})).unwrap()));
        assert!(!display_names(&from_form(&on, &json!({ DISPLAY_NAMES: "off" })).unwrap()));
    }
}
