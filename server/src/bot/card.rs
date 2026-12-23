//! Discord: how the upload menu (menu.rs) and its outcome look. Each is one card ("Components V2"):
//! a box whose edge has the colour of its state, with sections, lines between them and a preview.
//!
//! - A message sent as a card stays one: its text is in the components, never in `content`.
//! - Links in a card aren't unfurled, so it has a preview of its own.

use super::discord::{is_file, shown};
use super::parser::{Rating, Rules};
use serde_json::{Value, json};

/// `IS_COMPONENTS_V2`
const V2: u64 = 1 << 15;
/// Most characters of the tags shown (Discord and Telegram take about 4000 in all)
pub(super) const MAX_TAGS: usize = 1200;

/// Most links listed
pub(super) const MAX_LINES: usize = 12;

const GREY: u32 = 0x4E5058;
const BLUE: u32 = 0x5865F2;
const GREEN: u32 = 0x248046;
const AMBER: u32 = 0xF0B232;
const RED: u32 = 0xDA373C;
const DARK: u32 = 0x7A1F6B;

/// What is uploaded, as a card shows it.
#[derive(Clone)]
pub struct Source {
    pub(super) name: String,
    /// its address, where that may be shown
    pub(super) link: Option<String>,
    preview: Option<String>,
    pub(super) count: usize,
}

/// Text that is shown as it is, on one line.
fn plain(t: &str) -> String {
    let mut out = String::new();
    for c in t.chars().map(|c| if c.is_control() { ' ' } else { c }) {
        if "\\*_~`|[]<>#".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn short(t: &str, max: usize) -> String {
    if t.chars().count() <= max { t.to_string() } else { t.chars().take(max - 1).chain(['…']).collect() }
}

/// The name of the attached preview ([`Source::with_thumbnail`])
pub const THUMBNAIL: &str = "preview.webp";

impl Source {
    /// The same with the site's own thumbnail, sent along as [`THUMBNAIL`].
    pub fn with_thumbnail(&self) -> Source {
        Source { preview: Some(format!("attachment://{THUMBNAIL}")), ..self.clone() }
    }

    pub fn of(links: &[String]) -> Source {
        let (name, link) = match links {
            // (its address has the bot's token in it)
            [one] if super::telegram::is_file(one) => ("attached file".to_string(), None),
            [one] if is_file(one) => (short(shown(one).rsplit('/').next().unwrap_or("file"), 60), None),
            [one] => {
                // without its query, and without anything the chats take for formatting
                let u = url::Url::parse(one).ok();
                let host = u.as_ref().and_then(|u| u.host_str()).unwrap_or("link").trim_start_matches("www.").to_string();
                let path = u.as_ref().map_or("", |u| u.path()).trim_end_matches('/');
                let odd = path.contains(|c: char| !(c.is_ascii_alphanumeric() || "/.-".contains(c)));
                (if odd { host } else { short(&format!("{host}{path}"), 60) }, Some(one.clone()))
            }
            many => (format!("{} files and links", many.len()), None),
        };
        // only what Discord surely loads
        let preview = links.iter().find_map(|l| {
            if let Some(id) = super::parser::youtube_id(l) {
                return Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"));
            }
            let name = shown(l).to_lowercase();
            let picture = is_file(l) && [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|x| name.ends_with(x));
            picture.then(|| l.clone())
        });
        Source { name, link, preview, count: links.len() }
    }

    /// As Discord's Markdown.
    fn label(&self) -> String {
        match &self.link {
            Some(l) => format!("[{}]({l})", self.name),
            None => plain(&self.name),
        }
    }
}

/// What became of a link.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Told {
    Done,
    /// uploaded, but a moderator looks at it first
    Waiting,
    Repost,
    Failed,
}

pub struct Outcome {
    pub told: Told,
    pub text: String,
    /// the item, where it may be shown
    pub url: Option<String>,
}

fn text(t: &str) -> Value {
    json!({ "type": 10, "content": t })
}

fn row(c: Vec<Value>) -> Value {
    json!({ "type": 1, "components": c })
}

fn line() -> Value {
    json!({ "type": 14, "divider": true, "spacing": 1 })
}

fn message(colour: u32, parts: Vec<Value>) -> Value {
    json!({ "flags": V2, "components": [{ "type": 17, "accent_color": colour, "components": parts }], "allowed_mentions": { "parse": [] } })
}

/// The title with what it is about, and the preview beside it (blurred unless it is safe).
fn head(title: &str, below: &str, source: &Source, rating: Option<Rating>) -> Value {
    let t = text(&format!("### {title}\n{below}"));
    match &source.preview {
        Some(url) => {
            let hidden = matches!(rating, Some(Rating::Nsfw | Rating::Nsfl));
            json!({ "type": 9, "components": [t], "accessory": { "type": 11, "media": { "url": url }, "spoiler": hidden } })
        }
        None => t,
    }
}

fn tag_line(tags: &[String]) -> String {
    let mut out = String::new();
    for (i, t) in tags.iter().enumerate() {
        let t = format!("`{}`", t.replace('`', "'"));
        if out.chars().count() + t.chars().count() > MAX_TAGS {
            out.push_str(&format!(" and {} more", tags.len() - i));
            break;
        }
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&t);
    }
    out
}

