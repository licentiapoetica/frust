//! Comment text → HTML, the one renderer every frontend shows (views/snippets/comments/, also live
//! through the comment fragment). Server port of what comments.js renderCommentContent did in the
//! browser:
//!
//! * ```` ``` ```` code blocks and `inline code`
//! * greentext (`>line`), `>>123` links to a comment, `@name` / `[@name]` mentions
//! * play times (`1:23`, `1:02:03`) that seek the item's player
//! * `[text](url)` links and `![alt](url)` images; bare links, a full link to this site shown as its
//!   path, external ones with the external-link icon
//! * images, videos (`#gif`: looping, muted) and audio from this site or an allowed comment image
//!   host (`websrv.allowed_comment_images`), YouTube (when the viewer wants it) and Vocaroo players,
//!   `/abyss/<n>` links
//! * `[spoiler]`, `[blur]`, the text effects and the Bad Apple link (shared with the sidebar frame)
//!
//! * `~~struck through~~`
//! * braille art (rows of U+2800–U+28FF) in a block of its own that keeps every row on one line
//!   (`.braille-art`, comment-fx.css; the browser's copy is public/s/js/braille-art.js)
//!
//! `*` and `_` are no Markdown here (they weren't in the browser either: it escaped them).
//! Custom emojis (`:name:`) stay text; the shared script shows them as pictures.
//! Everything is escaped; the only HTML is the tags built here.

use crate::util::escape_html as esc;
use once_cell::sync::Lazy;
use regex::Regex;

/// Comments longer than this many characters or lines are shown cut short with a "show the whole
/// comment" switch (as comments.js ITEM_VIEW_MAX_CHARS / _LINES).
pub const LONG_CHARS: usize = 500;
pub const LONG_LINES: usize = 6;

pub struct Opts<'a> {
    /// This site's hosts (a full link to one of them is shown as its path)
    pub site_hosts: &'a [String],
    /// Hosts whose images, videos and audio are shown in place (with their subdomains)
    pub media_hosts: &'a [String],
    /// YouTube links become players
    pub youtube: bool,
    /// Names of the files uploaded with the comment, to tell them from links to uploads
    pub own_files: &'a [&'a str],
    /// Moderator tools: a delete button on the comment's own files (before 2026-12 `/c/…`), as a plain form
    /// with this CSRF token, coming back to this address
    pub attachment_delete: Option<(&'a str, &'a str)>,
}

pub fn is_long(content: &str) -> bool {
    content.chars().count() > LONG_CHARS || content.split('\n').count() > LONG_LINES
}

pub fn render(content: &str, o: &Opts) -> String {
    // code blocks first, so nothing inside them is touched
    let mut blocks: Vec<String> = Vec::new();
    let text = CODE_BLOCK.replace_all(content, |c: &regex::Captures| {
        let body = &c[1];
        // ```lang\n…: the language name isn't shown
        let body = match body.split_once('\n') {
            Some((first, rest)) if !first.trim().is_empty() && first.trim().chars().all(|ch| ch.is_ascii_alphanumeric() || "+-#.".contains(ch)) => rest,
            _ => body.strip_prefix('\n').unwrap_or(body),
        };
        blocks.push(format!("<pre><code>{}</code></pre>", esc(body.trim_end_matches('\n'))));
        format!("\u{2}BLOCK{}\u{3}", blocks.len() - 1)
    });
    let text = braille_art(&text, &mut blocks);
    let html = text.split('\n').map(|line| render_line(line.trim_end_matches('\r'), o)).collect::<Vec<_>>().join("\n");
    let html = super_tags(&html);
    BLOCK_MARK.replace_all(&html, |c: &regex::Captures| c[1].parse::<usize>().ok().and_then(|i| blocks.get(i)).cloned().unwrap_or_default()).into_owned()
}

/// Plain text (a profile description) as HTML: escaped, its line breaks as `<br>` (so they show
/// whatever the box's white-space), its braille art in a block as in comments. The templates'
/// `text_html` filter (crate::tpl).
pub fn text_html(text: &str) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let text = braille_art(text, &mut blocks);
    let html = esc(&text).replace("\r\n", "\n").replace('\n', "<br>");
    if blocks.is_empty() {
        return html;
    }
    BLOCK_MARK.replace_all(&html, |c: &regex::Captures| c[1].parse::<usize>().ok().and_then(|i| blocks.get(i)).cloned().unwrap_or_default()).into_owned()
}

