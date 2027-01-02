//! The Markdown of the text pages (/about, /rules, /terms) as HTML, for visitors without JavaScript.
//! The twin of public/s/js/page-markdown.js, which renders the same text again where scripts run (and
//! the editor's preview): greentext, `[color=…]`, `[size=…]`, picture places and kept empty lines
//! have to mean the same in both, change both.
use fancy_regex::{Captures, Regex};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("valid pattern"));
    };
}
re!(CODE, r"(`+)(?!`).*?[^`]\1(?!`)");
re!(KEPT, "\u{1}([0-9]+)\u{1}");
re!(COLOR, r"(?i)\[color=(#[0-9a-f]{3,8}|[a-z]{3,30})\]((?:(?!\[/?color\b).)*)\[/color\]");
re!(SIZE, r"(?i)\[size=([0-9]{1,4})%?\]((?:(?!\[/?size\b).)*)\[/size\]");
re!(FENCE, r"^ {0,3}(`{3,}|~{3,})(.*)$");
re!(GREEN, r"^ {0,3}>(.*)$");
re!(BLOCK, r"^\s*([-*+]|[0-9]+[.)])\s|^\s+\S|^\s*\|");
re!(UNDERLINE, r"^\s*(=+|-+)\s*$");
re!(PICTURE, r#"(<img\b[^>]*?) title="([^"]*)""#);
re!(HEADING, r"<(/?)h([1-6])\b");

/// `replace_all` that leaves a text as it is when the pattern gives up on it (fancy_regex has a limit).
fn replace(re: &Regex, text: &str, f: impl Fn(&Captures<str>) -> String) -> String {
    re.try_replacen(text, 0, |c: &Captures<str>| f(c)).map_or_else(|_| text.to_string(), |t| t.into_owned())
}

fn is(re: &Regex, text: &str) -> bool {
    re.is_match(text).unwrap_or(false)
}

/// `[color=red]`, `[size=150]` within a line, not in `code`; a tag without its partner stays as written.
fn tags(line: &str) -> String {
    let codes = std::cell::RefCell::new(Vec::new());
    let mut line = replace(&CODE, line, |c| {
        let mut codes = codes.borrow_mut();
        codes.push(c[0].to_string());
        format!("\u{1}{}\u{1}", codes.len() - 1)
    });
    // (inner ones first)
    loop {
        let colored = replace(&COLOR, &line, |c| format!("<span style=\"color: {}\">{}</span>", &c[1], &c[2]));
        let next = replace(&SIZE, &colored, |c| {
            let percent = c[1].parse::<u32>().unwrap_or(100).clamp(50, 400);
            format!("<span style=\"font-size: {percent}%; line-height: 1.3\">{}</span>", &c[2])
        });
        if next == line {
            break;
        }
        line = next;
    }
    let codes = codes.into_inner();
    replace(&KEPT, &line, |c| c[1].parse::<usize>().ok().and_then(|n| codes.get(n).cloned()).unwrap_or_default())
}

/// Lines with > are greentext (green, the > stays, no quote box), empty lines after the first one keep
/// their space. Not in code blocks.
fn own_marks(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = Vec::new();
    let mut fence: Option<String> = None;
    let (mut green, mut empty) = (false, 0);
    for line in text.split('\n') {
        if fence.is_none() && line.trim().is_empty() {
            empty += 1;
        } else {
            // (not before an indented line, which may belong to the list item above)
            if empty < out.len() && !line.starts_with(char::is_whitespace) {
                for _ in 1..empty {
                    out.extend(["<br>".to_string(), String::new()]);
                }
            }
            empty = 0;
        }
        let mark = FENCE.captures(line).ok().flatten().map(|c| (c[1].to_string(), c[2].to_string()));
        let mut line = line.to_string();
        match (&fence, mark) {
            (Some(open), mark) => {
                if mark.is_some_and(|(m, rest)| m[..1] == open[..1] && m.len() >= open.len() && rest.trim().is_empty()) {
                    fence = None;
                }
            }
            (None, Some((m, rest))) if !(m.starts_with('`') && rest.contains('`')) => fence = Some(m),
            _ => {
                if let Ok(Some(c)) = GREEN.captures(line.as_str()) {
                    // (the empty line keeps it out of a list, table or heading beside it)
                    if !green && out.last().is_some_and(|last| is(&BLOCK, last)) {
                        out.push(String::new());
                    }
                    green = true;
                    out.push(format!("<span class=\"greentext\">&gt;{}</span>", tags(&c[1])));
                    continue;
                }
                if green && is(&UNDERLINE, &line) {
                    out.push(String::new());
                }
                line = tags(&line);
            }
        }
        green = false;
        out.push(line);
    }
    out.join("\n")
}

/// A picture's size and place, written as its title ("right 100", "center", "50%"), as attributes;
/// None when it is a title.
fn picture(title: &str) -> Option<String> {
    let (mut place, mut size) = (None, None);
    for word in title.to_lowercase().split_whitespace() {
        let (digits, percent) = word.strip_suffix('%').map_or((word.strip_suffix("px").unwrap_or(word), false), |d| (d, true));
        let number = digits.parse::<u32>().ok().filter(|n| *n > 0 && digits.len() <= 4 && digits.bytes().all(|b| b.is_ascii_digit()));
        match (word, number) {
            (_, Some(n)) if size.is_none() => size = Some(if percent { format!("{}%", n.min(100)) } else { n.min(4000).to_string() }),
            ("left" | "right" | "center" | "centre", _) if place.is_none() => place = Some(if word == "centre" { "center" } else { word }.to_string()),
            _ => return None,
        }
    }
    let class = place.map_or(String::new(), |p| format!(" page-img-{p}"));
    let width = size.map_or(String::new(), |s| format!(" width=\"{s}\""));
    Some(format!(" class=\"page-img{class}\"{width}"))
}

/// Without scripts, frames and forms. `style` stays, as the admin's own HTML may use it.
fn clean(html: &str, fill: impl Fn(&str, bool) -> String + Send + Sync + 'static) -> String {
    let more = ["audio", "video", "source", "track", "picture", "font", "input", "section", "main", "big", "address", "label"];
    let general = ["class", "id", "style", "title", "lang", "dir", "align", "valign", "width", "height", "role"];
    let media: HashSet<&str> = ["src", "controls", "loop", "muted", "autoplay", "poster", "preload", "playsinline"].into();
    let mut c = ammonia::Builder::default();
    c.add_tags(more)
        .add_generic_attributes(general)
        .add_generic_attribute_prefixes(["aria-"])
        .add_tag_attributes("a", ["target", "name", "download"])
        .add_tag_attributes("img", ["loading", "border", "srcset"])
        .add_tag_attributes("details", ["open"])
        .add_tag_attributes("ol", ["type", "reversed"])
        .add_tag_attributes("table", ["border", "cellpadding", "cellspacing", "bgcolor"])
        .add_tag_attributes("td", ["bgcolor"])
        .add_tag_attributes("font", ["color", "size", "face"])
        .add_tag_attributes("source", ["src", "srcset", "type", "media"])
        .add_tag_attributes("track", ["src", "kind", "srclang", "label", "default"])
        .add_tag_attributes("audio", media.iter().copied())
        .add_tag_attributes("video", media)
        // (only the boxes of task lists)
        .add_tag_attributes("input", ["checked"])
        .set_tag_attribute_values(HashMap::from([("input", HashMap::from([("type", "checkbox"), ("disabled", "")]))]))
        .link_rel(None)
        .attribute_filter(move |_, name, value| {
            if !value.contains('{') && !value.contains("%7B") && !value.contains("%7b") {
                return Some(value.into());
            }
            let address = matches!(name, "href" | "src");
            let value = if address || matches!(name, "title" | "alt") { fill(value, address) } else { value.to_string() };
            // (the address was looked at before it was filled in)
            let bare: String = value.chars().filter(|c| *c > ' ').collect::<String>().to_lowercase();
            let scripted = address && ["javascript:", "vbscript:", "data:"].iter().any(|s| bare.starts_with(s));
            (!scripted).then(|| value.into())
        });
    c.clean(html).to_string()
}

/// `values`, `page`: see [`crate::page_vars::fill`]. `shift`: # becomes <h1 + shift>.
pub fn render(text: &str, values: &Value, page: &str, shift: u8) -> String {
    let mut o = comrak::Options::default();
    (o.extension.table, o.extension.strikethrough, o.extension.autolink, o.extension.tasklist) = (true, true, true, true);
    // (HTML in the text is allowed, `clean` takes out what isn't)
    (o.render.hardbreaks, o.render.r#unsafe) = (true, true);
    let html = comrak::markdown_to_html(&own_marks(text), &o);
    let html = replace(&PICTURE, &html, |c| picture(&c[2]).map_or_else(|| c[0].to_string(), |attrs| format!("{}{attrs}", &c[1])));
    let (v, p) = (values.clone(), page.to_string());
    let html = clean(&html, move |s, address| if address { crate::page_vars::fill_address(s, &v, &p) } else { crate::page_vars::fill(s, &v, &p) });
    let html = crate::page_vars::fill_html(&html, values, page);
    if shift == 0 {
        return html;
    }
    replace(&HEADING, &html, |c| format!("<{}h{}", &c[1], (c[2].parse::<u8>().unwrap_or(1) + shift).min(6)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn html(text: &str) -> String {
        let vars = json!({ "user": "bob <b>", "display_name": "", "commit": "a1b2c3d", "domain": "f0ck.test", "edited": { "rules": "2027-01-01" } });
        render(text, &vars, "rules", 0)
    }

    #[test]
    fn markdown_as_in_the_browser() {
        for (text, want) in [
            ("# Rules\n\n1. Be *nice*\n2. ~~No~~", "<h1>Rules</h1>\n<ol>\n<li>Be <em>nice</em></li>\n<li><del>No</del></li>\n</ol>\n"),
            (
                "---\n\n#### Content Rating\n\n- tagged => **[color=#30a46c]SFW[/color]**\n\n---",
                "<hr>\n<h4>Content Rating</h4>\n<ul>\n<li>tagged =&gt; <strong><span style=\"color: #30a46c\">SFW</span></strong></li>\n</ul>\n<hr>\n",
            ),
            ("one\ntwo", "<p>one<br>\ntwo</p>\n"),
            ("a\n\n\n\nb", "<p>a</p>\n<br>\n<br>\n<p>b</p>\n"),
            (">be me\n>sad\nok", "<p><span class=\"greentext\">&gt;be me</span><br>\n<span class=\"greentext\">&gt;sad</span><br>\nok</p>\n"),
            ("```\n>x [color=red]y[/color]\n\n\nz\n```", "<pre><code>&gt;x [color=red]y[/color]\n\n\nz\n</code></pre>\n"),
            (
                "[color=red]a [size=900]b[/size][/color] `[color=red]c[/color]` [color=red]d",
                "<p><span style=\"color: red\">a <span style=\"font-size: 400%; line-height: 1.3\">b</span></span> <code>[color=red]c[/color]</code> [color=red]d</p>\n",
            ),
            (
                "![a](/b.png \"right 100\") ![c](/d.png \"A cat\")",
                "<p><img src=\"/b.png\" alt=\"a\" class=\"page-img page-img-right\" width=\"100\"> <img src=\"/d.png\" alt=\"c\" title=\"A cat\"></p>\n",
            ),
            (
                "{{user}} `{{commit}}` {{lastedited}} {{display_name:you & me}} {{nope}}",
                "<p>bob &lt;b&gt; <code>a1b2c3d</code> 2027-01-01 you &amp; me {{nope}}</p>\n",
            ),
            ("[me](/user/{{user}})", "<p><a href=\"/user/bob%20%3Cb%3E\">me</a></p>\n"),
        ] {
            assert_eq!(html(text), want, "{text}");
        }
        assert!(html("- [x] done").contains("type=\"checkbox\""));
        assert!(html("|a|b|\n|-|-|\n|1|2|").contains("<td>1</td>"));
        assert!(html("see https://f0ck.test/x").contains("<a href=\"https://f0ck.test/x\">"));
        assert_eq!(render("# A\n###### B", &json!({}), "rules", 3), "<h4>A</h4>\n<h6>B</h6>\n");
    }

    #[test]
    fn nothing_in_it_runs() {
        let parts = [
            "<script>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "[a](javascript:alert(1)) [b](JAVASCRIPT:alert(1))",
            "x <a href=\"java&#10;script:alert(1)\">b</a>",
            "<iframe src=/></iframe>",
            "<form action=/x><button data-on=\"click:x\">c</button><input name=q></form>",
            "<style>*{}</style>",
            "x <a href=\"{{user}}:alert(1)\">d</a>",
        ];
        let out = render(&parts.join("\n\n"), &json!({ "user": "javascript" }), "rules", 0).to_lowercase();
        for bad in ["<script", "onerror", "javascript:", "script:", "<iframe", "<form", "<button", "data-on", "<style", "name="] {
            assert!(!out.contains(bad), "{bad}: {out}");
        }
    }
}
