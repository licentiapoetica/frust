//! Chat commands (`src/inc/trigger/*.mjs`, except `parser.mjs` → `parser.rs`).
//!
//! Dropped: `trigger/debug.mjs` `!f0ck debug <js>` (ran arbitrary JavaScript in a `vm` context with
//! access to the bot and the database — remote code execution for anyone matching an admin prefix),
//! the inactive `gib f0ck`, `!tags add`/`!tags remove` triggers and `!f0ck cache` (toggled a flag
//! the server no longer has).

use super::events::Runtime;
use super::pipeline;
use super::{Client, Kind, Message, User, get_level};
use crate::config::Config;
use crate::db::RowExt;
use crate::sql;
use anyhow::Result;
use futures::future::BoxFuture;
use serde_json::json;
use std::sync::Arc;

pub type Handler = fn(Arc<Runtime>, Message) -> BoxFuture<'static, Result<()>>;

/// Trigger pattern: a fixed regex or one built from the config and the bot's upload command.
pub enum Call {
    Re(&'static str),
    Dyn(fn(&Config, &str) -> String),
}

impl Call {
    pub fn pattern(&self, cfg: &Config, word: &str) -> String {
        match self {
            Call::Re(s) => s.to_string(),
            Call::Dyn(f) => f(cfg, word),
        }
    }
}

/// `new self.trigger({ name, call, level, active, clients, f })`
pub struct Trigger {
    pub name: &'static str,
    pub call: Call,
    pub level: i64,
    pub active: bool,
    pub clients: &'static [Kind],
    /// Shown by `!help` (None = hidden, like the old ignore list).
    pub help: Option<&'static str>,
    pub f: Handler,
}

macro_rules! h {
    ($f:path) => {
        |rt, e| Box::pin($f(rt, e))
    };
}

pub fn all() -> Vec<Trigger> {
    let t = |name, call, level, clients, help, f| Trigger { name, call, level, active: true, clients, help, f };
    vec![
        t("level", Call::Re(r"(?i)^!level (.*)"), 0, Kind::ALL, None, h!(level)),
        t("self", Call::Re(r"(?i)^!self$"), 0, Kind::ALL, None, h!(self_info)),
        t("delete", Call::Re(r"(?i)^!(del|rm) .*"), 100, Kind::ALL, Some("!del <id or slug> ..."), h!(delete)),
        t("recover", Call::Re(r"(?i)^!(recover) .*"), 100, Kind::ALL, None, h!(recover)),
        t("f0ckgag", Call::Dyn(|cfg, _| f0ckgag_pattern(cfg)), 0, Kind::ALL, None, h!(f0ckgag)),
        t("f0ck", Call::Re(r"(?i)^!f0ck .*"), 100, Kind::ALL, None, h!(f0ck)),
        t("help", Call::Re(r"(?i)^!help$"), 0, Kind::ALL, Some("!help"), h!(help)),
        t("invite_matrix", Call::Re(r"(?i)^!invite$"), 0, &[Kind::Matrix], Some("!invite"), h!(invite_matrix)),
        t("matrix_link", Call::Re(r"(?i)(^!link(?:\s+(.+))?$)|(^(?:[a-z0-9]{6}|[0-9a-f]{64})$)"), 0, &[Kind::Matrix], None, h!(matrix_link)),
        t("telegram_link", Call::Re(r"(?i)^!link(?:\s+(.+))?$"), 0, &[Kind::Tg], None, h!(telegram_link)),
        t("irc_link", Call::Re(r"(?i)^!link(?:\s+(.+))?$"), 0, &[Kind::Irc], None, h!(irc_link)),
        t("invite_discord", Call::Re(r"(?i)^!invite$"), 0, &[Kind::Discord], Some("!invite"), h!(invite_discord)),
        t("discord_link", Call::Re(r"(?i)^!link(?:\s+(.+))?$|^[0-9a-f]{64}$"), 0, &[Kind::Discord], None, h!(discord_link)),
        t("tags show", Call::Re(r"(?i)^!tags show [A-Za-z0-9_-]+$"), 100, Kind::ALL, None, h!(tags_show)),
        t("thumbnailer", Call::Re(r"(?i)^!thumb .*"), 100, Kind::ALL, None, h!(thumbnailer)),
        t("parser", Call::Dyn(|_, word| super::parser::pattern(word)), 0, Kind::ALL, None, h!(super::parser::run)),
    ]
}

fn url_full(cfg: &Config) -> String {
    cfg.url_full().to_string()
}

// ── debug.mjs (safe parts) ──────────────────────────────────────────────────

async fn level(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let name = e.message.trim().get(7..).unwrap_or("").trim();
    let prefix = e.cached_user(name).and_then(|u| u["prefix"].as_str().map(str::to_string)).unwrap_or_default();
    let (level, verified) = get_level(&rt.st.cfg(), &User { prefix, ..Default::default() });
    e.reply(&json!({ "level": level, "verified": verified }).to_string()).await;
    Ok(())
}

async fn self_info(_rt: Arc<Runtime>, e: Message) -> Result<()> {
    let me = serde_json::to_string(&e.user)?;
    // Discord reads the _ of a name as markup: as code it can be copied
    e.reply(&if e.kind == Kind::Discord { format!("[pre]{}[/pre]", me.replace('`', "'")) } else { me }).await;
    Ok(())
}

// ── delete.mjs ──────────────────────────────────────────────────────────────

/// An item id from a command argument: a numeric id or a slug (album items resolve to their item).
/// Ids 0 and 1 are never touched.
async fn resolve_item(st: &crate::state::AppState, arg: &str) -> Option<i32> {
    crate::f0cklib::resolve_numeric_item_id(st, arg).await.and_then(|id| i32::try_from(id).ok()).filter(|id| *id > 1)
}

/// `!del` — admins only (level 100, like the website, where only admins and moderators delete
/// items). The old uploader exception (same nick, channel and network within 10 minutes) is gone:
/// IRC nicks aren't authenticated, so anyone could take the nick and delete the upload.
async fn delete(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let st = &rt.st;
    let cfg = st.cfg();
    if get_level(&cfg, &e.user).0 < 100 {
        // the trigger level already keeps others out; this guards against a lowered level
        return Ok(());
    }
    let mut deleted = vec![];
    for arg in &e.args {
        let Some(id) = resolve_item(st, arg).await else {
            e.reply(&format!("f0ck {arg}: f0ck not found")).await;
            continue;
        };
        let Some(item) = sql!("SELECT dest FROM items WHERE id = ", id, " AND active = true LIMIT 1").fetch_optional(&st.db).await? else {
            e.reply(&format!("f0ck {arg}: f0ck not found")).await;
            continue;
        };
        sql!("UPDATE items SET active = false, is_deleted = true WHERE id = ", id).execute(&st.db).await?;
        crate::routes::reports::resolve_for_deleted_items(st, vec![id], None).await;
        crate::media::delete::trash_item(st, id as i64, &item.string("dest")).await?;
        deleted.push(arg.clone());
    }
    e.reply(&format!("deleted {}/{} f0cks ({})", deleted.len(), e.args.len(), deleted.join(","))).await;
    Ok(())
}

async fn recover(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let st = &rt.st;
    let mut recovered = vec![];
    for arg in &e.args {
        let Some(id) = resolve_item(st, arg).await else {
            e.reply(&format!("f0ck {arg}: f0ck not found")).await;
            continue;
        };
        let Some(item) = sql!("SELECT dest FROM items WHERE id = ", id, " AND active = false AND is_purged = false LIMIT 1").fetch_optional(&st.db).await?
        else {
            e.reply(&format!("f0ck {arg}: f0ck not found")).await;
            continue;
        };
        crate::media::delete::publish_item(st, id as i64, &item.string("dest")).await?;
        // fix: also clear is_deleted (the old code left recovered items flagged as deleted)
        sql!("UPDATE items SET active = true, is_deleted = false WHERE id = ", id).execute(&st.db).await?;
        recovered.push(arg.clone());
    }
    e.reply(&format!("recovered {}/{} f0cks ({})", recovered.len(), e.args.len(), recovered.join(","))).await;
    Ok(())
}

// ── f0ckgag.mjs ─────────────────────────────────────────────────────────────

/// Links to an item on this site. Group 3 is the id, the 11-character slug, or `b/<file>` (a direct
/// link to the media file, any name and extension), on the normal or the .onion address; it must be followed by the end of the path, so
/// `/notifications` isn't read as a slug.
fn f0ckgag_pattern(cfg: &Config) -> String {
    let mut host = cfg.str("main.url.regex").filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| regex::escape(cfg.domain()));
    if let Some(onion) = crate::tor_service::host(cfg) {
        host = format!("(?:{host}|{})", regex::escape(onion));
    }
    format!(
        r"(?i)(https?://{host})(/(?:video|image|audio|tag/[^/\s]+|user/[^/\s]+(?:/favs|/list/[^/\s]+)?|list/[^/\s]+|h/[^/\s]+))?/([0-9]+|[A-Za-z0-9_-]{{11}}|b/[A-Za-z0-9_-]+\.[A-Za-z0-9]{{1,5}})(?:[^A-Za-z0-9_-]|$)"
    )
}

