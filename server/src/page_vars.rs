//! Placeholders in the admin's text pages (/about, /rules, /terms): `{{user}}`, `{{display_name}}`,
//! `{{commit}}`, `{{domain}}`, `{{lastedited}}` (when the page's text was last changed), with a text for when there is none (not logged in): `{{user:guest}}`.
//! Names it doesn't know stay as written. Parts of a text for members or guests only: [`visible`]. public/s/js/page-markdown.js fills them in the rendered
//! text (values: [`values`], in its script tag's data-vars), crate::page_markdown in the one that shows
//! without JavaScript.
use percent_encoding::percent_decode_str;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

static VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\{\{[ \t]*(user|display_name|commit|domain|last_?edited)[ \t]*(?::([^{}\n]*))?\}\}").expect("valid pattern"));

/// The same in an address, where Markdown has written { } as %7B %7D.
static ADDRESS_VAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\{|%7B){2}(?:\s|%20)*(user|display_name|commit|domain|last_?edited)(?:\s|%20)*(?::([^{}\n]*?))?(?:\}|%7D){2}").expect("valid pattern")
});

static SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\\?\[(/?)(members|guests)\]").expect("valid pattern"));

/// The user name of a logged-in visitor; "" for guests (anonymous sessions have made-up names).
fn member_name(session: &Value) -> &str {
    let user = session["user"].as_str().unwrap_or("").trim();
    if crate::config::truthy(&session["is_anon"]) || user == "anonymous" || user.starts_with("anon_") { "" } else { user }
}

pub fn is_member(session: &Value) -> bool {
    !member_name(session).is_empty()
}

/// A page's text as this visitor may see it: `[members]...[/members]` only for logged-in visitors,
/// `[guests]...[/guests]` only for the others, around words or whole sections. Without its closing
/// tag a section goes on to the end of the text; `\[members]` isn't one. The browser never gets the
/// other part: it is taken out before a text leaves the server (tpl::render, /api/v2/tos). The
/// editor's preview does the same in page-markdown.js (`sections`): change both.
pub fn visible(text: &str, member: bool) -> String {
    if !SECTION.is_match(text) {
        return text.to_string();
    }
    let text = text.replace("\r\n", "\n");
    let (mut out, mut pos) = (String::with_capacity(text.len()), 0);
    // open sections: for members, for guests
    let mut open = [0u32; 2];
    // after a part that was left out: its empty lines go with it
    let mut trim = false;
    let mut push = |open: &[u32; 2], mut part: &str| {
        if open[usize::from(member)] > 0 {
            trim = true;
            return;
        }
        while trim && part.starts_with('\n') && (out.is_empty() || out.ends_with("\n\n")) {
            part = &part[1..];
        }
        trim = trim && part.is_empty();
        out.push_str(part);
    };
    for c in SECTION.captures_iter(&text) {
        let (tag, kind) = (c.get(0).expect("whole match"), usize::from(c[2].eq_ignore_ascii_case("guests")));
        let close = &c[1] == "/";
        if tag.as_str().starts_with('\\') || (close && open[kind] == 0) {
            continue;
        }
        // alone on its line: the line goes too
        let (mut start, mut end) = (tag.start(), tag.end());
        let line = text[..start].rfind('\n').map_or(0, |i| i + 1);
        let next = text[end..].find('\n').map_or(text.len(), |i| end + i + 1);
        if line >= pos && text[line..start].trim().is_empty() && text[end..next].trim().is_empty() {
            (start, end) = (line, next);
        }
        push(&open, &text[pos..start]);
        if close {
            open[kind] -= 1
        } else {
            open[kind] += 1
        }
        pos = end;
    }
    push(&open, &text[pos..]);
    out
}

/// The values for this visitor (`edited`: see [`edited_times`]); "" for what there is none of.
pub fn values(session: &Value, commit: &str, domain: &str, edited: Value) -> Value {
    let text = |k: &str| session[k].as_str().unwrap_or("").trim();
    let user = member_name(session);
    let shown = if user.is_empty() || text("display_name").is_empty() { user } else { text("display_name") };
    json!({ "user": user, "display_name": shown, "commit": commit, "domain": domain, "edited": edited })
}

/// A stored time (RFC 3339) as shown, in the server's time zone: "2027-01-01 22:05 UTC+01:00"; "" for none.
pub fn shown_time(time: &str) -> String {
    let Ok(d) = chrono::DateTime::parse_from_rfc3339(time) else { return String::new() };
    let d = d.with_timezone(&chrono::Local);
    format!("{} {}", d.format("%Y-%m-%d %H:%M"), crate::tpl::tz_label(d.offset().local_minus_utc()))
}

