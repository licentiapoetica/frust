//! The styles of the chan frontend ("Style:" under a thread): the classic board styles and all of
//! f0ckm's themes. The colours are in public/s/fe/chan/css/styles.css (chan.css for the first ones),
//! by `<html data-style="<name>">`. The pick is the `ch_style` cookie, set by
//! `/scheme/chan?style=<name>` (routes/theme.rs).

use crate::http::Req;
use serde_json::{Value, json};

pub const COOKIE: &str = "ch_style";

pub struct Style {
    pub name: &'static str,
    pub label: &'static str,
    /// `light`, `dark` or `auto` (the device's)
    pub scheme: &'static str,
    /// The page's colour (`<meta name="theme-color">`)
    pub bg: &'static str,
    /// A theme of f0ckm.css
    pub site: bool,
}

pub const STYLES: &[Style] = &[
    // red on a NSFW board, else blue
    Style { name: "default", label: "Default", scheme: "light", bg: "#eef2ff", site: false },
    Style { name: "yotsuba", label: "Yotsuba", scheme: "light", bg: "#ffffee", site: false },
    Style { name: "yotsubab", label: "Yotsuba B", scheme: "light", bg: "#eef2ff", site: false },
    Style { name: "futaba", label: "Futaba", scheme: "light", bg: "#ffffee", site: false },
    Style { name: "burichan", label: "Burichan", scheme: "light", bg: "#eef2ff", site: false },
    Style { name: "photon", label: "Photon", scheme: "light", bg: "#eeeeee", site: false },
    Style { name: "tomorrow", label: "Tomorrow", scheme: "dark", bg: "#1d1f21", site: false },
    Style { name: "device", label: "Like the device", scheme: "auto", bg: "#eef2ff", site: false },
    Style { name: "f0ck", label: "f0ck", scheme: "dark", bg: "#111111", site: true },
    Style { name: "p1nk", label: "p1nk", scheme: "dark", bg: "#111111", site: true },
    Style { name: "orange", label: "orange", scheme: "dark", bg: "#111111", site: true },
    Style { name: "amoled", label: "amoled", scheme: "dark", bg: "#000000", site: true },
    Style { name: "paper", label: "paper", scheme: "light", bg: "#f6f8fa", site: true },
    Style { name: "atmos", label: "atmos", scheme: "dark", bg: "#111111", site: true },
    Style { name: "light", label: "light", scheme: "light", bg: "#f6f8fa", site: true },
    Style { name: "iced", label: "iced", scheme: "dark", bg: "#031c35", site: true },
    Style { name: "term", label: "term", scheme: "dark", bg: "#000000", site: true },
    Style { name: "xd", label: "xd", scheme: "dark", bg: "#0c0c0c", site: true },
    Style { name: "4d", label: "4d", scheme: "dark", bg: "#242424", site: true },
    Style { name: "f0ck95", label: "f0ck95", scheme: "light", bg: "#2f9a9a", site: true },
    Style { name: "f0ck95d", label: "f0ck95d", scheme: "dark", bg: "#0e0f0f", site: true },
    Style { name: "outrun", label: "outrun", scheme: "dark", bg: "#110420", site: true },
    Style { name: "teletext", label: "teletext", scheme: "dark", bg: "#000000", site: true },
    Style { name: "95", label: "95", scheme: "light", bg: "#2f9a9a", site: true },
];

pub fn find(name: &str) -> Option<&'static Style> {
    STYLES.iter().find(|s| s.name == name)
}

/// The value that forgets the pick: each board has its own style again.
pub const AUTO: &str = "auto";

/// The visitor's style: the cookie, else the board's, else what the light / dark choice of the other
/// frontends says.
fn of(req: Option<&Req>, board: Option<&str>) -> &'static Style {
    let cookie = |name: &str| req.and_then(|r| r.cookie(name));
    cookie(COOKIE)
        .and_then(find)
        .or_else(|| board.and_then(find))
        .or_else(|| match cookie("scheme") {
            Some("dark") => find("tomorrow"),
            Some("auto") => find("device"),
            _ => None,
        })
        .unwrap_or(&STYLES[0])
}

/// Whether the visitor picked one.
pub fn picked(req: Option<&Req>) -> bool {
    req.and_then(|r| r.cookie(COOKIE)).and_then(find).is_some()
}

/// For the templates: `ch_style` (what the page has; `board`: the style of the board it is of) and
/// `ch_styles` (all of them).
pub fn template_data(req: Option<&Req>, board: Option<&str>) -> (Value, Value) {
    let j = |s: &Style| json!({ "name": s.name, "label": s.label, "scheme": s.scheme, "bg": s.bg, "site": s.site, "own": own_colours(s) });
    (j(of(req, board)), STYLES.iter().map(j).collect())
}

/// Whether its colours are in styles.css (`html.ch-styled`).
fn own_colours(s: &Style) -> bool {
    !matches!(s.name, "default" | "yotsuba" | "yotsubab" | "tomorrow" | "device")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every theme of f0ckm.css can be picked, and every style has its colours.
    #[test]
    fn all_themes_are_styles() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap();
        let themes: std::collections::BTreeSet<String> = regex::Regex::new(r#"html\[theme=['"]([a-z0-9_-]+)['"]\]"#)
            .unwrap()
            .captures_iter(&read("public/s/css/f0ckm.css"))
            .map(|c| c[1].to_string())
            .collect();
        assert!(themes.len() >= 16);
        let site: std::collections::BTreeSet<String> = STYLES.iter().filter(|s| s.site).map(|s| s.name.to_string()).collect();
        assert_eq!(site, themes);
        let css = read("public/s/fe/chan/css/styles.css");
        for s in STYLES.iter().filter(|s| own_colours(s)) {
            assert!(css.contains(&format!("html[data-style=\"{}\"]", s.name)), "{} has no colours", s.name);
        }
    }
}