/// The item part (id, slug or `b/<file>`) of the first link to this site in a message.
fn f0ckgag_target(re: &regex::Regex, msg: &str) -> Option<String> {
    re.captures(msg).and_then(|c| c.get(3)).map(|m| m.as_str().rsplit('/').next().unwrap_or("").to_string())
}

/// The link to an item (`url`, on the normal address) for the answer to `msg`: on the .onion address
/// when that is what the message linked to.
fn same_address(cfg: &Config, msg: &str, url: &str) -> String {
    let asked_onion = crate::tor_service::host(cfg).is_some_and(|h| msg.to_lowercase().contains(&h.to_lowercase()));
    match (asked_onion, cfg.str(crate::tor_service::ADDRESS), url.strip_prefix(cfg.url_full())) {
        (true, Some(onion), Some(path)) => format!("{}{path}", onion.trim_end_matches('/')),
        _ => url.replace("http://", "https://"),
    }
}

/// `new Date(stamp * 1e3).toString().slice(0, 24)`
fn js_date(stamp: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(stamp, 0).single().map(|d| d.format("%a %b %d %Y %H:%M:%S").to_string()).unwrap_or_default()
}

/// The bot's line about an item: `{title} - {rating} - {id} - by {user} - {size} - {mime} - {date}`,
/// without the title part when the item has none. The parts come already formatted for the client.
fn info_line(title: Option<&str>, rating: &str, id: &str, user: &str, size: &str, mime: &str, date: &str) -> String {
    let rest = format!("{rating} - {id} - by {user} - {size} - {mime} - {date}");
    match title {
        Some(t) => format!("{t} - {rest}"),
        None => rest,
    }
}

