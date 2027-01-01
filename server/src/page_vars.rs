//! Placeholders in the admin's text pages (/about, /rules, /terms): `{{user}}`, `{{display_name}}`,
//! `{{commit}}`, `{{domain}}`, with a text for when there is none (not logged in): `{{user:guest}}`.
//! Names it doesn't know stay as written. public/s/js/page-markdown.js fills them in the rendered
//! text (values: [`values`], in its script tag's data-vars), [`fill`] in the plain text that shows
//! without JavaScript.
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::sync::LazyLock;

static VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\{\{[ \t]*(user|display_name|commit|domain)[ \t]*(?::([^{}\n]*))?\}\}").expect("valid pattern"));

/// The values for this visitor; "" for what there is none of.
pub fn values(session: &Value, commit: &str, domain: &str) -> Value {
    let text = |k: &str| session[k].as_str().unwrap_or("").trim();
    let user = text("user");
    // (anonymous sessions have made-up names)
    let member = !crate::config::truthy(&session["is_anon"]) && user != "anonymous" && !user.starts_with("anon_");
    let user = if member { user } else { "" };
    let shown = if user.is_empty() || text("display_name").is_empty() { user } else { text("display_name") };
    json!({ "user": user, "display_name": shown, "commit": commit, "domain": domain })
}

pub fn fill(text: &str, values: &Value) -> String {
    VAR.replace_all(text, |c: &Captures| {
        let value = values[c[1].to_lowercase()].as_str().unwrap_or("");
        if value.is_empty() { c.get(2).map_or("", |m| m.as_str().trim()).to_string() } else { value.to_string() }
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_filled() {
        let bob = values(&json!({ "user": "bob", "display_name": "Bob {{commit}}" }), "a1b2c3d", "f0ck.test");
        let text = "{{user}} {{ User }} {{display_name:x}} {{commit}} {{domain}} {{nope}} {user}";
        assert_eq!(fill(text, &bob), "bob bob Bob {{commit}} a1b2c3d f0ck.test {{nope}} {user}");
        assert_eq!(values(&json!({ "user": "al", "display_name": null }), "", "")["display_name"], "al");
        for guest in [json!(null), json!({ "user": "" }), json!({ "user": "anon_1" }), json!({ "user": "x", "is_anon": true })] {
            assert_eq!(fill("Hi {{user:guest}}{{user}}, {{ display_name: you there }} {{commit:?}}", &values(&guest, "", "")), "Hi guest, you there ?");
        }
    }
}
