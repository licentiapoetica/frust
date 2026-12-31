//! Link/media posting from chat (`src/inc/trigger/parser.mjs`): finds links (or Telegram media,
//! or a replied-to Matrix/Telegram file), downloads them with yt-dlp/curl/the Matrix media API,
//! checks size/mime/reposts and adds the item to the site.
//!
//! Flow per platform:
//! * IRC: any link in a channel whose name contains `main.upload_channel_keyword` (`w0bm`),
//!   or anywhere with the trigger (`!w`). IRC follows the site's rating/tag rules (tags only after `-t`).
//! * Discord: like Matrix, with the files attached to the message or to the one it replies to. What
//!   the command leaves out is asked for with buttons (menu.rs), unless the bot's settings say otherwise.
//! * Telegram/Matrix: `!w -sfw|-nsfw|-nsfl -t tag1, tag2` (site rating/tag rules), account must be linked
//!   (`!link`) unless the bot's settings say otherwise; Matrix only in `upload_channel_id` if set; Telegram also forwarded messages and the
//!   rest of a media group started with `!w`.

use super::card::{self, Told};
use super::card_tg;
use super::events::Runtime;
use super::{Client, Kind, Message, discord, get_level, menu, pipeline};
use crate::config::Config;
use crate::db::RowExt;
use crate::perms::{self, P};
use crate::sql;
use anyhow::Result;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ALL: &str = r"https?://([A-Za-z0-9_-]+(?:(?:\.[A-Za-z0-9_-]+)+))([A-Za-z0-9_.,@?^=%&:/~+#-]*[A-Za-z0-9_@?^=%&/~+#-])?";
static RE_ALL: Lazy<Regex> = Lazy::new(|| Regex::new(&format!("(?i){ALL}")).unwrap());
static RE_YT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:youtube\.com/\S*(?:(?:/e(?:mbed))?/|watch/?\?(?:\S*?&?v=))|youtu\.be/)([a-zA-Z0-9_-]{6,11})").unwrap());
static RE_IMGUR: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?:https?:)?//([A-Za-z0-9_]+\.)?imgur\.com/\S+").unwrap());
static RE_4CHAN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)https?://i\.4cdn\.org/([A-Za-z0-9_]+)/([0-9]+)\.([A-Za-z0-9_]{3,4})").unwrap());
static RE_INSTA: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?im)(?:https?://www\.)?instagram\.com\S*?/(?:p|reel)/([A-Za-z0-9_]{11})/?").unwrap());
static RE_PH: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:https?://)?(?:[A-Za-z0-9_]+\.)?pornhub\.(?:com|org)/view_video\.php\?viewkey=([A-Za-z0-9_-]+)").unwrap());
static RE_IGNORE: Lazy<Regex> = Lazy::new(|| Regex::new(r"!i(gnore)?\b").unwrap());
static RE_SFW: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?:^|\s)-sfw\b").unwrap());
static RE_NSFW: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?:^|\s)-nsfw\b").unwrap());
static RE_NSFL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?:^|\s)-nsfl\b").unwrap());
static RE_TAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)-t\s+(\S.*)").unwrap());
static RE_FLAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*-(nsfw|sfw|nsfl)\b").unwrap());
static RE_T_FLAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*-t\b").unwrap());

const PC_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/121.0.0.0 Safari/537.36";
use crate::media::youtube_cookies::CookieFile;

const FMT: &str = crate::media::YTDLP_FORMAT;
const FMT_IMGUR: &str = "bv*[height<=1080][url^=http]+ba[url^=http]/b[height<=1080][url^=http]";
const TG_MEDIA_KEYS: [&str; 7] = ["video", "audio", "photo", "document", "animation", "voice", "video_note"];

/// Media groups (Telegram albums) whose first message carried `!w`.
static MEDIA_GROUPS: Lazy<Mutex<HashSet<String>>> = Lazy::new(|| Mutex::new(HashSet::new()));

pub fn trigger_word(cfg: &Config) -> String {
    cfg.str_or("main.trigger", "!w").split_whitespace().next().unwrap_or("!w").to_string()
}

/// Trigger pattern: any link, or a message starting with the upload command.
pub fn pattern(word: &str) -> String {
    format!(r"(?i){ALL}|^{}", command(word).trim_start_matches(LEAD))
}

const LEAD: &str = r"(?:^|\s)";

/// The upload command in a message (`!w`, also `!w0bm`), as a regex. An ordinary word counts only at
/// the start of the message, as people also just use it.
fn command(word: &str) -> String {
    let plain = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let lead = if plain(word.chars().next()) { r"^\s*" } else { LEAD };
    let end = if plain(word.chars().last()) { r"(?:0bm)?\b" } else { r"(?:\s|$)" };
    format!("{lead}{}{end}", regex::escape(word))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Mxc,
    /// A file attached to a Discord message
    Discord,
    Pornhub,
    Instagram,
    Imgur,
    YouTube,
    FourChan,
    Generic,
}

/// The video of a YouTube link.
pub fn youtube_id(link: &str) -> Option<String> {
    RE_YT.captures(link).map(|c| c[1].to_string())
}

pub fn site(link: &str) -> Site {
    if link.starts_with("mxc://") {
        Site::Mxc
    } else if RE_PH.is_match(link) {
        Site::Pornhub
    } else if RE_INSTA.is_match(link) {
        Site::Instagram
    } else if RE_IMGUR.is_match(link) {
        Site::Imgur
    } else if RE_YT.is_match(link) {
        Site::YouTube
    } else if RE_4CHAN.is_match(link) {
        Site::FourChan
    } else {
        Site::Generic
    }
}

/// Links in a text, excluding links to this site.
pub fn extract_links(text: &str, domain: &str) -> Vec<String> {
    RE_ALL.find_iter(text).map(|m| m.as_str().to_string()).filter(|l| domain.is_empty() || !l.contains(domain)).collect()
}

/// What a chat upload must carry, from the same site config as the web upload
/// (`routes/uploads/upload.rs`): normally a rating plus the admin setting `min_tags`; in
/// `websrv.shitpost_mode` a rating only with `websrv.shitpost_require_rating` and
/// `websrv.shitpost_min_tags` tags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    pub rating_required: bool,
    pub min_tags: usize,
    /// `-nsfl` is accepted (`enable_nsfl`).
    pub nsfl: bool,
    /// Without `-t`, read the rest of the message as tags (Telegram/Matrix). IRC lines are chat
    /// text, so there tags are only taken after `-t`.
    pub bare_tags: bool,
}

impl Rules {
    pub fn from_site(cfg: &Config, min_tags_setting: i64, bare_tags: bool) -> Rules {
        if crate::settings::shitpost_mode(cfg) {
            Rules {
                rating_required: cfg.get("websrv.shitpost_require_rating") == &Value::Bool(true),
                min_tags: crate::config::as_int(cfg.get("websrv.shitpost_min_tags")).unwrap_or(0).max(0) as usize,
                nsfl: cfg.enable_nsfl(),
                bare_tags,
            }
        } else {
            Rules { rating_required: true, min_tags: min_tags_setting.max(0) as usize, nsfl: cfg.enable_nsfl(), bare_tags }
        }
    }

    /// Is this enough for an upload?
    pub fn met(&self, rating: Option<Rating>, tags: &[String]) -> bool {
        (rating.is_some() || !self.rating_required) && tags.len() >= self.min_tags
    }

    /// Usage line for replies, e.g. `!w <url> -sfw/-nsfw -t tag1, tag2 (rating and at least 2 tags required)`.
    pub fn usage(&self, trigger: &str, with_url: bool) -> String {
        let url = if with_url { " <url>" } else { "" };
        let flags = if self.nsfl { "-sfw/-nsfw/-nsfl" } else { "-sfw/-nsfw" };
        let rating = if self.rating_required { format!(" {flags}") } else { format!(" [{flags}]") };
        let tags = if self.min_tags > 0 { " -t tag1, tag2" } else { " [-t tag1, tag2]" };
        let need = match (self.rating_required, self.min_tags) {
            (true, 0) => " (rating required)".to_string(),
            (true, n) => format!(" (rating and at least {n} tag{} required)", if n == 1 { "" } else { "s" }),
            (false, 0) => String::new(),
            (false, n) => format!(" (at least {n} tag{} required)", if n == 1 { "" } else { "s" }),
        };
        format!("{trigger}{url}{rating}{tags}{need}")
    }
}

/// Upload rating, assigned as its rating tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rating {
    Sfw,
    Nsfw,
    Nsfl,
}

impl Rating {
    /// Tag id like the web upload: sfw = 1, nsfw = 2, nsfl = `nsfl_tag_id` (default 3).
    pub fn tag_id(self, cfg: &Config) -> i64 {
        match self {
            Rating::Sfw => 1,
            Rating::Nsfw => 2,
            Rating::Nsfl => cfg.nsfl_tag_id(),
        }
    }
}

/// Result of parsing `!w -sfw|-nsfw|-nsfl -t tags`.
#[derive(Debug, PartialEq, Eq)]
pub enum WArgs {
    /// `rating` is `None` only when the site doesn't require one.
    Ok {
        rating: Option<Rating>,
        tags: Vec<String>,
    },
    /// Nothing given although something is required.
    Help,
    BothRatings,
    MissingRating,
    /// `-nsfl` while `enable_nsfl` is off.
    NsflDisabled,
    TooFewTags(usize),
}

fn is_rating_name(t: &str) -> bool {
    ["sfw", "nsfw", "nsfl"].contains(&t.to_lowercase().as_str())
}

/// Tags of a comma-separated text, each once. Like on the web, rating names are no tags.
pub fn tag_list(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for t in text.split(',').map(str::trim).filter(|t| !t.is_empty() && !is_rating_name(t)) {
        if !tags.iter().any(|x| x == t) {
            tags.push(t.to_string());
        }
    }
    tags
}