pub(super) fn name(r: Rating) -> &'static str {
    match r {
        Rating::Sfw => "SFW",
        Rating::Nsfw => "NSFW",
        Rating::Nsfl => "NSFL",
    }
}

pub(super) fn no_tags(rules: Rules) -> String {
    match rules.min_tags {
        0 => "none yet, optional".into(),
        n => format!("none yet, at least {n}"),
    }
}

/// What is left to do before it can be uploaded.
pub(super) fn missing(rating: Option<Rating>, tags: &[String], rules: Rules) -> Option<String> {
    let tags_missing = match (rules.min_tags.saturating_sub(tags.len()), tags.is_empty()) {
        (0, _) => None,
        (1, true) => Some("add a tag".to_string()),
        (n, true) => Some(format!("add {n} tags")),
        (1, false) => Some("add 1 more tag".into()),
        (n, false) => Some(format!("add {n} more tags")),
    };
    let all: Vec<String> = (rules.rating_required && rating.is_none()).then(|| "pick a rating".to_string()).into_iter().chain(tags_missing).collect();
    (!all.is_empty()).then(|| all.join(" and "))
}

/// The menu. `id` makes the `custom_id` of a button.
pub fn menu(id: impl Fn(&str) -> String, source: &Source, rating: Option<Rating>, tags: &[String], rules: Rules) -> Value {
    let button = |what: &str, label: &str, style: u8| json!({ "type": 2, "custom_id": id(what), "label": label, "style": style });
    // the picked one keeps its colour, the others turn grey
    let rate = |r: Rating, what: &str, style: u8| match rating {
        Some(x) if x == r => button(what, &format!("✓ {}", name(r)), style),
        Some(_) => button(what, name(r), 2),
        None => button(what, name(r), style),
    };
    let mut ratings = vec![rate(Rating::Sfw, "sfw", 3), rate(Rating::Nsfw, "nsfw", 4)];
    if rules.nsfl {
        ratings.push(rate(Rating::Nsfl, "nsfl", 4));
    }
    let tag_text = if tags.is_empty() { no_tags(rules) } else { tag_line(tags) };
    let mut upload = button("go", "Upload", 1);
    upload["disabled"] = json!(!rules.met(rating, tags));

    let mut parts = vec![
        head("New upload", &source.label(), source, rating),
        line(),
        text(&format!("**Rating**{}", if rules.rating_required { "" } else { " (optional)" })),
        row(ratings),
        line(),
        json!({ "type": 9, "components": [text(&format!("**Tags**\n{tag_text}"))],
                "accessory": button("type", if tags.is_empty() { "Add tags" } else { "Edit tags" }, 2) }),
        line(),
        row(vec![upload, button("cancel", "Cancel", 2)]),
    ];
    if let Some(m) = missing(rating, tags, rules) {
        parts.push(text(&format!("-# To upload, {m}.")));
    }
    let colour = match rating {
        None => GREY,
        Some(Rating::Sfw) => GREEN,
        Some(Rating::Nsfw) => RED,
        Some(Rating::Nsfl) => DARK,
    };
    message(colour, parts)
}

/// While it downloads.
pub fn working(source: &Source, rating: Option<Rating>) -> Value {
    message(BLUE, vec![head("Uploading", &format!("{}\n-# charging my lazor", source.label()), source, rating)])
}

/// A menu that is over without an upload.
pub fn closed(why: &str) -> Value {
    message(GREY, vec![text(&format!("### Nothing uploaded\n{why}"))])
}

/// Discord only takes a button to an address that looks public.
fn button_url(url: &str) -> bool {
    url.encode_utf16().count() <= 512
        && url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| h.contains('.')))
}