/// Rows of braille art are at least this many characters wide (art pasted as one line).
const BRAILLE_ROW: usize = 8;

fn is_braille(c: char) -> bool {
    ('\u{2800}'..='\u{28FF}').contains(&c)
}

/// Braille art: lines of nothing but braille characters (and spaces), two rows or more, become a
/// block that keeps every row whole and the rows close together. Art pasted as one line with its
/// rows separated by spaces (chat copypasta, made for a box exactly one row wide) is split into its
/// rows again; spaces inside a row become blank braille cells, which are as wide as the others.
/// Same rules as public/s/js/braille-art.js.
fn braille_art(text: &str, blocks: &mut Vec<String>) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let mut rows: Vec<String> = Vec::new();
        let mut end = i;
        while let Some(r) = lines.get(end).and_then(|l| art_rows(l)) {
            rows.extend(r);
            end += 1;
        }
        if rows.len() >= 2 {
            blocks.push(format!("<span class=\"braille-art\">{}</span>", esc(&rows.join("\n"))));
            out.push(format!("\u{2}BLOCK{}\u{3}", blocks.len() - 1));
            i = end;
        } else {
            out.push(lines[i].to_string());
            i += 1;
        }
    }
    out.join("\n")
}

/// The rows of one line of braille art, or None when the line is something else.
fn art_rows(line: &str) -> Option<Vec<String>> {
    let line = line.trim_end();
    if !line.chars().any(is_braille) || !line.chars().all(|c| is_braille(c) || c == ' ' || c == '\t') {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let widths: Vec<usize> = words.iter().map(|w| w.chars().count()).collect();
    let (narrow, wide) = (widths.iter().min().copied().unwrap_or(0), widths.iter().max().copied().unwrap_or(0));
    if words.len() >= 2 && narrow >= BRAILLE_ROW && wide - narrow <= 2 {
        return Some(words.into_iter().map(String::from).collect());
    }
    Some(vec![line.replace([' ', '\t'], "\u{2800}")])
}

/// [spoiler], [blur], the text effects and the Bad Apple link, on the finished HTML
fn super_tags(html: &str) -> String {
    let html = crate::routes::comments::bad_apple_links(html);
    let html = crate::routes::comments::wrap_tags(&html, "spoiler", "class=\"spoiler\"");
    let html = crate::routes::comments::wrap_tags(&html, "blur", "class=\"blur-text\"");
    crate::routes::comments::comment_fx(&html)
}

static CODE_BLOCK: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)```(.*?)```").expect("code block regex"));
static BLOCK_MARK: Lazy<Regex> = Lazy::new(|| Regex::new("\u{2}BLOCK(\\d+)\u{3}").expect("block mark regex"));
static TOKEN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(concat!(
        r"`(?P<code>[^`\n]+)`",
        r"|~~(?P<del>[^~\n]+)~~",
        r"|!\[(?P<img_alt>[^\]\n]*)\]\((?P<img_url>[^)\s]+)\)",
        r"|\[(?P<link_text>[^\]\n]*)\]\((?P<link_url>[^)\s]+)\)",
        r"|\[@(?P<bmention>[^\]\n]+)\]",
        r"|(?P<url>https?://[^\s<>\[\]\x22]+)",
        r"|(?P<path>/[A-Za-z0-9_\-][^\s<>\[\]\x22]*)",
        r"|@(?P<mention>[A-Za-z0-9_\-.]+)",
        r"|>>(?P<ctx>\d+)",
        r"|(?P<ts>(?:\d{1,2}:)?\d{1,3}:[0-5]\d)\b",
    ))
    .expect("comment token regex")
});