async fn f0ckgag(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let cfg = rt.st.cfg();
    let Some(re) = rt.regex(&f0ckgag_pattern(&cfg)) else { return Ok(()) };
    let Some(dat) = f0ckgag_target(&re, &e.message) else { return Ok(()) };
    let nsfl = cfg.nsfl_tag_id() as i32;
    let mut q = sql!(
        "SELECT i.id, i.mime, i.size, i.username, i.stamp, i.title,
           (SELECT t.tag FROM tags_assign ta JOIN tags t ON t.id = ta.tag_id WHERE ta.item_id = i.id AND ta.tag_id IN (1, 2, ",
        nsfl,
        ") ORDER BY ta.tag_id ASC LIMIT 1) AS rating
         FROM items i "
    );
    if dat.contains('.') {
        q.push("WHERE i.dest = ").bind(dat);
    } else {
        let Some(id) = crate::f0cklib::resolve_numeric_item_id(&rt.st, &dat).await.and_then(|i| i32::try_from(i).ok()) else {
            e.reply("no f0cks given! lol D:").await;
            return Ok(());
        };
        q.push("WHERE i.id = ").bind(id);
    }
    let Some(row) = q.push(" LIMIT 1").fetch_optional(&rt.st.db).await? else {
        e.reply("no f0cks given! lol D:").await;
        return Ok(());
    };
    let rating = row.str("rating").filter(|s| !s.is_empty()).unwrap_or("untagged").to_string();
    let id = row.i64("id").unwrap_or(0);
    let size = format!("~{}", crate::util::format_size(row.val("size")));
    let date = js_date(row.i64("stamp").unwrap_or(0));
    let (user, mime) = (row.string("username"), row.string("mime"));
    let title = super::chat_title(row.str("title"));
    let esc = crate::util::escape_html;
    match e.kind {
        Kind::Matrix => {
            let color = match rating.as_str() {
                "sfw" => "#00ff00",
                "nsfw" => "#ff0000",
                _ => "#888888",
            };
            let body = info_line(title.as_deref(), &rating, &format!("[{id}]"), &user, &size, &mime, &date);
            let rating_html = format!("<font color=\"{color}\"><b>{}</b></font>", esc(&rating));
            let html = info_line(title.as_deref().map(esc).as_deref(), &rating_html, &format!("[{id}]"), &esc(&user), &esc(&size), &esc(&mime), &esc(&date));
            e.reply_rich(&body, &html).await;
        }
        _ => {
            // IRC and Discord: the ID, not the link, so the same item isn't previewed a second time
            let (head, r) = if e.kind == Kind::Discord {
                (format!("[{id}]"), format!("[b]{rating}[/b]"))
            } else if e.kind == Kind::Irc {
                let color = match rating.as_str() {
                    "sfw" => "green",
                    "nsfw" => "red",
                    _ => "brown",
                };
                (format!("[{id}]"), format!("[color={color}]{rating}[/color]"))
            } else {
                (same_address(&cfg, &e.message, &super::item_url(&rt.st, id).await), rating)
            };
            e.reply(&info_line(title.as_deref(), &r, &head, &user, &size, &mime, &date)).await;
        }
    }
    Ok(())
}

// ── f0ck.mjs (admin commands) ───────────────────────────────────────────────

async fn dir_stats(dir: &std::path::Path) -> (usize, u64) {
    let (mut n, mut size) = (0, 0);
    if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(ent)) = rd.next_entry().await {
            n += 1;
            size += tokio::fs::metadata(ent.path()).await.map(|m| m.len()).unwrap_or(0);
        }
    }
    (n, size)
}

