//! Telegram: how the upload menu (menu.rs) and its outcome look. A message in HTML, its settings in
//! a quote (which Telegram draws as a box), with coloured buttons below. It answers the
//! command, which shows what is uploaded. A finished upload is just its address.

use super::card::{MAX_LINES, MAX_TAGS, Outcome, Source, Told, all_done, missing, name, no_tags, short, title};
use super::parser::{Rating, Rules};
use serde_json::{Value, json};

/// A message as `sendMessage` and `editMessageText` take it, without the chat.
fn message(text: String, buttons: Vec<Vec<Value>>, preview: Option<&str>) -> Value {
    let link = match preview {
        Some(url) => json!({ "url": url, "prefer_small_media": true }),
        None => json!({ "is_disabled": true }),
    };
    json!({ "text": text, "parse_mode": "HTML", "link_preview_options": link, "reply_markup": { "inline_keyboard": buttons } })
}

pub fn esc(t: &str) -> String {
    t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// An address of the site to tap on. Telegram makes no link of a "localhost" (a site being tried
/// out), but of its number.
fn site_link(url: &str) -> String {
    let to = url.replacen("://localhost", "://127.0.0.1", 1);
    format!("<a href=\"{}\">{}</a>", esc(&to), esc(url))
}

fn tag_line(tags: &[String]) -> String {
    let (mut out, mut len) = (vec![], 0);
    for (i, t) in tags.iter().enumerate() {
        len += t.chars().count() + 2;
        if len > MAX_TAGS {
            out.push(format!("and {} more", tags.len() - i));
            break;
        }
        out.push(format!("<code>{}</code>", esc(t)));
    }
    out.join("  ")
}

/// The menu. `id` makes the `callback_data` of a button.
pub fn menu(id: impl Fn(&str) -> String, source: &Source, rating: Option<Rating>, tags: &[String], rules: Rules) -> Value {
    let button = |what: &str, label: &str, style: Option<&str>| {
        let mut b = json!({ "text": label, "callback_data": id(what) });
        if let Some(s) = style {
            b["style"] = json!(s);
        }
        b
    };
    // the picked one keeps its colour, the others lose theirs
    let rate = |r: Rating, what: &str, style: &str| match rating {
        Some(x) if x == r => button(what, &format!("✓ {}", name(r)), Some(style)),
        Some(_) => button(what, name(r), None),
        None => button(what, name(r), Some(style)),
    };
    let mut ratings = vec![rate(Rating::Sfw, "sfw", "success"), rate(Rating::Nsfw, "nsfw", "danger")];
    if rules.nsfl {
        ratings.push(rate(Rating::Nsfl, "nsfl", "danger"));
    }
    let missing = missing(rating, tags, rules);
    let rating_text = match rating {
        Some(r) => name(r),
        None if rules.rating_required => "none yet",
        None => "none yet, optional",
    };
    let tag_text = if tags.is_empty() { no_tags(rules) } else { tag_line(tags) };
    let count = if source.count > 1 { format!("<b>Items</b>  {}\n", source.count) } else { String::new() };
    let below = missing.as_ref().map_or_else(String::new, |m| format!("\n<i>To upload, {m}.</i>"));
    let text = format!("<blockquote>{count}<b>Rating</b>  {}\n<b>Tags</b>  {tag_text}</blockquote>{below}", widen(rating_text));
    let buttons = vec![
        ratings,
        vec![button("type", if tags.is_empty() { "Add tags" } else { "Edit tags" }, None)],
        // (tapped too early, it says what is missing)
        vec![button("go", "Upload", missing.is_none().then_some("primary")), button("cancel", "Cancel", None)],
    ];
    message(text, buttons, source.link.as_deref())
}

/// Asks for the tags: Telegram has no text field for a bot, but opens a reply to this.
pub fn ask_tags(tags: &[String]) -> Value {
    let now = match tags {
        [] => String::new(),
        // tapped, it is copied
        t => format!("\n\nNow: <code>{}</code>\nReply with - for none.", esc(&short(&t.join(", "), MAX_TAGS))),
    };
    json!({
        "text": format!("Reply with the tags, separated by commas.{now}"), "parse_mode": "HTML",
        "reply_markup": { "force_reply": true, "selective": true, "input_field_placeholder": "cats, funny, loop" },
    })
}

/// Steps until the lazor is charged
pub const CHARGE: usize = 3;

/// While it downloads: a lazor charges, a dot for each step. (Telegram refuses an edit that changes
/// nothing: no picture twice in a row.)
pub fn working(source: &Source, charged: usize) -> Value {
    message(format!("<i>charging my lazor{}</i>", ".".repeat(charged)), vec![], source.link.as_deref())
}

/// Makes a line about [`WIDTH`] letters wide, unseen: a message is as wide as its text, and its
/// buttons are as wide as the message. (Spaces at the end don't count, so the last one is an empty
/// Braille letter. A narrow phone wraps it.)
fn widen(line: &str) -> String {
    format!("{line}{}\u{2800}", "\u{2002}".repeat(WIDTH.saturating_sub(line.chars().count())))
}

const WIDTH: usize = 44;

/// A menu that is over without an upload.
pub fn closed(why: &str) -> Value {
    message(format!("<b>Nothing uploaded</b>\n{}", esc(why)), vec![], None)
}

/// The addresses, when all went well; `None` when there is more to say.
fn addresses(all: &[Outcome]) -> Option<String> {
    let (urls, more) = all_done(all)?;
    let more = if more > 0 { format!("\n<i>and {more} more</i>") } else { String::new() };
    let urls: Vec<String> = urls.lines().map(site_link).collect();
    Some(format!("{}{more}", urls.join("\n")))
}

/// What became of it.
pub fn outcome(rating: Option<Rating>, tags: &[String], all: &[Outcome]) -> Value {
    if let Some(c) = addresses(all) {
        return message(c, vec![], None);
    }
    let mut text = format!("<b>{}</b>", title(all));
    if all.iter().any(|o| matches!(o.told, Told::Done | Told::Waiting)) {
        let what: Vec<String> = [rating.map(|r| name(r).to_string()), (!tags.is_empty()).then(|| tag_line(tags))].into_iter().flatten().collect();
        if !what.is_empty() {
            text.push_str(&format!("\n\n<blockquote>{}</blockquote>", what.join("  ")));
        }
    }
    let said = |o: &Outcome, max: usize| o.url.as_deref().map_or_else(|| esc(&short(&o.text, max)), site_link);
    let lines: Vec<String> = match all {
        [one] => {
            let text = Some(esc(&short(&one.text, 1000))).filter(|t| !t.is_empty());
            text.into_iter().chain(one.url.as_deref().map(site_link)).collect()
        }
        _ => all.iter().take(MAX_LINES).map(|o| format!("- {}: {}", o.told.words(), said(o, 150))).collect(),
    };
    if !lines.is_empty() {
        text.push_str(&format!("\n\n{}", lines.join("\n")));
    }
    message(text, vec![], None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules { rating_required: true, min_tags: 0, nsfl: true, bare_tags: true };

    fn one(told: Told, text: &str, url: Option<&str>) -> Outcome {
        Outcome { told, text: text.into(), url: url.map(str::to_string) }
    }

    #[test]
    fn a_menu() {
        let s = Source::of(&["https://youtu.be/dQw4w9WgXcQ?a=1&b=2".into()]);
        let m = |r, t: &[String]| menu(|w| format!("up:0123456789abcdef:{w}"), &s, r, t, RULES);
        let v = m(None, &[]);
        let t = v["text"].as_str().unwrap();
        assert!(!t.contains("youtu.be") && !t.contains("Items") && t.contains("To upload, pick a rating."), "{t}");
        let rows = &v["reply_markup"]["inline_keyboard"];
        assert_eq!((&rows[0][0]["style"], &rows[0][1]["style"], rows[2][0].get("style")), (&json!("success"), &json!("danger"), None));
        for b in rows.as_array().unwrap().iter().flat_map(|r| r.as_array().unwrap()) {
            assert!((1..=64).contains(&b["callback_data"].as_str().unwrap().len()));
        }
        let many: Vec<String> = (0..900).map(|i| format!("<tag> {i}")).collect();
        let v = m(Some(Rating::Nsfw), &many);
        let t = v["text"].as_str().unwrap();
        assert!(t.contains("<code>&lt;tag&gt; 0</code>") && t.contains(" more</blockquote>") && !t.contains("To upload"), "{t}");
        // (4096 characters without the markup)
        assert!(t.replace("<code>", "").replace("</code>", "").replace("&lt;", "<").replace("&gt;", ">").chars().count() < 4096);
        assert_eq!(
            (&v["link_preview_options"]["url"], &v["reply_markup"]["inline_keyboard"][2][0]["style"]),
            (&json!("https://youtu.be/dQw4w9WgXcQ?a=1&b=2"), &json!("primary"))
        );
        assert!(ask_tags(&many)["text"].as_str().unwrap().chars().count() < 4096);
    }

    #[test]
    fn the_token_is_never_shown() {
        let file = "https://api.telegram.org/file/bot123:SECRET/videos/file_1.mp4".to_string();
        for links in [vec![file.clone()], vec![file.clone(), file]] {
            let s = Source::of(&links);
            let all = [one(Told::Failed, "no", None)];
            for v in [menu(str::to_string, &s, None, &[], RULES), working(&s, 0), outcome(None, &[], &all)] {
                assert!(!v.to_string().contains("SECRET"), "{v}");
            }
        }
    }

    #[test]
    fn the_lazor_moves() {
        let s = Source::of(&["https://x.y/z".into(), "https://x.y/a".into()]);
        assert!(menu(str::to_string, &s, None, &[], RULES)["text"].as_str().unwrap().contains("<b>Items</b>  2"));
        assert_eq!(working(&s, CHARGE)["text"], "<i>charging my lazor...</i>");
        for i in 0..CHARGE {
            assert_ne!(working(&s, i), working(&s, i + 1));
        }
    }

    #[test]
    fn outcomes() {
        let tags = ["cats".to_string()];
        let show = |all: &[Outcome]| outcome(Some(Rating::Sfw), &tags, all)["text"].as_str().unwrap().to_string();
        assert_eq!(show(&[one(Told::Done, "4 MB", Some("https://f0ck.example/1"))]), "<a href=\"https://f0ck.example/1\">https://f0ck.example/1</a>");
        assert_eq!(site_link("http://localhost:1337/1"), "<a href=\"http://127.0.0.1:1337/1\">http://localhost:1337/1</a>");
        let t = show(&[one(Told::Failed, "go <away>", None)]);
        assert!(t.starts_with("<b>Not uploaded</b>") && t.contains("go &lt;away&gt;") && !t.contains("cats"), "{t}");
        assert!(show(&[one(Told::Waiting, "4 MB", None)]).contains("SFW  <code>cats</code>"));
        let t = show(&[one(Told::Done, "", Some("https://f0ck.example/1")), one(Told::Repost, "", Some("https://f0ck.example/2"))]);
        assert!(t.contains("1 of 2 uploaded") && t.contains("- Already on the site: <a href=\"https://f0ck.example/2\">"), "{t}");
        assert!(addresses(&[one(Told::Repost, "", None)]).is_none());
    }
}