/// When the pages were last edited: {"rules": "2027-01-01 22:05 UTC+01:00", ...}
pub fn edited_times(times: &BTreeMap<String, String>) -> Value {
    times.iter().map(|(page, time)| (page.clone(), Value::from(shown_time(time)))).collect::<serde_json::Map<_, _>>().into()
}

/// When a page was last edited is kept in `site_settings` (`rules_text_edited`) since 2027-01. For
/// texts from before, the time comes from the audit log (whose entries can expire).
pub async fn times_from_audit_log(db: &sqlx::PgPool) -> sqlx::Result<()> {
    sqlx::query(
        r#"INSERT INTO site_settings (key, value)
           SELECT substr(action, 8) || '_edited', to_char(max(created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
           FROM audit_log WHERE action IN ('update_about_text', 'update_rules_text', 'update_terms_text') GROUP BY action
           ON CONFLICT (key) DO NOTHING"#,
    )
    .execute(db)
    .await?;
    Ok(())
}

fn value<'a>(values: &'a Value, name: &str, page: &str) -> &'a str {
    let name = name.to_lowercase();
    if name.starts_with("last") { &values["edited"][page] } else { &values[name] }.as_str().unwrap_or("")
}

/// `page`: which one the text is of (about, rules, terms)
pub fn fill(text: &str, values: &Value, page: &str) -> String {
    VAR.replace_all(text, |c: &Captures| match value(values, &c[1], page) {
        "" => c.get(2).map_or("", |m| m.as_str().trim()).to_string(),
        v => v.to_string(),
    })
    .into_owned()
}

/// [`fill`] in HTML: the values are escaped (the rest of the text is already).
pub fn fill_html(html: &str, values: &Value, page: &str) -> String {
    VAR.replace_all(html, |c: &Captures| match value(values, &c[1], page) {
        "" => c.get(2).map_or("", |m| m.as_str().trim()).to_string(),
        v => crate::util::escape_html(v),
    })
    .into_owned()
}