async fn f0ck(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let st = &rt.st;
    let cfg = st.cfg();
    let fs = |n: f64| crate::util::format_size_f(n);
    match e.args.first().map(String::as_str) {
        Some("stats") => {
            let (b, t, ca) = (dir_stats(&cfg.paths.b).await, dir_stats(&cfg.paths.t).await, dir_stats(&cfg.paths.ca).await);
            e.reply(&format!("{} f0cks: {}, {} thumbnails: {}, {} coverarts: {}", b.0, fs(b.1 as f64), t.0, fs(t.1 as f64), ca.0, fs(ca.1 as f64))).await;
        }
        Some("limit") => {
            let (max, large) = (st.settings.upload_limit(&cfg, false), st.settings.upload_limit(&cfg, true));
            e.reply(&format!("up to {} ({} with big uploads)", fs(max), fs(large))).await;
        }
        Some("thumb") => {
            let ids: Vec<i32> = sql!("SELECT id FROM items").fetch_scalar_list(&st.db).await?;
            let mut have = std::collections::HashSet::new();
            if let Ok(mut rd) = tokio::fs::read_dir(&cfg.paths.t).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    let name = ent.file_name().to_string_lossy().to_string();
                    if let Some(id) = name.strip_suffix(".webp").and_then(crate::thumbs::id_of).and_then(|i| i32::try_from(i).ok()) {
                        have.insert(id);
                    }
                }
            }
            let missing = ids.iter().filter(|i| !have.contains(i)).count();
            e.reply(&format!("{missing}, {}, {}", ids.len(), have.len())).await;
        }
        Some("uptime") => {
            let out = crate::proc::spawn_with(
                "sudo",
                &["-n", "systemctl", "status", "f0ck"],
                crate::proc::Opts { ignore_exit_code: true, quiet: true, ..Default::default() },
            )
            .await?;
            if let Some(line) = out.stdout_str().lines().nth(2) {
                e.reply(&line.trim().replace("Active: active (running)", "i'm active")).await;
            }
        }
        Some("restart") => {
            e.reply("hay hay patron, hemen!").await;
            tokio::spawn(async {
                if let Err(err) = crate::proc::spawn("sudo", &["-n", "systemctl", "restart", "f0ck"]).await {
                    tracing::error!("[BOT] restart failed: {err:#}");
                }
            });
        }
        Some("clearTmp") => {
            if let Ok(mut rd) = tokio::fs::read_dir(&cfg.paths.tmp).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    if ent.file_name() != ".empty" && ent.file_type().await.map(|t| t.is_file()).unwrap_or(false) {
                        let _ = tokio::fs::remove_file(ent.path()).await;
                    }
                }
            }
            e.reply("cleared lol").await;
        }
        Some("status") => {
            let c = pipeline::count_f0cks(st).await?;
            e.reply(&format!("tagged: {}; untagged: {}; sfw: {}; nsfw: {}; total: {}", c.tagged, c.untagged, c.sfw, c.nsfw, c.tagged + c.untagged)).await;
        }
        Some("help") => {
            e.reply("cmds: stats, limit, thumb, uptime, restart, clearTmp, status").await;
        }
        _ => {}
    }
    Ok(())
}

// ── help.mjs ────────────────────────────────────────────────────────────────

pub fn help_text(rt: &Runtime, kind: Kind, level: i64, trigger_word: &str) -> String {
    let mut cmds: Vec<String> =
        rt.triggers.iter().filter(|t| t.active && t.clients.contains(&kind) && t.level <= level).filter_map(|t| t.help.map(str::to_string)).collect();
    let rules = |bare_tags| super::parser::Rules::from_site(&rt.st.cfg(), rt.st.settings.min_tags(), bare_tags);
    cmds.push(match kind {
        Kind::Matrix | Kind::Tg | Kind::Discord => rules(true).usage(trigger_word, false),
        Kind::Irc => rules(false).usage(trigger_word, true),
    });
    cmds.sort();
    cmds.dedup();
    format_help(kind, &cmds)
}

fn format_help(kind: Kind, cmds: &[String]) -> String {
    if kind == Kind::Irc {
        // one line: the IRC client refuses messages with 5+ lines, and markdown doesn't render there
        return format!("[b]Available commands:[/b] {}", cmds.join(" | "));
    }
    format!("**Available Commands:**\n```\n{}\n```", cmds.join("\n"))
}

async fn help(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let cfg = rt.st.cfg();
    let level = get_level(&cfg, &e.user).0;
    let text = help_text(&rt, e.kind, level, &rt.st.bot.trigger(&cfg, &e.client));
    e.reply(&text).await;
    Ok(())
}

// ── matrix_invite.mjs ───────────────────────────────────────────────────────