fn render_line(line: &str, o: &Opts) -> String {
    let t = line.trim_start();
    if t.is_empty() {
        return "&nbsp;".to_string();
    }
    // greentext; >>123 at the start is a link, not a quote
    let ctx_start = t.strip_prefix(">>").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    if t.starts_with('>') && !ctx_start {
        return format!("<span class=\"greentext\">&gt;{}</span>", esc(&t[1..]));
    }
    if line.len() > 10_000 {
        return esc(line);
    }
    let mut out = String::new();
    let mut pos = 0;
    while let Some(c) = TOKEN.captures_at(line, pos) {
        let m = c.get(0).expect("whole match");
        let before = line[..m.start()].chars().next_back();
        let after = line[m.end()..].chars().next();
        if let Some(html) = token_html(&c, before, after, o) {
            out.push_str(&esc(&line[pos..m.start()]));
            let (html, rest) = html;
            out.push_str(&html);
            // trailing punctuation that isn't part of a link goes back to the text
            pos = m.end() - rest;
        } else {
            // not a token here (wrong neighbour): this character is text, look again after it
            let next = m.start() + line[m.start()..].chars().next().map(char::len_utf8).unwrap_or(1);
            out.push_str(&esc(&line[pos..next]));
            pos = next;
        }
    }
    out.push_str(&esc(&line[pos..]));
    out
}

/// The HTML of one token and how many bytes at its end are given back as text, or None when the
/// match doesn't count here.
fn token_html(c: &regex::Captures, before: Option<char>, after: Option<char>, o: &Opts) -> Option<(String, usize)> {
    let word_before = before.is_some_and(|b| b.is_alphanumeric() || b == '_');
    if let Some(code) = c.name("code") {
        return Some((format!("<code>{}</code>", esc(code.as_str())), 0));
    }
    if let Some(del) = c.name("del") {
        return Some((format!("<del>{}</del>", esc(del.as_str())), 0));
    }
    if let (Some(alt), Some(url)) = (c.name("img_alt"), c.name("img_url")) {
        let url = url.as_str();
        return Some((
            match media_kind(url, o) {
                Some(Media::Image) => image_html(url, alt.as_str(), o),
                _ => link_html(url, Some(alt.as_str()).filter(|a| !a.is_empty()), o),
            },
            0,
        ));
    }
    if let (Some(text), Some(url)) = (c.name("link_text"), c.name("link_url")) {
        let text = text.as_str();
        if let (Some(name), true) = (text.strip_prefix('@'), url.as_str().starts_with("/user/")) {
            return Some((mention_html(name), 0));
        }
        return Some((link_html(url.as_str(), Some(text).filter(|t| !t.is_empty()), o), 0));
    }
    if let Some(name) = c.name("bmention") {
        return Some((mention_html(name.as_str()), 0));
    }
    if let Some(url) = c.name("url") {
        let (url, cut) = trim_link(url.as_str());
        return Some((url_html(url, o), cut));
    }
    if let Some(path) = c.name("path") {
        // a path only at the start of a word (or right after a ] of a tag)
        if before.is_some_and(|b| !b.is_whitespace() && b != ']' && b != '(') {
            return None;
        }
        let (path, cut) = trim_link(path.as_str());
        return Some((url_html(path, o), cut));
    }
    if let Some(name) = c.name("mention") {
        if word_before || before == Some('[') {
            return None;
        }
        let full = name.as_str();
        let name = full.trim_end_matches('.');
        return Some((mention_html(name), full.len() - name.len()));
    }
    if let Some(id) = c.name("ctx") {
        if word_before {
            return None;
        }
        let id = id.as_str();
        return Some((format!("<a href=\"#c{id}\" class=\"comment-context-link\" data-id=\"{id}\">&gt;&gt;{id}</a>"), 0));
    }
    if let Some(ts) = c.name("ts") {
        if word_before || matches!(before, Some('.' | '/' | ':')) || after == Some(':') {
            return None;
        }
        let parts: Vec<i64> = ts.as_str().split(':').filter_map(|p| p.parse().ok()).collect();
        let secs = parts.iter().fold(0, |acc, p| acc * 60 + p);
        return Some((format!("<a href=\"#\" class=\"comment-timestamp\" data-time=\"{secs}\">{}</a>", ts.as_str()), 0));
    }
    None
}