/// [`fill`] in a link's or picture's address.
pub fn fill_address(address: &str, values: &Value, page: &str) -> String {
    ADDRESS_VAR
        .replace_all(address, |c: &Captures| {
            let other = percent_decode_str(c.get(2).map_or("", |m| m.as_str())).decode_utf8_lossy();
            crate::util::encode_uri_component(match value(values, &c[1], page) {
                "" => other.trim(),
                v => v,
            })
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_filled() {
        let edited = values(&json!(null), "", "", edited_times(&[("rules".to_string(), "2027-01-01T12:00:00Z".to_string())].into()));
        assert_eq!(fill("{{lastedited}} {{ Last_Edited }}", &edited, "rules"), format!("{0} {0}", shown_time("2027-01-01T12:00:00Z")));
        assert!(regex::Regex::new(r"^202\d-\d\d-\d\d \d\d:\d\d UTC([+-]\d\d:\d\d)?$").unwrap().is_match(&shown_time("2027-01-01T12:00:00Z")));
        assert_eq!(shown_time("x"), "");
        assert_eq!(fill("{{lastedited:never}}", &edited, "terms"), "never");
        let bob = values(&json!({ "user": "bob", "display_name": "Bob {{commit}}" }), "a1b2c3d", "f0ck.test", json!({ "rules": "2027-01-01" }));
        let text = "{{user}} {{ User }} {{display_name:x}} {{commit}} {{domain}} {{nope}} {user}";
        assert_eq!(fill(text, &bob, "rules"), "bob bob Bob {{commit}} a1b2c3d f0ck.test {{nope}} {user}");
        assert_eq!(values(&json!({ "user": "al", "display_name": null }), "", "", json!({}))["display_name"], "al");
        for guest in [json!(null), json!({ "user": "" }), json!({ "user": "anon_1" }), json!({ "user": "x", "is_anon": true })] {
            assert_eq!(
                fill("Hi {{user:guest}}{{user}}, {{ display_name: you there }} {{commit:?}}", &values(&guest, "", "", json!({})), "rules"),
                "Hi guest, you there ?"
            );
        }
    }

    #[test]
    fn sections_for_members_and_guests() {
        // (text, members see, guests see)
        for (text, member, guest) in [
            ("no tags \r\n", "no tags \r\n", "no tags \r\n"),
            ("Hi [members]you[/members][guests]stranger[/guests]!", "Hi you!", "Hi stranger!"),
            ("a\n\n[members]\n## For us\n\n- x\n[/members]\n\nb", "a\n\n## For us\n\n- x\n\nb", "a\n\nb"),
            ("a\n\n[members]\nm\n[/members]\n[guests]\ng\n[/guests]\n\nb", "a\n\nm\n\nb", "a\n\ng\n\nb"),
            ("a\r\n\r\n[Members]\r\nm\r\n[/MEMBERS]\r\n\r\nb", "a\n\nm\n\nb", "a\n\nb"),
            ("[members]a[members]b[/members]c[/members]d", "abcd", "d"),
            ("[members]a[guests]b[/guests][/members]", "a", ""),
            ("a [members]to the end\nb", "a to the end\nb", "a "),
            ("a[/members] \\[members]b", "a[/members] \\[members]b", "a[/members] \\[members]b"),
            ("ä [guests]ö[/guests] ü", "ä  ü", "ä ö ü"),
        ] {
            assert_eq!((visible(text, true).as_str(), visible(text, false).as_str()), (member, guest), "{text:?}");
        }
        assert!(is_member(&json!({ "user": "bob" })) && !is_member(&json!(false)) && !is_member(&json!({ "user": "x", "is_anon": true })));
    }

    /// What is for members only isn't in anything a guest gets: no frontend's page, nor the rules dialog.
    #[tokio::test]
    async fn guests_never_get_the_members_part() {
        use base64::Engine;
        let Some(t) = crate::testdb::open(|_| ()).await else { return };
        let text = "Hello\n\n[members]\nSECRETM\n[/members]\n[guests]\nSECRETG\n[/guests]\n";
        t.st.settings.update(|s| (s.about_text, s.rules_text, s.terms_text) = (text.into(), text.into(), text.into()));
        let member = format!("session={}", t.login(10).await);
        // the page's source, with the encoded text in it
        let source = |body: String| {
            let raw = body.split("-raw-data\" type=\"application/json\">").nth(1).and_then(|r| r.split('<').next()).unwrap_or("").to_string();
            let raw = base64::engine::general_purpose::STANDARD.decode(raw.trim()).unwrap();
            assert!(raw.starts_with(b"Hello"), "{body}");
            body + &String::from_utf8(raw).unwrap()
        };
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"] {
            for page in ["about", "rules", "terms"] {
                let path = format!("/{page}?frontend={fe}");
                let guest = source(t.get(&path, None).await.body);
                assert!(guest.contains("SECRETG") && !guest.contains("SECRETM"), "{path}");
                let bob = source(t.get(&path, Some(&member)).await.body);
                assert!(bob.contains("SECRETM") && !bob.contains("SECRETG"), "{path}");
            }
        }
        let tos = t.get("/api/v2/tos", None).await.body;
        assert!(tos.contains("SECRETG") && !tos.contains("SECRETM"), "{tos}");
        assert!(t.get("/api/v2/tos", Some(&member)).await.body.contains("SECRETM"));
        t.finish().await;
    }

    /// Saving a changed text dates it, saving it unchanged doesn't; older texts are dated by the audit log.
    #[tokio::test]
    async fn pages_know_their_last_edit() {
        let Some(t) = crate::testdb::open(|c| c["websrv"]["admin_confirm"] = "off".into()).await else { return };
        let root = format!("session={}", t.login(12).await);
        sqlx::query("INSERT INTO audit_log (user_id, action, created_at) VALUES (12, 'update_terms_text', '2025-03-04 12:00+00'), (12, 'update_terms_text', '2025-02-01 12:00+00')")
            .execute(t.db())
            .await
            .unwrap();
        crate::settings::load_from_db(&t.st).await;
        let times = || t.st.settings.get().text_edited.clone();
        assert_eq!(times().get("terms").map(String::as_str), Some("2025-03-04T12:00:00Z"));
        assert!(!times().contains_key("rules"));

        let save = |text: &'static str| {
            let (t, root) = (&t, &root);
            async move { t.post("/admin/terms", &[("csrf_token", "testcsrf"), ("terms_text", text)], root, true).await }
        };
        let p = save("Edited {{lastedited}}").await;
        let now = times()["terms"].clone();
        assert!(now.as_str() > "2027");
        assert!(p.status == 200 && p.body.contains(&format!("\"edited\":\"{}\"", shown_time(&now))), "{}", p.body);
        // kept in the database, and not overwritten from the log
        t.st.settings.update(|s| {
            s.text_edited.insert("terms".into(), "2026-01-02T12:00:00Z".into());
        });
        crate::settings::load_from_db(&t.st).await;
        assert_eq!(times()["terms"], now);

        t.st.settings.update(|s| {
            s.text_edited.insert("terms".into(), "2026-01-02T12:00:00Z".into());
        });
        assert!(save("Edited {{lastedited}}").await.body.contains("2026-01-02"));
        assert!(t.get("/terms", None).await.body.contains("2026-01-02"));
        t.finish().await;
    }
}