async fn invite_matrix(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let Client::Matrix(matrix) = &e.client else { return Ok(()) };
    let st = &rt.st;
    let mxid = e.user.account.clone().unwrap_or_default();
    let full = url_full(&st.cfg());
    let session = match super::parser::linked_user(st, &e).await? {
        Some((uid, _)) => crate::app::user_session(st, uid).await,
        None => None,
    };
    let Some(session) = session.filter(|s| !s.banned) else {
        matrix.sendmsg(&mxid, &format!("Link your account first: get a token on {full}/settings, then send !link <TOKEN> to this bot.")).await;
        return Ok(());
    };
    let token = match crate::routes::apiv2::settings::create_invite(st, &session, Some((Kind::Matrix, &mxid))).await? {
        Ok(t) => t,
        Err(why) => {
            matrix.sendmsg(&mxid, &why).await;
            return Ok(());
        }
    };
    matrix.sendmsg(&mxid, &format!("**Your Invite Token:** {token}\n**Register here:** {full}/register?token={token}")).await;
    e.reply("I've sent you a direct message with your invite token.").await;
    Ok(())
}

/// `!invite` on Discord: an invite of the linked account, by direct message.
async fn invite_discord(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let Client::Discord(discord) = &e.client else { return Ok(()) };
    let st = &rt.st;
    let who = e.user.account.clone().unwrap_or_default();
    let full = url_full(&st.cfg());
    let session = match super::parser::linked_user(st, &e).await? {
        Some((uid, _)) => crate::app::user_session(st, uid).await,
        None => None,
    };
    let Some(session) = session.filter(|s| !s.banned) else {
        e.reply(&format!("Link your account first: get a token on {full}/settings#linked, then send me !link <TOKEN> in a direct message.")).await;
        return Ok(());
    };
    // a direct message has to get through before an invite is used up for it
    if e.discord_public() && !discord.dm(&who, "Here comes your invite.").await {
        e.reply(NO_DM).await;
        return Ok(());
    }
    let token = match crate::routes::apiv2::settings::create_invite(st, &session, Some((Kind::Discord, &who))).await? {
        Ok(t) => t,
        Err(why) => {
            e.reply(&why).await;
            return Ok(());
        }
    };
    discord.dm(&who, &format!("[b]Your Invite Token:[/b] {token}\n[b]Register here:[/b] {full}/register?token={token}")).await;
    if e.discord_public() {
        e.reply("I've sent you a direct message with your invite token.").await;
    }
    Ok(())
}

const NO_DM: &str = "I can't send you a direct message. Allow them in this server's privacy settings, or write to me first.";

// ── matrix_link.mjs / telegram_link.mjs ─────────────────────────────────────

enum LinkResult {
    Invalid,
    AlreadyLinked,
    Taken,
    Linked,
}

/// Link a chat account (`alias`, `kind` = `matrix`/`telegram`/`irc`/`discord`) to the website user owning `token`.
/// Fix: tokens expire (`link_token.expires_at`, 10 minutes) — the old code accepted them forever.
async fn link_account(rt: &Runtime, token: &str, alias: &str, kind: &str, case_insensitive: bool) -> Result<LinkResult> {
    let db = &rt.st.db;
    let Some(user_id) = sql!("SELECT user_id FROM link_token WHERE token = ", token, " AND (expires_at IS NULL OR expires_at > LOCALTIMESTAMP) LIMIT 1")
        .fetch_optional(db)
        .await?
        .and_then(|r| r.i64("user_id"))
    else {
        return Ok(LinkResult::Invalid);
    };
    let alias_cmp = if case_insensitive { "lower(alias) = lower(" } else { "alias = (" };
    let mut q = sql!("SELECT 1 FROM user_alias WHERE userid = ", user_id as i32, " AND type = ", kind, " AND ");
    q.push(alias_cmp).bind(alias).push(")");
    if q.fetch_optional(db).await?.is_some() {
        return Ok(LinkResult::AlreadyLinked);
    }
    let mut q = sql!("SELECT 1 FROM user_alias WHERE type = ", kind, " AND ");
    q.push(alias_cmp).bind(alias).push(")");
    if q.fetch_optional(db).await?.is_some() {
        return Ok(LinkResult::Taken);
    }
    let mut tx = db.begin().await?;
    sql!("INSERT INTO user_alias (userid, alias, type) VALUES (", user_id as i32, ", ", alias, ", ", kind, ") ON CONFLICT DO NOTHING")
        .execute(&mut *tx)
        .await?;
    sql!("DELETE FROM link_token WHERE token = ", token).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(LinkResult::Linked)
}

