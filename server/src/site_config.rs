//! Site settings set in the admin panel (wiki: Decisions, "Configuration").
//!
//! The settings of how the site behaves (uploads, comments, registration, guests, privacy,
//! appearance, ...) used to be config.yaml keys. They are set at /admin/settings now (linked from the
//! dashboard's Tools) and kept in `site_settings` as `config:<config path>` = the value as JSON.
//! config.yaml keeps how the server runs: database, domain, ports, paths, secrets. The chat bots
//! have a page of their own (/admin/chatbots, crate::bot::config) and are stored the same way.
//!
//! - **Types:** every setting has a [`Kind`] (on/off, a number in a range, one of some options, a
//!   text, a list): the page's field, and the check on save ([`normalize`]) with a clear message.
//! - **Import, once:** a setting with no row yet gets one on startup, from config.yaml's value when
//!   it has the key, otherwise from the default (what config_example.yaml had, i.e. what a fresh
//!   install started with). Nobody's site changes behaviour on the update.
//! - **Then the panel wins:** the values are laid over the loaded config (also after every
//!   config.yaml reload), so the code keeps asking `cfg.enabled("websrv.halls_enabled")` and gets the
//!   panel's value. A key still in config.yaml is ignored: the log says so on startup, the page lists
//!   it. `f0ckm config-update` leaves it alone (it runs before the server's first start, without the
//!   database, so it can't know whether the value was imported yet).
//! - **Several processes:** a change sends `pg_notify('features')`; each process reloads.
//! - **Restart:** a setting only read at startup is marked so on the page.
//!
//! `websrv.allow_comment_deletion` is gone: the `comment_delete` permission alone decides
//! ([`retire_comment_deletion`] carries the old switch over once). So are `websrv.open_registration`
//! and `open_registration_web_toggle`: the dashboard's Registration switch alone decides
//! ([`retire_registration_toggle`]).

use crate::config::Config;
use crate::http::Req;
use crate::state::AppState;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// What a setting holds: its field on the page and the check on save.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// on / off
    Bool,
    /// a whole number from `min` to `max`
    Int { min: i64, max: i64 },
    /// one of these numbers (value, label)
    Choice(&'static [(i64, &'static str)]),
    /// one line of text, at most `max` characters
    Text { max: usize },
    /// a few lines of plain text, at most `max` characters
    Area { max: usize },
    /// a web address (http or https), or empty
    Link,
    /// an .onion address (crate::tor_service::parse_address), or empty
    Onion,
    /// a list of texts, one per line (at most `max_items`, each at most `max_len` characters, each
    /// checked as `item` says)
    Lines { max_items: usize, max_len: usize, item: Item },
    /// a size in bytes, entered in MB (at most `max_mb`)
    Megabytes { max_mb: u64 },
    /// an image: the page shows it and takes an upload (routes/profile_media.rs); the value is its
    /// URL (a path under public/ or our upload under /s/img/navbar/)
    Image,
    /// some of these (value, label), as checkboxes; the value is the list of the ticked ones, in
    /// this order
    Flags(&'static [(&'static str, &'static str)]),
    /// one (a select) or, with `many`, some (checkboxes) of the names
    /// `options` lists (value, label), for lists the site only knows at run time: installed
    /// frontends, the themes in f0ckm.css, uploaded fonts
    Pick { options: fn(&AppState) -> Vec<(String, String)>, many: bool },
    /// media type → file extension (`video/mp4 mp4`), one pair per line on the page; the value is
    /// an object
    TypeMap { max_items: usize },
}

/// A media type (`video/mp4`, `application/vnd.rar`): two lower-case words joined by `/`.
fn is_media_type(t: &str) -> bool {
    let word = |w: &str| !w.is_empty() && w.len() <= 100 && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-.+".contains(c));
    t.split_once('/').is_some_and(|(a, b)| word(a) && word(b))
}

/// A file extension: 1 to 10 lower-case letters and digits.
fn is_extension(t: &str) -> bool {
    !t.is_empty() && t.len() <= 10 && t.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// A name a [`Kind::Pick`] value may be: letters, digits, `-`, `_`, `.`, a space; at most 100.
fn is_name(t: &str) -> bool {
    t.len() <= 100 && t.chars().all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
}

/// What the lines of a [`Kind::Lines`] setting have to be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Item {
    /// any text
    Any,
    /// a host name (`tenor.com`; a scheme or a trailing slash is taken off)
    Host,
    /// a media type or a whole kind (`image`, `video/mp4`)
    MediaType,
}

const MB: u64 = 1024 * 1024;

pub struct Setting {
    /// the config path the code reads
    pub key: &'static str,
    /// the page section ([`SECTIONS`])
    pub section: &'static str,
    /// a subheading inside the section ("" for none)
    pub group: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: Kind,
    /// what a fresh install starts with, as JSON (config_example.yaml's value before it moved)
    pub default: &'static str,
    /// only read at startup: a change applies after a restart
    pub restart: bool,
}

pub struct Section {
    pub id: &'static str,
    pub title: &'static str,
    pub intro: &'static str,
}

/// The section on /admin/chatbots; the others are on /admin/settings.
pub const BOTS: &str = "bots";

pub const SECTIONS: &[Section] = &[
    Section { id: "features", title: "Features", intro: "Parts of the site that can be switched on and off." },
    Section { id: "uploads", title: "Uploads", intro: "What can be uploaded, how much, and how it is checked." },
    Section {
        id: "downloads",
        title: "Link downloads",
        intro: "How videos are downloaded from links (with yt-dlp), for URL uploads on the site and the chat bots.",
    },
    Section { id: "comments", title: "Comments", intro: "What comments can hold and how they look." },
    Section {
        id: "registration",
        title: "Registration",
        intro: "How accounts come about, and when they end. Opening registration and applications are on the dashboard.",
    },
    Section {
        id: "guests",
        title: "Guests and anonymous accounts",
        intro: "Guests are visitors without an account; anonymous accounts are tied to a device instead of a password. What anonymous accounts may do (upload, comment, favourite, ...) is the Anon role on the Permissions page; what guests may post is set here.",
    },
    Section {
        id: "private",
        title: "Private society",
        intro: "The whole site behind a login: visitors without one see a made-up error page instead (the gate); logging in and registering still work.",
    },
    Section {
        id: "gate",
        title: "Cloudflare gate page",
        intro: "What the made-up Cloudflare error says. Visitors see it while Private society is on and its gate is the Cloudflare error. The sign-in opens from a letter of the title (the last \"a\", or the last letter) or the window's bottom left corner.",
    },
    Section {
        id: "privacy",
        title: "Privacy and retention",
        intro: "What is stored about visitors, and for how long. The privacy page shows these values. Hashing IPs stays in config.yaml, with its secret.",
    },
    Section {
        id: "tor",
        title: "Tor",
        intro: "The site's own .onion address, and visitors who open its normal address through Tor. The latter are recognised by the public list of Tor exits, refreshed every hour; a VPN doesn't count as Tor.",
    },
    Section {
        id: "appearance",
        title: "Appearance",
        intro: "How the site looks until a visitor picks their own. Favicon, brand image and text are on the dashboard (Branding); fonts are uploaded under Tools → Fonts.",
    },
    Section {
        id: "media",
        title: "Media types",
        intro: "Which files the site takes and how it stores them. PDF, archive and Flash uploads have their own switches under Uploads and bring their types along.",
    },
    Section {
        id: "admin",
        title: "Admin dashboard",
        intro: "An extra lock on the dashboard, so a stolen login cookie doesn't open it. Moderation outside the dashboard (deleting posts, bans) stays as it is.",
    },
    Section {
        id: BOTS,
        title: "Uploads from chat",
        intro: "How links and files posted in a chat become uploads. They follow the site's own upload rules (rating, tags).",
    },
    Section {
        id: "captcha",
        title: "Captcha",
        intro: "Both kinds run on this server, nothing is sent to anyone else. Pick one for the whole site, and another one for single places.",
    },
    Section {
        id: "remote",
        title: "Remote site",
        intro: "Mirror another f0ck site's items here. Its address and the login (or token) stay in config.yaml (remote.url, remote.token or remote.username and remote.password).",
    },
];

const fn sw(key: &'static str, group: &'static str, label: &'static str, description: &'static str, default: bool) -> Setting {
    toggle(key, "features", group, label, description, default)
}

const fn toggle(key: &'static str, section: &'static str, group: &'static str, label: &'static str, description: &'static str, default: bool) -> Setting {
    Setting { key, section, group, label, description, kind: Kind::Bool, default: if default { "true" } else { "false" }, restart: false }
}

// ── option lists of the Pick settings ──

fn pick_languages(_: &AppState) -> Vec<(String, String)> {
    crate::i18n::VALID_LANGS
        .iter()
        .map(|l| {
            let name = match *l {
                "en" => "English",
                "de" => "Deutsch",
                "nl" => "Nederlands",
                "zange" => "Zange",
                other => other,
            };
            (l.to_string(), name.to_string())
        })
        .collect()
}

fn pick_frontends(st: &AppState) -> Vec<(String, String)> {
    let mut out = vec![crate::tpl::DEFAULT_FRONTEND.to_string()];
    out.extend(st.tpl.frontends().into_iter().filter(|n| n != crate::tpl::DEFAULT_FRONTEND));
    out.into_iter().map(|f| (f.clone(), f)).collect()
}

/// The themes f0ckm.css defines.
fn pick_themes(st: &AppState) -> Vec<(String, String)> {
    crate::settings::css_themes(&st.cfg()).iter().map(|t| (t.clone(), t.clone())).collect()
}

/// The theme's own font, then every font file of the font manager (Tools → Fonts).
fn pick_fonts(st: &AppState) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "The theme's font".to_string())];
    for fam in crate::fonts::families(&st.cfg()) {
        for (file, weight) in &fam.faces {
            out.push((file.clone(), format!("{} {weight}", fam.name)));
        }
        if let Some((file, lo, hi)) = &fam.variable {
            out.push((file.clone(), format!("{} {lo}–{hi}", fam.name)));
        }
    }
    out
}

fn pick_layouts(_: &AppState) -> Vec<(String, String)> {
    vec![("modern".into(), "Modern".into()), ("legacy".into(), "Legacy".into())]
}