/// The addresses of the uploads, if all went well: that is all there is to say then.
pub(super) fn all_done(all: &[Outcome]) -> Option<(String, usize)> {
    let urls: Vec<&str> = all.iter().filter(|o| o.told == Told::Done).filter_map(|o| o.url.as_deref()).collect();
    let shown = || urls.iter().take(MAX_LINES).copied().collect::<Vec<_>>().join("\n");
    (!urls.is_empty() && urls.len() == all.len()).then(|| (shown(), urls.len().saturating_sub(MAX_LINES)))
}

impl Told {
    pub(super) fn words(self) -> &'static str {
        match self {
            Told::Done => "Uploaded",
            Told::Waiting => "Waiting for approval",
            Told::Repost => "Already on the site",
            Told::Failed => "Not uploaded",
        }
    }
}

pub(super) fn title(all: &[Outcome]) -> String {
    match all {
        [one] => one.told.words().into(),
        _ => format!("{} of {} uploaded", all.iter().filter(|o| matches!(o.told, Told::Done | Told::Waiting)).count(), all.len()),
    }
}

/// What became of it.
pub fn outcome(source: &Source, rating: Option<Rating>, tags: &[String], all: &[Outcome]) -> Value {
    if let Some((urls, more)) = all_done(all) {
        let more = if more > 0 { format!("\n-# and {more} more") } else { String::new() };
        return message(GREEN, vec![head("Uploaded", &format!("{urls}{more}"), source, rating)]);
    }
    let count = |t: Told| all.iter().filter(|o| o.told == t).count();
    let colour = if count(Told::Failed) > 0 { RED } else { AMBER };
    let mut parts = vec![head(&title(all), &source.label(), source, rating)];
    if count(Told::Done) + count(Told::Waiting) > 0 {
        let what = [rating.map(|r| format!("**{}**", name(r))), (!tags.is_empty()).then(|| tag_line(tags))];
        let what: Vec<String> = what.into_iter().flatten().collect();
        if !what.is_empty() {
            parts.extend([line(), text(&what.join("  "))]);
        }
    }
    match all {
        [one] => {
            if !one.text.is_empty() {
                let small = if one.told == Told::Failed { "" } else { "-# " };
                parts.push(text(&format!("{small}{}", plain(&short(&one.text, 1000)))));
            }
            match &one.url {
                Some(u) if button_url(u) => parts.push(row(vec![json!({ "type": 2, "style": 5, "label": "Open", "url": u })])),
                Some(u) => parts.push(text(u)),
                None => {}
            }
        }
        _ => {
            let lines: Vec<String> = all
                .iter()
                .map(|o| {
                    let what = o.told.words();
                    let more = o.url.clone().unwrap_or_else(|| plain(&short(&o.text, 150)));
                    format!("- {what}: {more}")
                })
                .take(MAX_LINES)
                .collect();
            parts.extend([line(), text(&lines.join("\n"))]);
        }
    }
    message(colour, parts)
}