async fn matrix_link(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let Client::Matrix(matrix) = &e.client else { return Ok(()) };
    let explicit = e.message.to_lowercase().starts_with("!link");
    let raw = e.args.first().cloned().unwrap_or_else(|| e.message.clone());
    let token = raw.replacen("!link", "", 1).trim().to_uppercase();
    let alias = e.user.account.clone().unwrap_or_default();
    if token.is_empty() {
        matrix.sendmsg(&alias, "Please paste your link token here.").await;
        if !e.channelid.contains(&alias) {
            e.reply("I've sent you a DM. Please paste your token there.").await;
        }
        return Ok(());
    }
    match link_account(&rt, &token, &alias, "matrix", true).await {
        Ok(LinkResult::Invalid) => {
            // a random 6-character message that isn't a token is ignored silently
            if explicit {
                e.reply("Invalid or expired token. Please generate a new one.").await;
            }
        }
        Ok(LinkResult::AlreadyLinked) => {
            e.reply("This Matrix account is already linked to your website profile.").await;
        }
        Ok(LinkResult::Taken) => {
            e.reply("This Matrix account is already linked to a different website profile.").await;
        }
        Ok(LinkResult::Linked) => {
            e.reply_rich(
                &format!("Successfully linked Matrix account {alias} to your website profile!"),
                &format!("Successfully linked Matrix account <b>{}</b> to your website profile!", crate::util::escape_html(&alias)),
            )
            .await;
        }
        Err(err) => {
            tracing::error!("[Matrix Link] Error: {err:#}");
            if explicit {
                e.reply("An internal error occurred while linking your account.").await;
            }
        }
    }
    Ok(())
}

async fn telegram_link(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let full = url_full(&rt.st.cfg());
    let token = e.args.first().map(|s| s.trim().to_uppercase()).unwrap_or_default();
    if token.is_empty() {
        e.reply(&format!("Please generate a link token on the website at {full}/settings and then send: !link <TOKEN>")).await;
        return Ok(());
    }
    let alias = e.user.account.clone().unwrap_or_default();
    let text = match link_account(&rt, &token, &alias, "telegram", false).await {
        Ok(LinkResult::Invalid) => "Invalid or expired token. Please generate a new one at the website settings page.".to_string(),
        Ok(LinkResult::AlreadyLinked) => "This Telegram account is already linked to your website profile.".to_string(),
        Ok(LinkResult::Taken) => "This Telegram account is already linked to a different website profile.".to_string(),
        Ok(LinkResult::Linked) => {
            let name = e.user.username.as_ref().map(|u| format!("@{u}")).unwrap_or_else(|| e.user.nick.clone());
            format!("Successfully linked Telegram account {name} (ID: {alias}) to your website profile!")
        }
        Err(err) => {
            tracing::error!("[Telegram Link] Error: {err:#}");
            "An internal error occurred while linking your account.".to_string()
        }
    };
    e.reply(&text).await;
    Ok(())
}

/// `!link <TOKEN>` on Discord, or the token alone. Only in a direct message: one posted in a server
/// is deleted, as anyone there could link their own account with it.
async fn discord_link(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let Client::Discord(discord) = &e.client else { return Ok(()) };
    let full = url_full(&rt.st.cfg());
    let command = e.message.to_lowercase().starts_with("!link");
    let token = if command { e.args.first().cloned().unwrap_or_default() } else { e.message.clone() }.trim().to_uppercase();
    let alias = e.user.account.clone().unwrap_or_default();
    let how = format!("Generate a link token at {full}/settings#linked and send it here: !link <TOKEN>");
    if e.discord_public() {
        if !token.is_empty() {
            let gone = sql!("DELETE FROM link_token WHERE token = ", token).execute(&rt.st.db).await?;
            if command || gone > 0 {
                e.reply(&format!("Never post your token where others can read it. It no longer works: generate a new one at {full}/settings#linked and send it to me in a direct message.")).await;
            }
        } else if discord.dm(&alias, &how).await {
            e.reply("I've sent you a direct message. Send me your token there.").await;
        } else {
            e.reply(NO_DM).await;
        }
        return Ok(());
    }
    if token.is_empty() {
        e.reply(&how).await;
        return Ok(());
    }
    let text = match link_account(&rt, &token, &alias, "discord", false).await {
        Ok(LinkResult::Invalid) => format!("Invalid or expired token. Please generate a new one at {full}/settings#linked"),
        Ok(LinkResult::AlreadyLinked) => "This Discord account is already linked to your website profile.".to_string(),
        Ok(LinkResult::Taken) => "This Discord account is already linked to a different website profile.".to_string(),
        Ok(LinkResult::Linked) => format!("Successfully linked your Discord account (ID: {alias}) to your website profile!"),
        Err(err) => {
            tracing::error!("[Discord Link] Error: {err:#}");
            "An internal error occurred while linking your account.".to_string()
        }
    };
    e.reply(&text).await;
    Ok(())
}