fn pick_thumb_sizes(_: &AppState) -> Vec<(String, String)> {
    [("s", "Small"), ("m", "Medium"), ("l", "Large"), ("xl", "Extra large")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_bad_apple(_: &AppState) -> Vec<(String, String)> {
    [("win10", "Windows 10"), ("classic", "Classic"), ("xp", "XP"), ("breeze", "Breeze")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_remote_types(_: &AppState) -> Vec<(String, String)> {
    [("video", "Videos"), ("image", "Images"), ("audio", "Audio")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_remote_src(_: &AppState) -> Vec<(String, String)> {
    [("false", "Keep them"), ("admins", "Keep them, only admins see them"), ("true", "Don't keep them")]
        .iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect()
}

fn pick_gate(_: &AppState) -> Vec<(String, String)> {
    [("cloudflare", "A made-up Cloudflare error"), ("nginx", "A plain 502 Bad Gateway"), ("custom", "Our own template")]
        .iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect()
}

fn pick_gate_status(_: &AppState) -> Vec<(String, String)> {
    [("ok", "Ok"), ("error", "Error")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_gate_source(_: &AppState) -> Vec<(String, String)> {
    [("browser", "Browser"), ("cloudflare", "Cloudflare"), ("host", "Host")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_forwards(_: &AppState) -> Vec<(String, String)> {
    [("anyone", "Anyone"), ("linked", "Linked accounts"), ("off", "Off")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

const CAP_KINDS: [(&str, &str); 2] = [("puzzles", "Puzzles (Cap)"), ("letters", "Moving letters")];

fn cap_kinds(first: &[(&str, &str)], last: &[(&str, &str)]) -> Vec<(String, String)> {
    first.iter().chain(&CAP_KINDS).chain(last).map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_cap_guest_kind(_: &AppState) -> Vec<(String, String)> {
    cap_kinds(&[("default", "As the whole site")], &[])
}

fn pick_cap_site_kind(_: &AppState) -> Vec<(String, String)> {
    cap_kinds(&[], &[])
}

fn pick_cap_kind(_: &AppState) -> Vec<(String, String)> {
    cap_kinds(&[("default", "The default (set above)")], &[])
}

fn pick_cap_kind_or_off(_: &AppState) -> Vec<(String, String)> {
    cap_kinds(&[("default", "The default (set above)")], &[("off", "None")])
}

fn pick_cap_exempt(_: &AppState) -> Vec<(String, String)> {
    [("staff", "Admins and moderators"), ("admins", "Only admins"), ("none", "Nobody")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn pick_cap_scope(_: &AppState) -> Vec<(String, String)> {
    [("off", "Nobody"), ("anon", "Guests and anonymous accounts"), ("all", "Everyone")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

const fn pick(
    key: &'static str,
    group: &'static str,
    label: &'static str,
    description: &'static str,
    options: fn(&AppState) -> Vec<(String, String)>,
    many: bool,
    default: &'static str,
) -> Setting {
    Setting { key, section: "appearance", group, label, description, kind: Kind::Pick { options, many }, default, restart: false }
}

pub const SETTINGS: &[Setting] = &[
    sw("websrv.halls_enabled", "Content", "Lists", "The site's curated lists (/lists, /list/<slug>).", false),
    sw("websrv.userhalls_enabled", "Content", "User lists", "Members make their own lists of items.", false),
    sw("websrv.enable_userhall_image_upload", "Content", "List cover images", "Members upload a cover image for their lists.", false),
    sw("websrv.albums_enabled", "Content", "Albums", "Several files uploaded as one post (the Album tab of the upload form).", false),
    sw("websrv.enable_item_title", "Content", "Item titles", "A title field on the upload form, shown on the item.", true),
    sw("websrv.enable_oc", "Content", "OC marker", "Item managers mark items as original content.", false),
    sw("websrv.abyss_enabled", "Content", "Abyss", "/abyss, the endless vertical scroller.", true),
    sw("websrv.meme_creator", "Content", "Meme creator", "Members make memes from templates (/memes).", false),
    sw(
        "websrv.enable_swf",
        "Content",
        "Flash",
        "Flash (SWF) items play through Ruffle, appear in the scroller and can be uploaded (their media types come along).",
        false,
    ),
    Setting {
        key: crate::ruffle::SETTING,
        section: "features",
        group: "Content",
        label: "Ruffle version",
        description: "The Flash player SWFs run in. einsz's build (github.com/einsz/ruffle) is Ruffle with fixes that aren't upstream yet: more Flash files play right in it. A change applies to the next Flash that is opened.",
        kind: Kind::Pick { options: crate::ruffle::pick_builds, many: false },
        default: r#""upstream""#,
        restart: false,
    },
    sw(
        "websrv.enable_archive",
        "Uploads",
        "Archive uploads",
        "Uploads of archives: the archive types config.yaml's mimes lists, or else zip, rar, 7z, tar, gz, bz2 and xz.",
        false,
    ),
    sw("websrv.enable_youtube_upload", "Uploads", "YouTube items", "A YouTube link becomes an embedded YouTube item instead of a download.", true),
    sw(
        "websrv.enable_dynamic_thumbs",
        "Uploads",
        "Bigger thumbnails for popular items",
        "Items with 5 or more favs and comments get a larger thumbnail in the main feed.",
        false,
    ),
    sw("main.hide_comments_from_public", "Comments & social", "Hide comments from guests", "Only logged-in visitors see comments.", false),
    sw(
        "websrv.allow_fileupload_comments",
        "Comments & social",
        "Files in comments",
        "Comments can have file attachments. Anyone with the permission \"Files in comments, always\" can attach files even while this is off (admins need it too).",
        false,
    ),
    sw("websrv.enable_comment_polls", "Comments & social", "Polls", "Polls in comments.", false),
    sw("websrv.enable_danmaku", "Comments & social", "Danmaku", "Comments scrolling over videos.", true),
    sw("websrv.enable_global_chat", "Comments & social", "Chat", "The site-wide chat.", false),
    sw("websrv.private_messages", "Comments & social", "Direct messages", "Members message each other, end-to-end encrypted.", false),
    sw("websrv.dm_attachments", "Comments & social", "Files in direct messages", "Members attach files to direct messages.", false),
    sw(
        "websrv.dm_unencrypted",
        "Comments & social",
        "Unencrypted direct messages",
        "New messages and files are stored as they are, without end-to-end encryption: whoever runs the server can read them.",
        false,
    ),
    sw("websrv.enable_user_invites", "Accounts", "Invites", "Eligible members create invite tokens.", true),
    sw("websrv.enable_user_api_keys", "Accounts", "API keys", "Members create personal API keys (uploads with X-API-Key, ShareX).", false),
    sw("websrv.enable_data_export", "Accounts", "Data export", "Members download their data from the settings.", true),
    sw("websrv.enable_profile_description", "Accounts", "Profile descriptions", "Members write a description on their profile.", true),
    sw("websrv.user_banner_enabled", "Accounts", "Profile banners", "Members upload a banner for their profile.", true),
    sw("websrv.comment_banner_enabled", "Accounts", "Banners on comments", "Members' banners show behind their comments (needs profile banners).", true),
    sw("websrv.allow_language_change", "Accounts", "Language choice", "Members and guests pick their own language.", false),
    sw("websrv.enable_autoplay", "Display", "Autoplay", "Videos start by themselves, for guests and new accounts (members change it in their settings).", true),
    sw("websrv.enable_swiping", "Display", "Swiping", "Swipe between items on touch screens, for guests and new accounts.", true),
    sw("websrv.hide_sidebar_default", "Display", "Sidebar closed", "The right sidebar starts closed until a visitor opens it.", true),
    Setting {
        key: "main.upload_limit",
        section: "uploads",
        group: "",
        label: "Uploads per 12 hours",
        description: "Most uploads one account may make in a rolling 12-hour window. Admins and moderators aren't limited.",
        kind: Kind::Int { min: 0, max: 100_000 },
        default: r#"300"#,
        restart: false,
    },
    Setting {
        key: "main.downloads_per_user",
        section: "uploads",
        group: "",
        label: "Link downloads at once",
        description: "How many links the server downloads for one person at the same time (website and chat bots). More of them wait for their turn. 0: no limit per person.",
        kind: Kind::Int { min: 0, max: 100 },
        default: r#"2"#,
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_HEIGHT,
        section: "downloads",
        group: "Video",
        label: "Highest resolution",
        description: "The best version up to this height is taken, and uploaders can pick a lower one for each link; the upload size limit still applies. If a site has nothing that small, its smallest version is taken.",
        kind: Kind::Choice(crate::media::VIDEO_HEIGHTS),
        default: "1080",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_FPS,
        section: "downloads",
        group: "Video",
        label: "Highest frame rate",
        description: "In frames per second. 60 makes bigger files than 30.",
        kind: Kind::Choice(&[(0, "No limit"), (60, "60"), (30, "30")]),
        default: "0",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_CODEC,
        section: "downloads",
        group: "Video",
        label: "Video codec",
        description: "Taken in the best quality the site has in it; another codec only if this one is missing. H.264 plays on every device, AV1 makes the smallest files. YouTube has H.264 only up to 1080p and no H.265.",
        kind: Kind::Choice(&[(0, "Any (best quality)"), (4, "AV1"), (3, "VP9"), (2, "H.265 (HEVC)"), (1, "H.264 (AVC)")]),
        default: "0",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_VBR,
        section: "downloads",
        group: "Video",
        label: "Highest video bitrate",
        description: "In kbit/s: a version above it is passed over for a smaller one. 1080p on YouTube has about 1700 in AV1 and 3500 in H.264. 0: no limit.",
        kind: Kind::Int { min: 0, max: 200_000 },
        default: "0",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_AUDIO,
        section: "downloads",
        group: "Audio",
        label: "Audio codec",
        description: "Another one only if this one is missing. AAC plays on every device.",
        kind: Kind::Choice(&[(0, "Any (best quality)"), (2, "Opus"), (1, "AAC")]),
        default: "0",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_ABR,
        section: "downloads",
        group: "Audio",
        label: "Highest audio bitrate",
        description: "In kbit/s. YouTube has mostly 50 and 130. 0: no limit.",
        kind: Kind::Int { min: 0, max: 2_000 },
        default: "0",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_MAX_MINUTES,
        section: "downloads",
        group: "Limits",
        label: "Longest video",
        description: "In minutes; longer ones are refused. Videos whose site does not tell the length are taken. 0: no limit.",
        kind: Kind::Int { min: 0, max: 10_000 },
        default: "0",
        restart: false,
    },
    Setting {
        key: crate::media::YTDLP_RATE,
        section: "downloads",
        group: "Limits",
        label: "Speed limit",
        description: "In KB per second, for each download. 0: no limit.",
        kind: Kind::Int { min: 0, max: 1_000_000 },
        default: "0",
        restart: false,
    },
    toggle(
        crate::media::YOUTUBE_DIRECT,
        "downloads",
        "YouTube",
        "YouTube without the proxy",
        "YouTube is reached from this server's own address instead of through main.socks, because it refuses Tor. YouTube then sees the server's IP. Everything else keeps using the proxy.",
        false,
    ),
    toggle("websrv.web_url_upload", "uploads", "", "Uploads from a URL", "Members upload by pasting a link; the server downloads the file.", true),
    toggle("websrv.web_meta_extraction", "uploads", "", "Details from links", "Title, place and similar details are fetched from a link when uploading.", true),
    toggle(
        "websrv.location_lookup",
        "uploads",
        "",
        "Look up places",
        "Pictures with GPS coordinates also get their city and country suggested as tags. The coordinates are sent to the service below. Off: nothing is sent.",
        true,
    ),
    Setting {
        key: "websrv.location_lookup_url",
        section: "uploads",
        group: "",
        label: "Places service",
        description: "The address asked for the place of coordinates, with {lat} and {lon} where they go. Takes answers like those of Nominatim, Photon and BigDataCloud. A key it needs goes into the address.",
        kind: Kind::Link,
        default: r#""https://nominatim.openstreetmap.org/reverse?lat={lat}&lon={lon}&format=json&zoom=10&addressdetails=1""#,
        restart: false,
    },
    toggle(
        "websrv.api_raw_data",
        "uploads",
        "",
        "Raw data in the API",
        "The API's items carry the uploaded file's original name, checksum and image hash. Off: only for the uploader and staff.",
        false,
    ),
    toggle(
        "websrv.bypass_duplicate_check",
        "uploads",
        "",
        "Allow duplicates",
        "Skip the duplicate check (the same file, or a visually similar one) on every upload path; duplicates are stored.",
        false,
    ),
    toggle(
        "websrv.require_video_sound",
        "uploads",
        "",
        "Videos need sound",
        "Videos without an audio track, or with a silent one, are rejected on every upload path.",
        false,
    ),
    toggle("enable_pdf", "uploads", "", "PDF uploads", "PDF uploads (application/pdf comes along, no media type to add).", false),
    toggle("enable_private_uploads", "uploads", "", "Unlisted and private uploads", "Uploads can be unlisted or private. Off: every upload is public.", false),
    Setting {
        key: "default_upload_visibility",
        section: "uploads",
        group: "",
        label: "Default visibility",
        description: "Visibility of new uploads. A member's own default wins when members may choose.",
        kind: Kind::Choice(&[(0, "Public"), (1, "Unlisted"), (2, "Private")]),
        default: r#"0"#,
        restart: false,
    },
    toggle(
        "allow_user_upload_visibility",
        "uploads",
        "",
        "Members choose visibility",
        "Members pick the visibility of each upload and set their own default (needs unlisted and private uploads). Admins always can.",
        false,
    ),
    toggle(
        "enable_expiring_uploads",
        "uploads",
        "",
        "Expiring uploads",
        "Uploads can delete themselves after a while, or after being viewed once (burn after read).",
        false,
    ),
    toggle("websrv.shitpost_mode", "uploads", "", "Shitpost mode", "Every upload except albums is a shitpost: no rating or tag requirements.", false),
    toggle("websrv.shitpost_require_rating", "uploads", "", "Shitposts need a rating", "Shitposts still need a rating (admin API uploads excepted).", false),
    Setting {
        key: "websrv.shitpost_min_tags",
        section: "uploads",
        group: "",
        label: "Tags on a shitpost",
        description: "How many tags a shitpost needs at least.",
        kind: Kind::Int { min: 0, max: 50 },
        default: r#"0"#,
        restart: false,
    },
    toggle(
        "websrv.protect_files",
        "uploads",
        "",
        "Files only with a session",
        "Direct file links need a session cookie; without one they answer 401 (or the gate page of a private society).",
        false,
    ),
    toggle("websrv.show_mime_picker", "uploads", "", "Media type picker", "The media type choice in the filter dialog.", true),
    Setting {
        key: "websrv.swf_thumb",
        section: "uploads",
        group: "",
        label: "Flash thumbnail",
        description: "Image shown for Flash items.",
        kind: Kind::Image,
        default: r#""/s/img/swf.png""#,
        restart: false,
    },
    Setting {
        key: "websrv.archive_thumb",
        section: "uploads",
        group: "",
        label: "Archive thumbnail",
        description: "Image shown for archive items.",
        kind: Kind::Image,
        default: r#""/s/img/archive.webp""#,
        restart: false,
    },
    // Comments
    toggle("enable_comments", "comments", "", "Comments", "Comments on items. Off: no comments anywhere; the comment field and comment pages disappear.", true),
    toggle(
        "websrv.embed_youtube_in_comments",
        "comments",
        "",
        "YouTube players in comments",
        "The default of the member setting that turns YouTube links in comments into players.",
        true,
    ),
    toggle(
        "websrv.comment_polls_unvote",
        "comments",
        "",
        "Poll votes can be taken back",
        "Voters can withdraw their vote. Off: a vote can only be moved to another option.",
        true,
    ),
    Setting {
        key: "websrv.default_comment_display_mode",
        section: "comments",
        group: "",
        label: "Comment layout",
        description: "How comments are shown until a member picks their own: as a tree of replies, or in order.",
        kind: Kind::Choice(&[(0, "Tree"), (1, "Linear")]),
        default: "1",
        restart: false,
    },
    Setting {
        key: "websrv.allowed_comment_images",
        section: "comments",
        group: "",
        label: "Image hosts",
        description: "Images from these hosts (and their subdomains) show in comments and as chat backgrounds. One host per line.",
        kind: Kind::Lines { max_items: 100, max_len: 200, item: Item::Host },
        default: r#"["i.imgur.com", "tenor.com", "giphy.com"]"#,
        restart: false,
    },
    Setting {
        key: "websrv.sidebar_comments_max",
        section: "comments",
        group: "",
        label: "Recent comments in the sidebar",
        description: "How many of the newest comments the sidebar lists, at most.",
        // GET /activity answers with 50 at most
        kind: Kind::Int { min: 1, max: 50 },
        default: "20",
        restart: false,
    },
    Setting {
        key: "websrv.comment_banner_max_height",
        section: "comments",
        group: "",
        label: "Banner height on comments",
        description: "Largest height of a member's banner behind their comments, in pixels.",
        kind: Kind::Int { min: 0, max: 2000 },
        default: "300",
        restart: false,
    },
    toggle(
        "websrv.fileupload_comments_multifile",
        "comments",
        "Attachments",
        "Several files per comment",
        "A comment can have more than one attachment.",
        true,
    ),
    Setting {
        key: "websrv.fileupload_comments_max",
        section: "comments",
        group: "Attachments",
        label: "Files per comment",
        description: "At most this many attachments on one comment.",
        kind: Kind::Int { min: 1, max: 50 },
        default: "5",
        restart: false,
    },
    Setting {
        key: "websrv.fileupload_comments_size",
        section: "comments",
        group: "Attachments",
        label: "File size",
        description: "Largest attachment, in MB (admins: times the big upload multiplier).",
        kind: Kind::Megabytes { max_mb: 4096 },
        default: "104857600",
        restart: false,
    },
    Setting {
        key: "websrv.fileupload_comments_mimes",
        section: "comments",
        group: "Attachments",
        label: "File types",
        description: "Kinds (image, video, audio) or single media types (video/mp4), one per line.",
        kind: Kind::Lines { max_items: 100, max_len: 100, item: Item::MediaType },
        default: r#"["image", "video", "audio"]"#,
        restart: false,
    },
    // Registration
    toggle(
        "websrv.open_registration_require_mail_andor_token",
        "registration",
        "",
        "Email or invite needed",
        "With registration open, a new account needs a confirmed email (activation link) or an invite token. Off: a name and a password are enough.",
        false,
    ),
    toggle(
        "websrv.session_browser_check",
        "registration",
        "",
        "Logins stay in their browser",
        "A login that suddenly shows up in another browser (say, a copied cookie in Firefox instead of Chrome) is ended everywhere. Browser updates and a phone's \"desktop site\" switch don't count. It stops a careless thief, not one who also copies the browser's name.",
        true,
    ),
    Setting {
        key: crate::devices::MAX_DAYS,
        section: "registration",
        group: "",
        label: "Members sign in again after",
        description: "Days after which a member's login ends, however often it is used, so a stolen cookie doesn't work forever. 0: never (a login nobody uses still ends after 30 days).",
        kind: Kind::Int { min: 0, max: 3650 },
        default: "90",
        restart: false,
    },
    Setting {
        key: crate::devices::MAX_DAYS_STAFF,
        section: "registration",
        group: "",
        label: "Admins and moderators sign in again after",
        description: "The same for accounts that can do more damage, in days. 0: never.",
        kind: Kind::Int { min: 0, max: 3650 },
        default: "14",
        restart: false,
    },
    toggle(
        crate::devices::MAIL,
        "registration",
        "",
        "Mail about new sign-ins",
        "When someone signs in to an account from a browser it hasn't used before, its owner gets a mail as well as the notification, if the account has an email address. At most 5 a day per address, without the IP. Needs the mail server in config.yaml (smtp).",
        false,
    ),
    toggle(
        "smtp.mail_reset_password",
        "registration",
        "",
        "Forgot password",
        "Members can reset a forgotten password by mail. Needs the mail server in config.yaml (smtp).",
        false,
    ),
    Setting {
        key: "websrv.inactivity_ban_days",
        section: "registration",
        group: "",
        label: "Ban inactive accounts after",
        description: "Days without a visit after which a member's account is banned and its sessions end (admins and moderators excepted). Checked every 6 hours; 0 is off. On a site with many old accounts this bans most of them at once (f0ckm users unban-inactive lifts those bans).",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "0",
        restart: false,
    },
    toggle(
        crate::temp_mail::SETTING,
        "registration",
        "Temporary mail addresses",
        "Block temporary mail addresses",
        "No new account, application or change of address with an email from a throwaway service (Mailinator and some 12,000 more). The list comes with f0ckm and is fetched again from GitHub every day while this is on. New services can slip through. Accounts that have such an address keep it. Who leaves the email empty isn't affected: switch on \"Email or invite needed\" to ask for one.",
        false,
    ),
    Setting {
        key: crate::temp_mail::BLOCK,
        section: "registration",
        group: "Temporary mail addresses",
        label: "Also block",
        description: "More mail domains to block, one per line (like example.com). Their subdomains count too. Only while the switch above is on.",
        kind: Kind::Lines { max_items: 1000, max_len: 253, item: Item::Host },
        default: "[]",
        restart: false,
    },
    Setting {
        key: crate::temp_mail::ALLOW,
        section: "registration",
        group: "Temporary mail addresses",
        label: "Never block",
        description: "Mail domains that are always fine, even when the list has them, one per line.",
        kind: Kind::Lines { max_items: 1000, max_len: 253, item: Item::Host },
        default: "[]",
        restart: false,
    },
    Setting {
        key: "websrv.user_invite_slots",
        section: "registration",
        group: "Invites",
        label: "Invites per member",
        description: "Invite tokens a member can have; a slot frees up 30 days after its token was used.",
        kind: Kind::Int { min: 1, max: 1000 },
        default: "2",
        restart: false,
    },
    Setting {
        key: "websrv.invite_criteria.uploads",
        section: "registration",
        group: "Invites",
        label: "Uploads before inviting",
        description: "Uploads a member needs before they may invite.",
        kind: Kind::Int { min: 0, max: 1000000 },
        default: "150",
        restart: false,
    },
    Setting {
        key: "websrv.invite_criteria.age_days",
        section: "registration",
        group: "Invites",
        label: "Account age before inviting",
        description: "Days since the account was made.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "90",
        restart: false,
    },
    Setting {
        key: "websrv.invite_criteria.comments",
        section: "registration",
        group: "Invites",
        label: "Comments before inviting",
        description: "Comments a member needs.",
        kind: Kind::Int { min: 0, max: 1000000 },
        default: "500",
        restart: false,
    },
    Setting {
        key: "websrv.invite_criteria.tags",
        section: "registration",
        group: "Invites",
        label: "Tags before inviting",
        description: "Tags a member needs to have added.",
        kind: Kind::Int { min: 0, max: 1000000 },
        default: "1000",
        restart: false,
    },
    // Guests and anonymous accounts
    toggle("websrv.public_nsfw", "guests", "Guests", "NSFW for guests", "Guests see NSFW items.", false),
    toggle("websrv.public_untagged", "guests", "Guests", "Untagged items for guests", "Guests see items that have no rating yet.", false),
    toggle(
        "main.guest_anonymize",
        "guests",
        "Guests",
        "Hide names from guests",
        "Guests see uploaders, commenters and favs as \"anonymous\" (no names, avatars or banners); profiles and user pages are closed to them.",
        false,
    ),
    toggle(
        "websrv.expose_repost_links_to_guests",
        "guests",
        "Guests",
        "Repost links for guests",
        "Guests see the row that links an item to its reposts.",
        false,
    ),
    toggle(
        "guest_posting.comment",
        "guests",
        "Posting without an account",
        "Guests comment",
        "Visitors comment and reply without logging in, registering or a passkey, under no name. Only their IP address is kept (Privacy and retention: with \"Store IP addresses\" off not even that, and then only a captcha and the limits per address stand against spam). Not while comments are hidden from guests, and not in a private society.",
        false,
    ),
    toggle(
        "guest_posting.tag",
        "guests",
        "Posting without an account",
        "Guests add tags",
        "The same for adding tags to items. They can't remove any. Captchas for guests are set under Captcha; adding tags asks nobody for one by default.",
        false,
    ),
    toggle(
        "guest_posting.upload",
        "guests",
        "Posting without an account",
        "Guests upload",
        "The same for uploading files (no links). They can rate them NSFW only with \"NSFW for guests\" on, and never NSFL. The upload limit counts per address. With manual approval, or a number of uploads before an uploader is trusted, all of them wait for approval.",
        false,
    ),
    Setting {
        key: "guest_posting.max_file_mb",
        section: "guests",
        group: "Posting without an account",
        label: "Largest upload of a guest",
        description: "In MB; also for guests' files on boards, where a board's own smaller limit still counts. 0: the same limit as for members (Dashboard, \"Max upload size\"). Accounts, anonymous ones too, keep the members' limit.",
        kind: Kind::Int { min: 0, max: 1048576 },
        default: r#"0"#,
        restart: false,
    },
    toggle(
        "guest_posting.names",
        "guests",
        "Posting without an account",
        "Names for guests",
        "Guests' comments and uploads carry a name of two words made from their IP address, like \"GuardedSpirit\": always the same one for the same address, so others can recognise them. It doesn't give the address away, but it links everything posted from there, and it isn't proof: two addresses can have the same name, and a new address gets a new one. Posts keep the name they were made with. Where names are hidden from guests, these are too.",
        false,
    ),
    toggle(
        "enable_anonymous_access",
        "guests",
        "Anonymous accounts",
        "Anonymous accounts",
        "Visitors can use the site with an anonymous account tied to their device, without registering. Off: anonymous sessions end.",
        false,
    ),
    toggle(
        "anonymous_permissions.anonymize_users",
        "guests",
        "Anonymous accounts",
        "Hide names from anonymous accounts",
        "Like for guests; they still see their own profile and favs.",
        true,
    ),
    toggle(
        "websrv.anon_hw_fingerprint",
        "guests",
        "Anonymous accounts",
        "Device fingerprint",
        "Store a fingerprint of an anonymous account's device, so bans stick. Off: none is taken, and stored ones are deleted at the next cleanup (the privacy page says which).",
        false,
    ),
    toggle(
        "anonymous_permissions.filter",
        "guests",
        "Filters",
        "Filters",
        "Guests and anonymous accounts may filter by media type, and anonymous accounts switch content modes. Off: neither, SFW only.",
        true,
    ),
    toggle("anonymous_permissions.exclude_tags", "guests", "Filters", "Excluding tags", "Anonymous accounts may exclude tags from what they see.", true),
    Setting {
        key: "anonymous_permissions.allowed_modes",
        section: "guests",
        group: "Filters",
        label: "Content modes",
        description: "The modes anonymous accounts may switch to; the ratings left out are also left out of what they see.",
        kind: Kind::Flags(&[("sfw", "SFW"), ("nsfw", "NSFW"), ("untagged", "Untagged"), ("all", "All"), ("nsfl", "NSFL")]),
        default: r#"["sfw", "nsfw", "untagged", "all", "nsfl"]"#,
        restart: false,
    },
    Setting {
        key: "anonymous_permissions.allowed_mimes",
        section: "guests",
        group: "Filters",
        label: "Media types",
        description: "The media types guests and anonymous accounts may filter by.",
        kind: Kind::Flags(&[("image", "Images"), ("video", "Videos"), ("audio", "Audio"), ("flash", "Flash"), ("pdf", "PDF"), ("archive", "Archives")]),
        default: r#"["image", "video", "audio", "flash", "pdf"]"#,
        restart: false,
    },
    // Privacy and retention
    toggle(
        "websrv.log_user_ips",
        "privacy",
        "",
        "Store IP addresses",
        "The IP addresses of members and guests are stored (for bans and abuse checks), hashed unless config.yaml turns hash_user_ips off. Off: none are kept with accounts, sessions and posts, and who posts without an account can't be banned. A hash is still kept for a while with login attempts and for the limits per address, and with IP bans, invite requests and account applications.",
        false,
    ),
    Setting {
        key: "websrv.retention_ip_days",
        section: "privacy",
        group: "Retention",
        label: "IP addresses",
        description: "Days until stored IP addresses are deleted. 0 keeps them.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "30",
        restart: false,
    },
    Setting {
        key: "websrv.retention_activity_log_days",
        section: "privacy",
        group: "Retention",
        label: "Activity log of anonymous accounts",
        description: "Days until their actions, IPs and fingerprints in the log are deleted. 0 keeps them.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "90",
        restart: false,
    },
    Setting {
        key: "websrv.retention_login_attempts_days",
        section: "privacy",
        group: "Retention",
        label: "Login attempts",
        description: "Days until login attempts (hashed IP and name) are deleted. 0 keeps them.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "30",
        restart: false,
    },
    Setting {
        key: "websrv.retention_sessions_days",
        section: "privacy",
        group: "Retention",
        label: "Unused sessions",
        description: "Days a session may go unused before it is deleted (logged out). 0 keeps them.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "365",
        restart: false,
    },
    Setting {
        key: "websrv.retention_fingerprint_days",
        section: "privacy",
        group: "Retention",
        label: "Device fingerprints",
        description: "Days an anonymous account may be inactive before its fingerprint is cleared (never while it's banned). 0 keeps them.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "365",
        restart: false,
    },
    Setting {
        key: "websrv.retention_scraper_days",
        section: "privacy",
        group: "Retention",
        label: "Scraper guard",
        description: "Days until the scraper guard's request counts and past blocks are deleted. 0 keeps them.",
        kind: Kind::Int { min: 0, max: 36500 },
        default: "30",
        restart: false,
    },
    Setting {
        key: "websrv.dm_attachment_expiry_days",
        section: "privacy",
        group: "Messages",
        label: "Files in direct messages",
        description: "Days until files sent in direct messages expire.",
        kind: Kind::Int { min: 1, max: 3650 },
        default: "90",
        restart: false,
    },
    // Appearance
    pick("websrv.frontend", "Look", "Frontend", "The layout new visitors get.", pick_frontends, false, r#""f0ckm""#),
    toggle(
        "websrv.chan_name_show",
        "appearance",
        "Look",
        "Imageboard heading",
        "The site's name in the heading of the boards' front page (chan frontend). Off: only the picture there, or no heading without one.",
        true,
    ),
    Setting {
        key: "websrv.chan_name",
        section: "appearance",
        group: "Look",
        label: "Imageboard heading text",
        description: "The name in that heading and on the chan frontend's login page. Empty: the site's domain.",
        kind: Kind::Text { max: 60 },
        default: r#""""#,
        restart: false,
    },
    Setting {
        key: "websrv.chan_image",
        section: "appearance",
        group: "Look",
        label: "Imageboard picture",
        description: "The chan frontend's logo: next to the site's name, and above every page without a banner. Default: the site's brand image; without one there is only the name. Banners of a board: Admin, Boards.",
        kind: Kind::Image,
        default: r#""""#,
        restart: false,
    },
    toggle(
        "websrv.boards_everywhere",
        "appearance",
        "Look",
        "Boards next to the site",
        "The boards (Admin, Boards) open for everyone at /boards, as a discussion forum in the look of chan, without the chan frontend: it is only offered when ticked below. Threads stay out of the site's grid, search and random.",
        false,
    ),
    toggle("websrv.frontend_switch", "appearance", "Look", "Visitors pick a frontend", "Visitors can switch to another frontend (/frontend/<name>).", true),
    pick(
        "websrv.frontends",
        "Look",
        "Frontends to pick from",
        "None ticked: all installed ones. The site's own frontend always stays.",
        pick_frontends,
        true,
        "[]",
    ),
    pick("websrv.theme", "Look", "Theme", "The theme new visitors get.", pick_themes, false, r#""amoled""#),
    pick(
        "websrv.themes",
        "Look",
        "Themes to pick from",
        "None ticked: only the default theme, which is always offered.",
        pick_themes,
        true,
        r#"["amoled", "atmos", "f0ck", "f0ck95", "f0ck95d", "95", "iced", "orange", "p1nk", "teletext", "outrun", "4d", "light", "paper", "term", "xd"]"#,
    ),
    pick("websrv.default_font", "Look", "Font", "The font new visitors get.", pick_fonts, false, r#""Manrope-Regular.woff2""#),
    pick("websrv.default_layout", "Look", "Item page", "The item page layout new visitors get.", pick_layouts, false, r#""legacy""#),
    pick("websrv.default_thumb_size", "Look", "Thumbnail size", "The size of the grid's thumbnails new visitors get.", pick_thumb_sizes, false, r#""m""#),
    Setting {
        key: "websrv.eps",
        section: "appearance",
        group: "Look",
        label: "Items per page",
        description: "How many items a page of the grid shows.",
        kind: Kind::Int { min: 1, max: 1000 },
        default: "155",
        restart: false,
    },
    pick("websrv.language", "Language", "Language", "The language new visitors get.", pick_languages, false, r#""en""#),
    pick(
        "websrv.languages",
        "Language",
        "Languages to pick from",
        "None ticked: all of them; the default language is always offered.",
        pick_languages,
        true,
        r#"["en", "de", "nl", "zange"]"#,
    ),
    toggle("websrv.background", "appearance", "Members' defaults", "Animated background", "Until a member changes it in their settings.", true),
    toggle(
        "websrv.user_alternative_infobox",
        "appearance",
        "Members' defaults",
        "Alternative infobox",
        "The item page's other info box, until a member changes it.",
        true,
    ),
    toggle(
        "websrv.user_alternative_steuerung",
        "appearance",
        "Members' defaults",
        "Alternative controls",
        "The item page's other controls, until a member changes it.",
        false,
    ),
    toggle(
        "onara",
        "appearance",
        "Members' defaults",
        "Onara viewer",
        "Items open in a fullscreen viewer instead of their page, until a member changes it.",
        false,
    ),
    Setting {
        key: "websrv.description",
        section: "appearance",
        group: "Text",
        label: "Description",
        description: "What search engines and shared links show about the site, and the app's description.",
        kind: Kind::Text { max: 300 },
        default: r#""Example Description""#,
        restart: false,
    },
    Setting {
        key: "websrv.phrases",
        section: "appearance",
        group: "Text",
        label: "Phrases",
        description: "One of them, picked at random, shows on item pages and the tags page. One per line.",
        kind: Kind::Lines { max_items: 500, max_len: 300, item: Item::Any },
        default: r#"["Hello World"]"#,
        restart: false,
    },
    toggle("websrv.show_content_warning", "appearance", "Extras", "Content warning", "Visitors see a content warning before the site.", false),
    toggle("websrv.bad_apple.enabled", "appearance", "Extras", "Bad Apple", "The Konami code (and links to #bad-apple) plays Bad Apple.", true),
    pick("websrv.bad_apple.theme", "Extras", "Bad Apple window", "The window it plays in.", pick_bad_apple, false, r#""classic""#),
    toggle("websrv.bad_apple.sound", "appearance", "Extras", "Bad Apple sound", "Off: it plays silently.", true),
    toggle("websrv.show_koepfe", "appearance", "Köpfe", "Show Köpfe", "A random one of the pictures below peeks in; visitors can hide it.", false),
    // shown as the pictures themselves, with upload and delete (crate::koepfe, `koepfe_row`)
    Setting {
        key: "websrv.koepfe",
        section: "appearance",
        group: "Köpfe",
        label: "Pictures",
        description: "PNG, JPG, GIF, WebP or AVIF, up to 20 MB each.",
        kind: Kind::Lines { max_items: 500, max_len: 500, item: Item::Any },
        default: "[]",
        restart: false,
    },
    // f0ck-core.js f0ckEcho; a visitor switches it off in their settings
    Setting {
        key: "websrv.video_echo.level",
        section: "appearance",
        group: "Reverb between videos",
        label: "Strength (%)",
        description: "How loud the reverb comes in when a video stops, 0 to 100; it is never louder than the video was. Visitors switch the reverb on in their settings. Easiest to set by ear in the tuner of the default frontend (sidebar, Tuner, Reverb).",
        kind: Kind::Int { min: 0, max: 100 },
        default: "60",
        restart: false,
    },
    Setting {
        key: "websrv.video_echo.length",
        section: "appearance",
        group: "Reverb between videos",
        label: "Length (milliseconds)",
        description: "How long the reverb takes until it is practically gone.",
        kind: Kind::Int { min: 300, max: 8000 },
        default: "2500",
        restart: false,
    },
    Setting {
        key: "websrv.video_echo.tone",
        section: "appearance",
        group: "Reverb between videos",
        label: "Tone (Hz)",
        description: "The reverb is muffled above this frequency; 20000 leaves it as it is.",
        kind: Kind::Int { min: 200, max: 20000 },
        default: "20000",
        restart: false,
    },
    Setting {
        key: "websrv.video_echo.next",
        section: "appearance",
        group: "Reverb between videos",
        label: "Next video fades in (milliseconds)",
        description: "How long the sound of the next video takes to come up after a skip.",
        kind: Kind::Int { min: 0, max: 3000 },
        default: "600",
        restart: false,
    },
    // Media types
    Setting {
        key: "allowedMimes",
        section: "media",
        group: "",
        label: "Uploads take",
        description: "Kinds (image, video, audio: every type of that kind below) or single media types (video/mp4), one per line.",
        kind: Kind::Lines { max_items: 200, max_len: 100, item: Item::MediaType },
        default: r#"["audio", "image", "video"]"#,
        restart: false,
    },
    Setting {
        key: "mimes",
        section: "media",
        group: "",
        label: "Known media types",
        description: "Every media type the site knows and the file extension it is stored with, one \"media/type extension\" per line. A file has to be one of these and taken by the line above.",
        kind: Kind::TypeMap { max_items: 500 },
        default: r#"{"image/png": "png", "video/webm": "webm", "image/gif": "gif", "image/jpg": "jpg", "image/jpeg": "jpeg", "image/webp": "webp", "video/mp4": "mp4", "video/quicktime": "mp4", "audio/mpeg": "mp3", "audio/mp3": "mp3", "audio/ogg": "ogg", "audio/opus": "opus", "audio/flac": "flac", "audio/x-flac": "flac", "audio/mp4": "m4a", "audio/x-m4a": "m4a", "audio/aac": "m4a", "video/x-m4v": "mp4", "video/x-matroska": "mkv", "video/mpeg": "mp4", "application/x-shockwave-flash": "swf", "application/vnd.adobe.flash.movie": "swf", "application/pdf": "pdf", "application/zip": "zip", "application/x-zip-compressed": "zip", "application/x-rar-compressed": "rar", "application/vnd.rar": "rar", "application/x-rar": "rar", "application/rar": "rar", "application/x-rar-archive": "rar", "application/x-7z-compressed": "7z", "application/x-tar": "tar", "application/gzip": "gz", "application/x-bzip2": "bz2", "application/x-xz": "xz"}"#,
        restart: false,
    },
    toggle("enable_nsfl", "media", "Ratings", "NSFL", "The NSFL rating and mode. Off: NSFL uploads are refused and the mode is hidden.", false),
    toggle("enable_item_slugs", "media", "Addresses", "Item slugs", "Items are addressed by a random 11-character slug instead of their number.", true),
    // Tor
    toggle(
        crate::tor_service::ENABLED,
        "tor",
        ".onion service",
        "Run it",
        "The site can be opened at its .onion address. Needs a running Tor: the Docker setup has one that is ready for it. Off: nobody gets in through the .onion address.",
        false,
    ),
    Setting {
        key: crate::tor_service::ADDRESS,
        section: "tor",
        group: ".onion service",
        label: ".onion address",
        description: "Tor makes it. Leave it empty and it is filled in by itself, within a minute or two of Tor's first start. Set it by hand for a Tor of your own whose address this server can't read.",
        kind: Kind::Onion,
        default: "\"\"",
        restart: false,
    },
    toggle(
        crate::tor_service::ADVERTISE,
        "tor",
        ".onion service",
        "Offer it in Tor Browser",
        "Visitors who open the normal address in Tor Browser get the button \".onion available\" (the header Onion-Location). Off: nothing on the normal address points to the .onion one, except the page that blocked Tor visitors get.",
        true,
    ),
    Setting {
        key: crate::tor_service::TITLE,
        section: "tor",
        group: ".onion service",
        label: "Website title there",
        description: "What the site is called on its .onion address, in place of its domain: in the browser's title, in the navbar and wherever pages name the site. Links it gives for copying are .onion links then. Empty: the domain, as everywhere. Your own texts (about, rules, message of the day, pictures) and what people write stay as they are; {{domain}} in a text page becomes this title.",
        kind: Kind::Text { max: 60 },
        default: r#""""#,
        restart: false,
    },
    Setting {
        key: crate::tor_exits::SETTING,
        section: "tor",
        group: "Visitors through Tor",
        label: "Tor on the normal address",
        description: "\"Read only\": Tor visitors can look around and sign in, but not register, post, comment, upload or change anything. \"Block\": they get a page saying that Tor isn't allowed, with the .onion address if there is one. Nobody can sign in through Tor then, and admins are blocked too: use a browser without Tor. The .onion address is not affected. The first list is fetched when you switch this on.",
        kind: Kind::Pick { options: crate::tor_exits::pick_modes, many: false },
        default: r#""allow""#,
        restart: false,
    },
    toggle(
        crate::tor_exits::MARK_GUESTS,
        "tor",
        "Visitors through Tor",
        "Mark guests' posts from Tor",
        "When a guest comments, tags or uploads through Tor, that is kept with the post, and moderators see it in the post history. Only for posting without an account, and only while \"Log user IPs\" is on.",
        true,
    ),
    // Admin dashboard
    Setting {
        key: crate::admin_confirm::SETTING,
        section: "admin",
        group: "",
        label: "Confirm to open it",
        description: "What an admin confirms with before the dashboard opens for 10 minutes. Resetting passwords, changing roles, viewing as another user and this setting ask every time. \"Passkey or hardware key\" takes both, a password manager's passkeys too; \"Hardware key only\" just those that can't leave their device (a YubiKey, Windows Hello). These two need JavaScript and two passkeys on every admin's account, and ask for two different ones when you switch them on. Lost them all? Run f0ckm admin-passkey-reset <user> on the server.",
        kind: Kind::Pick { options: crate::admin_confirm::pick_levels, many: false },
        default: r#""off""#,
        restart: false,
    },
    // Chat bots
    Setting {
        key: "main.trigger",
        section: BOTS,
        group: "",
        label: "Upload command",
        description: "The word that uploads the links of a message, or the message it replies to. Used by every bot that has no upload command of its own. Empty: !w.",
        kind: Kind::Text { max: 20 },
        default: r#""!w""#,
        restart: false,
    },
    Setting {
        key: "main.upload_channel_keyword",
        section: BOTS,
        group: "",
        label: "Upload channels",
        description: "IRC channels and Telegram groups with this in their name take every link as an upload, without the command. Matrix and Discord always need the command. Empty: w0bm.",
        kind: Kind::Text { max: 60 },
        default: r#""w0bm""#,
        restart: false,
    },
    Setting {
        key: "main.bot_youtube_download",
        section: BOTS,
        group: "",
        label: "Download YouTube videos",
        description: "Off: a YouTube link becomes an embedded YouTube item, like on the upload page. On: the video is downloaded; quality, codecs and the YouTube account are under Site settings, Link downloads.",
        kind: Kind::Bool,
        default: "false",
        restart: false,
    },
    Setting {
        key: crate::bot::parser::FORWARDS,
        section: BOTS,
        group: "",
        label: "Messages forwarded to the Telegram bot",
        description: "A forwarded message with a file or a link is uploaded without !w, a rating or tags. Anyone: also from people without an account here (the upload carries their Telegram name). Linked accounts: only from members who linked their Telegram account in their settings; it counts as their upload. Off: forwarded messages are ignored.",
        kind: Kind::Pick { options: pick_forwards, many: false },
        default: r#""anyone""#,
        restart: false,
    },
    // Captcha
    toggle("cap.enabled", "captcha", "", "Captcha", "Off: no captcha anywhere, except on boards with their own.", true),
    Setting {
        key: "cap.kind",
        section: "captcha",
        group: "",
        label: "Which captcha",
        description: "Puzzles: one click, the browser solves them by itself (without JavaScript: letters in a still picture). Moving letters: drawn with moving dots, to be typed in. A screenshot of them is only noise, so an AI looking at the page can't read them; a program written for this one still can, and blind visitors can't solve them.",
        kind: Kind::Pick { options: pick_cap_site_kind, many: false },
        default: r#""puzzles""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_guest",
        section: "captcha",
        group: "",
        label: "Which captcha for guests",
        description: "The default for everyone who isn't logged in, also at registration and login. Anonymous accounts are logged in and get the one above. A place with its own captcha below uses that one for guests too.",
        kind: Kind::Pick { options: pick_cap_guest_kind, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.exempt",
        section: "captcha",
        group: "",
        label: "Never asked for a captcha",
        description: "For reports, uploads, comments, tags and boards. The login after repeated failures asks everyone: nobody is logged in there yet.",
        kind: Kind::Pick { options: pick_cap_exempt, many: false },
        default: r#""staff""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_register",
        section: "captcha",
        group: "Which captcha where",
        label: "Registration",
        description: "When creating an account.",
        kind: Kind::Pick { options: pick_cap_kind_or_off, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_login",
        section: "captcha",
        group: "Which captcha where",
        label: "Login",
        description: "After repeated failed logins. None: the address is locked out for a while instead.",
        kind: Kind::Pick { options: pick_cap_kind_or_off, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_report",
        section: "captcha",
        group: "Which captcha where",
        label: "Reports",
        description: "When reporting an item or a comment.",
        kind: Kind::Pick { options: pick_cap_kind_or_off, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_upload",
        section: "captcha",
        group: "Which captcha where",
        label: "Uploads",
        description: "Who solves one is set below.",
        kind: Kind::Pick { options: pick_cap_kind, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_comment",
        section: "captcha",
        group: "Which captcha where",
        label: "Comments",
        description: "Who solves one is set below.",
        kind: Kind::Pick { options: pick_cap_kind, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_tag",
        section: "captcha",
        group: "Which captcha where",
        label: "Adding tags",
        description: "Who solves one is set below.",
        kind: Kind::Pick { options: pick_cap_kind, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.kind_board",
        section: "captcha",
        group: "Which captcha where",
        label: "Boards (guests)",
        description: "Guests posting on a board, unless the board has its own captcha (Admin → Boards). Accounts get the one for uploads or comments.",
        kind: Kind::Pick { options: pick_cap_kind_or_off, many: false },
        default: r#""default""#,
        restart: false,
    },
    Setting {
        key: "cap.uploads",
        section: "captcha",
        group: "Before uploads, comments and tags",
        label: "Uploads",
        description: "Who solves one before uploading. API-key uploads never do.",
        kind: Kind::Pick { options: pick_cap_scope, many: false },
        default: r#""anon""#,
        restart: false,
    },
    Setting {
        key: "cap.comments",
        section: "captcha",
        group: "Before uploads, comments and tags",
        label: "Comments",
        description: "Who solves one before commenting.",
        kind: Kind::Pick { options: pick_cap_scope, many: false },
        default: r#""anon""#,
        restart: false,
    },
    Setting {
        key: "cap.tags",
        section: "captcha",
        group: "Before uploads, comments and tags",
        label: "Adding tags",
        description: "Who solves one before adding tags to an item. The tags of an upload belong to the upload.",
        kind: Kind::Pick { options: pick_cap_scope, many: false },
        default: r#""off""#,
        restart: false,
    },
    Setting {
        key: "cap.pass_minutes",
        section: "captcha",
        group: "Before uploads, comments and tags",
        label: "One captcha covers",
        description: "Minutes one solved captcha covers that action, so a multi-file upload, a few comments or a few tags need only one. 0: every upload (per file), every comment and every tag.",
        kind: Kind::Int { min: 0, max: 1440 },
        default: "10",
        restart: false,
    },
    Setting {
        key: "cap.pass_minutes_anon",
        section: "captcha",
        group: "Before uploads, comments and tags",
        label: "One captcha covers (guests and anonymous accounts)",
        description: "The same for anonymous accounts, and for visitors who post without an account.",
        kind: Kind::Int { min: 0, max: 1440 },
        default: "0",
        restart: false,
    },
    Setting {
        key: "cap.challenge_count",
        section: "captcha",
        group: "Difficulty",
        label: "Puzzles",
        description: "Puzzles per captcha.",
        kind: Kind::Int { min: 1, max: 500 },
        default: "50",
        restart: false,
    },
    Setting {
        key: "cap.difficulty",
        section: "captcha",
        group: "Difficulty",
        label: "Puzzle size",
        description: "Hex digits per puzzle; each one more is 16 times the work.",
        kind: Kind::Int { min: 1, max: 8 },
        default: "4",
        restart: false,
    },
    Setting {
        key: "cap.hard_challenge_count",
        section: "captcha",
        group: "Difficulty",
        label: "Puzzles after failed logins",
        description: "For an IP with repeated failed logins or registrations. 0: four times the puzzles above.",
        kind: Kind::Int { min: 0, max: 2000 },
        default: "0",
        restart: false,
    },
    Setting {
        key: "cap.hard_difficulty",
        section: "captcha",
        group: "Difficulty",
        label: "Puzzle size after failed logins",
        description: "0: the puzzle size above.",
        kind: Kind::Int { min: 0, max: 8 },
        default: "0",
        restart: false,
    },
    Setting {
        key: "cap.letters_min",
        section: "captcha",
        group: "Moving letters",
        label: "Letters",
        description: "Characters in the picture. After repeated failed logins or registrations it has two more (at most 8). From six on they stand in two rows.",
        kind: Kind::Int { min: 3, max: 8 },
        default: "4",
        restart: false,
    },
    Setting {
        key: "cap.letters_max",
        section: "captcha",
        group: "Moving letters",
        label: "Up to",
        description: "Every picture has a random number of characters, from the number above up to this one (4 and 6: four, five or six). 0, or less than above: always the number above.",
        kind: Kind::Int { min: 0, max: 8 },
        default: "0",
        restart: false,
    },
    Setting {
        key: "cap.wait_after",
        section: "captcha",
        group: "Waiting after wrong answers",
        label: "Wrong answers in a row",
        description: "After this many, a visitor (by address) gets no new characters to type in for a while, with or without JavaScript. A right answer starts over. Not for the puzzles: the browser doesn't get those wrong. 0: no waiting.",
        kind: Kind::Int { min: 0, max: 100 },
        default: "5",
        restart: false,
    },
    Setting {
        key: "cap.wait_seconds",
        section: "captcha",
        group: "Waiting after wrong answers",
        label: "First wait",
        description: "Seconds. As many wrong answers again and the next wait is 5 times as long, then 15 times, then 60 times (60: one minute, 5 minutes, 15 minutes, one hour), never more than a day.",
        kind: Kind::Int { min: 1, max: 3600 },
        default: "60",
        restart: false,
    },
    // Remote site
    toggle(
        "remote.enabled",
        "remote",
        "",
        "Mirror",
        "Items of the remote site are mirrored here (needs its address and a login in config.yaml). Items deleted there go to the trash here.",
        false,
    ),
    Setting {
        key: "remote.mode",
        section: "remote",
        group: "",
        label: "What it shows",
        description: "The content mode the remote is read in.",
        kind: Kind::Choice(&[(0, "SFW"), (1, "NSFW"), (2, "Untagged"), (3, "All")]),
        default: r#"3"#,
        restart: false,
    },
    Setting {
        key: "remote.types",
        section: "remote",
        group: "",
        label: "Kinds",
        description: "Only these kinds are mirrored; none ticked: all. A kind dropped later: f0ckm remote-sync --prune deletes its mirrored items.",
        kind: Kind::Pick { options: pick_remote_types, many: true },
        default: r#"[]"#,
        restart: false,
    },
    toggle(
        "remote.keep_ids",
        "remote",
        "",
        "Same numbers",
        "Items get the remote's numbers where those are free here, so /123 is the same item on both sites.",
        true,
    ),
    Setting {
        key: "remote.interval",
        section: "remote",
        group: "When",
        label: "Sync every",
        description: "Minutes between syncs while the server runs; in between it looks for tags and deleted items, a few hundred items a minute. 0: only f0ckm remote-sync.",
        kind: Kind::Int { min: 0, max: 10080 },
        default: r#"0"#,
        restart: false,
    },
    Setting {
        key: "remote.watch",
        section: "remote",
        group: "When",
        label: "Look for new items every",
        description: "Seconds between checks for new remote items, which are mirrored and shown at once. Also looks for tags and deleted items, a few hundred items a minute, the newest every time. 0: off, else at least 10.",
        kind: Kind::Int { min: 0, max: 86400 },
        default: r#"0"#,
        restart: false,
    },
    Setting {
        key: "remote.push_tags",
        section: "remote",
        group: "Send to the remote",
        label: "Tags added here",
        description: "Tags and ratings given to mirrored items here are added on the remote site too, right away, under the account in config.yaml. Only what is added from now on.",
        kind: Kind::Choice(&[(0, "Stay here"), (1, "Send the admins'"), (2, "Send everyone's")]),
        default: r#"0"#,
        restart: false,
    },
    Setting {
        key: "remote.push_uploads",
        section: "remote",
        group: "Send to the remote",
        label: "Files uploaded here",
        description: "Public uploads (no private, unlisted or expiring ones, no albums) are uploaded to the remote site too, with their tags, under the account in config.yaml. Only new ones from now on.",
        kind: Kind::Choice(&[(0, "Stay here"), (1, "Send the admins'"), (2, "Send everyone's")]),
        default: r#"0"#,
        restart: false,
    },
    Setting {
        key: "remote.redact_src",
        section: "remote",
        group: "Media",
        label: "Source links",
        description: "The mirrored items' source URLs. Not keeping them also blanks the ones synced before.",
        kind: Kind::Pick { options: pick_remote_src, many: false },
        default: r#""false""#,
        restart: false,
    },
    toggle(
        "remote.store_media",
        "remote",
        "Media",
        "Keep media",
        "Viewed files are kept here (faster after the first view, but fills the disk). Off: streamed from the remote every time.",
        false,
    ),
    Setting {
        key: "remote.max_media_mb",
        section: "remote",
        group: "Media",
        label: "Largest kept file",
        description: "In MB; larger files are always streamed.",
        kind: Kind::Int { min: 1, max: 1048576 },
        default: r#"1024"#,
        restart: false,
    },
    // Private society
    toggle(
        "websrv.private_society",
        "private",
        "",
        "Private society",
        "Only logged-in visitors see the site and its files; everyone else gets the gate.",
        false,
    ),
    Setting {
        key: "websrv.private_society_gate",
        section: "private",
        group: "",
        label: "Gate",
        description: "What visitors without a login see.",
        kind: Kind::Pick { options: pick_gate, many: false },
        default: r#""cloudflare""#,
        restart: false,
    },
    Setting {
        key: "websrv.private_society_gate_template",
        section: "private",
        group: "",
        label: "Own template",
        description: "For the own template: its file name in views/ (letters, digits, - and _), without .html.",
        kind: Kind::Text { max: 100 },
        default: r#""_gate_template""#,
        restart: false,
    },
    // The Cloudflare gate page (crate::gate): the fields of the editor at
    // https://github.com/donlon/cloudflare-error-page; the defaults are the page as it always was
    Setting {
        key: "websrv.cloudflare_gate.title",
        section: "gate",
        group: "Heading",
        label: "Title",
        description: "The big heading.",
        kind: Kind::Text { max: 100 },
        default: r#""Bad Gateway""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.error_code",
        section: "gate",
        group: "Heading",
        label: "Error code",
        description: "The label next to it, usually a number.",
        kind: Kind::Text { max: 20 },
        default: r#""502""#,
        restart: false,
    },
    toggle("websrv.cloudflare_gate.visit", "gate", "Heading", "\"Visit ...\" line", "The line under the heading: Visit (text) for (what).", true),
    Setting {
        key: "websrv.cloudflare_gate.visit_text",
        section: "gate",
        group: "Heading",
        label: "Visit: text",
        description: "The words of the link.",
        kind: Kind::Text { max: 100 },
        default: r#""cloudflare.com""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.visit_link",
        section: "gate",
        group: "Heading",
        label: "Visit: link",
        description: "Where it goes.",
        kind: Kind::Link,
        default: r#""https://www.cloudflare.com/""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.visit_for",
        section: "gate",
        group: "Heading",
        label: "Visit: for",
        description: "What to visit it for.",
        kind: Kind::Text { max: 100 },
        default: r#""more information""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.error_source",
        section: "gate",
        group: "Status",
        label: "Error here",
        description: "Which of the three the arrow points at.",
        kind: Kind::Pick { options: pick_gate_source, many: false },
        default: r#""host""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.browser_status",
        section: "gate",
        group: "Browser",
        label: "Status",
        description: "Its mark, and the colour of its text.",
        kind: Kind::Pick { options: pick_gate_status, many: false },
        default: r#""ok""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.browser_location",
        section: "gate",
        group: "Browser",
        label: "Location",
        description: "The line under the picture.",
        kind: Kind::Text { max: 60 },
        default: r#""You""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.browser_name",
        section: "gate",
        group: "Browser",
        label: "Name",
        description: "The grey name under it.",
        kind: Kind::Text { max: 40 },
        default: r#""Browser""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.browser_text",
        section: "gate",
        group: "Browser",
        label: "Status text",
        description: "Empty: Working or Error, as the status says.",
        kind: Kind::Text { max: 60 },
        default: r#""""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.cloudflare_status",
        section: "gate",
        group: "Cloudflare",
        label: "Status",
        description: "Its mark, and the colour of its text.",
        kind: Kind::Pick { options: pick_gate_status, many: false },
        default: r#""ok""#,
        restart: false,
    },
    toggle(
        "websrv.cloudflare_gate.real_location",
        "gate",
        "Cloudflare",
        "Visitor's own data centre",
        "Behind Cloudflare, name the city of the data centre closest to the visitor. Off: always the location below.",
        true,
    ),
    Setting {
        key: "websrv.private_society_gate_location",
        section: "gate",
        group: "Cloudflare",
        label: "Location",
        description: "The data centre city when the visitor's own isn't known (the site isn't behind Cloudflare) or is switched off.",
        kind: Kind::Text { max: 60 },
        default: r#""Frankfurt""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.cloudflare_name",
        section: "gate",
        group: "Cloudflare",
        label: "Name",
        description: "The name under it (\"Cloudflare\" is blue, as on the real page).",
        kind: Kind::Text { max: 40 },
        default: r#""Cloudflare""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.cloudflare_text",
        section: "gate",
        group: "Cloudflare",
        label: "Status text",
        description: "Empty: Working or Error, as the status says.",
        kind: Kind::Text { max: 60 },
        default: r#""""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.host_status",
        section: "gate",
        group: "Host",
        label: "Status",
        description: "Its mark, and the colour of its text.",
        kind: Kind::Pick { options: pick_gate_status, many: false },
        default: r#""error""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.host_location",
        section: "gate",
        group: "Host",
        label: "Location",
        description: "Empty: the site's address.",
        kind: Kind::Text { max: 60 },
        default: r#""""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.host_name",
        section: "gate",
        group: "Host",
        label: "Name",
        description: "The grey name under it.",
        kind: Kind::Text { max: 40 },
        default: r#""Host""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.host_text",
        section: "gate",
        group: "Host",
        label: "Status text",
        description: "Empty: Working or Error, as the status says.",
        kind: Kind::Text { max: 60 },
        default: r#""""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.what_happened",
        section: "gate",
        group: "Explanation",
        label: "What happened?",
        description: "Plain text; line breaks are kept.",
        kind: Kind::Area { max: 1000 },
        default: r#""There is an internal server error on Cloudflare's network.""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.what_can_i_do",
        section: "gate",
        group: "Explanation",
        label: "What can I do?",
        description: "Plain text; line breaks are kept.",
        kind: Kind::Area { max: 1000 },
        default: r#""You know what to do.""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.footer_text",
        section: "gate",
        group: "Performance & security by",
        label: "Text",
        description: "The name at the end of the footer.",
        kind: Kind::Text { max: 100 },
        default: r#""Cloudflare""#,
        restart: false,
    },
    Setting {
        key: "websrv.cloudflare_gate.footer_link",
        section: "gate",
        group: "Performance & security by",
        label: "Link",
        description: "Where it goes.",
        kind: Kind::Link,
        default: r#""https://www.cloudflare.com/""#,
        restart: false,
    },
];

/// The `site_settings` key of a setting.
pub fn db_key(key: &str) -> String {
    format!("config:{key}")
}

/// The setting with this config path.
pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// A server's settings (in its AppState).
#[derive(Default)]
pub struct State {
    /// the current values (loaded at startup, changed by the panel or another process)
    values: RwLock<BTreeMap<&'static str, Value>>,
    /// settings config.yaml itself still sets (remembered when it is read: the running config has
    /// the panel's values over it, so it can't tell any more)
    ignored: RwLock<Vec<&'static str>>,
}

impl State {
    fn values(&self) -> BTreeMap<&'static str, Value> {
        self.values.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The settings config.yaml still sets ([`ignored_keys`] of the file as last read).
    pub fn ignored(&self) -> Vec<&'static str> {
        self.ignored.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A setting's default as a value.
pub fn default_value(s: &Setting) -> Value {
    serde_json::from_str(s.default).unwrap_or(Value::Null)
}

/// A value for a setting (from config.yaml, a form or JSON), checked and in its stored form; the
/// error says what it has to be.
pub fn normalize(kind: Kind, v: &Value) -> Result<Value, String> {
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    match kind {
        Kind::Bool => match v {
            Value::Bool(b) => Ok(json!(b)),
            Value::Number(n) => Ok(json!(n.as_f64().unwrap_or(0.0) != 0.0)),
            Value::String(s) => {
                // a plain form's switch sends "off" then "on" (joined): the last one counts
                match s.rsplit(',').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => Ok(json!(true)),
                    "off" | "false" | "0" | "no" | "" => Ok(json!(false)),
                    _ => Err("on or off".into()),
                }
            }
            _ => Err("on or off".into()),
        },
        Kind::Int { min, max } => {
            let n = match v {
                Value::Number(n) => n.as_i64(),
                _ => text(v).and_then(|t| t.parse::<i64>().ok()),
            };
            match n {
                Some(n) if n >= min && n <= max => Ok(json!(n)),
                _ => Err(format!("a whole number from {min} to {max}")),
            }
        }
        Kind::Choice(options) => {
            let n = match v {
                Value::Number(n) => n.as_i64(),
                _ => text(v).and_then(|t| t.parse::<i64>().ok()),
            };
            match n {
                Some(n) if options.iter().any(|(o, _)| *o == n) => Ok(json!(n)),
                _ => Err(format!("one of: {}", options.iter().map(|(_, l)| *l).collect::<Vec<_>>().join(", "))),
            }
        }
        Kind::Image => match text(v) {
            Some(t) if t.chars().count() <= 300 && (t.starts_with('/') || t.is_empty()) && !t.contains("..") => Ok(json!(t)),
            _ => Err("an image path starting with /".into()),
        },
        Kind::Text { max } => match text(v) {
            Some(t) if t.chars().count() <= max => Ok(json!(t)),
            Some(_) => Err(format!("at most {max} characters")),
            None => Err("a text".into()),
        },
        Kind::Area { max } => match text(v).map(|t| t.replace("\r\n", "\n")) {
            Some(t) if t.chars().count() <= max => Ok(json!(t)),
            Some(_) => Err(format!("at most {max} characters")),
            None => Err("a text".into()),
        },
        // it ends up in a href: nothing but http(s), so no javascript: links
        Kind::Link => match text(v) {
            Some(t) if t.is_empty() => Ok(json!(t)),
            Some(t) if t.chars().count() <= 300 && url::Url::parse(&t).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) => Ok(json!(t)),
            _ => Err("a web address starting with https:// or http://".into()),
        },
        Kind::Onion => match text(v) {
            Some(t) if t.is_empty() => Ok(json!(t)),
            Some(t) => crate::tor_service::parse_address(&t).map(|a| json!(a)).ok_or_else(|| "an .onion address: 56 letters and digits, then .onion".into()),
            None => Err("an .onion address".into()),
        },
        Kind::TypeMap { max_items } => {
            let pairs: Vec<(String, String)> = match v {
                Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), text(v).unwrap_or_default())).collect(),
                Value::String(t) => t
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| {
                        let (a, b) = l.split_once(|c: char| c.is_whitespace() || c == ':' || c == '=').unwrap_or((l, ""));
                        (a.trim().to_string(), b.trim_matches(|c: char| c.is_whitespace() || c == ':' || c == '=' || c == '.').to_string())
                    })
                    .collect(),
                Value::Null => Vec::new(),
                _ => return Err("one \"media/type extension\" per line".into()),
            };
            if pairs.len() > max_items {
                return Err(format!("at most {max_items} lines"));
            }
            let mut out = serde_json::Map::new();
            for (t, e) in pairs {
                let (t, e) = (t.to_ascii_lowercase(), e.to_ascii_lowercase());
                if !is_media_type(&t) || !is_extension(&e) {
                    return Err(format!("one \"media/type extension\" per line (like video/mp4 mp4), not \"{t} {e}\""));
                }
                out.insert(t, json!(e));
            }
            Ok(Value::Object(out))
        }
        Kind::Pick { many: false, .. } => match text(v) {
            Some(t) if is_name(t.trim()) => Ok(json!(t.trim())),
            _ => Err("one of the listed ones".into()),
        },
        Kind::Pick { many: true, .. } => {
            let picked: Vec<String> = match v {
                Value::Array(a) => a.iter().filter_map(text).flat_map(|t| t.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>()).collect(),
                Value::String(t) => t.split(',').map(|x| x.trim().to_string()).collect(),
                Value::Null => Vec::new(),
                _ => return Err("some of the listed ones".into()),
            };
            let mut out: Vec<String> = Vec::new();
            for x in picked.into_iter().filter(|x| !x.is_empty()) {
                if !is_name(&x) {
                    return Err(format!("some of the listed ones, not \"{x}\""));
                }
                if !out.contains(&x) {
                    out.push(x);
                }
            }
            Ok(json!(out))
        }
        Kind::Flags(opts) => {
            let picked: Vec<String> = match v {
                Value::Array(a) => a.iter().filter_map(text).flat_map(|t| t.split(',').map(|x| x.trim().to_ascii_lowercase()).collect::<Vec<_>>()).collect(),
                Value::String(t) => t.split(',').map(|x| x.trim().to_ascii_lowercase()).collect(),
                Value::Null => Vec::new(),
                _ => return Err("a choice of the listed ones".into()),
            };
            let picked: Vec<String> = picked.into_iter().filter(|x| !x.is_empty()).collect();
            if let Some(bad) = picked.iter().find(|x| !opts.iter().any(|(o, _)| o == x)) {
                let names: Vec<&str> = opts.iter().map(|(o, _)| *o).collect();
                return Err(format!("some of {}, not \"{bad}\"", names.join(", ")));
            }
            Ok(json!(opts.iter().filter(|(o, _)| picked.iter().any(|x| x == o)).map(|(o, _)| *o).collect::<Vec<_>>()))
        }
        Kind::Megabytes { max_mb } => {
            let n = match v {
                Value::Number(n) => n.as_u64(),
                _ => text(v).and_then(|t| t.parse::<u64>().ok()),
            };
            match n {
                Some(n) if n >= 1 && n <= max_mb * MB => Ok(json!(n)),
                _ => Err(format!("a size from 1 byte to {max_mb} MB")),
            }
        }
        Kind::Lines { max_items, max_len, item } => {
            let items: Vec<String> = match v {
                Value::Array(a) => a.iter().filter_map(text).collect(),
                Value::String(s) => s.lines().map(|l| l.trim().to_string()).collect(),
                Value::Null => Vec::new(),
                _ => return Err("one entry per line".into()),
            };
            let mut items: Vec<String> = items.into_iter().filter(|i| !i.is_empty()).collect();
            for i in items.iter_mut() {
                *i = match item {
                    Item::Any => i.clone(),
                    Item::Host => {
                        let h = i.to_ascii_lowercase();
                        let h = h.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string();
                        if h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') || !h.contains('.') {
                            return Err(format!("host names, one per line (like tenor.com), not \"{i}\""));
                        }
                        h
                    }
                    Item::MediaType => {
                        let m = i.to_ascii_lowercase();
                        let (kind, sub) = m.split_once('/').map(|(k, s)| (k, Some(s))).unwrap_or((m.as_str(), None));
                        let word = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-.+".contains(c));
                        if !word(kind) || sub.is_some_and(|s| !word(s)) {
                            return Err(format!("media types or kinds, one per line (like image or video/mp4), not \"{i}\""));
                        }
                        m
                    }
                };
            }
            if items.len() > max_items {
                return Err(format!("at most {max_items} lines"));
            }
            if items.iter().any(|i| i.chars().count() > max_len) {
                return Err(format!("lines of at most {max_len} characters"));
            }
            Ok(json!(items))
        }
    }
}

/// The value to import for a setting: config.yaml's (checked), or the default when it has none or
/// an unusable one.
/// Older or other spellings of a setting's key in config.yaml (the code read them all): the import
/// takes the first one set, and they show up as ignored like the key itself.
pub const ALIASES: &[(&str, &[&str])] = &[
    ("enable_anonymous_access", &["anonymous_access", "websrv.enable_anonymous_access", "websrv.anonymous_access"]),
    ("main.guest_anonymize", &["guest_anonymize"]),
    ("onara", &["websrv.onara"]),
    ("enable_item_slugs", &["websrv.enable_item_slugs"]),
    ("allow_user_upload_visibility", &["websrv.allow_user_upload_visibility"]),
    ("default_upload_visibility", &["websrv.default_upload_visibility"]),
    ("cap.enabled", &["recaptcha.enabled"]),
    ("anonymous_permissions.filter", &["websrv.anonymous_permissions.filter"]),
    (
        "anonymous_permissions.exclude_tags",
        &["anonymous_permissions.exclude_tag", "anonymous_permissions.tag_exclude", "websrv.anonymous_permissions.exclude_tags"],
    ),
    ("anonymous_permissions.anonymize_users", &["anonymous_permissions.anon_anonymize", "websrv.anonymous_permissions.anonymize_users"]),
    ("anonymous_permissions.allowed_modes", &["websrv.anonymous_permissions.allowed_modes"]),
    ("anonymous_permissions.allowed_mimes", &["websrv.anonymous_permissions.allowed_mimes"]),
];

fn aliases(key: &str) -> &'static [&'static str] {
    ALIASES.iter().find(|(k, _)| *k == key).map(|(_, a)| *a).unwrap_or(&[])
}

/// config.yaml's value of a setting: its key, else the first alias set.
fn file_value<'a>(cfg: &'a Config, key: &str) -> &'a Value {
    std::iter::once(key).chain(aliases(key).iter().copied()).map(|k| cfg.get(k)).find(|v| !v.is_null()).unwrap_or(&Value::Null)
}

pub fn import_value(cfg: &Config, s: &Setting) -> Value {
    match file_value(cfg, s.key) {
        // a config.yaml with an address but without the switch had the service on
        Value::Null if s.key == crate::tor_service::ENABLED => {
            json!(cfg.str(crate::tor_service::ADDRESS).and_then(crate::tor_service::parse_address).is_some())
        }
        Value::Null => default_value(s),
        v => normalize(s.kind, v).unwrap_or_else(|e| {
            tracing::warn!("[SETTINGS] config.yaml's {} isn't {e}: the default is used", s.key);
            default_value(s)
        }),
    }
}

/// `cfg` with the settings' values laid over it: what the code sees.
pub fn overlay(mut cfg: Config, vals: &BTreeMap<&'static str, Value>) -> Config {
    for (key, v) in vals {
        set_path(&mut cfg.raw, key, v.clone());
    }
    cfg
}

fn set_path(root: &mut Value, path: &str, v: Value) {
    let mut cur = root;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        if !cur.is_object() {
            *cur = json!({});
        }
        let map = cur.as_object_mut().expect("an object");
        if parts.peek().is_none() {
            map.insert(p.to_string(), v);
            return;
        }
        cur = map.entry(p.to_string()).or_insert_with(|| json!({}));
    }
}

/// Startup: import the settings without a row, load all of them and lay them over the config.
pub async fn init(st: &AppState) {
    let cfg = st.cfg();
    if let Err(e) = retire_comment_deletion(st, &cfg).await {
        tracing::error!("[SETTINGS] carrying over websrv.allow_comment_deletion failed: {e:#}");
    }
    if let Err(e) = retire_registration_toggle(st, &cfg).await {
        tracing::error!("[SETTINGS] carrying over websrv.open_registration failed: {e:#}");
    }
    if let Err(e) = retire_anon_actions(st, &cfg).await {
        tracing::error!("[SETTINGS] carrying over anonymous_permissions failed: {e:#}");
    }
    if let Err(e) = retire_cap_human(st, &cfg).await {
        tracing::error!("[SETTINGS] carrying over cap.human failed: {e:#}");
    }
    for s in SETTINGS {
        let v = import_value(&cfg, s);
        // DO NOTHING: another process (or an earlier start) imported it already
        let r = sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING")
            .bind(db_key(s.key))
            .bind(v.to_string())
            .execute(&st.db)
            .await;
        match r {
            Ok(done) if done.rows_affected() > 0 => tracing::info!("[SETTINGS] {} imported: {v}", s.key),
            Ok(_) => {}
            Err(e) => tracing::warn!("[SETTINGS] importing {} failed: {e}", s.key),
        }
    }
    // the bots and their admins (crate::bot::config); their tokens and passwords stay out of the log
    for key in crate::bot::config::KEYS {
        let v = crate::bot::config::import(&cfg, key);
        let r = sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING")
            .bind(db_key(key))
            .bind(v.to_string())
            .execute(&st.db)
            .await;
        match r {
            Ok(done) if done.rows_affected() > 0 => tracing::info!("[SETTINGS] {key} imported: {} of them", v.as_array().map_or(0, Vec::len)),
            Ok(_) => {}
            Err(e) => tracing::warn!("[SETTINGS] importing {key} failed: {e}"),
        }
    }
    let ignored = ignored_keys(&cfg);
    *st.features.ignored.write().unwrap_or_else(|e| e.into_inner()) = ignored.clone();
    if !ignored.is_empty() {
        tracing::warn!(
            "[SETTINGS] config.yaml still sets {} (ignored: they are set in the admin panel under Settings now; delete them from config.yaml, or use the button on Admin → Site settings)",
            ignored.join(", ")
        );
    }
    reload(st).await;
}

/// Moving letters were a switch (`cap.human`); `cap.kind` picks the captcha now. As long as `cap.kind`
/// has no row, a switch that was on becomes "letters". The old row stays for older servers.
async fn retire_cap_human(st: &AppState, cfg: &Config) -> anyhow::Result<()> {
    let old: Option<String> = sqlx::query_scalar("SELECT value FROM site_settings WHERE key = $1").bind(db_key("cap.human")).fetch_optional(&st.db).await?;
    if old.map_or_else(|| cfg.truthy("cap.human"), |v| v == "true") {
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING")
            .bind(db_key("cap.kind"))
            .bind(json!("letters").to_string())
            .execute(&st.db)
            .await?;
    }
    Ok(())
}

/// Deleting one's own comment needed a switch (`websrv.allow_comment_deletion`, off by default)
/// and the `comment_delete` permission (granted by default). The permission alone decides now.
/// Once: when the switch was off, nobody keeps the permission (roles: no; grants of groups and
/// accounts, which never had an effect, removed), so the site behaves as before; admins grant it
/// per group from then on. Returns whether it ran.
pub async fn retire_comment_deletion(st: &AppState, cfg: &Config) -> anyhow::Result<bool> {
    const OLD: &str = "websrv.allow_comment_deletion";
    let mut tx = st.db.begin().await?;
    // the marker: one process, one time
    let first = sqlx::query("INSERT INTO site_settings (key, value) VALUES ('retired:allow_comment_deletion', 'true') ON CONFLICT (key) DO NOTHING")
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    if !first {
        return Ok(false);
    }
    // the panel's value when this server version had it already, else config.yaml's (default off)
    let saved: Option<String> =
        sqlx::query_scalar("DELETE FROM site_settings WHERE key = $1 RETURNING value").bind(db_key(OLD)).fetch_optional(&mut *tx).await?;
    let was_on = match saved {
        Some(v) => v == "true",
        None => match cfg.get(OLD) {
            Value::Bool(b) => *b,
            Value::Null => false,
            v => crate::config::truthy(v),
        },
    };
    if !was_on {
        let text: Option<String> = sqlx::query_scalar("SELECT value FROM site_settings WHERE key = 'permissions'").fetch_optional(&mut *tx).await?;
        let mut pc = text.map(|t| crate::perms::PermConfig::parse(&t)).unwrap_or_default();
        for role in crate::perms::Role::ALL {
            pc.roles.entry(role.key().to_string()).or_default().insert("comment_delete".into(), false);
        }
        for perms in pc.groups.values_mut() {
            perms.retain(|k, v| !(k == "comment_delete" && *v));
        }
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ('permissions', $1) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(pc.to_json())
            .execute(&mut *tx)
            .await?;
        sqlx::query(r#"UPDATE "user" SET permissions = permissions - 'comment_delete' WHERE permissions->>'comment_delete' = 'true'"#)
            .execute(&mut *tx)
            .await?;
        st.settings.update(|s| s.permissions = pc);
    }
    tx.commit().await?;
    tracing::info!(
        "[FEATURES] websrv.allow_comment_deletion was {}: the comment_delete permission alone decides now{}",
        if was_on { "on" } else { "off" },
        if was_on { "" } else { " (taken from every role, group and account, as before)" }
    );
    Ok(true)
}

/// What anonymous accounts may do (upload, comment, ...) had its default in config.yaml's
/// `anonymous_permissions`; the Anon role on the Permissions page decides now. Once: each of those
/// config.yaml set (top level or under `websrv.`), and the page hasn't, becomes the role's value,
/// so the site behaves as before. Returns whether it ran.
pub async fn retire_anon_actions(st: &AppState, cfg: &Config) -> anyhow::Result<bool> {
    let mut tx = st.db.begin().await?;
    let first = sqlx::query("INSERT INTO site_settings (key, value) VALUES ('retired:anonymous_permissions', 'true') ON CONFLICT (key) DO NOTHING")
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    if !first {
        return Ok(false);
    }
    let file = match cfg.get("anonymous_permissions") {
        Value::Object(m) => Some(m.clone()),
        _ => cfg.get("websrv.anonymous_permissions").as_object().cloned(),
    };
    let text: Option<String> = sqlx::query_scalar("SELECT value FROM site_settings WHERE key = 'permissions'").fetch_optional(&mut *tx).await?;
    let mut pc = text.map(|t| crate::perms::PermConfig::parse(&t)).unwrap_or_default();
    let anon = pc.roles.entry(crate::perms::Role::Anon.key().to_string()).or_default();
    let mut carried = Vec::new();
    for (p, old) in crate::perms::ANON_CONFIG_KEYS {
        let Some(v) = file.as_ref().and_then(|m| m.get(*old)) else { continue };
        let key = crate::perms::info(*p).key;
        if !anon.contains_key(key) {
            anon.insert(key.to_string(), crate::config::truthy(v));
            carried.push(key);
        }
    }
    if !carried.is_empty() {
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ('permissions', $1) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(pc.to_json())
            .execute(&mut *tx)
            .await?;
        st.settings.update(|s| s.permissions = pc);
        tracing::info!("[SETTINGS] anonymous_permissions → the Anon role on the Permissions page: {}", carried.join(", "));
    }
    tx.commit().await?;
    Ok(true)
}

/// config.yaml keys that are gone without a setting of their own (carried over once, see the
/// `retire_*` functions): listed as ignored like the moved ones.
const RETIRED: &[&str] = &[
    "websrv.allow_comment_deletion",
    "websrv.open_registration",
    "websrv.open_registration_web_toggle",
    // anonymous accounts' actions: the Anon role on the Permissions page (retire_anon_actions)
    "anonymous_permissions.upload",
    "anonymous_permissions.comment",
    "anonymous_permissions.comment_attachments",
    "anonymous_permissions.poll_vote",
    "anonymous_permissions.tag",
    "anonymous_permissions.rate_item",
    "anonymous_permissions.favorite",
    "anonymous_permissions.chan",
    // never checked anywhere
    "anonymous_permissions.comment_vote",
    "anonymous_permissions.tag_vote",
    // never applied: anonymous_permissions.anonymize_users always won
    "main.anon_anonymize",
    // never read
    "websrv.cleanup_timeframe_days",
    "websrv.ban_video",
    "main.ignored",
    "websrv.cache",
    "websrv.fileupload_comments_mode",
];

/// Whether registration is open was config.yaml's `websrv.open_registration`, unless
/// `open_registration_web_toggle` gave it to the dashboard's switch (`registration_open`). The
/// switch alone decides now. Once: when config.yaml decided, its value becomes the switch's, so the
/// site behaves as before. Returns whether it ran.
pub async fn retire_registration_toggle(st: &AppState, cfg: &Config) -> anyhow::Result<bool> {
    let mut tx = st.db.begin().await?;
    let first = sqlx::query("INSERT INTO site_settings (key, value) VALUES ('retired:open_registration', 'true') ON CONFLICT (key) DO NOTHING")
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    if !first {
        return Ok(false);
    }
    if cfg.is_false("websrv.open_registration_web_toggle") {
        let open = cfg.truthy("websrv.open_registration");
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ('registration_open', $1) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(if open { "true" } else { "false" })
            .execute(&mut *tx)
            .await?;
        st.settings.update(|s| s.registration_open = open);
        tracing::info!(
            "[SETTINGS] registration was decided by config.yaml ({}): the dashboard's switch decides now, set to that",
            if open { "open" } else { "closed" }
        );
    }
    tx.commit().await?;
    Ok(true)
}

/// Reads the values again (a change in the panel, here or in another process) and applies them.
pub async fn reload(st: &AppState) {
    let rows: Vec<(String, String)> = match sqlx::query_as("SELECT key, value FROM site_settings WHERE key LIKE 'config:%'").fetch_all(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[SETTINGS] loading failed, keeping the current values: {e}");
            return;
        }
    };
    {
        let mut v = st.features.values.write().unwrap_or_else(|e| e.into_inner());
        for s in SETTINGS {
            let Some((_, text)) = rows.iter().find(|(k, _)| *k == db_key(s.key)) else { continue };
            let parsed = serde_json::from_str::<Value>(text).unwrap_or(Value::String(text.clone()));
            match normalize(s.kind, &parsed) {
                Ok(val) => {
                    v.insert(s.key, val);
                }
                Err(e) => tracing::warn!("[SETTINGS] the stored {} isn't {e}: keeping {}", s.key, v.get(s.key).cloned().unwrap_or_else(|| default_value(s))),
            }
        }
        for key in crate::bot::config::KEYS {
            let Some((_, text)) = rows.iter().find(|(k, _)| *k == db_key(key)) else { continue };
            match serde_json::from_str::<Value>(text) {
                Ok(list @ Value::Array(_)) => {
                    v.insert(key, list);
                }
                _ => tracing::warn!("[SETTINGS] the stored {key} isn't a list: keeping the current one"),
            }
        }
        let cookies = crate::media::youtube_cookies::KEY;
        if let Some(Ok(c @ Value::String(_))) = rows.iter().find(|(k, _)| *k == db_key(cookies)).map(|(_, text)| serde_json::from_str(text)) {
            v.insert(cookies, c);
        }
    }
    apply(st).await;
}

/// Lays the current values over the running config, and derives what depends on it.
pub async fn apply(st: &AppState) {
    let cfg = overlay((*st.cfg()).clone(), &st.features.values());
    st.cfg.store(Arc::new(cfg));
    crate::settings::load_from_db(st).await;
    crate::bot::sync(st);
}

/// A config.yaml that was just (re)loaded, with the panel's values over it.
pub fn over(st: &AppState, cfg: Config) -> Config {
    *st.features.ignored.write().unwrap_or_else(|e| e.into_inner()) = ignored_keys(&cfg);
    overlay(cfg, &st.features.values())
}

/// Re-read config.yaml and lay the panel's settings over it again (the file watcher, and after
/// Admin → Site settings removed the lines that no longer do anything).
pub async fn reload_file(st: &AppState) -> anyhow::Result<()> {
    let c = st.cfg().reload()?;
    st.cfg.store(Arc::new(over(st, c)));
    // Site settings derived from the config (DB values still win)
    crate::settings::load_from_db(st).await;
    Ok(())
}

/// Settings config.yaml still sets (from before they moved to the panel).
pub fn ignored_keys(file: &Config) -> Vec<&'static str> {
    SETTINGS
        .iter()
        .flat_map(|s| std::iter::once(s.key).chain(aliases(s.key).iter().copied()))
        .chain(RETIRED.iter().copied())
        .chain(crate::bot::config::KEYS)
        .filter(|k| !file.get(k).is_null())
        .collect()
}

/// A setting's current value.
pub fn value(st: &AppState, key: &str) -> Value {
    let v = st.features.values.read().unwrap_or_else(|e| e.into_inner());
    v.get(key).cloned().or_else(|| find(key).map(default_value)).unwrap_or(Value::Null)
}

/// Whether an on/off setting is on now.
pub fn is_on(st: &AppState, key: &str) -> bool {
    value(st, key) == json!(true)
}

/// Sets settings (checked values of known keys), tells the other processes, and applies them here.
pub async fn save(st: &AppState, changes: &[(&'static str, Value)]) -> anyhow::Result<()> {
    let mut tx = st.db.begin().await?;
    for (key, v) in changes {
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(db_key(key))
            .bind(v.to_string())
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("SELECT pg_notify('features', '')").execute(&mut *tx).await?;
    tx.commit().await?;
    {
        let mut vals = st.features.values.write().unwrap_or_else(|e| e.into_inner());
        for (key, v) in changes {
            vals.insert(key, v.clone());
        }
    }
    apply(st).await;
    Ok(())
}

/// A value as the page shows it in its field (lines one per line).
fn field_value(kind: Kind, v: &Value) -> Value {
    match (kind, v) {
        (Kind::Lines { .. }, Value::Array(a)) => json!(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")),
        (Kind::Text { .. } | Kind::Image, Value::String(s)) => json!(s),
        (Kind::Megabytes { .. }, Value::Number(n)) => json!(mb_text(n.as_u64().unwrap_or(0))),
        (Kind::TypeMap { .. }, Value::Object(m)) => json!(m.iter().map(|(k, v)| format!("{k} {}", v.as_str().unwrap_or(""))).collect::<Vec<_>>().join("\n")),
        _ => v.clone(),
    }
}

/// Bytes as MB for a field and "Default: ..." (`100`, `2.5`).
fn mb_text(bytes: u64) -> String {
    let mb = bytes as f64 / MB as f64;
    let t = format!("{mb:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// [`shown`], with the labels of a [`Kind::Pick`] list.
fn shown_in(st: &AppState, kind: Kind, v: &Value) -> String {
    let Kind::Pick { options, many } = kind else { return shown(kind, v) };
    let o = options(st);
    let label = |x: &str| o.iter().find(|(v, _)| v == x).map(|(_, l)| l.clone()).unwrap_or_else(|| x.to_string());
    match v {
        Value::Array(a) if a.is_empty() && many => "none".into(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(label).collect::<Vec<_>>().join(", "),
        Value::String(x) => label(x),
        v => v.to_string(),
    }
}

/// A value as words, for "Default: ...".
fn shown(kind: Kind, v: &Value) -> String {
    match (kind, v) {
        (Kind::Bool, Value::Bool(b)) => (if *b { "on" } else { "off" }).into(),
        (Kind::Megabytes { .. }, Value::Number(n)) => format!("{} MB", mb_text(n.as_u64().unwrap_or(0))),
        (Kind::TypeMap { .. }, Value::Object(m)) => format!("{} media types", m.len()),
        (Kind::Choice(o), Value::Number(n)) => o.iter().find(|(x, _)| Some(*x) == n.as_i64()).map(|(_, l)| l.to_string()).unwrap_or_default(),
        (Kind::Lines { .. } | Kind::Flags(_), Value::Array(a)) if a.is_empty() => "none".into(),
        (Kind::Flags(o), Value::Array(a)) => o.iter().filter(|(x, _)| a.iter().any(|v| v == x)).map(|(_, l)| *l).collect::<Vec<_>>().join(", "),
        (Kind::Lines { .. }, Value::Array(a)) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        (_, Value::String(s)) if s.is_empty() => "empty".into(),
        (_, Value::String(s)) => s.clone(),
        (_, v) => v.to_string(),
    }
}

/// The settings page's data: sections, their settings with value, default and kind.
pub fn page(st: &AppState, req: &Req) -> Value {
    let ignored = st.features.ignored.read().unwrap_or_else(|e| e.into_inner()).clone();
    let gate_presets: Vec<Value> = crate::gate::PRESETS.iter().map(|p| json!({ "value": p.id, "label": p.label })).collect();
    let gate_preset = crate::gate::current_preset(|k| value(st, k));
    json!({ "sections": sections(st, req, |id| id != BOTS), "ignored": ignored, "gate_presets": gate_presets, "gate_preset": gate_preset })
}

/// The sections a page shows, with their settings.
pub fn sections(st: &AppState, req: &Req, shown: impl Fn(&str) -> bool) -> Vec<Value> {
    let vals = st.features.values();
    let cfg = st.cfg();
    let chan = crate::boards::unused::in_chan(st, Some(req));
    SECTIONS
        .iter()
        .filter(|sec| shown(sec.id))
        .map(|sec| {
            let mut items: Vec<Value> = SETTINGS
                .iter()
                .filter(|s| s.section == sec.id)
                .map(|s| {
                    let def = default_value(s);
                    let v = vals.get(s.key).cloned().unwrap_or_else(|| def.clone());
                    let (kind, min, max, options) = match s.kind {
                        Kind::Bool => ("bool", Value::Null, Value::Null, json!([])),
                        Kind::Int { min, max } => ("int", json!(min), json!(max), json!([])),
                        Kind::Choice(o) => {
                            ("choice", Value::Null, Value::Null, json!(o.iter().map(|(v, l)| json!({ "value": v, "label": l })).collect::<Vec<_>>()))
                        }
                        Kind::Text { max } => ("text", Value::Null, json!(max), json!([])),
                        Kind::Area { max } => ("area", Value::Null, json!(max), json!([])),
                        Kind::Link => ("link", Value::Null, json!(300), json!([])),
                        Kind::Onion => ("text", Value::Null, json!(300), json!([])),
                        Kind::Lines { max_items, .. } => ("lines", Value::Null, json!(max_items), json!([])),
                        Kind::Megabytes { max_mb } => ("megabytes", Value::Null, json!(max_mb), json!([])),
                        Kind::TypeMap { max_items } => ("lines", Value::Null, json!(max_items), json!([])),
                        Kind::Image => ("image", Value::Null, Value::Null, json!([])),
                        Kind::Flags(o) => {
                            ("flags", Value::Null, Value::Null, json!(o.iter().map(|(v, l)| json!({ "value": v, "label": l })).collect::<Vec<_>>()))
                        }
                        Kind::Pick { options, many } => {
                            let mut o = options(st);
                            // the one choice stays visible when it isn't on the list (a removed font); in a
                            // list of several it is left out, and gone with the next save
                            if let Value::String(c) = &v {
                                if !o.iter().any(|(x, _)| x == c) {
                                    o.push((c.clone(), format!("{c} (not available)")));
                                }
                            }
                            let o = json!(o.iter().map(|(v, l)| json!({ "value": v, "label": l })).collect::<Vec<_>>());
                            (if many { "flags" } else { "choice" }, Value::Null, Value::Null, o)
                        }
                    };
                    json!({
                        "key": s.key, "group": s.group, "label": s.label, "description": s.description, "kind": kind,
                        "min": min, "max": max, "options": options, "restart": s.restart,
                        "value": field_value(s.kind, &v), "default": shown_in(st, s.kind, &def), "changed": v != def,
                        // greyed out: chan doesn't use it
                        "unused": crate::boards::unused::setting(chan, &cfg, s.key),
                        "id": format!("set-{}", s.key.replace(['.', '_'], "-")),
                        // a list field as tall as its lines (4 to 16)
                        "rows": field_value(s.kind, &v).as_str().map(|t| t.lines().count() + 1).unwrap_or(4).clamp(4, 16),
                    })
                })
                .collect();
            if let Some(row) = items.iter_mut().find(|i| i["key"] == json!("websrv.koepfe")) {
                koepfe_row(&cfg, row);
            }
            if let Some(i) = items.iter().position(|i| i["key"] == json!("websrv.log_user_ips")) {
                items.insert(i + 1, ip_hashing_row(&cfg));
            }
            let changed = items.iter().filter(|i| i["changed"] == json!(true)).count();
            let unused = items.iter().all(|i| i["unused"] == json!(true));
            json!({ "id": sec.id, "title": sec.title, "intro": sec.intro, "settings": items, "changed": changed, "unused": unused })
        })
        .collect()
}

/// The Köpfe: the pictures instead of a list of addresses.
fn koepfe_row(cfg: &Config, row: &mut Value) {
    let pictures = crate::koepfe::pictures(cfg);
    row["kind"] = json!("koepfe");
    row["changed"] = json!(!pictures.is_empty());
    row["value"] = json!(pictures);
}

/// Whether stored IPs are hashed, next to the switch for storing them: only shown, since config.yaml
/// sets it (with its secret, of which only the place is named).
fn ip_hashing_row(cfg: &Config) -> Value {
    let on = crate::settings::hash_user_ips(cfg);
    let description = if on {
        format!("Stored IP addresses are hashed (HMAC-SHA256). The secret comes from: {}.", crate::security::ip_hash_secrets(cfg).source)
    } else {
        "Stored IP addresses are kept in plain text. Login attempts are hashed either way.".to_string()
    };
    json!({
        "key": "websrv.hash_user_ips", "group": "", "label": "Hash IP addresses", "description": description, "kind": "fixed",
        "value": on, "changed": false, "unused": false, "id": "set-websrv-hash-user-ips",
    })
}

/// The changes a section's form sends (`set:<path>` fields), checked: the values that differ from
/// the current ones, or the first setting whose value doesn't fit, with what it has to be.
pub fn changes_from_form(st: &AppState, section: &str, body: &Value) -> Result<Vec<(&'static str, Value)>, (&'static Setting, String)> {
    let mut out = Vec::new();
    for s in SETTINGS.iter().filter(|s| s.section == section) {
        let Some(raw) = body.get(format!("set:{}", s.key)) else { continue };
        // repeated fields (a switch's "off" then "on") come as an array or joined; checkboxes
        // (Flags) are all of them
        let raw = match (s.kind, raw) {
            (Kind::Flags(_) | Kind::Pick { many: true, .. }, v) => v.clone(),
            (_, Value::Array(a)) => a.last().cloned().unwrap_or(Value::Null),
            (_, v) => v.clone(),
        };
        // a size is entered in MB, kept in bytes
        let raw = match (s.kind, raw.as_str().map(|t| t.trim().replace(',', "."))) {
            (Kind::Megabytes { .. }, Some(t)) => match t.parse::<f64>() {
                Ok(mb) if mb.is_finite() && mb > 0.0 => json!((mb * MB as f64).round() as u64),
                _ => return Err((s, "a size in MB, like 10 or 2.5".into())),
            },
            _ => raw,
        };
        let mut v = normalize(s.kind, &raw).map_err(|e| (s, e))?;
        let current = value(st, s.key);
        // a Pick only takes what its list offers
        if let Kind::Pick { options, many } = s.kind {
            // what it has already and isn't there any more (a removed theme or font) doesn't keep the
            // section from being saved
            if v == current && !many {
                continue;
            }
            let o = options(st);
            if let (Value::Array(new), Value::Array(old)) = (&mut v, &current) {
                new.retain(|x| !old.contains(x) || o.iter().any(|(name, _)| x == name));
            }
            let names: Vec<String> = match &v {
                Value::String(x) => vec![x.clone()],
                Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                _ => vec![],
            };
            if let Some(bad) = names.iter().find(|x| !o.iter().any(|(v, _)| v == *x)) {
                let what = if many { "some of the listed ones" } else { "one of the listed ones" };
                return Err((s, format!("{what}, not \"{bad}\"")));
            }
        }
        if v != current {
            out.push((s.key, v));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(yaml: &str) -> Config {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let raw: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        Config { raw: serde_json::to_value(raw).unwrap(), paths: crate::config::resolve_paths(&root), base: root }
    }

    #[test]
    fn every_setting_is_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for s in SETTINGS {
            assert!(SECTIONS.iter().any(|sec| sec.id == s.section), "{}", s.key);
            assert!(seen.insert(s.key), "{} twice", s.key);
            assert!(!s.description.is_empty() && !s.label.is_empty());
            let d = default_value(s);
            assert_eq!(normalize(s.kind, &d).as_ref(), Ok(&d), "{}: its default must pass its own check", s.key);
        }
        assert_eq!(SETTINGS.iter().filter(|s| s.section == "features").count(), 31);
        // a section's groups come in one run each (the page puts a heading where one starts)
        for sec in SECTIONS {
            let groups: Vec<&str> = SETTINGS.iter().filter(|s| s.section == sec.id).map(|s| s.group).collect();
            let mut runs: Vec<&str> = groups.clone();
            runs.dedup();
            let mut unique = runs.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(runs.len(), unique.len(), "{}: a group split in two: {groups:?}", sec.id);
        }
    }

    #[test]
    fn ip_hashing_is_shown_without_its_secret() {
        let cfg = |raw: Value| {
            let base = std::path::PathBuf::from("/nonexistent");
            Config { raw, paths: crate::config::resolve_paths(&base), base }
        };
        let mut raw = json!({ "websrv": { "hash_user_ips": true }, "main": { "ip_hash_secret": "s3cret-value" } });
        let on = ip_hashing_row(&cfg(raw.clone()));
        assert_eq!((&on["kind"], &on["value"]), (&json!("fixed"), &json!(true)));
        assert!(!on.to_string().contains("s3cret-value"));
        raw["websrv"]["hash_user_ips"] = json!(false);
        let off = ip_hashing_row(&cfg(raw));
        assert_eq!(off["value"], json!(false));
        assert!(off["description"].as_str().unwrap().contains("plain text"));
        // a form can't change it
        assert!(!SETTINGS.iter().any(|s| s.key == "websrv.hash_user_ips"));
    }

    #[test]
    fn values_are_checked_by_kind() {
        assert_eq!(normalize(Kind::Bool, &json!("off,on")), Ok(json!(true)), "a plain form's switch: the last value");
        assert_eq!(normalize(Kind::Bool, &json!("off")), Ok(json!(false)));
        assert!(normalize(Kind::Bool, &json!("maybe")).is_err());
        let int = Kind::Int { min: 0, max: 10 };
        assert_eq!(normalize(int, &json!(" 7 ")), Ok(json!(7)));
        assert_eq!(normalize(int, &json!(11)).unwrap_err(), "a whole number from 0 to 10");
        assert!(normalize(int, &json!("x")).is_err());
        let ch = Kind::Choice(&[(0, "Public"), (2, "Private")]);
        assert_eq!(normalize(ch, &json!("2")), Ok(json!(2)));
        assert_eq!(normalize(ch, &json!(1)).unwrap_err(), "one of: Public, Private");
        assert_eq!(normalize(Kind::Text { max: 3 }, &json!(" ab ")), Ok(json!("ab")));
        assert!(normalize(Kind::Text { max: 3 }, &json!("abcd")).is_err());
        assert_eq!(normalize(Kind::Area { max: 5 }, &json!("a\r\nb ")), Ok(json!("a\nb")));
        assert!(normalize(Kind::Area { max: 2 }, &json!("abc")).is_err());
        assert_eq!(normalize(Kind::Link, &json!("")), Ok(json!("")));
        assert_eq!(normalize(Kind::Link, &json!("https://example.org/a?b=c")), Ok(json!("https://example.org/a?b=c")));
        for bad in ["javascript:alert(1)", "data:text/html,x", "//example.org", "example.org", "/about"] {
            assert!(normalize(Kind::Link, &json!(bad)).is_err(), "{bad}");
        }
        assert_eq!(normalize(Kind::Image, &json!("/s/img/x.png")), Ok(json!("/s/img/x.png")));
        assert!(normalize(Kind::Image, &json!("https://evil.example/x.png")).is_err(), "only our own paths");
        assert!(normalize(Kind::Image, &json!("/s/../../etc/passwd")).is_err());
        let lines = Kind::Lines { max_items: 2, max_len: 5, item: Item::Any };
        assert_eq!(normalize(lines, &json!("a\n\n b \n")), Ok(json!(["a", "b"])));
        assert_eq!(normalize(lines, &json!(["x", 1])), Ok(json!(["x", "1"])));
        assert!(normalize(lines, &json!("a\nb\nc")).is_err());
        assert!(normalize(lines, &json!("toolong")).is_err());
        let hosts = Kind::Lines { max_items: 10, max_len: 100, item: Item::Host };
        assert_eq!(normalize(hosts, &json!("https://Tenor.com/\ni.imgur.com")), Ok(json!(["tenor.com", "i.imgur.com"])));
        assert!(normalize(hosts, &json!("not a host")).unwrap_err().contains("not \"not a host\""));
        let types = Kind::Lines { max_items: 10, max_len: 100, item: Item::MediaType };
        assert_eq!(normalize(types, &json!("Image\nvideo/mp4")), Ok(json!(["image", "video/mp4"])));
        assert!(normalize(types, &json!("video/")).is_err());
        let size = Kind::Megabytes { max_mb: 10 };
        assert_eq!(normalize(size, &json!(1048576)), Ok(json!(1048576)));
        assert!(normalize(size, &json!(11 * 1048576)).is_err());
        assert_eq!(mb_text(104857600), "100");
        assert_eq!(mb_text(2621440), "2.5");
    }

    /// The import takes config.yaml's value when it fits the setting, else the default (what the
    /// example had).
    #[test]
    fn import_keeps_what_the_site_had() {
        let c = cfg(
            "websrv:\n  halls_enabled: false\n  enable_comment_polls: true\n  shitpost_min_tags: \"3\"\nmain:\n  upload_limit: banana\ndefault_upload_visibility: 2\n",
        );
        let v = |k: &str| import_value(&c, find(k).unwrap());
        assert_eq!(v("websrv.halls_enabled"), json!(false));
        assert_eq!(v("websrv.enable_comment_polls"), json!(true));
        assert_eq!(v("websrv.shitpost_min_tags"), json!(3));
        assert_eq!(v("main.upload_limit"), json!(300), "not a number: the default");
        assert_eq!(v("default_upload_visibility"), json!(2));
        assert_eq!(v("websrv.userhalls_enabled"), json!(false), "no key: the example's value");
        assert_eq!(v("websrv.swf_thumb"), json!("/s/img/swf.png"));
        assert!(ignored_keys(&c).contains(&"main.upload_limit"));
    }

    /// The panel's values win over config.yaml, also for keys config.yaml doesn't have.
    #[test]
    fn overlay_wins() {
        let c = cfg("websrv:\n  halls_enabled: true\n  port: 1\n");
        let vals: BTreeMap<&'static str, Value> =
            [("websrv.halls_enabled", json!(false)), ("main.upload_limit", json!(5)), ("websrv.swf_thumb", json!("/x.png"))].into_iter().collect();
        let o = overlay(c, &vals);
        assert!(o.is_false("websrv.halls_enabled"));
        assert_eq!(o.int("main.upload_limit"), Some(5));
        assert_eq!(o.str_or("websrv.swf_thumb", ""), "/x.png");
        assert_eq!(o.get("websrv.port"), &json!(1), "the rest stays");
    }
}
