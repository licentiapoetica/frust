//! Errors the server logs, kept for the admin panel (wiki: Decisions, "Monitoring").
//!
//! A `tracing` layer catches every `error!` event (warnings stay in the log only) and hands it to a
//! background task, which stores it grouped by kind in `error_log`: the message with numbers, ids
//! and quoted values taken out, plus where in the code it came from. A kind keeps its count, first
//! and last time and its latest full message; the retention job removes kinds not seen for 30
//! days. Admins get a `server_error` notification when a kind is new, or comes back after a quiet
//! day; never more than once a day per kind. The list is at /admin/errors (routes/admin/errors.rs).
//!
//! Logging never waits for the database: events go into a small queue and are dropped when it is
//! full or the database is away. The writer's own failures go to stderr, not through `tracing`, so
//! a database outage can't feed itself.

use crate::state::AppState;
use std::fmt::Write as _;
use std::sync::OnceLock;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// One caught error event.
#[derive(Debug, Clone)]
pub struct Caught {
    pub target: String,
    pub location: Option<String>,
    pub message: String,
}

static QUEUE: OnceLock<mpsc::Sender<Caught>> = OnceLock::new();
const QUEUE_LEN: usize = 256;
/// Longest message kept (the full text is in the log anyway).
const MAX_MESSAGE: usize = 2000;

/// The layer to add to the server's subscriber, and the receiving end for [`spawn_writer`].
pub fn layer() -> (ErrorLayer, mpsc::Receiver<Caught>) {
    let (tx, rx) = mpsc::channel(QUEUE_LEN);
    let _ = QUEUE.set(tx);
    (ErrorLayer, rx)
}

pub struct ErrorLayer;

impl<S: Subscriber> Layer<S> for ErrorLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() != Level::ERROR || meta.target().starts_with(module_path!()) {
            return;
        }
        let Some(tx) = QUEUE.get() else { return };
        let mut v = Fields::default();
        event.record(&mut v);
        let location = meta.file().map(|f| match meta.line() {
            Some(l) => format!("{f}:{l}"),
            None => f.to_string(),
        });
        // full or no writer yet: dropped (the line is still in the log)
        let _ = tx.try_send(Caught { target: meta.target().to_string(), location, message: v.text() });
    }
}

/// The event's message, then its other fields as ` key=value`.
#[derive(Default)]
struct Fields {
    message: String,
    rest: String,
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.rest, " {}={value:?}", field.name());
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.rest, " {}={value}", field.name());
        }
    }
}

impl Fields {
    fn text(self) -> String {
        let mut s = self.message + &self.rest;
        if s.len() > MAX_MESSAGE {
            let mut cut = MAX_MESSAGE;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            s.truncate(cut);
            s.push('…');
        }
        s
    }
}

