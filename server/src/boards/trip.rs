//! The name field of a post: `Name`, `Name#password` (a tripcode, shown as `!…`) and
//! `Name##password` (`!!…`). Both are keyed with the site's secret, so nobody can find a password by
//! trying them at home as with the old crypt(3) tripcodes.

use crate::state::AppState;

#[derive(Debug, Default, PartialEq)]
pub struct Name {
    pub name: Option<String>,
    pub trip: Option<String>,
}

/// Longest name kept.
const NAME_MAX: usize = 50;

pub fn parse(st: &AppState, field: &str) -> Name {
    split(field, |kind, pw| {
        use base64::Engine;
        let raw = hex::decode(super::hmac(st, kind, pw)).unwrap_or_default();
        base64::engine::general_purpose::STANDARD.encode(raw).replace('+', ".").chars().take(if kind == "trip" { 10 } else { 11 }).collect()
    })
}

fn split(field: &str, hash: impl Fn(&str, &str) -> String) -> Name {
    let field = field.trim();
    let (name, secret) = field.split_once('#').map_or((field, None), |(n, s)| (n, Some(s)));
    // nobody types a tripcode by hand: `!` is only for real ones
    let name: String = name.chars().filter(|c| !c.is_control()).map(|c| if c == '!' { '\u{203c}' } else { c }).take(NAME_MAX).collect();
    let name = name.trim();
    let trip = match secret {
        Some(s) if s.starts_with('#') && s.len() > 1 => Some(format!("!!{}", hash("secure", &s[1..]))),
        Some(s) if !s.is_empty() && s != "#" => Some(format!("!{}", hash("trip", s))),
        _ => None,
    };
    Name { name: (!name.is_empty() && name != super::ANON_NAME).then(|| name.to_string()), trip }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_tripcodes() {
        let p = |f: &str| {
            let n = split(f, |k, p| format!("<{k}:{p}>"));
            (n.name.unwrap_or_default(), n.trip.unwrap_or_default())
        };
        assert_eq!(p("  "), ("".into(), "".into()));
        assert_eq!(p("Anonymous"), ("".into(), "".into()));
        assert_eq!(p("moot"), ("moot".into(), "".into()));
        assert_eq!(p("moot#hunter2"), ("moot".into(), "!<trip:hunter2>".into()));
        assert_eq!(p("moot##pw#2"), ("moot".into(), "!!<secure:pw#2>".into()));
        assert_eq!(p("#pw"), ("".into(), "!<trip:pw>".into()));
        assert_eq!(p("moot#"), ("moot".into(), "".into()));
        // a tripcode can't be typed into the name
        assert!(!p("moot !Ep8pui8Vw2").0.contains('!'));
    }
}