/// What a command carries, whatever the site asks for.
struct Given {
    rating: Option<Rating>,
    tags: Vec<String>,
    /// `-t` was there
    explicit_tags: bool,
}

fn given(message: &str, trigger: &str, rules: Rules) -> std::result::Result<Given, WArgs> {
    let has_sfw = RE_SFW.is_match(message);
    let has_nsfw = RE_NSFW.is_match(message);
    let has_nsfl = RE_NSFL.is_match(message);
    let tag_match = RE_TAGS.captures(message);
    if [has_sfw, has_nsfw, has_nsfl].iter().filter(|b| **b).count() > 1 {
        return Err(WArgs::BothRatings);
    }
    if has_nsfl && !rules.nsfl {
        return Err(WArgs::NsflDisabled);
    }
    let rating = if has_nsfl {
        Some(Rating::Nsfl)
    } else if has_nsfw {
        Some(Rating::Nsfw)
    } else if has_sfw {
        Some(Rating::Sfw)
    } else {
        None
    };
    let explicit_tags = tag_match.is_some();
    let input = match tag_match {
        Some(c) => c[1].to_string(),
        None if rules.bare_tags => {
            let trig = Regex::new(&format!("(?i){}", command(trigger))).ok();
            let s = RE_ALL.replace_all(message, "");
            let s = match trig {
                Some(t) => t.replace(&s, " ").into_owned(),
                None => s.into_owned(),
            };
            let s = RE_FLAGS.replace_all(&s, "");
            RE_T_FLAG.replace_all(&s, "").trim().to_string()
        }
        None => String::new(),
    };
    Ok(Given { rating, tags: tag_list(&input), explicit_tags })
}

/// What Discord's menu starts with, when the command doesn't say enough. A text without rating,
/// `-t` and comma is what someone wrote about the link, not a tag.
fn to_ask(message: &str, trigger: &str, rules: Rules) -> Option<(Option<Rating>, Vec<String>)> {
    let Given { rating, mut tags, explicit_tags } = given(message, trigger, rules).ok()?;
    if rating.is_none() && !explicit_tags && tags.len() < 2 {
        tags.clear();
    }
    let nothing = rating.is_none() && tags.is_empty();
    (nothing || !rules.met(rating, &tags)).then_some((rating, tags))
}

pub fn parse_w_args(message: &str, trigger: &str, rules: Rules) -> WArgs {
    let Given { rating, tags, explicit_tags } = match given(message, trigger, rules) {
        Ok(g) => g,
        Err(e) => return e,
    };
    let nothing_given = rating.is_none() && !explicit_tags && tags.is_empty();
    if nothing_given && (rules.rating_required || rules.min_tags > 0) {
        return WArgs::Help;
    }
    if rules.rating_required && rating.is_none() {
        return WArgs::MissingRating;
    }
    if tags.len() < rules.min_tags {
        return WArgs::TooFewTags(tags.len());
    }
    WArgs::Ok { rating, tags }
}

// (no `youtube:player-client` here: YouTube keeps changing which clients get formats, yt-dlp's default keeps up)
fn yt_dlp_base(cfg: &Config) -> Vec<String> {
    let runtime = crate::media::ytdlp_js_runtime(cfg);
    ["--js-runtimes", runtime.as_str(), "--geo-bypass"].iter().map(|s| s.to_string()).collect()
}

/// `--proxy` for sites that go through `main.socks` when it's configured (by way of the SSRF guard).
fn socks_or_guard(cfg: &Config) -> Vec<String> {
    vec!["--proxy".into(), crate::media::proxy_url(cfg)]
}

/// `--proxy` for the other sites: always the SSRF guard (they never used the SOCKS proxy).
fn guard() -> Vec<String> {
    crate::net_guard::ytdlp_args()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// yt-dlp arguments for the metadata probe (`--dump-json`).
pub fn meta_args(cfg: &Config, s: Site, link: &str) -> Vec<String> {
    let proxy = socks_or_guard(cfg);
    let base = yt_dlp_base(cfg);
    let mut a: Vec<String> = match s {
        Site::Pornhub => [guard(), base, strings(&["--referer", "https://www.pornhub.com", "--no-progress", "--no-warnings", "--user-agent", PC_UA])].concat(),
        Site::Instagram | Site::FourChan => [proxy, base, strings(&["-f", FMT])].concat(),
        Site::Imgur => [proxy, base].concat(),
        Site::YouTube => [proxy, base, strings(&["-f", FMT, "-I", "1"])].concat(),
        Site::Generic | Site::Mxc | Site::Discord => [guard(), base, strings(&["-f", FMT])].concat(),
    };
    a.extend(strings(&["--skip-download", "--dump-json", "--", link]));
    a
}

/// yt-dlp arguments for the download.
pub fn download_args(cfg: &Config, s: Site, link: &str, max_bytes: f64, out_template: &str) -> Vec<String> {
    let proxy = socks_or_guard(cfg);
    let base = yt_dlp_base(cfg);
    let mut a: Vec<String> = match s {
        Site::Pornhub => [guard(), strings(&["--no-playlist", "--referer", "https://www.pornhub.com", "--user-agent", PC_UA, "-f", FMT])].concat(),
        Site::Instagram | Site::FourChan => [proxy, base, strings(&["-f", FMT])].concat(),
        Site::Imgur => [proxy, base, strings(&["-f", FMT_IMGUR])].concat(),
        Site::YouTube => [proxy, base, strings(&["-f", FMT, "-I", "1"])].concat(),
        Site::Generic | Site::Mxc | Site::Discord => [guard(), base, strings(&["-f", FMT])].concat(),
    };
    a.extend([
        "--max-filesize".to_string(),
        format!("{}k", crate::util::js_num(max_bytes / 1024.0)),
        "--postprocessor-args".into(),
        "ffmpeg:-bitexact".into(),
        "--downloader-args".into(),
        crate::media::YTDLP_FFMPEG_INPUT.into(),
        "-o".into(),
        out_template.to_string(),
        "--print".into(),
        "after_move:filepath".into(),
        "--merge-output-format".into(),
        "mp4".into(),
        "--".into(),
        link.to_string(),
    ]);
    a
}

/// First JSON line of yt-dlp output.
pub fn extract_json(stdout: &str) -> Option<Value> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{') || l.starts_with('['))
        .find_map(|l| serde_json::from_str(l).ok())
        .or_else(|| serde_json::from_str(stdout).ok())
}

/// Why YouTube gave no video, from what yt-dlp printed. `cookies`: it had an account's.
fn youtube_refusal(err: &str, cookies: bool) -> Option<String> {
    let line = err.lines().map(str::trim).find_map(|l| l.strip_prefix("ERROR: [youtube] ").or_else(|| l.split_once("ERROR: [youtube] ").map(|(_, r)| r)))?;
    // ("<video id>: <reason>")
    let why = line.split_once(": ").map_or(line, |(_, w)| w);
    if why.contains("not a bot") {
        let hint = if cookies {
            "the YouTube cookies on /admin/chatbots don't help (any more)"
        } else {
            "it does that to Tor and many proxies; an admin can add YouTube cookies on /admin/chatbots"
        };
        return Some(format!("it takes this server for a bot ({hint})"));
    }
    let why = why.split("; please report").next().unwrap_or(why).trim();
    Some(trunc(why, 300)).filter(|w| !w.is_empty())
}

fn referer_for(link: &str, force_host: Option<&str>) -> String {
    match url::Url::parse(link) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("");
            let host = force_host.map(str::to_string).unwrap_or_else(|| {
                let parts: Vec<&str> = host.split('.').collect();
                if parts.len() >= 2 { parts[parts.len() - 2..].join(".") } else { host.to_string() }
            });
            format!("{}://{host}/", u.scheme())
        }
        Err(_) => link.to_string(),
    }
}

/// `getMimeViaCurl(link)`: extension from the `Content-Type` of a HEAD request.
async fn ext_via_curl(cfg: &Config, link: &str) -> Option<String> {
    let referer = referer_for(link, None);
    let mut args = vec!["-I", "-s", "-f", "-L", "--max-time", "60", "--user-agent", PC_UA, "--referer", &referer];
    let proxy = crate::media::proxy_url(cfg);
    args.extend(["--proxy", proxy.as_str()]);
    args.extend(["--", link]);
    let out = crate::proc::spawn("curl", &args).await.ok()?.stdout_str();
    let ct = out.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("content-type").then(|| v.trim().to_string())
    })?;
    let mime = ct.split(';').next().unwrap_or("").trim().to_lowercase();
    cfg.mimes().get(&mime).and_then(|v| v.as_str()).map(str::to_string)
}

async fn file_mime(path: &Path) -> Result<String> {
    Ok(crate::proc::spawn("file", &["--mime-type", "-b", &path.to_string_lossy()]).await?.stdout_str().trim().to_string())
}

/// Message shown while downloading; on Telegram and Discord it is edited with the outcome.
struct Progress<'a> {
    up: &'a Upload,
    e: &'a Message,
    sent: Option<Value>,
}

impl Progress<'_> {
    async fn say(&self, text: &str) {
        if let Some(m) = &self.sent {
            if self.e.edit_reply(m, text).await {
                return;
            }
        }
        self.up.say(self.e, text).await;
    }
}

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The website account (`id`, `user`) linked to the sender's Telegram/Matrix/Discord/IRC account
/// (`!link`). On IRC the account comes from a fresh WHOIS (`irc_identified`), never from the nick.
pub(crate) async fn linked_user(st: &crate::state::AppState, e: &Message) -> Result<Option<(i64, String)>> {
    let (kind, alias) = match e.kind {
        Kind::Matrix => ("matrix", e.user.account.clone().unwrap_or_default()),
        Kind::Tg => ("telegram", e.user.account.clone().unwrap_or_default()),
        Kind::Discord => ("discord", e.user.account.clone().unwrap_or_default()),
        Kind::Irc => match e.irc_identified().await {
            Some(account) => ("irc", super::irc_alias(&account, &e.network)),
            None => return Ok(None),
        },
    };
    alias_user(st, kind, &alias).await
}