/// `!link <TOKEN>` on IRC (new: IRC had no linking, so uploads were credited to whoever held a
/// nick). Only in a private message, and only while the nick is identified to services (fresh
/// WHOIS: user mode +r / logged in); the account linked is the services account, per network.
/// A token posted in a channel is deleted: anyone there could link their own account with it.
async fn irc_link(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let full = url_full(&rt.st.cfg());
    let bot = e.irc_bot_nick();
    let token = e.args.first().map(|s| s.trim().to_uppercase()).unwrap_or_default();
    if !e.irc_private() {
        if !token.is_empty() {
            sql!("DELETE FROM link_token WHERE token = ", token.clone()).execute(&rt.st.db).await?;
            e.reply(&format!("{}: never post your token in a channel. It has been deleted; generate a new one at {full}/settings#linked and send it with /msg {bot} !link <TOKEN>", e.user.nick)).await;
        } else {
            e.reply(&format!("{}: generate a token at {full}/settings#linked, then send /msg {bot} !link <TOKEN>", e.user.nick)).await;
        }
        return Ok(());
    }
    if token.is_empty() {
        e.reply(&format!("Generate a link token at {full}/settings#linked, then send: /msg {bot} !link <TOKEN>")).await;
        return Ok(());
    }
    let Some(account) = e.irc_identified().await else {
        e.reply("You must be identified with NickServ (user mode +r) to link your account. Identify and try again.").await;
        return Ok(());
    };
    let alias = super::irc_alias(&account, &e.network);
    let text = match link_account(&rt, &token, &alias, "irc", true).await {
        Ok(LinkResult::Invalid) => format!("Invalid or expired token. Please generate a new one at {full}/settings#linked"),
        Ok(LinkResult::AlreadyLinked) => format!("The IRC account {account} is already linked to your website profile."),
        Ok(LinkResult::Taken) => format!("The IRC account {account} is already linked to a different website profile."),
        Ok(LinkResult::Linked) => format!("Successfully linked IRC account {account} ({}) to your website profile!", e.network),
        Err(err) => {
            tracing::error!("[IRC Link] Error: {err:#}");
            "An internal error occurred while linking your account.".to_string()
        }
    };
    e.reply(&text).await;
    Ok(())
}

// ── tags.mjs ────────────────────────────────────────────────────────────────

async fn tags_show(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let arg = e.args.get(1).map(String::as_str).unwrap_or("");
    let Some(id) = crate::f0cklib::resolve_numeric_item_id(&rt.st, arg).await.filter(|i| *i > 0) else {
        e.reply("lol no").await;
        return Ok(());
    };
    let link = super::item_url(&rt.st, id).await;
    let tags: Vec<String> = pipeline::get_tags(&rt.st, id).await?.iter().map(|t| t.string("tag")).collect();
    if tags.is_empty() {
        e.reply(&format!("item {link} has no tags!")).await;
    } else {
        e.reply(&format!("item {link} is tagged as: {}", tags.join(", "))).await;
    }
    Ok(())
}

// ── thumbnails.mjs ──────────────────────────────────────────────────────────