/// The message with what changes between occurrences of the same error taken out: quoted values
/// become `"…"`, numbers, hex ids and UUIDs `#`. Two errors of the same kind have the same sample.
pub fn sample(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let chars: Vec<char> = message.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' || c == '\'' || c == '`' {
            // a quoted value: up to the closing quote on the same line
            if let Some(end) = chars[i + 1..].iter().position(|&d| d == c || d == '\n') {
                if chars[i + 1 + end] == c {
                    out.push(c);
                    out.push('…');
                    out.push(c);
                    i += end + 2;
                    continue;
                }
            }
            out.push(c);
            i += 1;
        } else if c.is_ascii_alphanumeric() {
            // a word: kept, unless it is a number or looks like an id (digits mixed into hex)
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let digits = word.chars().filter(char::is_ascii_digit).count();
            let hexish = word.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            if digits == word.chars().filter(|c| c.is_ascii_alphanumeric()).count() || (digits > 0 && hexish && word.len() >= 8) {
                out.push('#');
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out.chars().take(300).collect()
}

/// What identifies a kind of error.
pub fn fingerprint(c: &Caught) -> String {
    let key = format!("{}\n{}\n{}", c.target, c.location.as_deref().unwrap_or(""), sample(&c.message));
    crate::util::sha256(&key)[..32].to_string()
}

/// Stores the caught errors as they come. Runs for the life of the server.
pub fn spawn_writer(st: &AppState, mut rx: mpsc::Receiver<Caught>) {
    let st = st.clone();
    tokio::spawn(async move {
        while let Some(c) = rx.recv().await {
            if let Err(e) = record(&st, &c).await {
                eprintln!("[ERRLOG] could not store an error ({e}): {}", c.message);
            }
        }
    });
}

/// Adds one occurrence to its kind, and notifies the admins when the kind is new or back after a
/// quiet day (at most once a day per kind).
pub async fn record(st: &AppState, c: &Caught) -> anyhow::Result<()> {
    let fp = fingerprint(c);
    let row: (i32, Option<chrono::DateTime<chrono::Utc>>, Option<chrono::DateTime<chrono::Utc>>, bool) = sqlx::query_as(
        r#"WITH before AS (SELECT last_seen FROM error_log WHERE fingerprint = $1)
           INSERT INTO error_log (fingerprint, target, location, sample, message)
           VALUES ($1, $2, $3, $4, $5)
           ON CONFLICT (fingerprint) DO UPDATE
             SET count = error_log.count + 1, message = EXCLUDED.message, last_seen = now()
           RETURNING id, (SELECT last_seen FROM before), notified_at,
                     notified_at IS NULL OR notified_at < now() - interval '1 day'"#,
    )
    .bind(&fp)
    .bind(&c.target)
    .bind(&c.location)
    .bind(sample(&c.message))
    .bind(&c.message)
    .fetch_one(&st.db)
    .await?;
    let (id, before, _notified, may_notify) = row;
    let quiet_day = before.is_none_or(|b| b < chrono::Utc::now() - chrono::Duration::days(1));
    if quiet_day && may_notify {
        notify_admins(st, id, c).await?;
    }
    Ok(())
}

async fn notify_admins(st: &AppState, id: i32, c: &Caught) -> anyhow::Result<()> {
    let short: String = sample(&c.message).chars().take(140).collect();
    let data = serde_json::json!({ "message": short, "location": c.location });
    let mut tx = st.db.begin().await?;
    sqlx::query("UPDATE error_log SET notified_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query(
        r#"INSERT INTO notifications (user_id, type, reference_id, data)
           SELECT id, 'server_error', $1, $2 FROM "user" WHERE admin = true"#,
    )
    .bind(id)
    .bind(data)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_group_the_same_error() {
        assert_eq!(sample("Failed to load item 4711: timeout"), "Failed to load item #: timeout");
        assert_eq!(sample("Failed to load item 815: timeout"), "Failed to load item #: timeout");
        assert_eq!(sample("user \"alice\" not found"), "user \"…\" not found");
        assert_eq!(sample("file 033cdc57b8931c52d438a5924e497892.webp missing"), "file #.webp missing");
        assert_eq!(sample("session 3f2a9c1e-7b4d-4e21-9a0b-5c6d7e8f9a0b gone"), "session # gone");
        // words stay words, also with digits in them
        assert_eq!(sample("ffmpeg h264 decode failed"), "ffmpeg h264 decode failed");
        assert_eq!(sample("an unclosed \"quote stays"), "an unclosed \"quote stays");
    }

    #[test]
    fn fingerprints_follow_kind_and_place() {
        let c = |m: &str, loc: &str| Caught { target: "f0ckm::media".into(), location: Some(loc.into()), message: m.into() };
        assert_eq!(fingerprint(&c("item 1 failed", "a.rs:1")), fingerprint(&c("item 2 failed", "a.rs:1")));
        assert_ne!(fingerprint(&c("item 1 failed", "a.rs:1")), fingerprint(&c("item 1 failed", "b.rs:9")));
        assert_ne!(fingerprint(&c("item 1 failed", "a.rs:1")), fingerprint(&c("item 1 broke", "a.rs:1")));
    }
}