/// The website account (`id`, `user`) a chat account (`user_alias`, `kind` + `alias`) is linked to.
pub(crate) async fn alias_user(st: &crate::state::AppState, kind: &str, alias: &str) -> Result<Option<(i64, String)>> {
    if alias.is_empty() {
        return Ok(None);
    }
    let row = sql!(
        r#"SELECT "user".id, "user"."user" FROM user_alias JOIN "user" ON "user".id = user_alias.userid
           WHERE lower(user_alias.alias) = lower("#,
        alias,
        ") AND user_alias.type = ",
        kind,
        " LIMIT 1"
    )
    .fetch_optional(&st.db)
    .await?;
    Ok(row.and_then(|r| r.i64("id").map(|id| (id, r.string("user")))))
}

pub async fn run(rt: Arc<Runtime>, e: Message) -> Result<()> {
    let st = &rt.st;
    let cfg = st.cfg();
    let trigger = st.bot.trigger(&cfg, &e.client);
    let full = cfg.url_full().to_string();
    let mut links = extract_links(&e.message, cfg.domain());
    if let Some(m) = &e.media {
        links.push(m.clone());
    }

    let upload_room = cfg.client("matrix").and_then(|c| c["upload_channel_id"].as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    if e.kind == Kind::Matrix && upload_room.as_ref().is_some_and(|r| *r != e.channelid) {
        return Ok(());
    }

    // Discord: its files, else the message it replies to. Only with the command, and only where
    // uploads are taken (direct messages always are).
    let is_w = rt.regex(&format!("(?i){}", command(&trigger))).is_some_and(|r| r.is_match(&e.message));
    if let Client::Discord(discord) = &e.client {
        let room = cfg.client("discord").and_then(|c| c["upload_channel_id"].as_str()).filter(|s| !s.is_empty());
        let in_room = room.is_some_and(|r| discord.is_in(&e.channelid, r));
        if !is_w || room.is_some() && !in_room && e.discord_public() {
            return Ok(());
        }
        links.extend(discord::files(&e.raw));
        let replied = &e.raw["referenced_message"];
        if links.is_empty() && replied.is_object() {
            let own = e.user.account.as_deref() == replied["author"]["id"].as_str();
            if !own && !in_room && e.discord_public() && get_level(&cfg, &e.user).0 <= 10 {
                e.reply(&format!("You can only {trigger} your own messages in this channel.")).await;
                return Ok(());
            }
            links = extract_links(&discord::text(replied), cfg.domain());
            links.extend(discord::files(replied));
        }
        if links.is_empty() {
            let usage = Rules::from_site(&cfg, st.settings.min_tags(), true).usage(&trigger, false);
            e.reply(&format!("{usage}: with a link or a file, or as a reply to one")).await;
            return Ok(());
        }
    }

    if links.is_empty() {
        if let (Kind::Matrix, Some(r)) = (e.kind, &e.reply_to) {
            let in_upload_room = upload_room.as_ref().is_some_and(|r| *r == e.channelid);
            let level = get_level(&cfg, &e.user).0;
            if e.user.account.as_deref() != Some(r.sender.as_str()) && !in_upload_room && level <= 10 {
                e.reply(&format!("You can only {trigger} your own messages in this room.")).await;
                return Ok(());
            }
            if let Some(m) = &r.mxc_url {
                links.push(m.clone());
            } else if let Some(u) = &r.url {
                links.push(u.clone());
            } else if let Some(text) = &r.message {
                links.extend(extract_links(text, cfg.domain()));
            }
        }
        if let (Kind::Tg, Some(replied), Client::Tg(tg)) = (e.kind, e.raw.get("reply_to_message").cloned(), &e.client) {
            let key = replied.as_object().and_then(|o| o.keys().find(|k| TG_MEDIA_KEYS.contains(&k.as_str())).cloned());
            if let Some(key) = key {
                let media = if key == "photo" { replied[&key].as_array().and_then(|a| a.last()).cloned().unwrap_or_default() } else { replied[&key].clone() };
                match media["file_id"].as_str() {
                    Some(fid) => match tg.get_file(fid).await {
                        Some(url) => links.push(url),
                        None => {
                            e.reply("Could not resolve the replied-to file. It may be too large (>20MB) for the Telegram Bot API.").await;
                            return Ok(());
                        }
                    },
                    None => {
                        e.reply("Failed to fetch the replied-to media file.").await;
                        return Ok(());
                    }
                }
            } else if let Some(text) = replied["text"].as_str().or(replied["caption"].as_str()) {
                links.extend(extract_links(text, cfg.domain()));
            }
        }
    }
    if links.is_empty() || RE_IGNORE.is_match(&e.message) {
        return Ok(());
    }

    let forwarded = is_forward(&e);
    if forwarded && e.kind == Kind::Tg && forward_rule(&cfg, true) == Forward::Ignore {
        return Ok(());
    }
    let media_group = e.raw["media_group_id"].as_str().map(str::to_string);
    let keyword = cfg.str_or("main.upload_channel_keyword", "w0bm").to_lowercase();
    if (e.kind == Kind::Matrix || !e.channel.to_lowercase().contains(&keyword)) && !is_w && !forwarded {
        return Ok(());
    }

    // Rating and tags follow the site's upload rules (`Rules::from_site`). They apply to `!w` on
    // Matrix/Telegram and to every IRC upload (links in upload channels too). Forwarded Telegram
    // messages upload without them, unless the bot asks.
    let irc = e.kind == Kind::Irc;
    let rules = Rules::from_site(&cfg, st.settings.min_tags(), !irc);
    let usage = rules.usage(&trigger, irc);
    let mut rating: Option<Rating> = None;
    let mut tags: Vec<String> = vec![];
    // Discord, Telegram: what is missing is asked for with buttons, once it is clear that they may upload
    let asks = (is_w || forwarded) && st.bot.asks(&cfg, &e.client);
    let ask = match asks {
        true if is_w => to_ask(&e.message, &trigger, rules),
        // (what a forwarded message says are no tags)
        true => Some((None, vec![])),
        false => None,
    };
    if ask.is_none() && (irc || (is_w && matches!(e.kind, Kind::Matrix | Kind::Tg | Kind::Discord))) {
        match parse_w_args(&e.message, &trigger, rules) {
            WArgs::Ok { rating: r, tags: t } => {
                rating = r;
                tags = t;
            }
            WArgs::Help => {
                e.reply(&usage).await;
                return Ok(());
            }
            WArgs::BothRatings => {
                e.reply(if rules.nsfl { "pick one: -sfw, -nsfw or -nsfl" } else { "pick one: -sfw or -nsfw, not both" }).await;
                return Ok(());
            }
            WArgs::NsflDisabled => {
                e.reply("NSFL mode is currently disabled").await;
                return Ok(());
            }
            WArgs::MissingRating => {
                e.reply(&format!("missing rating: {usage}")).await;
                return Ok(());
            }
            WArgs::TooFewTags(n) => {
                e.reply(&format!("at least {} tag{} required (got {n}): {usage}", rules.min_tags, if rules.min_tags == 1 { "" } else { "s" })).await;
                return Ok(());
            }
        }
    }

    // The linked website account. Each bot's settings say whether uploading needs one; without, the
    // upload carries the chat name (`Upload::username`). An IRC upload is credited to a website user
    // only by the services account, never by the nick, which anyone can take.
    let needs_link = st.bot.needs_link(&cfg, &e.client);
    let mut website_user: Option<(i64, String)> = None;
    if irc {
        let account = e.irc_identified().await;
        if let Some(account) = &account {
            match alias_user(st, "irc", &super::irc_alias(account, &e.network)).await {
                Ok(u) => website_user = u,
                Err(err) => {
                    tracing::error!("[PARSER] DB Link check error: {err:#}");
                    return Ok(());
                }
            }
        }
        if needs_link && website_user.is_none() {
            let nick = &e.user.nick;
            e.reply(&match account {
                None => format!(
                    "{nick}: you must be identified with NickServ (user mode +r) to upload. Identify, link your account ({full}/settings#linked) and try again."
                ),
                Some(account) => format!(
                    "{nick}: the IRC account {account} isn't linked to a website account. Generate a token at {full}/settings#linked, then send /msg {} !link <TOKEN>",
                    e.irc_bot_nick()
                ),
            })
            .await;
            return Ok(());
        }
    }
    if matches!(e.kind, Kind::Matrix | Kind::Tg | Kind::Discord) {
        match linked_user(st, &e).await {
            Ok(u) => website_user = u,
            // not as someone without an account: a banned one could get around the ban
            Err(err) => {
                tracing::error!("[PARSER] DB Link check error: {err:#}");
                return Ok(());
            }
        }
        if is_w && needs_link && website_user.is_none() {
            e.reply(&link_first(&e, &full)).await;
            return Ok(());
        }
    }

    if e.kind == Kind::Tg && forwarded && forward_rule(&cfg, website_user.is_some()) == Forward::NeedsLink {
        // (in a group people forward things to each other: no answer there)
        if e.raw["chat"]["type"] == "private" {
            e.reply(&format!("Only linked accounts can upload by forwarding. Link yours at {full}/settings, then send !link <TOKEN> to this bot.")).await;
        }
        return Ok(());
    }
    if e.kind == Kind::Tg {
        let group_known = media_group.as_ref().is_some_and(|g| MEDIA_GROUPS.lock().contains(g));
        if !is_w && !forwarded && !group_known {
            return Ok(());
        }
        if let (Some(g), true) = (&media_group, is_w) {
            let mut groups = MEDIA_GROUPS.lock();
            if groups.len() > 1000 {
                groups.clear();
            }
            groups.insert(g.clone());
        }
        if let Some(g) = &media_group {
            // one menu for the whole album: that of its command, or of its first forwarded file
            let joined = if ask.is_some() { !menu::album(g, &links) } else { !is_w && !forwarded && menu::join(g, &links) };
            if joined {
                return Ok(());
            }
        }
    }

    let (large, skip_approval) = match account_may(st, website_user.as_ref()).await {
        Ok(p) => p,
        Err(no) => {
            e.reply(&no).await;
            return Ok(());
        }
    };
    if asks {
        menu::seen(&e).await;
    }
    let ctx = Upload { rt: rt.clone(), cfg: cfg.clone(), website_user, rating, tags, large, skip_approval, menu: None };
    if let Some((rating, tags)) = ask {
        // nobody types tags for what is here already
        let mut new = vec![];
        for link in links {
            match ctx.known(&link).await {
                Some(id) => ctx.repost(&e, "link", id).await,
                None => new.push(link),
            }
        }
        if !new.is_empty() {
            menu::open(st, &e, new, rating, tags).await;
        }
        return Ok(());
    }
    for link in links {
        if !ctx.process(&e, &link).await? {
            break;
        }
    }
    Ok(())
}

/// An upload whose rating and tags come from a menu (menu.rs), `sent`: that message, which
/// shows the outcome. Who may upload is checked again, a while may have passed.
pub async fn from_menu(rt: Arc<Runtime>, e: Message, sent: Value, source: card::Source, links: Vec<String>, rating: Option<Rating>, tags: Vec<String>) {
    let st = &rt.st;
    let cfg = st.cfg();
    let busy = match &e.client {
        Client::Tg(t) => Some(menu::Busy::start(t.clone(), sent.clone(), source.clone())),
        _ => None,
    };
    let mut ctx = Upload {
        rt: rt.clone(),
        cfg: cfg.clone(),
        website_user: None,
        rating,
        tags,
        large: false,
        skip_approval: false,
        menu: Some(Shown { sent, source, all: Default::default(), item: Default::default(), busy: Mutex::new(busy) }),
    };
    // (forwarding has a setting of its own)
    let needs_link = if is_forward(&e) { forward_rule(&cfg, false) != Forward::Upload } else { st.bot.needs_link(&cfg, &e.client) };
    let user = match linked_user(st, &e).await {
        Ok(None) if needs_link => Err(link_first(&e, cfg.url_full())),
        Ok(u) => account_may(st, u.as_ref()).await.map(|may| (u, may)),
        Err(err) => {
            tracing::error!("[PARSER] DB Link check error: {err:#}");
            Err("something went wrong lol".into())
        }
    };
    match user {
        Ok((u, (large, skip_approval))) => {
            ctx.website_user = u;
            ctx.large = large;
            ctx.skip_approval = skip_approval;
        }
        Err(no) => {
            ctx.say(&e, &no).await;
            return ctx.settle(&e).await;
        }
    }
    for link in links {
        match ctx.process(&e, &link).await {
            // the outcome tells of each
            Ok(_) => {}
            Err(err) => {
                tracing::error!("[PARSER] upload from a menu: {err:#}");
                ctx.say(&e, "something went wrong lol").await;
            }
        }
    }
    ctx.settle(&e).await;
}

/// What someone without a linked account is told.
fn link_first(e: &Message, full: &str) -> String {
    let lt = match e.kind {
        Kind::Tg => "Telegram",
        Kind::Discord => "Discord",
        _ => "matrix",
    };
    format!(
        "You must link your account to use this command. Go to {full}/settings to link your {lt} account. Then send !link <TOKEN> to this bot{}.",
        if e.discord_public() { " in a direct message" } else { "" }
    )
}

/// May the linked website account upload: big files too, and without approval? `Err`: why not.
/// Without an account the defaults count.
async fn account_may(st: &crate::state::AppState, user: Option<&(i64, String)>) -> std::result::Result<(bool, bool), String> {
    let Some((uid, _)) = user else { return Ok((false, false)) };
    let Some(sess) = crate::app::user_session(st, *uid).await else { return Ok((false, false)) };
    if sess.banned {
        return Err("Your website account is banned.".into());
    }
    if !perms::can(st, Some(&sess), P::Upload) {
        return Err(perms::denied_msg(P::Upload));
    }
    Ok((perms::can(st, Some(&sess), P::UploadLarge), perms::can(st, Some(&sess), P::UploadSkipApproval)))
}

/// Setting: who may upload by forwarding a message to the Telegram bot.
pub const FORWARDS: &str = "main.telegram_forwards";

/// What happens to a forwarded Telegram message ([`FORWARDS`]).
#[derive(Debug, PartialEq)]
enum Forward {
    Upload,
    Ignore,
    /// Only linked accounts may, and the sender has none
    NeedsLink,
}

/// Is it a message forwarded on Telegram?
pub(super) fn is_forward(e: &Message) -> bool {
    e.kind == Kind::Tg && ["forward_origin", "forward_from", "forward_date"].iter().any(|k| e.raw.get(k).is_some())
}

fn forward_rule(cfg: &Config, linked: bool) -> Forward {
    match cfg.str_or(FORWARDS, "anyone") {
        "anyone" => Forward::Upload,
        "linked" if linked => Forward::Upload,
        "linked" => Forward::NeedsLink,
        _ => Forward::Ignore,
    }
}

/// `main.bot_youtube_download`: download YouTube links with yt-dlp instead of embedding them
/// (default off).
pub fn youtube_download(cfg: &Config) -> bool {
    cfg.bool("main.bot_youtube_download").unwrap_or(false)
}

/// Row for `Upload::add_item`.
struct NewItem {
    src: String,
    dest: String,
    mime: String,
    size: i64,
    checksum: String,
    phash: Option<String>,
    /// Source link, for the thumbnail.
    link: String,
    manual: bool,
}

/// The message of a menu the upload was started from: it shows what became of it.
struct Shown {
    sent: Value,
    source: card::Source,
    all: Mutex<Vec<card::Outcome>>,
    /// the first item it made
    item: Mutex<Option<i64>>,
    /// Telegram: moves while it uploads
    busy: Mutex<Option<menu::Busy>>,
}

struct Upload {
    rt: Arc<Runtime>,
    cfg: Arc<Config>,
    website_user: Option<(i64, String)>,
    /// The big upload size (`upload_large` of the linked account)
    large: bool,
    /// `upload_skip_approval` of the linked account
    skip_approval: bool,
    rating: Option<Rating>,
    tags: Vec<String>,
    menu: Option<Shown>,
}

impl Upload {
    /// Tells why a link wasn't uploaded.
    async fn say(&self, e: &Message, text: &str) {
        self.tell(e, text, card::Outcome { told: Told::Failed, text: text.into(), url: None }).await;
    }

    /// It is on the site already. `how`: what gave it away.
    async fn repost(&self, e: &Message, how: &str, id: i64) {
        let url = super::repost_url(&self.rt.st, id).await;
        let public = url.starts_with("http");
        let o = card::Outcome { told: Told::Repost, text: if public { "" } else { "That item isn't public." }.into(), url: public.then(|| url.clone()) };
        self.tell(e, &format!("repost motherf0cker ({how}): {url}"), o).await;
    }

    /// It is uploaded. `about`: size and the like.
    async fn done(&self, e: &Message, manual: bool, text: &str, about: String, (id, url): (i64, String)) {
        if let Some(m) = self.menu.as_ref().filter(|_| !manual) {
            m.item.lock().get_or_insert(id);
        }
        let told = if manual { Told::Waiting } else { Told::Done };
        // (an item that waits opens for nobody but the moderators)
        let o = card::Outcome { told, text: about, url: (!manual).then_some(url) };
        self.tell(e, &format!("{}{text}", if manual { "[approval pending] " } else { "" }), o).await;
    }

    /// What became of a link: a reply with `text`; from a menu, kept for [`Upload::settle`].
    async fn tell(&self, e: &Message, text: &str, o: card::Outcome) {
        match &self.menu {
            Some(m) => m.all.lock().push(o),
            None => {
                e.reply(text).await;
            }
        }
    }

    /// A menu's upload is through: its card says what became of it.
    async fn settle(&self, e: &Message) {
        let Some(m) = &self.menu else { return };
        let all = std::mem::take(&mut *m.all.lock());
        let d = match &e.client {
            Client::Discord(d) => d,
            Client::Tg(t) => {
                let busy = m.busy.lock().take();
                if let Some(b) = busy {
                    b.end(card::all_done(&all).is_some()).await;
                }
                t.edit_card(&m.sent, card_tg::outcome(self.rating, &self.tags, &all)).await;
                return;
            }
            _ => return,
        };
        let show = |source: &card::Source| card::outcome(source, self.rating, &self.tags, &all);
        let item = *m.item.lock();
        if let Some(thumb) = match item {
            Some(id) => pipeline::thumbnail(&self.rt.st, id).await,
            None => None,
        } {
            if d.edit_with(&m.sent, &show(&m.source.with_thumbnail()), Some((card::THUMBNAIL, &thumb))).await {
                return;
            }
        }
        // (a server may not let it attach files)
        if !d.edit_with(&m.sent, &show(&m.source), None).await {
            d.edit_with(&m.sent, &card::bare(&all), None).await;
        }
    }

    /// The item that has this link as its source.
    async fn known(&self, link: &str) -> Option<i64> {
        let st = &self.rt.st;
        if link.starts_with("mxc://") || discord::is_file(link) {
            return None;
        }
        let shown = super::telegram::sanitize_url(link);
        if let Some(id) = pipeline::check_repost_link(st, &shown).await.unwrap_or(None) {
            return Some(id);
        }
        // embedded, a video has one address
        let video = RE_YT.captures(link).filter(|_| !youtube_download(&self.cfg))?;
        pipeline::check_repost_link(st, &format!("https://www.youtube.com/watch?v={}", &video[1])).await.unwrap_or(None)
    }

    /// Handle one link. `Ok(false)` stops processing the remaining links (like the old `return`).
    async fn process(&self, e: &Message, link: &str) -> Result<bool> {
        let st = &self.rt.st;
        let cfg = &self.cfg;
        let file = e.kind == Kind::Discord && discord::is_file(link);
        let shown = if file { discord::shown(link) } else { super::telegram::sanitize_url(link) };
        let s = if file { Site::Discord } else { site(link) };

        if !matches!(s, Site::Mxc | Site::Discord) {
            if let Some(id) = pipeline::check_repost_link(st, &shown).await.unwrap_or(None) {
                self.repost(e, "link", id).await;
                return Ok(true);
            }
        }
        if s == Site::YouTube && !youtube_download(cfg) {
            return self.embed_youtube(e, link).await;
        }
        let uuid = pipeline::gen_uuid();
        let level = get_level(cfg, &e.user).0;
        let max_bytes = st.settings.upload_limit(cfg, level > 50 || self.large);

        // extension probe
        let mut refused = None;
        let ext = match s {
            // decided by what is in it, once it is here
            Site::Discord => None,
            Site::Mxc => {
                let r = e.reply_to.as_ref();
                let mime = r.and_then(|r| r.mimetype.clone());
                match mime.and_then(|m| cfg.mimes().get(&m).and_then(|v| v.as_str()).map(str::to_string)) {
                    Some(x) => Some(x),
                    None => {
                        let fname = r.and_then(|r| r.filename.clone()).unwrap_or_default();
                        let fext = fname.rsplit_once('.').map(|(_, x)| x.to_lowercase()).unwrap_or_default();
                        Some(if !fext.is_empty() && cfg.mimes().values().any(|v| v.as_str() == Some(fext.as_str())) { fext } else { "bin".into() })
                    }
                }
            }
            _ => {
                let mut args = meta_args(cfg, s, link);
                // (removed again once yt-dlp is through)
                let cookies = CookieFile::for_link(cfg, link);
                args.splice(0..0, cookies.iter().flat_map(CookieFile::args));
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                let probed = match crate::proc::spawn_with(
                    "yt-dlp",
                    &argv,
                    crate::proc::Opts { quiet: true, timeout: std::time::Duration::from_secs(180), ..Default::default() },
                )
                .await
                {
                    Ok(out) => extract_json(&out.stdout_str()).and_then(|m| m["ext"].as_str().map(str::to_string)),
                    Err(err) => {
                        tracing::warn!("[METADATA ERROR] yt-dlp failed for {shown}: {}", super::telegram::sanitize_url(&err.to_string()));
                        if s == Site::YouTube {
                            refused = youtube_refusal(&err.to_string(), cookies.is_some());
                        }
                        None
                    }
                };
                match probed {
                    Some(x) => Some(x),
                    None => ext_via_curl(cfg, link).await,
                }
            }
        };
        // .mpg isn't a stored extension, but MPEG video links are taken and transcoded to MP4 below
        let ext_ok = ext
            .as_deref()
            .map(str::to_lowercase)
            .is_some_and(|x| cfg.mimes().values().any(|v| v.as_str() == Some(x.as_str())) || (x == "mpg" && cfg.mimes().contains_key("video/mpeg")));
        if !matches!(s, Site::Mxc | Site::Discord) && !ext_ok {
            if let Some(why) = refused {
                self.say(e, &format!("YouTube won't hand over the video: {why}")).await;
                return Ok(false);
            }
            // fix: the old message echoed the raw link — for Telegram files that includes the bot token
            let msg = trunc(&format!("lol, go f0ck yourself (mime schmime: {} for {shown})", ext.as_deref().unwrap_or("undefined")), 1024);
            self.say(e, &msg).await;
            return Ok(false);
        }

        // (a menu's message says so already)
        let sent = match &self.menu {
            Some(_) => None,
            None => e.reply_opts("[charging my lazor] downloading", json!({ "disable_notification": true })).await,
        };
        let progress = Progress { up: self, e, sent };
        let start = std::time::Instant::now();
        let source = match self.download(e, s, link, &uuid, ext.as_deref(), max_bytes).await {
            Ok(p) => p,
            Err(msg) => {
                progress.say(&msg).await;
                return Ok(false);
            }
        };
        let secs = start.elapsed().as_secs();
        match self.finish(e, &progress, link, source.clone(), &uuid, max_bytes, secs).await {
            Ok(cont) => Ok(cont),
            Err(err) => {
                let _ = tokio::fs::remove_file(&source).await;
                tracing::error!("[PARSER] {shown}: {err:#}");
                progress.say("something went wrong lol").await;
                Ok(false)
            }
        }
    }

    /// Download to `tmp/`; `Err` is the message for the user.
    async fn download(&self, e: &Message, s: Site, link: &str, uuid: &str, ext: Option<&str>, max_bytes: f64) -> std::result::Result<PathBuf, String> {
        let cfg = &self.cfg;
        let tmp = cfg.paths.tmp.clone();
        let fail = "something went wrong lol".to_string();
        if s == Site::Mxc {
            let Client::Matrix(m) = &e.client else { return Err(fail) };
            let bytes = m.download(link, max_bytes as u64).await.map_err(|err| format!("Matrix download failed: {err}"))?;
            let ext = ext.filter(|x| *x != "bin" && x.chars().all(|c| c.is_ascii_alphanumeric())).unwrap_or("bin");
            let dest = tmp.join(format!("{uuid}.{ext}"));
            tokio::fs::write(&dest, bytes).await.map_err(|_| fail.clone())?;
            return Ok(dest);
        }
        if s == Site::Discord {
            let Client::Discord(d) = &e.client else { return Err(fail) };
            let part = tmp.join(format!("{uuid}.tmp"));
            d.download(link, &part, max_bytes as u64).await.map_err(|err| format!("Discord download failed: {err}"))?;
            let mime = file_mime(&part).await.unwrap_or_default();
            let ext = cfg.mimes().get(&mime).and_then(|v| v.as_str()).unwrap_or("bin").to_string();
            let dest = tmp.join(format!("{uuid}.{ext}"));
            tokio::fs::rename(&part, &dest).await.map_err(|_| fail)?;
            return Ok(dest);
        }
        let who = match &self.website_user {
            Some((_, name)) => name.clone(),
            None => format!("{}:{}", e.kind.as_str(), e.user.account.as_deref().unwrap_or(&e.user.nick)),
        };
        let _own = crate::proc::own_download_turn(cfg, &who).await;
        let template = tmp.join(format!("{uuid}.%(ext)s")).to_string_lossy().to_string();
        let mut args = download_args(cfg, s, link, max_bytes, &template);
        let cookies = CookieFile::for_link(cfg, link);
        args.splice(0..0, cookies.iter().flat_map(CookieFile::args));
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let res = crate::proc::spawn_with("yt-dlp", &argv, self.download_opts(uuid, max_bytes, 1800)).await;
        let path = match res {
            Ok(out) => out.stdout_str().lines().map(str::trim).rfind(|l| !l.is_empty()).map(str::to_string),
            Err(err) if err.is::<crate::proc::TooLarge>() => {
                self.remove_partial(uuid);
                return Err("too large lol".into());
            }
            Err(err) => {
                tracing::warn!(
                    "[PARSER] yt-dlp download failed for {}: {}",
                    super::telegram::sanitize_url(link),
                    super::telegram::sanitize_url(&err.to_string())
                );
                if s == Site::Imgur {
                    return self.curl_fallback(link, uuid, max_bytes).await.ok_or(fail);
                }
                return Err(fail);
            }
        };
        let Some(path) = path else { return Err(fail) };
        if path.contains("larger than") {
            return Err("too large lol".into());
        }
        // only accept files yt-dlp wrote into our tmp dir
        let p = PathBuf::from(&path);
        let canon_tmp = tokio::fs::canonicalize(&tmp).await.unwrap_or(tmp.clone());
        match tokio::fs::canonicalize(&p).await {
            Ok(c) if c.starts_with(&canon_tmp) => Ok(c),
            _ => Err(fail),
        }
    }

    /// A download that is stopped once more than `max_bytes` have arrived.
    fn download_opts(&self, uuid: &str, max_bytes: f64, timeout_secs: u64) -> crate::proc::Opts {
        crate::proc::Opts {
            quiet: true,
            timeout: std::time::Duration::from_secs(timeout_secs),
            size_limit: Some(crate::proc::SizeLimit { dir: self.cfg.paths.tmp.clone(), prefix: format!("{uuid}."), max: max_bytes as u64 }),
            ..Default::default()
        }
    }

    /// Delete what a stopped download left in `tmp/`.
    fn remove_partial(&self, uuid: &str) {
        let prefix = format!("{uuid}.");
        for f in std::fs::read_dir(&self.cfg.paths.tmp).into_iter().flatten().flatten() {
            if f.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }

    /// Imgur: plain curl download when yt-dlp fails.
    async fn curl_fallback(&self, link: &str, uuid: &str, max_bytes: f64) -> Option<PathBuf> {
        let cfg = &self.cfg;
        let tmpfile = cfg.paths.tmp.join(format!("{uuid}.tmp"));
        let out = tmpfile.to_string_lossy().to_string();
        let referer = referer_for(link, Some("imgur.com"));
        let max = format!("{}", max_bytes as u64);
        let mut args = vec![
            "-s",
            "-f",
            "-L",
            "-o",
            &out,
            "--max-filesize",
            &max,
            "--connect-timeout",
            "30",
            "--max-time",
            "300",
            "--user-agent",
            PC_UA,
            "--referer",
            &referer,
            "-H",
            "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
            "-H",
            "Accept-Language: en-US,en;q=0.9",
        ];
        let proxy = crate::media::proxy_url(cfg);
        args.extend(["--proxy", proxy.as_str()]);
        args.extend(["--", link]);
        if crate::proc::spawn_with("curl", &args, self.download_opts(uuid, max_bytes, 600)).await.is_err() {
            let _ = tokio::fs::remove_file(&tmpfile).await;
            return None;
        }
        let mime = file_mime(&tmpfile).await.ok()?;
        match cfg.mimes().get(&mime).and_then(|v| v.as_str()) {
            Some(ext) => {
                let dest = cfg.paths.tmp.join(format!("{uuid}.{ext}"));
                tokio::fs::rename(&tmpfile, &dest).await.ok()?;
                Some(dest)
            }
            None => {
                tracing::error!("[PARSER] Imgur fallback downloaded unsupported MIME type: {mime:?}");
                let _ = tokio::fs::remove_file(&tmpfile).await;
                None
            }
        }
    }

    /// Checks, conversion, repost detection, insert. `Err` → generic failure message.
    #[allow(clippy::too_many_arguments)]
    async fn finish(&self, e: &Message, progress: &Progress<'_>, link: &str, mut source: PathBuf, uuid: &str, max_bytes: f64, secs: u64) -> Result<bool> {
        let st = &self.rt.st;
        let cfg = &self.cfg;
        let size = tokio::fs::metadata(&source).await?.len();
        if size as f64 > max_bytes {
            let _ = tokio::fs::remove_file(&source).await;
            progress.say(&format!("too large lol. ({} / {})", crate::util::format_size_f(size as f64), crate::util::format_size_f(max_bytes))).await;
            return Ok(false);
        }

        let mut mime = file_mime(&source).await?;
        let tmp = &cfg.paths.tmp;
        if mime == "video/x-matroska" {
            let out = tmp.join(format!("{uuid}.remux.mp4"));
            crate::proc::spawn("ffmpeg", &["-y", "-i", &source.to_string_lossy(), "-codec", "copy", &out.to_string_lossy()]).await?;
            let _ = tokio::fs::remove_file(&source).await;
            source = out;
            mime = "video/mp4".into();
        }
        if pipeline::needs_transcode(&mime) {
            let out = tmp.join(format!("{uuid}.conv.mp4"));
            pipeline::transcode_to_mp4(&source, &out).await?;
            let _ = tokio::fs::remove_file(&source).await;
            source = out;
            mime = "video/mp4".into();
        }
        if source.extension().is_some_and(|x| x == "opus") {
            let out = source.with_extension("ogg");
            crate::proc::spawn("ffmpeg", &["-y", "-i", &source.to_string_lossy(), "-codec", "copy", &out.to_string_lossy()]).await?;
            let _ = tokio::fs::remove_file(&source).await;
            source = out;
            mime = "audio/ogg".into();
        }

        if !cfg.mimes().contains_key(&mime) {
            let _ = tokio::fs::remove_file(&source).await;
            progress.say(&format!("lol, go f0ck yourself ({mime})")).await;
            return Ok(false);
        }
        // the same list as the web upload's (with the types a switched-on kind brings along)
        if !crate::media::mime::allowed_mimes(cfg).iter().any(|a| a == &mime) {
            let _ = tokio::fs::remove_file(&source).await;
            progress.say(&format!("lol, go f0ck yourself (blocked type: {mime})")).await;
            return Ok(false);
        }
        if crate::media::mime::too_many_pixels(&source, &mime).await {
            let _ = tokio::fs::remove_file(&source).await;
            progress.say("this picture is too large").await;
            return Ok(false);
        }
        if crate::media::sound_required(cfg, &mime) && crate::media::video_has_no_sound(&source).await {
            let _ = tokio::fs::remove_file(&source).await;
            progress.say("this video has no sound").await;
            return Ok(false);
        }
        if crate::media::broken_timestamps(&source, &mime).await {
            let _ = tokio::fs::remove_file(&source).await;
            // (a chat needs the whole address)
            let msg = crate::media::BROKEN_TIMESTAMPS_MSG.replace("/encoding", &format!("{}/encoding", cfg.url_full().trim_end_matches('/')));
            progress.say(&msg).await;
            return Ok(false);
        }

        // A compressed tar keeps its full extension (.tar.gz)
        if let Some(ext) = crate::media::mime::stored_ext(cfg, &source, &mime).await.filter(|e| e.starts_with("tar.")) {
            let out = source.with_file_name(format!("{uuid}.{ext}"));
            tokio::fs::rename(&source, &out).await?;
            source = out;
        }

        let checksum = pipeline::sha256_file(&source).await?;
        let mut repost = pipeline::check_repost_sum(st, &checksum).await?;
        let mut phash = None;
        if repost.is_none() {
            phash = pipeline::generate_phash(st, &source).await;
            if let Some(h) = &phash {
                repost = pipeline::check_repost_phash(st, h).await.unwrap_or(None);
            }
        }
        if let Some(id) = repost {
            let _ = tokio::fs::remove_file(&source).await;
            if self.menu.is_some() {
                self.repost(e, "checksum", id).await;
            } else {
                progress.say(&format!("repost motherf0cker (checksum): {}", super::repost_url(st, id).await)).await;
            }
            return Ok(false);
        }

        let filename = source.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let manual = self.needs_approval(e).await;
        let dest_dir = if manual { cfg.paths.pending.join("b") } else { cfg.paths.b.clone() };
        tokio::fs::copy(&source, dest_dir.join(&filename)).await?;
        let _ = tokio::fs::remove_file(&source).await;

        let src = if e.media.is_some() || discord::is_file(link) || link.contains("api.telegram.org") || link.starts_with("mxc://") {
            String::new()
        } else {
            trunc(link, 255)
        };
        let (id, link) = self.add_item(e, NewItem { src, dest: filename, mime, size: size as i64, checksum, phash, link: link.to_string(), manual }).await?;

        let speed = crate::util::calc_speed(size as f64, secs as f64);
        let speed = if speed.is_finite() { format!("{speed:.2} Mbit/s") } else { "yes".into() };
        let size = crate::util::format_size_f(size as f64);
        let out = format!("size: {size} | speed: {speed} | link: {link}");
        if let Some(m) = &progress.sent {
            e.delete_reply(m).await;
        }
        self.done(e, manual, &out, size, (id, link)).await;
        Ok(true)
    }

    /// Name the item is stored under: the linked website account, else the chat name prefixed with
    /// the network (`tg:name`). A chat name is chosen freely (a Telegram first name can be "admin"),
    /// and `:` never occurs in a site login, so an unlinked upload can't be credited to an account.
    fn username(&self, e: &Message) -> String {
        let chat_name = match e.kind {
            // unique there, unlike the shown name
            Kind::Tg | Kind::Discord => e.user.username.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| e.user.nick.clone()),
            _ => {
                if e.user.nick.is_empty() {
                    e.user.username.clone().unwrap_or_default()
                } else {
                    e.user.nick.clone()
                }
            }
        };
        match &self.website_user {
            Some((_, u)) => u.clone(),
            None => format!("{}:{chat_name}", e.kind.as_str()),
        }
    }

    /// The name to show for an upload without an account (`items.chat_name`); `username` stays what
    /// tells the uploaders apart. None: a linked account.
    fn chat_name(&self, e: &Message) -> Option<String> {
        self.website_user.is_none().then(|| shown_name(e.kind, &e.user, &e.raw, self.rt.st.bot.display_names(&self.cfg, &e.client)))
    }

    /// The web upload's rule (crate::routes::uploads::needs_approval): manual approval, or too few
    /// approved uploads under this name yet.
    async fn needs_approval(&self, e: &Message) -> bool {
        let st = &self.rt.st;
        !self.skip_approval && (st.settings.manual_approval() || crate::routes::uploads::below_trust(st, &trunc(&self.username(e), 40)).await)
    }

    /// Insert the item, then comment subscription, rating/tags, thumbnails and notifications.
    /// Returns the item's id and URL.
    async fn add_item(&self, e: &Message, it: NewItem) -> Result<(i64, String)> {
        let st = &self.rt.st;
        let cfg = &self.cfg;
        let username = self.username(e);
        let chat_name = self.chat_name(e);
        let slug = crate::util::generate_slug(11);
        let item_id: i64 = sql!(
            "INSERT INTO items (src, dest, mime, size, checksum, phash, username, userchannel, usernetwork, stamp, active, slug, chat_name) VALUES (",
            it.src,
            ", ",
            it.dest.clone(),
            ", ",
            it.mime.clone(),
            ", ",
            it.size as i32,
            ", ",
            it.checksum,
            ", ",
            it.phash,
            ", ",
            trunc(&username, 40),
            ", ",
            trunc(&e.channel, 255),
            ", ",
            trunc(&e.network, 40),
            ", ",
            crate::util::now_secs() as i32,
            ", ",
            !it.manual,
            ", ",
            slug.clone(),
            ", ",
            chat_name.clone(),
            ") RETURNING id"
        )
        .fetch_scalar::<i32, _>(&st.db)
        .await?
        .unwrap_or(0) as i64;

        if cfg.enabled("enable_comments") {
            if let Some((uid, _)) = &self.website_user {
                let _ = sql!("INSERT INTO comment_subscriptions (user_id, item_id) VALUES (", *uid as i32, ", ", item_id as i32, ") ON CONFLICT DO NOTHING")
                    .execute(&st.db)
                    .await;
            }
        }

        if self.rating.is_some() || !self.tags.is_empty() {
            if let Err(err) = self.assign_tags(item_id).await {
                tracing::error!("[PARSER] Failed to assign tags: {err:#}");
            }
        }

        let thumb = async {
            pipeline::gen_thumbnail(st, &it.dest, &it.mime, item_id, &it.link, it.manual).await?;
            pipeline::gen_blurred_thumbnail(st, item_id, it.manual).await
        };
        if thumb.await.is_err() {
            if let Err(err) = pipeline::placeholder_thumbnail(st, item_id, it.manual).await {
                tracing::error!("[PARSER] placeholder thumbnail failed for {item_id}: {err:#}");
            }
        }

        let url = super::item_url(st, item_id).await;
        if it.manual {
            pipeline::notify_admins(st, item_id).await;
        } else {
            // live feed: the main page adds the item without a reload (same event as web uploads)
            crate::f0cklib::clear_count_cache(st);
            let payload = json!({
                "id": item_id, "dest": it.dest, "mime": it.mime, "username": trunc(&username, 40), "display_name": chat_name,
                "tag_id": self.rating.map(|r| r.tag_id(cfg)).unwrap_or(0), "is_oc": false, "slug": slug, "visibility": 0,
                "is_album": false, "album_count": 0,
            });
            crate::social::helpers::notify(st, "new_item", &payload).await;
            st.bot.announce(st, &format!("{username} uploaded a new video {url}")).await;
        }
        Ok((item_id, url))
    }

    /// YouTube link without `main.bot_youtube_download`: a `video/youtube` embed item, the same
    /// as a YouTube link in the web upload (`websrv.enable_youtube_upload`). Nothing is downloaded.
    async fn embed_youtube(&self, e: &Message, link: &str) -> Result<bool> {
        let st = &self.rt.st;
        let Some(video_id) = RE_YT.captures(link).map(|c| c[1].to_string()) else { return Ok(true) };
        if !self.cfg.enabled("websrv.enable_youtube_upload") {
            self.say(e, "youtube embeds are disabled").await;
            return Ok(true);
        }
        let yt_url = format!("https://www.youtube.com/watch?v={video_id}");
        if let Some(id) = pipeline::check_repost_link(st, &yt_url).await.unwrap_or(None) {
            self.repost(e, "link", id).await;
            return Ok(true);
        }
        let manual = self.needs_approval(e).await;
        let item = NewItem {
            src: yt_url.clone(),
            dest: format!("yt:{video_id}"),
            mime: "video/youtube".into(),
            size: 0,
            checksum: format!("yt_{video_id}_{}", crate::util::now_ms()),
            phash: None,
            link: yt_url,
            manual,
        };
        match self.add_item(e, item).await {
            Ok((id, url)) => {
                self.done(e, manual, &format!("youtube | link: {url}"), String::new(), (id, url)).await;
                Ok(true)
            }
            Err(err) => {
                tracing::error!("[PARSER] YouTube embed {video_id}: {err:#}");
                self.say(e, "something went wrong lol").await;
                Ok(false)
            }
        }
    }

    /// Rating tag (sfw = 1, nsfw = 2, nsfl = `nsfl_tag_id`) + user tags, attributed to the linked
    /// website user.
    async fn assign_tags(&self, item_id: i64) -> Result<()> {
        let db = &self.rt.st.db;
        // without an account: the system account's, nobody here set them
        let user_id = match &self.website_user {
            Some((id, _)) => *id as i32,
            None => crate::routes::admin::ensure_ghost_user(&self.rt.st).await?,
        };
        let item = item_id as i32;
        if let Some(rating) = self.rating {
            let rating_tag = rating.tag_id(&self.cfg) as i32;
            sql!("INSERT INTO tags_assign (tag_id, item_id, user_id) VALUES (", rating_tag, ", ", item, ", ", user_id, ")").execute(db).await?;
        }
        for name in &self.tags {
            let name = trunc(name, 255);
            let id = match sql!("SELECT id FROM tags WHERE tag = ", name.clone(), " LIMIT 1").fetch_scalar::<i32, _>(db).await? {
                Some(id) => id,
                None => sql!("INSERT INTO tags (tag) VALUES (", name, ") RETURNING id").fetch_scalar::<i32, _>(db).await?.unwrap_or(0),
            };
            if id > 0 {
                sql!("INSERT INTO tags_assign (tag_id, item_id, user_id) VALUES (", id, ", ", item, ", ", user_id, ")").execute(db).await?;
            }
        }
        Ok(())
    }
}

/// How an uploader without an account is shown: the display name or the username of the chat,
/// without the network. Control and direction characters could garble the page around the name.
fn shown_name(kind: Kind, user: &super::User, raw: &Value, display: bool) -> String {
    let name = |s: &str| {
        let s: String =
            s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
        trunc(s.trim(), 40).to_string()
    };
    let nick = name(&user.nick);
    let username = name(user.username.as_deref().unwrap_or(""));
    let (first, second) = match kind {
        // the nick is the name there
        Kind::Irc => (nick, username),
        Kind::Tg if display => {
            let last = raw["from"]["last_name"].as_str().unwrap_or("");
            (name(&format!("{} {last}", user.nick)), username)
        }
        // @al:matrix.org
        Kind::Matrix if !display => (username.trim_start_matches('@').split(':').next().unwrap_or("").to_string(), nick),
        _ if display => (nick, username),
        _ => (username, nick),
    };
    [first, second].into_iter().find(|n| !n.is_empty()).unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_of_uploaders_without_an_account() {
        let user = |nick: &str, username: Option<&str>| crate::bot::User { nick: nick.into(), username: username.map(str::to_string), ..Default::default() };
        let raw = json!({ "from": { "first_name": "Al", "last_name": "Bundy" } });
        let al = user("Al", Some("al_b"));
        assert_eq!((shown_name(Kind::Tg, &al, &raw, true), shown_name(Kind::Tg, &al, &raw, false)), ("Al Bundy".into(), "al_b".into()));
        assert_eq!(shown_name(Kind::Tg, &user("Al", None), &raw, false), "Al", "no username");
        assert_eq!((shown_name(Kind::Discord, &al, &json!({}), true), shown_name(Kind::Discord, &al, &json!({}), false)), ("Al".into(), "al_b".into()));
        let mx = user("Al", Some("@al_b:matrix.org"));
        assert_eq!((shown_name(Kind::Matrix, &mx, &json!({}), true), shown_name(Kind::Matrix, &mx, &json!({}), false)), ("Al".into(), "al_b".into()));
        assert_eq!(shown_name(Kind::Irc, &user("al", Some("~ident")), &json!({}), false), "al");
        assert_eq!(shown_name(Kind::Discord, &user("\u{202e}\u{200b} ", Some("bo")), &json!({}), true), "bo", "nothing visible");
    }

    use super::*;
    use crate::bot::tests::test_cfg;

    #[test]
    fn youtube_download_needs_opt_in() {
        assert!(!youtube_download(&test_cfg(json!({}))));
        assert!(!youtube_download(&test_cfg(json!({ "main": { "bot_youtube_download": false } }))));
        assert!(youtube_download(&test_cfg(json!({ "main": { "bot_youtube_download": true } }))));
    }

    #[test]
    fn forwards_follow_their_setting() {
        let rule = |v: &str, linked| forward_rule(&test_cfg(json!({ "main": { "telegram_forwards": v } })), linked);
        assert_eq!((rule("anyone", false), rule("anyone", true)), (Forward::Upload, Forward::Upload));
        assert_eq!((rule("linked", false), rule("linked", true)), (Forward::NeedsLink, Forward::Upload));
        assert_eq!((rule("off", false), rule("off", true)), (Forward::Ignore, Forward::Ignore));
        assert_eq!(forward_rule(&test_cfg(json!({})), false), Forward::Upload, "as before without a value");
    }

    #[test]
    fn discord_asks_for_what_is_missing() {
        let rules = Rules { rating_required: true, min_tags: 2, nsfl: false, bare_tags: true };
        let ask = |m: &str| to_ask(m, "!save", rules);
        let tags = |t: &[&str]| t.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        assert_eq!(ask("https://yt.com/foobar !save"), Some((None, vec![])));
        assert_eq!(ask("look at this https://yt.com/foobar !save"), Some((None, vec![])), "a comment is no tag");
        assert_eq!(ask("https://a.b/c !save cats, dogs"), Some((None, tags(&["cats", "dogs"]))));
        assert_eq!(ask("https://a.b/c !save -sfw -t cats"), Some((Some(Rating::Sfw), tags(&["cats"]))));
        assert_eq!(ask("https://a.b/c !save -sfw cats, dogs"), None, "enough: uploads right away");
        assert_eq!(ask("https://a.b/c !save -sfw -nsfw"), None, "refused as ever");
        let free = Rules { rating_required: false, min_tags: 0, ..rules };
        assert_eq!(to_ask("https://a.b/c !save", "!save", free), Some((None, vec![])));
        assert_eq!(to_ask("https://a.b/c !save cats, dogs", "!save", free), None);
    }

    #[test]
    fn finds_links() {
        let l = extract_links("look https://youtu.be/dQw4w9WgXcQ and https://f0ck.me/123 and http://x.org/a.webm.", "f0ck.me");
        assert_eq!(l, vec!["https://youtu.be/dQw4w9WgXcQ", "http://x.org/a.webm"]);
        assert!(extract_links("no links", "").is_empty());
    }

    #[test]
    fn classifies_sites() {
        assert_eq!(site("mxc://x/y"), Site::Mxc);
        assert_eq!(site("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), Site::YouTube);
        assert_eq!(site("https://youtu.be/dQw4w9WgXcQ"), Site::YouTube);
        assert_eq!(site("https://i.imgur.com/abc.mp4"), Site::Imgur);
        assert_eq!(site("https://i.4cdn.org/wsg/1234.webm"), Site::FourChan);
        assert_eq!(site("https://www.instagram.com/reel/ABCDEFGHIJK/"), Site::Instagram);
        assert_eq!(site("https://www.pornhub.com/view_video.php?viewkey=ph123"), Site::Pornhub);
        assert_eq!(site("https://example.com/v.mp4"), Site::Generic);
    }

    const TG: Rules = Rules { rating_required: true, min_tags: 3, nsfl: false, bare_tags: true };
    const IRC: Rules = Rules { rating_required: true, min_tags: 0, nsfl: false, bare_tags: false };

    #[test]
    fn w_arguments() {
        let r2 = Rules { min_tags: 2, ..TG };
        assert_eq!(parse_w_args("!w", "!w", TG), WArgs::Help);
        assert_eq!(parse_w_args("!w -sfw -nsfw -t a", "!w", Rules { min_tags: 0, ..TG }), WArgs::BothRatings);
        assert_eq!(parse_w_args("!w -t a,b,c", "!w", TG), WArgs::MissingRating);
        assert_eq!(parse_w_args("!w -sfw -t a, b", "!w", TG), WArgs::TooFewTags(2));
        assert_eq!(
            parse_w_args("!w -nsfw -t big cat, dog,  dog ,x", "!w", TG),
            WArgs::Ok { rating: Some(Rating::Nsfw), tags: vec!["big cat".into(), "dog".into(), "x".into()] }
        );
        assert_eq!(parse_w_args("!w https://x.org/v.mp4 -sfw a, b", "!w", r2), WArgs::Ok { rating: Some(Rating::Sfw), tags: vec!["a".into(), "b".into()] });
        // rating names don't count as tags (like the web upload)
        assert_eq!(parse_w_args("!w -sfw -t sfw, a", "!w", r2), WArgs::TooFewTags(1));
    }

    #[test]
    fn any_word_can_upload() {
        let re = |p: String| Regex::new(&format!("(?i){p}")).unwrap();
        let has = |word: &str, m: &str| re(command(word)).is_match(m);
        for w in ["!w", ".up", "yoink", "w!", "??", "🦀", "a+b", "$^"] {
            assert!(has(w, w) && has(w, &format!("{w} -sfw")) && Regex::new(&pattern(w)).unwrap().is_match(&format!("{w} -sfw")), "{w}");
            assert!(!has(w, &format!("{w}x -sfw")), "{w}");
            let r = Rules { min_tags: 0, ..TG };
            assert_eq!(parse_w_args(&format!("{w} -sfw a, b"), w, r), WArgs::Ok { rating: Some(Rating::Sfw), tags: vec!["a".into(), "b".into()] }, "{w}");
        }
        assert!(has("!w", "look at this !w0bm") && has("!w", "!W") && !has("!w", "oh!w"));
        // an ordinary word is no command in the middle of a sentence
        assert!(has("yoink", "Yoink https://x.org/a") && !has("yoink", "I want to yoink https://x.org/a"));
        assert!(!Regex::new(&pattern("yoink")).unwrap().is_match("so yoink"));
    }

    #[test]
    fn builds_ytdlp_args() {
        let cfg = test_cfg(json!({ "main": { "socks": "socks5://127.0.0.1:9050" } }));
        let a = meta_args(&cfg, Site::YouTube, "https://youtu.be/x");
        // always the guard, which goes on to main.socks: ffmpeg can't use a SOCKS proxy itself
        assert!(a[0] == "--proxy" && a[1].starts_with("http://") && !a[1].contains("9050"), "{}", a[1]);
        assert_eq!(&a[a.len() - 2..], &["--", "https://youtu.be/x"]);
        assert!(a.windows(2).any(|w| w == ["-I", "1"]));
        // naming YouTube clients breaks once YouTube cuts one off
        assert!(!a.iter().any(|x| x.contains("player-client")));
        let a = download_args(&cfg, Site::Generic, "https://e.org/v", 104857600.0 * 3.5, "/tmp/u.%(ext)s");
        // Sites that never used main.socks still go through the SSRF guard, not the SOCKS proxy
        assert!(!a.iter().any(|x| x.contains("9050")));
        assert!(a.windows(2).any(|w| w == ["--max-filesize", "358400k"]));
        assert_eq!(a.last().unwrap(), "https://e.org/v");
        assert_eq!(referer_for("https://i.imgur.com/a.mp4", None), "https://imgur.com/");
    }

    #[test]
    fn says_why_youtube_refused() {
        let err = |l: &str| format!("Command 'yt-dlp --proxy http://u:p@127.0.0.1:1' failed with code Some(1): WARNING: [youtube] x: hm\n{l}");
        let bot = youtube_refusal(&err("ERROR: [youtube] jNQXAC9IVRw: Sign in to confirm you’re not a bot. Use --cookies"), false).unwrap();
        assert!(bot.contains("can add YouTube cookies") && !bot.contains("127.0.0.1"), "{bot}");
        assert_eq!(
            youtube_refusal(&err("ERROR: [youtube] x: No video formats found!; please report this issue on  https://e.org"), false).unwrap(),
            "No video formats found!"
        );
        assert_eq!(youtube_refusal("Command 'yt-dlp' failed with code Some(1): ERROR: [youtube] x: Video unavailable", true).unwrap(), "Video unavailable");
        assert_eq!(youtube_refusal("Command 'yt-dlp' timed out", false), None);
    }

    #[test]
    fn irc_arguments() {
        let p = |m: &str, r: Rules| parse_w_args(m, "!w", r);
        assert_eq!(p("look https://x.org/v.mp4", IRC), WArgs::Help);
        assert_eq!(p("!w https://x.org/v.mp4 -t a", IRC), WArgs::MissingRating);
        // the chat text around the link never becomes tags
        assert_eq!(p("lol https://x.org/v.mp4 -nsfw", IRC), WArgs::Ok { rating: Some(Rating::Nsfw), tags: vec![] });
        assert_eq!(p("https://x.org/v.mp4 -sfw -t cat, loop", IRC), WArgs::Ok { rating: Some(Rating::Sfw), tags: vec!["cat".into(), "loop".into()] });
        assert_eq!(p("https://x.org/v.mp4 -sfw -nsfw", IRC), WArgs::BothRatings);
        assert_eq!(p("https://x.org/v.mp4 -sfwx", IRC), WArgs::Help);
        // site requires tags → IRC too
        let irc3 = Rules { min_tags: 3, ..IRC };
        assert_eq!(p("lol https://x.org/v.mp4 -sfw", irc3), WArgs::TooFewTags(0));
        assert_eq!(p("https://x.org/v.mp4 -sfw -t a, b, c", irc3), WArgs::Ok { rating: Some(Rating::Sfw), tags: vec!["a".into(), "b".into(), "c".into()] });
    }

    #[test]
    fn site_rules() {
        let cfg = test_cfg(json!({}));
        assert_eq!(Rules::from_site(&cfg, 3, false), Rules { rating_required: true, min_tags: 3, nsfl: false, bare_tags: false });
        let cfg = test_cfg(json!({ "websrv": { "shitpost_mode": true } }));
        let r = Rules::from_site(&cfg, 3, false);
        assert_eq!(r, Rules { rating_required: false, min_tags: 0, nsfl: false, bare_tags: false });
        // shitpost mode without requirements: a plain link uploads untagged
        assert_eq!(parse_w_args("https://x.org/v.mp4", "!w", r), WArgs::Ok { rating: None, tags: vec![] });
        let cfg = test_cfg(json!({ "websrv": { "shitpost_mode": true, "shitpost_require_rating": true, "shitpost_min_tags": 1 } }));
        let r = Rules::from_site(&cfg, 3, false);
        assert_eq!(r, Rules { rating_required: true, min_tags: 1, nsfl: false, bare_tags: false });
        assert_eq!(r.usage("!w", true), "!w <url> -sfw/-nsfw -t tag1, tag2 (rating and at least 1 tag required)");
        assert_eq!(IRC.usage("!w", true), "!w <url> -sfw/-nsfw [-t tag1, tag2] (rating required)");
    }

    #[test]
    fn nsfl_rating() {
        let on = Rules { nsfl: true, ..IRC };
        let p = |m: &str, r: Rules| parse_w_args(m, "!w", r);
        assert_eq!(p("https://x.org/v.mp4 -nsfl", IRC), WArgs::NsflDisabled);
        assert_eq!(p("https://x.org/v.mp4 -nsfl", on), WArgs::Ok { rating: Some(Rating::Nsfl), tags: vec![] });
        assert_eq!(p("https://x.org/v.mp4 -nsfl -nsfw", on), WArgs::BothRatings);
        // the flag isn't read as a tag on Telegram/Matrix either
        assert_eq!(
            parse_w_args("!w -nsfl gore, x", "!w", Rules { nsfl: true, min_tags: 2, ..TG }),
            WArgs::Ok { rating: Some(Rating::Nsfl), tags: vec!["gore".into(), "x".into()] }
        );
        assert_eq!(on.usage("!w", true), "!w <url> -sfw/-nsfw/-nsfl [-t tag1, tag2] (rating required)");
        // site config: enable_nsfl, nsfl_tag_id
        let cfg = test_cfg(json!({ "enable_nsfl": true, "nsfl_tag_id": 7 }));
        assert!(Rules::from_site(&cfg, 0, false).nsfl);
        assert_eq!(Rating::Nsfl.tag_id(&cfg), 7);
        assert_eq!(Rating::Nsfl.tag_id(&test_cfg(json!({}))), 3);
        assert!(!Rules::from_site(&test_cfg(json!({})), 0, false).nsfl);
    }

    #[test]
    fn size_limit_fallback() {
        assert_eq!(crate::settings::config_max_file_size(&test_cfg(json!({ "main": { "maxfilesize": 1000 } }))), 1000.0);
        assert_eq!(crate::settings::config_max_file_size(&test_cfg(json!({ "main": {} }))), 150.0 * 1024.0 * 1024.0);
        assert_eq!(crate::settings::config_max_file_size(&test_cfg(json!({ "main": { "maxfilesize": 0 } }))), 150.0 * 1024.0 * 1024.0);
    }

    #[test]
    fn yt_dlp_json() {
        assert_eq!(extract_json("WARNING: x\n{\"ext\":\"mp4\"}\n").unwrap()["ext"], "mp4");
        assert!(extract_json("nope").is_none());
    }

    #[test]
    fn trigger_pattern() {
        let cfg = test_cfg(json!({ "main": { "trigger": "!w" } }));
        let re = Regex::new(&pattern(&trigger_word(&cfg))).unwrap();
        assert!(re.is_match("!w -sfw -t a"));
        assert!(re.is_match("!W0bm"));
        assert!(re.is_match("see https://x.org/v.mp4"));
        assert!(!re.is_match("!wat"));
        assert!(!re.is_match("hello"));
    }
}