/// A link without the punctuation that ends a sentence (and a `)` it doesn't open), and how many
/// bytes were cut.
fn trim_link(url: &str) -> (&str, usize) {
    let mut end = url.len();
    loop {
        let s = &url[..end];
        let Some(last) = s.chars().next_back() else { break };
        let unbalanced_paren = last == ')' && s.matches('(').count() < s.matches(')').count();
        if ".,!?;:'".contains(last) || unbalanced_paren {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    (&url[..end], url.len() - end)
}

fn mention_html(name: &str) -> String {
    format!("<a href=\"/user/{}\" class=\"mention\">@{}</a>", crate::util::encode_uri_component(name), esc(name))
}

#[derive(PartialEq)]
enum Media {
    Image,
    Video,
    Audio,
}

/// Host of a full URL, lowercase, without port and `www.`; None for a path.
fn host_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").split(':').next().unwrap_or("").to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

/// Shown in place: from this site (a path or one of its hosts) or an allowed host (or below it).
fn media_kind(url: &str, o: &Opts) -> Option<Media> {
    let allowed = match host_of(url) {
        None => url.starts_with('/') && !url.starts_with("//"),
        Some(h) => o.site_hosts.contains(&h) || o.media_hosts.iter().any(|m| h == *m || h.ends_with(&format!(".{m}"))),
    };
    if !allowed {
        return None;
    }
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    match path.rsplit_once('.').map(|(_, e)| e).unwrap_or("") {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" => Some(Media::Image),
        "mp4" | "webm" | "ogv" | "mov" => Some(Media::Video),
        "mp3" | "ogg" | "wav" | "flac" | "aac" | "opus" | "m4a" => Some(Media::Audio),
        _ => None,
    }
}

/// The moderators' delete button for one of the comment's own uploads.
fn delete_button(url: &str, o: &Opts) -> String {
    let own = url.starts_with("/c/") || url.strip_prefix("/media/").is_some_and(|n| o.own_files.contains(&n.split(['?', '#']).next().unwrap_or(n)));
    match o.attachment_delete.filter(|_| own) {
        Some((csrf, back)) => format!(
            "<form method=\"post\" action=\"/api/comments/attachment/delete\" class=\"cm-att-delete\" data-cm-action data-cm-confirm=\"Delete this file?\"><input type=\"hidden\" name=\"csrf_token\" value=\"{}\"><input type=\"hidden\" name=\"back\" value=\"{}\"><input type=\"hidden\" name=\"filename\" value=\"{}\"><button type=\"submit\" title=\"Delete this file\">[x]</button></form>",
            esc(csrf),
            esc(back),
            esc(url.split('#').next().unwrap_or(url))
        ),
        None => String::new(),
    }
}

fn image_html(url: &str, alt: &str, o: &Opts) -> String {
    let src = esc(url.split('#').next().unwrap_or(url));
    let img = format!("<img src=\"{src}\" alt=\"{}\" loading=\"lazy\">", esc(if alt.is_empty() { "image" } else { alt }));
    match delete_button(url, o) {
        b if b.is_empty() => img,
        b => format!("<span class=\"image-embed-wrap\">{img}{b}</span>"),
    }
}

/// A bare link: a player or picture when it is one, else a link.
fn url_html(url: &str, o: &Opts) -> String {
    let local = site_local(url, o);
    let url = local.as_deref().unwrap_or(url);
    if let Some(id) = youtube_id(url).filter(|_| o.youtube) {
        return format!(
            "<span class=\"yt-embed-wrap\"><iframe src=\"https://www.youtube.com/embed/{id}\" allow=\"accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture\" allowfullscreen referrerpolicy=\"strict-origin-when-cross-origin\" loading=\"lazy\" title=\"YouTube\"></iframe></span>"
        );
    }
    if let Some(id) = vocaroo_id(url) {
        return format!(
            "<span class=\"vocaroo-embed-wrap\"><iframe src=\"https://vocaroo.com/embed/{id}?autoplay=0\" width=\"300\" height=\"60\" allow=\"autoplay\" loading=\"lazy\" title=\"Vocaroo\"></iframe></span>"
        );
    }
    match media_kind(url, o) {
        Some(Media::Image) => return image_html(url, "", o),
        Some(Media::Video) => {
            let src = esc(url.trim_end_matches("#gif"));
            let player = if url.ends_with("#gif") {
                format!("<video src=\"{src}\" class=\"autoplay-gif\" autoplay loop muted playsinline preload=\"auto\"></video>")
            } else {
                format!("<video src=\"{src}\" controls loop muted playsinline preload=\"metadata\"></video>")
            };
            return format!("<span class=\"video-embed-wrap\">{player}{}</span>", delete_button(url, o));
        }
        Some(Media::Audio) => {
            return format!(
                "<span class=\"audio-embed-wrap\"><audio src=\"{}\" controls preload=\"metadata\"></audio>{}</span>",
                esc(url),
                delete_button(url, o)
            );
        }
        None => {}
    }
    if let Some(n) = url.strip_prefix("/abyss/").or_else(|| url.strip_prefix("/abyss#")).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
        return format!("<a href=\"/abyss/{n}\" class=\"abyss-link\" data-abyss-id=\"{n}\"><i class=\"fa-solid fa-dice-d6\"></i> /abyss/{n}</a>");
    }
    link_html(url, None, o)
}

/// A full link to this site as its path.
fn site_local(url: &str, o: &Opts) -> Option<String> {
    let host = host_of(url)?;
    if !o.site_hosts.contains(&host) {
        return None;
    }
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
    Some(if path.starts_with('/') { path.to_string() } else { format!("/{path}") })
}

fn link_html(url: &str, text: Option<&str>, o: &Opts) -> String {
    let local = site_local(url, o);
    let url = local.as_deref().unwrap_or(url);
    let external = url.starts_with("http://") || url.starts_with("https://");
    // only web links and paths; anything else (javascript:, data:) stays text
    if !external && !(url.starts_with('/') && !url.starts_with("//")) && !url.starts_with('#') {
        return esc(text.unwrap_or(url));
    }
    let shown = esc(text.unwrap_or(url));
    if external {
        format!(
            "<a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{shown}<i class=\"fa-solid fa-arrow-up-right-from-square external-link-icon\"></i></a>",
            esc(url)
        )
    } else {
        format!("<a href=\"{}\">{shown}</a>", esc(url))
    }
}

fn youtube_id(url: &str) -> Option<String> {
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"^https?://(?:www\.|m\.)?(?:youtube\.com/(?:watch\?(?:[^#]*&)?v=|shorts/)|youtu\.be/)([A-Za-z0-9_-]{11})").expect("youtube regex")
    });
    RE.captures(url).map(|c| c[1].to_string())
}