async fn thumbnailer(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let st = &rt.st;
    let mut done = vec![];
    for arg in &e.args {
        let Some(id) = resolve_item(st, arg).await else {
            e.reply(&format!("f0ck {arg}: f0ck not found")).await;
            continue;
        };
        let Some(item) = sql!("SELECT id, dest, mime, src FROM items WHERE id = ", id, " AND active = true LIMIT 1").fetch_optional(&st.db).await? else {
            e.reply(&format!("f0ck {arg}: f0ck not found")).await;
            continue;
        };
        pipeline::gen_thumbnail(st, &item.string("dest"), &item.string("mime"), id as i64, &item.string("src"), false).await?;
        done.push(arg.clone());
    }
    e.reply(&format!("thumbnails: {}/{} ({})", done.len(), e.args.len(), done.join(","))).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::tests::test_cfg;

    #[test]
    fn patterns_compile_and_match() {
        let cfg = test_cfg(json!({ "main": { "url": { "full": "https://f0ck.me", "domain": "f0ck.me", "regex": "f0ck\\.me" }, "trigger": "!w" } }));
        for t in all() {
            regex::Regex::new(&t.call.pattern(&cfg, "!w")).unwrap_or_else(|e| panic!("{}: {e}", t.name));
        }
        let re = |name: &str| regex::Regex::new(&all().into_iter().find(|t| t.name == name).unwrap().call.pattern(&cfg, "!w")).unwrap();
        assert!(re("delete").is_match("!rm 123"));
        assert!(!re("delete").is_match("!rm"));
        assert!(re("matrix_link").is_match("ab12cd"));
        assert!(re("matrix_link").is_match("!link AB12CD"));
        // current link tokens: 64 upper-case hex characters, pasted on their own in the DM
        let token = crate::util::generate_token().to_uppercase();
        assert!(re("matrix_link").is_match(&token));
        assert!(!re("matrix_link").is_match(&format!("{token}0")));
        assert!(!re("matrix_link").is_match("just some chat message"));
        assert!(re("tags show").is_match("!tags show 12"));
        assert!(re("tags show").is_match("!tags show AbC_dEf-123"));
        assert_eq!(all().into_iter().find(|t| t.name == "delete").unwrap().level, 100);
        let g = re("f0ckgag");
        let t = |m: &str| f0ckgag_target(&g, m);
        assert_eq!(t("look https://f0ck.me/video/1234 lol").as_deref(), Some("1234"));
        assert_eq!(t("https://f0ck.me/AbC_dEf-123").as_deref(), Some("AbC_dEf-123"));
        assert_eq!(t("see https://f0ck.me/tag/cats/AbC_dEf-123?x=1").as_deref(), Some("AbC_dEf-123"));
        assert_eq!(t("https://f0ck.me/b/abcdefgh.mp4").as_deref(), Some("abcdefgh.mp4"));
        // direct links to current uploads: 48 hex characters, any extension
        let hex = "0123456789abcdef".repeat(3);
        assert_eq!(t(&format!("lol https://f0ck.me/b/{hex}.webp")).as_deref(), Some(format!("{hex}.webp").as_str()));
        assert_eq!(t(&format!("https://f0ck.me/b/{hex}.m4a?x=1")).as_deref(), Some(format!("{hex}.m4a").as_str()));
        // longer path words aren't slugs
        assert_eq!(t("https://f0ck.me/notifications"), None);
        assert!(g.is_match("https://f0ck.me/user/x/favs/77"));
        // lists (once halls: /h/ links still work)
        assert!(g.is_match("https://f0ck.me/list/best/77"));
        assert!(g.is_match("https://f0ck.me/user/x/list/mine/77"));
        assert!(g.is_match("https://f0ck.me/h/best/77"));
        assert!(!g.is_match("https://example.com/1234"));
    }

    /// Links to the site's .onion address get the same answer, with a link to the same address.
    #[test]
    fn onion_links_are_the_site_too() {
        let onion = "gzt2k3zl2ia3wbodieqsz6dwardmmzl5lmq2nvdfftjqpxajw7yf6wyd.onion";
        let full = format!("http://{onion}");
        let cfg = |onion: &str| test_cfg(json!({ "main": { "url": { "full": "https://f0ck.me", "domain": "f0ck.me" }, "onion": onion } }));
        let target = |c: &Config, m: &str| f0ckgag_target(&regex::Regex::new(&f0ckgag_pattern(c)).unwrap(), m);
        let c = cfg(&full);
        assert_eq!(target(&c, &format!("look {full}/1234 lol")).as_deref(), Some("1234"));
        assert_eq!(target(&c, &format!("{full}/tag/cats/AbC_dEf-123")).as_deref(), Some("AbC_dEf-123"));
        assert_eq!(target(&c, &format!("{full}/b/abcdefgh.mp4")).as_deref(), Some("abcdefgh.mp4"));
        assert_eq!(target(&c, "https://f0ck.me/1234").as_deref(), Some("1234"));
        assert_eq!(target(&c, &format!("http://a{onion}/1234")), None, "another site's");
        assert_eq!(target(&cfg(""), &format!("{full}/1234")), None);
        assert_eq!(target(&cfg(""), "https:///1234"), None, "no address isn't an empty one");

        assert_eq!(same_address(&c, &format!("{full}/1234"), "https://f0ck.me/1234"), format!("{full}/1234"));
        assert_eq!(same_address(&c, "https://f0ck.me/1234", "https://f0ck.me/1234"), "https://f0ck.me/1234");
        assert_eq!(same_address(&cfg(""), "https://f0ck.me/1234", "https://f0ck.me/1234"), "https://f0ck.me/1234");
    }

    #[test]
    fn info_line_order() {
        let d = "Sun Mar 16 2025 14:14:13";
        assert_eq!(
            info_line(Some("PUN☆PUN☆マンの逆襲"), "sfw", "[33348]", "wizard", "~1021.05 kB", "video/webm", d),
            "PUN☆PUN☆マンの逆襲 - sfw - [33348] - by wizard - ~1021.05 kB - video/webm - Sun Mar 16 2025 14:14:13"
        );
        assert_eq!(info_line(None, "nsfw", "[1]", "x", "~1 kB", "image/png", d), "nsfw - [1] - by x - ~1 kB - image/png - Sun Mar 16 2025 14:14:13");
    }

    #[test]
    fn help_fits_irc() {
        let cmds: Vec<String> = ["!del <id> ...", "!help", "!w <url> or attachment"].iter().map(|s| s.to_string()).collect();
        let text = format_help(Kind::Irc, &cmds);
        let lines = crate::bot::irc::build_lines(crate::bot::Mode::Normal, "#c", &text).expect("IRC refuses the help text");
        assert_eq!(lines, vec!["PRIVMSG #c :\x02Available commands:\x02 !del <id> ... | !help | !w <url> or attachment"]);
        assert!(format_help(Kind::Matrix, &cmds).contains("```\n!del <id> ...\n!help\n"));
    }
}
