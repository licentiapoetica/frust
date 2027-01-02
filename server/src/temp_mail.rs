//! Temporary mail addresses (admin panel → Site settings → Registration, `websrv.block_temp_mail`, off
//! by default): no new account, application or change of address with one from a throwaway mail
//! service. Accounts that already have one keep it.
//!
//! - **The list** is github.com/disposable-email-domains (CC0, public domain). A copy comes with the
//!   server (`temp-mail-domains.txt`), so the check works at once and without the internet.
//! - **Refresh:** daily and only while the setting is on, through `main.socks` like every fetch, by one
//!   server at a time (advisory lock). It is kept in `site_settings` ([`KEY`]) and announced with
//!   `pg_notify`. When it can't be read, the list known before stays. No address ever leaves the site.
//! - **Own entries:** [`BLOCK`] adds domains, [`ALLOW`] takes some out and always wins. Every entry
//!   counts for its subdomains too.

use crate::config::Config;
use crate::db::RowExt;
use crate::proc::{Opts, spawn_with};
use crate::sql;
use crate::state::AppState;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub const SETTING: &str = "websrv.block_temp_mail";
pub const BLOCK: &str = "websrv.temp_mail_block";
pub const ALLOW: &str = "websrv.temp_mail_allow";
/// `site_settings` key and pg_notify channel of the list.
pub const KEY: &str = "temp_mail";
pub const REFUSED: &str = "Temporary email addresses can't be used here.";

const SOURCE: &str = "https://raw.githubusercontent.com/disposable-email-domains/disposable-email-domains/main/disposable_email_blocklist.conf";
/// An answer with fewer domains than this (the list has over ten thousand) is a broken one.
const MIN_DOMAINS: usize = 1000;
const REFRESH_SECS: i64 = 24 * 3600;
/// Wait after a failed refresh.
const RETRY_SECS: i64 = 3600;

static BUNDLED: LazyLock<HashSet<String>> = LazyLock::new(|| parse(include_str!("temp-mail-domains.txt")));

/// The fetched domains and when that was (unix time, 0: never, the bundled ones count).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Domains {
    pub at: i64,
    pub domains: HashSet<String>,
}

/// One domain per line; anything else (comments, an error page) is skipped.
fn parse(text: &str) -> HashSet<String> {
    text.lines().map(|l| l.trim().to_ascii_lowercase()).filter(|l| is_host(l)).collect()
}