/// The same without anything Discord might not take.
pub fn bare(all: &[Outcome]) -> Value {
    let lines: Vec<String> = all.iter().map(|o| format!("{} {}", plain(&short(&o.text, 150)), o.url.as_deref().unwrap_or(""))).take(MAX_LINES).collect();
    message(GREY, vec![text(&format!("### Outcome\n{}", lines.join("\n")))])
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules { rating_required: true, min_tags: 0, nsfl: true, bare_tags: true };

    /// What Discord's documentation asks of a card.
    fn check(v: &Value) -> String {
        fn walk(v: &Value, n: &mut usize, all: &mut String) {
            *n += 1;
            let kids = v["components"].as_array().cloned().unwrap_or_default();
            match v["type"].as_u64().unwrap() {
                1 => assert!((1..=5).contains(&kids.len())),
                2 => assert!(
                    v["label"].as_str().unwrap().chars().count() <= 80
                        && (v["style"] == 5) == v["url"].is_string()
                        && v["url"].is_string() != v["custom_id"].is_string()
                ),
                9 => assert!((1..=3).contains(&kids.len()) && v["accessory"].is_object()),
                10 => {
                    let t = v["content"].as_str().unwrap();
                    assert!(!t.trim().is_empty());
                    all.push_str(t);
                    all.push('\n');
                }
                11 | 14 | 17 => {}
                t => panic!("type {t}"),
            }
            kids.iter().chain(Some(&v["accessory"]).filter(|a| a.is_object())).for_each(|k| walk(k, n, all));
        }
        let (mut n, mut all) = (0, String::new());
        assert_eq!(v["flags"], V2);
        assert!(v.get("content").is_none());
        v["components"].as_array().unwrap().iter().for_each(|c| walk(c, &mut n, &mut all));
        assert!(n <= 40 && all.encode_utf16().count() <= 4000, "{n} parts, {} characters", all.len());
        all
    }

    #[test]
    fn menus_are_valid_cards() {
        let yt = Source::of(&["https://www.youtube.com/watch?v=dQw4w9WgXcQ".into()]);
        let many: Vec<String> = (0..900).map(|i| format!("tag `number` {i}")).collect();
        let m = |s: &Source, r, t: &[String], rules| menu(|w| format!("up:x:{w}"), s, r, t, rules);
        let v = m(&yt, None, &[], RULES);
        let t = check(&v);
        assert!(t.contains("[youtube.com/watch](https://www.youtube.com/watch?v=dQw4w9WgXcQ)") && t.contains("To upload, pick a rating."), "{t}");
        let card = &v["components"][0];
        assert_eq!(card["components"][0]["accessory"]["media"]["url"], "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg");
        assert_eq!((&card["accent_color"], &card["components"][0]["accessory"]["spoiler"]), (&json!(GREY), &json!(false)));

        let v = m(&yt, Some(Rating::Nsfw), &many, RULES);
        let t = check(&v);
        assert!(t.contains(" more") && !t.contains("To upload"), "{t}");
        assert_eq!((&v["components"][0]["accent_color"], &v["components"][0]["components"][0]["accessory"]["spoiler"]), (&json!(RED), &json!(true)));
        assert_eq!(Source::of(&["https://youtu.be/a_b_c?list=RD".into()]).label(), "[youtu.be](https://youtu.be/a_b_c?list=RD)");
        let t = check(&m(&Source::of(&["https://x.y/a_b".into()]), None, &many[..1], Rules { min_tags: 3, ..RULES }));
        assert!(t.contains("pick a rating and add 2 more tags"), "{t}");
    }

    #[test]
    fn outcomes_are_valid_cards() {
        let s = Source::of(&["https://cdn.discordapp.com/attachments/1/2/my_cat.png?ex=1".into()]);
        assert_eq!(s.label(), "my\\_cat.png");
        assert!(s.preview.is_some());
        let o = |told, text: &str, url: Option<&str>| Outcome { told, text: text.into(), url: url.map(str::to_string) };
        let tags = ["cats".to_string()];
        let show = |all: &[Outcome]| outcome(&s, Some(Rating::Sfw), &tags, all);

        // nothing but the address, beside the preview
        let v = show(&[o(Told::Done, "4 MB", Some("https://f0ck.example/1"))]);
        assert_eq!(check(&v), "### Uploaded\nhttps://f0ck.example/1\n");
        assert_eq!((&v["components"][0]["accent_color"], v.to_string().contains("my_cat.png")), (&json!(GREEN), true));
        let lots: Vec<Outcome> = (0..30).map(|i| o(Told::Done, "", Some(&format!("https://f0ck.example/{i}")))).collect();
        assert!(check(&show(&lots)).contains("and 18 more"));
        let t = check(&show(&[o(Told::Waiting, "4 MB", None)]));
        assert!(t.contains("Waiting for approval") && t.contains("**SFW**  `cats`"), "{t}");
        assert!(show(&[o(Told::Repost, "", Some("https://f0ck.example/1"))]).to_string().contains(r#""label":"Open""#));
        // Discord refuses a button to such an address
        let v = show(&[o(Told::Repost, "", Some("http://localhost:1337/1"))]);
        assert!(check(&v).contains("http://localhost:1337/1") && !v.to_string().contains("Open"));
        let t = check(&show(&[o(Told::Failed, "too large lol", None)]));
        assert!(t.contains("### Not uploaded") && t.contains("too large lol") && !t.contains("cats"), "{t}");
        let all: Vec<Outcome> = (0..30).map(|i| o(if i == 0 { Told::Done } else { Told::Repost }, &"x".repeat(500), None)).collect();
        assert!(check(&show(&all)).contains("1 of 30 uploaded"));
        for v in [bare(&all), closed("too late"), working(&s, None)] {
            check(&v);
        }
    }
}