fn vocaroo_id(url: &str) -> Option<String> {
    static RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^https?://(?:www\.)?(?:voca\.ro|vocaroo\.com)/([A-Za-z0-9_-]+)/?$").expect("vocaroo regex"));
    let id = RE.captures(url)?[1].to_string();
    (!["upload", "contact", "privacy", "tos", "about", "embed"].contains(&id.to_ascii_lowercase().as_str())).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        let site = vec!["f0ck.me".to_string()];
        let media = vec!["i.imgur.com".to_string(), "tenor.com".to_string()];
        render(s, &Opts { site_hosts: &site, media_hosts: &media, youtube: true, own_files: &[], attachment_delete: None })
    }

    #[test]
    fn text_is_escaped_and_markdown_emphasis_stays_text() {
        assert_eq!(r("<b>hi</b> *x* _y_"), "&lt;b&gt;hi&lt;/b&gt; *x* _y_");
        assert_eq!(r("~~gone~~ ~x"), "<del>gone</del> ~x");
        assert_eq!(r("a\n\nb"), "a\n&nbsp;\nb");
    }

    #[test]
    fn quotes_links_and_mentions() {
        assert_eq!(r(">>12 yes"), "<a href=\"#c12\" class=\"comment-context-link\" data-id=\"12\">&gt;&gt;12</a> yes");
        assert_eq!(r(">implying"), "<span class=\"greentext\">&gt;implying</span>");
        assert_eq!(r("a>>12"), "a&gt;&gt;12", "not inside a word");
        assert_eq!(r("hi @bob."), "hi <a href=\"/user/bob\" class=\"mention\">@bob</a>.");
        assert_eq!(r("mail a@b.c"), "mail a@b.c");
        assert_eq!(r("[@Al Bo]"), "<a href=\"/user/Al%20Bo\" class=\"mention\">@Al Bo</a>");
    }

    #[test]
    fn play_times() {
        assert_eq!(r("at 1:23!"), "at <a href=\"#\" class=\"comment-timestamp\" data-time=\"83\">1:23</a>!");
        assert_eq!(r("1:02:03"), "<a href=\"#\" class=\"comment-timestamp\" data-time=\"3723\">1:02:03</a>");
        assert_eq!(r("v1.2:30 12:345"), "v1.2:30 12:345");
    }

    #[test]
    fn links_media_and_players() {
        assert_eq!(r("https://f0ck.me/123."), "<a href=\"/123\">/123</a>.");
        assert!(r("see https://example.com/x?a=1&b=2").contains("href=\"https://example.com/x?a=1&amp;b=2\" target=\"_blank\""));
        assert!(r("https://i.imgur.com/a.png").starts_with("<img src=\"https://i.imgur.com/a.png\""));
        assert!(r("https://media.tenor.com/a.gif").starts_with("<img "), "subdomain of an allowed host");
        assert!(r("https://evil.example/a.png").starts_with("<a "), "other hosts stay links");
        assert!(r("/media/ab.webm#gif").contains("class=\"autoplay-gif\" autoplay loop muted"));
        assert!(r("/media/ab.mp3").contains("<audio src=\"/media/ab.mp3\" controls"));
        assert!(r("https://youtu.be/dQw4w9WgXcQ").contains("youtube.com/embed/dQw4w9WgXcQ"));
        assert!(r("https://www.youtube.com/watch?list=x&v=dQw4w9WgXcQ").contains("embed/dQw4w9WgXcQ"));
        assert!(r("https://vocaroo.com/1abcDEF").contains("vocaroo.com/embed/1abcDEF"));
        assert!(!r("https://vocaroo.com/upload").contains("iframe"));
        assert!(r("/abyss/42").contains("class=\"abyss-link\""));
        assert_eq!(r("[site](javascript:void)"), "site", "only web links and paths");
        assert_eq!(r("[the item](/123)"), "<a href=\"/123\">the item</a>");
        assert_eq!(r("a/b"), "a/b", "a path only at the start of a word");
    }

    #[test]
    fn code_spoilers_and_effects() {
        assert_eq!(r("`<x>` ok"), "<code>&lt;x&gt;</code> ok");
        assert_eq!(r("```rust\nlet a = 1:23;\n```"), "<pre><code>let a = 1:23;</code></pre>");
        assert_eq!(r("[spoiler]x[/spoiler]"), "<span class=\"spoiler\">x</span>");
        assert!(r("[rb]x[/rb]").contains("cfx-rb"));
    }

    #[test]
    fn braille_art() {
        let row = |c: char| c.to_string().repeat(10);
        let (a, b) = (row('⣿'), row('⠄'));
        let block = format!("<span class=\"braille-art\">{a}\n{b}\n{a}</span>");
        assert_eq!(r(&format!("{a} {b} {a}")), block, "one line, rows separated by spaces");
        assert_eq!(r(&format!("{a}\r\n{b}\n{a}\n")), format!("{block}\n&nbsp;"), "one row a line");
        assert_eq!(r(&format!("look:\n{a} {b}\n{a}\nnice")), format!("look:\n<span class=\"braille-art\">{a}\n{b}\n{a}</span>\nnice"));
        assert_eq!(r("⣿⣿ ⣿⣿⣿⣿\n⣿⣿⣿⣿⣿⣿⣿"), "<span class=\"braille-art\">⣿⣿\u{2800}⣿⣿⣿⣿\n⣿⣿⣿⣿⣿⣿⣿</span>", "short words are one row");
        assert_eq!(r(&a), a, "one row is text");
        assert_eq!(r(&format!("{a} hi\n{a}")), format!("{a} hi\n{a}"), "other characters: text");
        assert_eq!(r(&format!("```\n{a} {b}\n```")), format!("<pre><code>{a} {b}</code></pre>"), "code stays code");
        assert_eq!(
            text_html(&format!("<b>me</b>\n{a} {b}\r\nhi")),
            format!("&lt;b&gt;me&lt;/b&gt;<br><span class=\"braille-art\">{a}\n{b}</span><br>hi"),
            "descriptions: line breaks and art"
        );
        assert_eq!(text_html("a & b\nc"), "a &amp; b<br>c");
    }

    #[test]
    fn moderators_get_a_delete_button_on_uploads() {
        let site = vec!["f0ck.me".to_string()];
        for (url, own) in [("/media/ab.png", true), ("/c/ab.png", true), ("/media/an-upload.png", false)] {
            let html =
                render(url, &Opts { site_hosts: &site, media_hosts: &[], youtube: false, own_files: &["ab.png"], attachment_delete: Some(("tok", "/1#c5")) });
            assert_eq!(html.contains("action=\"/api/comments/attachment/delete\"") && html.contains(&format!("value=\"{url}\"")), own, "{html}");
        }
    }

    #[test]
    fn long_comments() {
        assert!(!is_long("short"));
        assert!(is_long(&"x".repeat(501)));
        assert!(is_long("1\n2\n3\n4\n5\n6\n7"));
    }
}