fn is_host(d: &str) -> bool {
    d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && d.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

/// The domain of an address the way mail is delivered to it (lower case, punycode). `None`: not a
/// plain domain, like the one in `x<a@b.example>`, which the mailer would read differently.
fn domain(email: &str) -> Option<String> {
    let (_, d) = email.trim().rsplit_once('@')?;
    let d = url::Host::parse(d.trim_end_matches('.')).ok()?.to_string();
    is_host(&d).then_some(d)
}

/// The domain or one it belongs to is in the list (`a.b.example`: also `b.example`).
fn listed(domain: &str, has: impl Fn(&str) -> bool) -> bool {
    std::iter::successors(Some(domain), |d| d.split_once('.').map(|(_, rest)| rest)).any(has)
}

fn refused(email: &str, list: &HashSet<String>, block: &[String], allow: &[String]) -> bool {
    let Some(d) = domain(email) else { return true };
    let own = |l: &[String]| listed(&d, |d| l.iter().any(|e| e == d));
    !own(allow) && (own(block) || listed(&d, |d| list.contains(d)))
}

/// The setting is on and this address is from a temporary mail service.
pub fn is_refused(st: &AppState, email: &str) -> bool {
    let cfg = st.cfg();
    if !cfg.truthy(SETTING) {
        return false;
    }
    let own = |key| cfg.str_list(key).unwrap_or_default();
    let fetched = st.temp_mail.load();
    let list = if fetched.domains.is_empty() { &*BUNDLED } else { &fetched.domains };
    refused(email, list, &own(BLOCK), &own(ALLOW))
}

// ── The list ────────────────────────────────────────────────────────────────

fn wanted(cfg: &Config) -> bool {
    cfg.truthy(SETTING)
}

async fn fetch(st: &AppState) -> anyhow::Result<HashSet<String>> {
    let proxy = crate::media::proxy_url(&st.cfg());
    let args = ["--proxy", &proxy, "-sS", "-f", "--proto", "=https", "--compressed", "--max-time", "60", "--max-filesize", "10000000", "--", SOURCE];
    let out = spawn_with("curl", &args, Opts { timeout: Duration::from_secs(70), quiet: true, ..Default::default() }).await?.stdout;
    enough(parse(&String::from_utf8_lossy(&out)))
}

fn enough(domains: HashSet<String>) -> anyhow::Result<HashSet<String>> {
    anyhow::ensure!(domains.len() >= MIN_DOMAINS, "only {} domains in the answer", domains.len());
    Ok(domains)
}

/// Reads the stored list (startup, and when a server stored a new one).
pub async fn load(st: &AppState) -> anyhow::Result<()> {
    let row = sql!("SELECT value FROM site_settings WHERE key = ", KEY).fetch_optional(&st.db).await?;
    if let Some(r) = row {
        let list: Domains = serde_json::from_str(&r.string("value")).context("the stored list")?;
        st.temp_mail.store(Arc::new(list));
    }
    Ok(())
}

fn is_stale(st: &AppState, now: i64) -> bool {
    now - st.temp_mail.load().at >= REFRESH_SECS
}

async fn refresh(st: &AppState) -> anyhow::Result<()> {
    // One server at a time; the lock goes with the connection
    let mut tx = st.db.begin().await?;
    let mine: Option<bool> = sql!("SELECT pg_try_advisory_xact_lock(hashtext('temp_mail'))").fetch_scalar(&mut *tx).await?;
    if mine != Some(true) {
        return Ok(());
    }
    // another server may just have done it
    load(st).await?;
    let now = crate::util::now_secs();
    if !is_stale(st, now) {
        return Ok(());
    }
    let list = Domains { at: now, domains: fetch(st).await? };
    sql!(
        "INSERT INTO site_settings (key, value) VALUES (",
        KEY,
        ", ",
        serde_json::to_string(&list)?,
        ") ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value"
    )
    .execute(&mut *tx)
    .await?;
    sql!("SELECT pg_notify(", KEY, ", '')").execute(&mut *tx).await?;
    tx.commit().await?;
    tracing::info!("[TEMP MAIL] {} domains of temporary mail services", list.domains.len());
    st.temp_mail.store(Arc::new(list));
    Ok(())
}

/// Keeps the list fresh while the setting is on.
pub fn spawn(st: &AppState) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = load(&st).await {
            tracing::error!("[TEMP MAIL] Loading the list failed: {e:#}");
        }
        let mut not_before = 0;
        loop {
            let now = crate::util::now_secs();
            if wanted(&st.cfg()) && now >= not_before && is_stale(&st, now) {
                if let Err(e) = refresh(&st).await {
                    tracing::warn!("[TEMP MAIL] The list can't be refreshed, the one known before stays: {e:#}");
                    not_before = now + RETRY_SECS;
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_bundled_list_is_usable() {
        assert!(enough(BUNDLED.clone()).is_ok());
        assert!(BUNDLED.contains("mailinator.com"));
        for real in ["gmail.com", "outlook.com", "proton.me", "gmx.de", "web.de", "duck.com", "mozmail.com", "icloud.com"] {
            assert!(!BUNDLED.contains(real), "{real}");
        }
        assert!(enough(parse("<html>\n# a.example\nb.example\n")).is_err(), "a broken answer");
    }

    #[test]
    fn finds_the_domain_however_it_is_written() {
        let list = parse("trash.example\nxn--mll-hoa.example\n");
        let no = |e: &str| refused(e, &list, &[], &[]);
        for e in ["a@trash.example", "a@TRASH.Example", "a@x.y.trash.example", "a@trash.example.", "a@ｔrash.example", "a@müll.example"] {
            assert!(no(e), "{e}");
        }
        assert!(no("x<a@trash.example>") && no("a@trash.example(x)"), "what the mailer would read differently");
        for e in ["a@good.example", "trash.example@good.example", "a@nottrash.example", "a@example"] {
            assert_eq!(no(e), e == "a@example", "{e}");
        }
    }

    #[test]
    fn own_entries_count_and_allowed_wins() {
        let list = parse("trash.example\n");
        let (block, allow) = (["bad.example".to_string()], ["trash.example".to_string(), "ok.bad.example".to_string()]);
        assert!(refused("a@bad.example", &list, &block, &allow));
        assert!(!refused("a@trash.example", &list, &block, &allow));
        assert!(!refused("a@ok.bad.example", &list, &block, &allow));
    }

    #[tokio::test]
    async fn no_account_or_new_address_with_one() {
        let Some(t) = crate::testdb::open(|c| c["cap"]["enabled"] = false.into()).await else { return };
        crate::settings::save(&t.st, "registration_open", "true").await.unwrap();
        crate::settings::load_from_db(&t.st).await;
        let alice = format!("session={}", t.login(10).await);
        let pw = "a-long-enough-password";
        let register = async |name: &str, email: &str, json: bool| {
            let f = [("username", name), ("email", email), ("password", pw), ("password_confirm", pw), ("return_to", "/")];
            t.post("/register", &f, "", json).await
        };
        let change = async |email: &str| t.form("PUT", "/api/v2/settings/email", &[("email", email), ("csrf_token", "testcsrf")], &alice, true).await;

        // off: as before
        let p = register("one", "one@mailinator.com", true).await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        assert!(!change("x@mailinator.com").await.body.contains(REFUSED));

        crate::site_config::save(&t.st, &[(SETTING, json!(true))]).await.unwrap();
        let p = register("two", "two@mailinator.com", true).await;
        assert!(p.body.contains(REFUSED), "{}", p.body);
        // without JavaScript: back to the form, with the message
        let p = register("two", "two@mailinator.com", false).await;
        assert!(p.location.as_deref().is_some_and(|l| l.contains("register_error=email_temp")), "{:?}", p.location);
        assert!(change("x@mailinator.com").await.body.contains(REFUSED));
        let n: Option<i64> = sql!(r#"SELECT count(*) FROM "user" WHERE login = 'two'"#).fetch_scalar(t.db()).await.unwrap();
        assert_eq!(n, Some(0));

        for (name, email) in [("three", "three@good.example"), ("four", "")] {
            let p = register(name, email, true).await;
            assert!(p.body.contains("\"success\":true"), "{name}: {}", p.body);
        }
        crate::site_config::save(&t.st, &[(ALLOW, json!(["mailinator.com"]))]).await.unwrap();
        let p = register("two", "two@mailinator.com", true).await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        t.finish().await;
    }
}
