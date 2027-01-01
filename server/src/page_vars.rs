//! Placeholders in the admin's text pages (/about, /rules, /terms): `{{user}}`, `{{display_name}}`,
//! `{{commit}}`, `{{domain}}`, `{{lastedited}}` (when the page's text was last changed), with a text for when there is none (not logged in): `{{user:guest}}`.
//! Names it doesn't know stay as written. public/s/js/page-markdown.js fills them in the rendered
//! text (values: [`values`], in its script tag's data-vars), [`fill`] in the plain text that shows
//! without JavaScript.
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

static VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\{\{[ \t]*(user|display_name|commit|domain|last_?edited)[ \t]*(?::([^{}\n]*))?\}\}").expect("valid pattern"));

/// The values for this visitor (`edited`: see [`edited_times`]); "" for what there is none of.
pub fn values(session: &Value, commit: &str, domain: &str, edited: Value) -> Value {
    let text = |k: &str| session[k].as_str().unwrap_or("").trim();
    let user = text("user");
    // (anonymous sessions have made-up names)
    let member = !crate::config::truthy(&session["is_anon"]) && user != "anonymous" && !user.starts_with("anon_");
    let user = if member { user } else { "" };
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

/// `page`: which one the text is of (about, rules, terms)
pub fn fill(text: &str, values: &Value, page: &str) -> String {
    VAR.replace_all(text, |c: &Captures| {
        let name = c[1].to_lowercase();
        let value = if name.starts_with("last") { &values["edited"][page] } else { &values[name] }.as_str().unwrap_or("");
        if value.is_empty() { c.get(2).map_or("", |m| m.as_str().trim()).to_string() } else { value.to_string() }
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
