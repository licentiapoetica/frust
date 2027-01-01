//! The mirror's other direction: tags added here go to the remote (`remote.push_tags`), new uploads
//! too (`remote.push_uploads`). Everything is sent with the login of config.yaml, so the remote shows
//! that account as tagger and uploader, whoever it was here.
//!
//! * `remote_tags` remembers per mirrored item which tags the remote had. A tag here without a row
//!   there is new here; a row without its tag was removed here; a row the remote doesn't confirm any
//!   more was removed there ([`merge_tags`]). Tags that stay here only have `there = false`.
//! * [`round`] sends what is new: right when something is added ([`wake`]), and once a minute. What was added while sending was off (or by
//!   someone whose tags aren't sent) is marked as staying here, so switching it on publishes nothing old.
//! * Removing a tag here takes it off the remote only when it was sent from here and is still ours
//!   there. Any other tag of the remote's comes back with the next look.
//! * Uploads: public ones with a file, not albums, expiring ones or threads on boards. The remote
//!   answers a file it already has with that item's id.

use super::*;
use crate::db::Row;
use reqwest::{Method, StatusCode};

/// Items whose tags are sent per round, and files.
const TAG_ITEMS: i64 = 60;
const FILES: i64 = 5;
/// A file that couldn't be sent is tried again this often, later each time.
const TRIES: i32 = 8;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(900);
/// The longest tag the remote takes, in bytes.
const TAG_MAX: usize = 70;
/// Since when uploads are sent: `<whose>|<remote>|<unix seconds>`.
const SINCE: &str = "remote_push_since";
/// Without being woken, a round comes this often (retries, and changes that sent no live event).
const EVERY: Duration = Duration::from_secs(60);
/// Between being woken and the round: an upload's or several tags' other rows get in too.
const SETTLE: Duration = Duration::from_secs(1);
/// One process sends at a time.
const LOCK: i64 = 0x7265_6d70;

/// Whose tags or uploads are sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    Nobody,
    Admins,
    Everyone,
}

impl Whose {
    pub fn of(v: Option<i64>) -> Whose {
        match v {
            Some(1) => Whose::Admins,
            Some(2) => Whose::Everyone,
            _ => Whose::Nobody,
        }
    }

    fn sends(self, admin: bool) -> bool {
        self == Whose::Everyone || (self == Whose::Admins && admin)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Sent {
    pub tags: usize,
    pub untagged: usize,
    pub files: usize,
}

fn is_rating(normalized: &str) -> bool {
    matches!(normalized, "sfw" | "nsfw" | "nsfl")
}

/// The remote's tags of an item merged into the ones here; whether anything changed here.
/// `uploader` is the tagger of tags that come without one.
pub(super) async fn merge_tags(st: &AppState, rc: &RemoteCfg, item: i64, uploader: i64, tags: &[Value], users: &mut Users) -> Result<bool> {
    let known = sql!(
        "SELECT COALESCE(a.name, r.tag) AS name, a.tag, a.tag_id, a.name IS NOT NULL AS here, r.there IS TRUE AS there, r.sent IS TRUE AS sent
         FROM (SELECT a.tag_id, t.tag, COALESCE(t.normalized, '') AS name FROM tags_assign a JOIN tags t ON t.id = a.tag_id WHERE a.item_id = ",
        item as i32,
        ") a FULL JOIN (SELECT tag, there, sent FROM remote_tags WHERE item_id = ",
        item as i32,
        ") r ON r.tag = a.name"
    )
    .fetch_all(&st.db)
    .await?;
    // Rated here: that rating stays (and is sent, when it may be)
    let rated_here = known.iter().any(|r| r.bool("here") && !r.bool("there") && is_rating(&r.string("name")));

    // The rating comes twice: as a pseudo tag (id -1 sfw, -2 nsfw, no tagger) and, when someone
    // rated it, as the real sfw/nsfw tag with its tagger.
    struct Theirs {
        /// as in `tags.normalized`
        name: String,
        tag: String,
        tagger: Option<String>,
    }
    let mut wanted: Vec<Theirs> = Vec::new();
    for t in tags {
        let tag = t["tag"].as_str().unwrap_or("").trim();
        if tag.is_empty() {
            continue;
        }
        let name = match t["normalized"].as_str().unwrap_or(tag) {
            r @ ("sfw" | "nsfw") => r.to_string(),
            _ if t["id"].as_i64().unwrap_or(0) < 0 => continue,
            _ => match known.iter().find(|r| r.str("tag") == Some(tag)) {
                Some(r) => r.string("name"),
                // The database's own: util::slugify only keeps ASCII
                None => sql!("SELECT slugify(", clip(tag, 255), ")").fetch_scalar::<String, _>(&st.db).await?.unwrap_or_default(),
            },
        };
        let tagger = t["user"].as_str().filter(|u| !u.is_empty()).map(str::to_string);
        match wanted.iter_mut().find(|w| w.name == name) {
            Some(w) if tagger.is_some() => w.tagger = tagger,
            Some(_) => {}
            None => wanted.push(Theirs { name, tag: clip(tag, 255), tagger }),
        }
    }

    let mut changed = false;
    for r in known.iter().filter(|r| r.bool("there") && !wanted.iter().any(|w| w.name == r.string("name"))) {
        if let Some(tag_id) = r.i64("tag_id") {
            changed |= sql!("DELETE FROM tags_assign WHERE item_id = ", item as i32, " AND tag_id = ", tag_id as i32).execute(&st.db).await? > 0;
        }
        forget(st, item, &r.string("name")).await?;
    }
    for w in wanted {
        let row = known.iter().find(|r| r.string("name") == w.name);
        let is = |k: &str| row.is_some_and(|r| r.bool(k));
        if is("here") {
            if !is("there") {
                mark(st, item, &w.name, true, false).await?;
            }
            continue;
        }
        let rating = is_rating(&w.name);
        if rated_here && rating {
            continue;
        }
        // Removed here after it was sent from here: `round` takes it off the remote
        if is("there") && is("sent") && rc.push_tags != Whose::Nobody {
            continue;
        }
        let tag_id = match w.name.as_str() {
            "sfw" => 1,
            "nsfw" => 2,
            _ => match ensure_any_tag(st, &w.tag).await? {
                Some(id) => id,
                None => continue,
            },
        };
        let by = match w.tagger {
            Some(u) => {
                let (uid, _) = users.get(st, None, &u).await?;
                users.avatar_from_profile(st, rc, uid, &u).await?;
                uid
            }
            None if uploader > 0 => uploader,
            None => users.get(st, Some(REDACTED), REDACTED).await?.0,
        };
        // First the memory: a tag without it counts as new here
        mark(st, item, &w.name, true, false).await?;
        assign_tag(st, item, tag_id, by).await?;
        changed = true;
    }
    Ok(changed)
}

async fn forget(st: &AppState, item: i64, name: &str) -> Result<()> {
    sql!("DELETE FROM remote_tags WHERE item_id = ", item as i32, " AND tag = ", name).execute(&st.db).await?;
    Ok(())
}

/// Remember a tag of a mirrored item by its `tags.normalized`: its row in `tags` goes away with the
/// last item that has it. (`sent` is only ever set, not taken back.)
async fn mark(st: &AppState, item: i64, name: &str, there: bool, sent: bool) -> Result<()> {
    sql!(
        "INSERT INTO remote_tags (item_id, tag, there, sent) VALUES (",
        item as i32,
        ", ",
        name,
        ", ",
        there,
        ", ",
        sent,
        ") ON CONFLICT (item_id, tag) DO UPDATE SET there = EXCLUDED.there, sent = remote_tags.sent OR EXCLUDED.sent"
    )
    .execute(&st.db)
    .await?;
    Ok(())
}

/// Fresh tags to the open pages of an item.
pub(super) async fn announce_tags(st: &AppState, item: i64) {
    match crate::util::get_tags(st, item, None, None).await {
        Ok(tags) => crate::social::helpers::notify(st, "tags", &json!({ "item_id": item, "fresh": true, "tags": tags })).await,
        Err(e) => tracing::error!("[REMOTE] tags of item {item}: {e:#}"),
    }
}

/// The local id of an item's uploader (0: none).
pub(super) async fn uploader_of(st: &AppState, item: i64) -> Result<i64> {
    let id = sql!(r#"SELECT u.id FROM items i JOIN "user" u ON u."user" = i.username WHERE i.id = "#, item as i32).fetch_scalar::<i32, _>(&st.db).await?;
    Ok(id.unwrap_or(0) as i64)
}

static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Something may be new to send: a tag, an upload, the settings (called for their live events).
pub fn wake() {
    WAKE.notify_one();
}

/// Sends while the server runs. Also with sending off: what is added meanwhile is marked as staying here.
pub(super) async fn run(st: AppState) {
    loop {
        let mut again = false;
        if let Some(rc) = settings(&st.cfg()) {
            match round(&st, &rc).await {
                Ok(s) if s != Sent::default() => {
                    // (a round takes a few files and items, there can be more)
                    again = true;
                    tracing::info!("[REMOTE] sent to {}: {} file(s), {} tag(s), {} tag(s) removed", rc.base, s.files, s.tags, s.untagged);
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("[REMOTE] sending to {} failed, tried again: {e:#}", rc.base),
            }
        }
        if !again {
            let _ = tokio::time::timeout(EVERY, WAKE.notified()).await;
        }
        tokio::time::sleep(SETTLE).await;
    }
}

/// Send what is new here: uploads, then tags.
pub async fn round(st: &AppState, rc: &RemoteCfg) -> Result<Sent> {
    // Before any waiting: what is uploaded right after switching it on counts
    let since = since(st, rc).await?;
    let _busy = BUSY.lock().await;
    let mut lock = st.db.begin().await?;
    if sql!("SELECT pg_try_advisory_xact_lock(", LOCK, ")").fetch_scalar::<bool, _>(&mut *lock).await? != Some(true) {
        return Ok(Sent::default());
    }
    let mut sent = Sent::default();
    let files = match since {
        Some(s) => send_files(st, rc, s, &mut sent).await,
        None => Ok(()),
    };
    let tags = send_tags(st, rc, &mut sent).await;
    lock.commit().await?;
    files.and(tags).map(|()| sent)
}

// ── Tags ────────────────────────────────────────────────────────────────────

/// Whether the remote can have this tag: it keeps letters and digits only, and knows no NSFL.
fn sendable(tag: &str, normalized: &str) -> bool {
    tag.len() <= TAG_MAX && tag.chars().any(char::is_alphanumeric) && normalized != "nsfl"
}

/// Mirrored items' tags that are new here (of one item, or all).
async fn new_here(st: &AppState, rc: &RemoteCfg, item: Option<i64>) -> Result<Vec<Row>> {
    let mut q = sql!(
        r#"SELECT a.item_id, r.remote_id, t.tag, COALESCE(t.normalized, '') AS name, u.admin IS TRUE AS admin
           FROM remote_items r JOIN tags_assign a ON a.item_id = r.item_id JOIN tags t ON t.id = a.tag_id LEFT JOIN "user" u ON u.id = a.user_id
           WHERE r.gone_at IS NULL AND NOT EXISTS (SELECT 1 FROM remote_tags m WHERE m.item_id = a.item_id AND m.tag = COALESCE(t.normalized, '')) AND r.source = "#,
        rc.base.clone()
    );
    if let Some(i) = item {
        q.push(" AND a.item_id = ").bind(i as i32);
    }
    q.push(" ORDER BY a.item_id DESC, a.tag_id");
    q.fetch_all(&st.db).await
}

async fn send_tags(st: &AppState, rc: &RemoteCfg, sent: &mut Sent) -> Result<()> {
    let mut items: Vec<(i64, i64)> = Vec::new();
    for r in new_here(st, rc, None).await? {
        let (item, rid) = (r.i64("item_id").unwrap_or(0), r.i64("remote_id").unwrap_or(0));
        if !rc.push_tags.sends(r.bool("admin")) || !sendable(&r.string("tag"), &r.string("name")) {
            mark(st, item, &r.string("name"), false, false).await?;
        } else if !items.contains(&(item, rid)) && items.len() < TAG_ITEMS as usize {
            items.push((item, rid));
        }
    }
    if rc.push_tags == Whose::Nobody {
        return Ok(());
    }
    // Sent from here, removed here
    let removed = sql!(
        "SELECT m.item_id, m.tag, r.remote_id FROM remote_tags m JOIN remote_items r ON r.item_id = m.item_id
         JOIN items i ON i.id = m.item_id
         WHERE m.there AND m.sent AND i.active AND r.gone_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM tags_assign a JOIN tags t ON t.id = a.tag_id WHERE a.item_id = m.item_id AND t.normalized = m.tag) AND r.source = ",
        rc.base.clone(),
        " ORDER BY m.item_id DESC LIMIT ",
        TAG_ITEMS
    )
    .fetch_all(&st.db)
    .await?;
    for r in &removed {
        let key = (r.i64("item_id").unwrap_or(0), r.i64("remote_id").unwrap_or(0));
        if !items.contains(&key) {
            items.push(key);
        }
    }
    if items.is_empty() {
        return Ok(());
    }

    let me = call(rc, "/api/v3/auth/me", None).await?["user"].as_str().unwrap_or("").to_string();
    let mut users = Users::new(rc);
    for chunk in items.chunks(BULK_MAX - 1) {
        let there = newest_there(rc).await?;
        let found = ask(rc, chunk.iter().map(|(_, rid)| *rid).collect(), there, true).await?;
        for (item, rid) in chunk {
            // Gone there: the next look hides it here
            let Some(entry) = found.get(rid) else { continue };
            let tags = entry["tags"].as_array().cloned().unwrap_or_default();
            for r in removed.iter().filter(|r| r.i64("item_id") == Some(*item)) {
                let name = r.string("tag");
                // By its id there (a name like "1337" would be read as one), and only while it is ours
                let ours = tags.iter().find(|t| same_tag(t, &name) && !me.is_empty() && t["user"].as_str() == Some(me.as_str()));
                if let Some(tid) = ours.and_then(|t| t["id"].as_i64()).filter(|i| *i > 0) {
                    let (status, v) = send(rc, Method::DELETE, &format!("/api/v3/item/{rid}/tags/{tid}"), None).await?;
                    check_refusal(status, &v, &format!("removing the tag {name:?} of #{rid}"))?;
                    if status.is_success() {
                        sent.untagged += 1;
                    }
                }
                // (still there, but not ours: the next look brings it back)
                forget(st, *item, &name).await?;
            }
            // `tags` is from before the removals: merged by the next look
            if removed.iter().any(|r| r.i64("item_id") == Some(*item)) {
                sent.tags += send_new(st, rc, *item, *rid, rc.push_tags).await?;
                continue;
            }
            let changed = merge_tags(st, rc, *item, uploader_of(st, *item).await?, &tags, &mut users).await?;
            sent.tags += send_new(st, rc, *item, *rid, rc.push_tags).await?;
            if changed {
                announce_tags(st, *item).await;
            }
        }
    }
    Ok(())
}

/// Whether the remote's tag entry is the tag `name` (it compares letters and digits only).
fn same_tag(entry: &Value, name: &str) -> bool {
    let plain = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    entry["tag"].as_str().is_some_and(|t| plain(t) == plain(name))
}

/// Send one item's new tags; how many.
async fn send_new(st: &AppState, rc: &RemoteCfg, item: i64, rid: i64, whose: Whose) -> Result<usize> {
    let mut n = 0;
    for r in new_here(st, rc, Some(item)).await? {
        let (tag, name) = (r.string("tag"), r.string("name"));
        if !whose.sends(r.bool("admin")) || !sendable(&tag, &name) {
            mark(st, item, &name, false, false).await?;
            continue;
        }
        let (status, v) = send(rc, Method::POST, &format!("/api/v3/item/{rid}/tags"), Some(&json!({ "tagname": tag }))).await?;
        check_refusal(status, &v, &format!("the tag {tag:?} for #{rid}"))?;
        mark(st, item, &name, status.is_success(), status.is_success()).await?;
        n += status.is_success() as usize;
    }
    Ok(n)
}

/// An answer that says no for good is logged (Ok); anything else that isn't a success is an error,
/// and tried again in the next round.
fn check_refusal(status: StatusCode, v: &Value, what: &str) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    if refused(status) {
        tracing::warn!("[REMOTE] {what}: refused, HTTP {status} {}", api_msg(v));
        return Ok(());
    }
    bail!("{what}: HTTP {status} {}", api_msg(v))
}

fn refused(status: StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 404 | 405 | 409 | 410 | 413 | 415 | 422)
}

// ── Uploads ─────────────────────────────────────────────────────────────────

/// Since when uploads are sent; None: they aren't. Starts anew when the setting or the remote changes.
async fn since(st: &AppState, rc: &RemoteCfg) -> Result<Option<i64>> {
    if rc.push_uploads == Whose::Nobody {
        sql!("DELETE FROM site_settings WHERE key = ", SINCE).execute(&st.db).await?;
        return Ok(None);
    }
    let prefix = format!("{:?}|{}|", rc.push_uploads, rc.base);
    let now = sql!("SELECT value FROM site_settings WHERE key = ", SINCE).fetch_scalar::<String, _>(&st.db).await?;
    if let Some(s) = now.as_deref().and_then(|v| v.strip_prefix(&prefix)).and_then(|s| s.parse().ok()) {
        return Ok(Some(s));
    }
    let s = crate::util::now_secs();
    sql!("INSERT INTO site_settings (key, value) VALUES (", SINCE, ", ", format!("{prefix}{s}"), ") ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .execute(&st.db)
        .await?;
    Ok(Some(s))
}

async fn send_files(st: &AppState, rc: &RemoteCfg, since: i64, sent: &mut Sent) -> Result<()> {
    let mut q = sql!(
        r#"SELECT i.id, i.dest, i.mime, COALESCE(p.tries, 0) AS tries,
                  (SELECT CASE WHEN bool_or(t.normalized IN ('nsfw', 'nsfl')) THEN 2 WHEN bool_or(t.normalized = 'sfw') THEN 1 ELSE 0 END
                   FROM tags_assign a JOIN tags t ON t.id = a.tag_id WHERE a.item_id = i.id) AS rating
           FROM items i LEFT JOIN "user" u ON u."user" = i.username LEFT JOIN remote_uploads p ON p.item_id = i.id
           WHERE i.active AND i.is_deleted IS NOT TRUE AND i.is_purged IS NOT TRUE AND i.visibility = 0 AND i.is_album IS NOT TRUE
             AND i.expires_at IS NULL AND i.burn_after_read IS NOT TRUE AND i.mime ~ '^(video|image|audio)/' AND i.mime <> 'video/youtube'
             AND NOT EXISTS (SELECT 1 FROM remote_items r WHERE r.item_id = i.id)
             AND NOT EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = i.id)
             AND (p.item_id IS NULL OR p.next_try <= "#,
        crate::util::now_secs(),
        ") AND i.stamp >= ",
        since
    );
    if rc.push_uploads == Whose::Admins {
        q.push(" AND u.admin");
    }
    q.push(" ORDER BY i.id LIMIT ").bind(FILES);
    for r in q.fetch_all(&st.db).await? {
        let id = r.i64("id").unwrap_or(0);
        // None: done, or refused for good
        let (retry, note) = match send_file(st, rc, &r).await {
            Ok(Ok(rid)) => {
                sent.files += 1;
                tracing::info!("[REMOTE] item {id} uploaded to {} as #{rid}", rc.base);
                continue;
            }
            Ok(Err(why)) => (false, why),
            Err(e) => (true, format!("{e:#}")),
        };
        let tries = r.i64("tries").unwrap_or(0) as i32 + 1;
        let next = (retry && tries < TRIES).then(|| crate::util::now_secs() + (60 << tries));
        tracing::warn!("[REMOTE] item {id} not uploaded to {}{}: {note}", rc.base, if next.is_some() { ", tried again later" } else { "" });
        sql!(
            "INSERT INTO remote_uploads (item_id, tries, next_try, note) VALUES (",
            id as i32,
            ", ",
            tries,
            ", ",
            next,
            ", ",
            clip(&note, 500),
            ") ON CONFLICT (item_id) DO UPDATE SET tries = EXCLUDED.tries, next_try = EXCLUDED.next_try, note = EXCLUDED.note"
        )
        .execute(&st.db)
        .await?;
    }
    Ok(())
}

/// Upload one item and link it to its remote one (the id there). The inner error is a no for good.
async fn send_file(st: &AppState, rc: &RemoteCfg, r: &Row) -> Result<Result<i64, String>> {
    let (id, dest, mime) = (r.i64("id").unwrap_or(0), r.string("dest"), r.string("mime"));
    let path = st.cfg().paths.b.join(&dest);
    if !crate::media::is_plain_name(&dest) || !path.is_file() {
        return Ok(Err("its file isn't here".into()));
    }
    // Checks the login, which the upload below can't repeat
    call(rc, "/api/v3/auth/me", None).await?;
    let file = tokio::fs::File::open(&path).await?;
    let len = file.metadata().await?.len();
    let part = reqwest::multipart::Part::stream_with_length(reqwest::Body::from(file), len).file_name(dest).mime_str(&mime)?;
    // The tags follow one by one (a list there is split at commas)
    let form = reqwest::multipart::Form::new().text("mode_tag", r.i64("rating").unwrap_or(0).to_string()).part("file", part);
    let url = format!("{}/api/v3/upload/file", rc.base);
    let resp = client().post(&url).bearer_auth(token(rc, false).await?).timeout(UPLOAD_TIMEOUT).multipart(form).send().await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if refused(status) {
        return Ok(Err(format!("refused, HTTP {status} {}", api_msg(&v))));
    }
    let Some(rid) = v["id"].as_i64().filter(|i| *i > 0 && status.is_success()) else { bail!("HTTP {status} {}", api_msg(&v)) };

    // A file it already had: that item can be deleted there, or mirrored here
    let found = ask(rc, vec![rid], newest_there(rc).await?, true).await?;
    let Some(entry) = found.get(&rid) else { return Ok(Err(format!("the remote had this file as #{rid} and deleted it"))) };
    let linked = sql!(
        "INSERT INTO remote_items (item_id, source, remote_id, remote_dest, synced_at, uploaded) VALUES (",
        id as i32,
        ", ",
        rc.base.clone(),
        ", ",
        rid as i32,
        ", ",
        clip(entry["item"]["dest"].as_str().unwrap_or(""), 255),
        ", ",
        crate::util::now_secs(),
        ", true) ON CONFLICT DO NOTHING"
    )
    .execute(&st.db)
    .await?;
    if linked == 0 {
        return Ok(Err(format!("the remote already has this file as #{rid}, which is mirrored here")));
    }
    sql!("DELETE FROM remote_uploads WHERE item_id = ", id as i32).execute(&st.db).await?;
    // The rating went along with the file (and a file it already had keeps its own there)
    sql!(
        "INSERT INTO remote_tags (item_id, tag, there, sent) SELECT a.item_id, t.normalized, false, false FROM tags_assign a JOIN tags t ON t.id = a.tag_id
         WHERE t.normalized IN ('sfw', 'nsfw', 'nsfl') AND a.item_id = ",
        id as i32,
        " ON CONFLICT DO NOTHING"
    )
    .execute(&st.db)
    .await?;
    let tags = entry["tags"].as_array().cloned().unwrap_or_default();
    let changed = merge_tags(st, rc, id, uploader_of(st, id).await?, &tags, &mut Users::new(rc)).await?;
    // The tags it was uploaded with belong to it, whatever `remote.push_tags` says
    if let Err(e) = send_new(st, rc, id, rid, Whose::Everyone).await {
        tracing::warn!("[REMOTE] tags of item {id} (#{rid} there): {e:#}");
    }
    if changed {
        announce_tags(st, id).await;
    }
    Ok(Ok(rid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::extract::{Path as P, State};
    use std::collections::BTreeMap;

    /// An item on the made-up remote: rating (1 SFW, 2 NSFW), tags with their tagger.
    #[derive(Default, Clone)]
    struct There {
        mode: i64,
        tags: Vec<(String, String)>,
    }

    #[derive(Clone, Default)]
    struct Fake {
        items: Arc<Mutex<BTreeMap<i64, There>>>,
        files: Arc<Mutex<Vec<String>>>,
        /// uploads are refused
        full: Arc<std::sync::atomic::AtomicBool>,
    }

    const ME: &str = "mirror";
    /// A tag's id there
    fn tid(name: &str) -> i64 {
        100 + name.bytes().map(i64::from).sum::<i64>()
    }

    impl Fake {
        fn tags(&self, id: i64) -> Vec<String> {
            let mut t: Vec<String> = self.items.lock().unwrap()[&id].tags.iter().map(|(n, by)| format!("{n}/{by}")).collect();
            t.sort();
            t
        }
        fn entry(&self, id: i64) -> Option<Value> {
            let items = self.items.lock().unwrap();
            let i = items.get(&id)?;
            let mut tags: Vec<Value> = i.tags.iter().map(|(n, by)| json!({ "id": tid(n), "tag": n, "normalized": n, "user": by })).collect();
            if i.mode > 0 {
                let name = if i.mode == 1 { "sfw" } else { "nsfw" };
                tags.insert(0, json!({ "id": -i.mode, "tag": name, "normalized": name, "user": null }));
            }
            Some(json!({ "item": { "id": id, "login": "x", "dest": format!("{id}.png") }, "tags": tags }))
        }
        fn edit(&self, id: i64, f: impl FnOnce(&mut There)) {
            f(self.items.lock().unwrap().entry(id).or_default());
        }
    }

    async fn fake() -> (Fake, String) {
        let f = Fake::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        use axum::routing::{delete, get, post};
        let app = axum::Router::new()
            .route("/api/v3/auth/me", get(async || Json(json!({ "user": ME }))))
            .route(
                "/api/v3/feed",
                get(async |State(f): State<Fake>| Json(json!({ "items": f.items.lock().unwrap().keys().map(|i| json!({ "id": i })).collect::<Vec<_>>() }))),
            )
            .route(
                "/api/v3/items/bulk",
                post(async |State(f): State<Fake>, Json(b): Json<Value>| {
                    let ids = b["ids"].as_array().unwrap().iter().filter_map(Value::as_i64);
                    Json(json!({ "items": ids.filter_map(|i| f.entry(i)).collect::<Vec<_>>() }))
                }),
            )
            .route(
                "/api/v3/item/{id}/tags",
                post(async |State(f): State<Fake>, P(id): P<i64>, Json(b): Json<Value>| {
                    let name = b["tagname"].as_str().unwrap().to_string();
                    f.edit(id, |i| match name.as_str() {
                        "sfw" => i.mode = 1,
                        "nsfw" => i.mode = 2,
                        _ => i.tags.push((name, ME.into())),
                    });
                    Json(json!({}))
                }),
            )
            .route(
                "/api/v3/item/{id}/tags/{tag}",
                delete(async |State(f): State<Fake>, P((id, tag)): P<(i64, i64)>| {
                    f.edit(id, |i| i.tags.retain(|(n, _)| tid(n) != tag));
                    Json(json!({}))
                }),
            )
            .route(
                "/api/v3/upload/file",
                post(async |State(f): State<Fake>, b: axum::body::Bytes| {
                    if f.full.load(std::sync::atomic::Ordering::SeqCst) {
                        return (StatusCode::BAD_REQUEST, Json(json!({ "msg": "file too large" })));
                    }
                    let b = String::from_utf8_lossy(&b).into_owned();
                    let id = f.items.lock().unwrap().keys().max().unwrap() + 1;
                    let mode = if b.contains("name=\"mode_tag\"\r\n\r\n2") { 2 } else { 1 };
                    f.edit(id, |i| i.mode = mode);
                    f.files.lock().unwrap().push(b);
                    (StatusCode::OK, Json(json!({ "id": id })))
                }),
            )
            .with_state(f.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (f, base)
    }

    #[tokio::test]
    async fn both_directions() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let st = &t.st;
        let (f, base) = fake().await;
        let mut cfg = (*st.cfg()).clone();
        cfg.raw["remote"] = json!({ "enabled": true, "url": base, "token": "t" });
        let off = settings(&cfg).expect("remote settings");
        assert_eq!((off.push_tags, off.push_uploads), (Whose::Nobody, Whose::Nobody));
        st.cfg.store(Arc::new(cfg));
        let with = |tags, uploads| RemoteCfg { push_tags: tags, push_uploads: uploads, ..off.clone() };
        let everyone = with(Whose::Everyone, Whose::Nobody);
        let sent = |files, tags, untagged| Sent { files, tags, untagged };

        // Item 2 is 102 there
        sql!("DELETE FROM tags_assign WHERE item_id IN (2, 3)").execute(&st.db).await.unwrap();
        sql!("INSERT INTO remote_items (item_id, source, remote_id, remote_dest) VALUES (2, ", base.clone(), ", 102, 'x.png')").execute(&st.db).await.unwrap();
        let tag = async |item: i64, name: &str, by: i64| assign_tag(st, item, ensure_any_tag(st, name).await.unwrap().unwrap(), by).await.unwrap();
        let untag = async |item: i32, name: &str| {
            sql!("DELETE FROM tags_assign WHERE item_id = ", item, " AND tag_id = (SELECT id FROM tags WHERE tag = ", name, ")").execute(&st.db).await.unwrap()
        };
        let here = async |item: i32| {
            sql!("SELECT t.tag FROM tags_assign a JOIN tags t ON t.id = a.tag_id WHERE a.item_id = ", item, " ORDER BY t.tag")
                .fetch_scalar_list::<String, _>(&st.db)
                .await
                .unwrap()
        };
        let look = async |rc: &RemoteCfg| compare(st, rc, &mirrored(st, rc, None, None).await.unwrap(), true).await.unwrap().retagged;

        // From there: tags added and removed later arrive
        f.edit(102, |i| *i = There { mode: 1, tags: vec![("old".into(), "ann".into()), ("keep".into(), "ann".into())] });
        assert_eq!(look(&off).await, 1);
        assert_eq!(here(2).await, ["keep", "old", "sfw"]);
        f.edit(102, |i| i.tags = vec![("keep".into(), "ann".into()), ("late".into(), "ben".into())]);
        assert_eq!(look(&off).await, 1);
        assert_eq!(look(&off).await, 0);
        assert_eq!(here(2).await, ["keep", "late", "sfw"]);

        // Names our database spells its own way are one tag, not a new one in every look
        f.edit(102, |i| i.tags.extend([("Müll".into(), "ann".into()), ("猫".into(), "ann".into())]));
        tag(2, "mull", 10).await;
        assert_eq!((look(&off).await, look(&off).await), (1, 0));
        assert_eq!(here(2).await, ["keep", "late", "mull", "sfw", "猫"]);
        f.edit(102, |i| i.tags.truncate(2));
        assert_eq!((look(&off).await, look(&off).await), (1, 0));
        assert_eq!(here(2).await, ["keep", "late", "sfw"]);

        // Added here with sending off: stays here, also through a look and after switching it on
        tag(2, "private joke", 10).await;
        assert_eq!(round(st, &off).await.unwrap(), sent(0, 0, 0));
        assert_eq!(look(&off).await, 0);
        assert_eq!(round(st, &everyone).await.unwrap(), sent(0, 0, 0));
        assert_eq!(here(2).await, ["keep", "late", "private joke", "sfw"]);
        assert_eq!(f.tags(102), ["keep/ann", "late/ben"]);

        // Sent: everyone's, then only the admins'
        tag(2, "from here", 10).await;
        assert_eq!(round(st, &everyone).await.unwrap(), sent(0, 1, 0));
        assert_eq!(round(st, &everyone).await.unwrap(), sent(0, 0, 0));
        tag(2, "bobs", 11).await;
        tag(2, "roots", 12).await;
        assert_eq!(round(st, &with(Whose::Admins, Whose::Nobody)).await.unwrap(), sent(0, 1, 0));
        assert_eq!(f.tags(102), ["from here/mirror", "keep/ann", "late/ben", "roots/mirror"]);
        assert_eq!(look(&everyone).await, 0);
        // What is there already isn't sent (that would make us its tagger)
        f.edit(102, |i| i.tags.push(("twice".into(), "ann".into())));
        tag(2, "twice", 10).await;
        assert_eq!(round(st, &everyone).await.unwrap(), sent(0, 0, 0));
        assert!(f.tags(102).contains(&"twice/ann".to_string()));

        // Removed here: gone there when it came from here, back here when it didn't
        untag(2, "from here").await;
        untag(2, "keep").await;
        assert_eq!(look(&everyone).await, 1);
        assert_eq!(here(2).await, ["bobs", "keep", "late", "private joke", "roots", "sfw", "twice"]);
        assert_eq!(round(st, &everyone).await.unwrap(), sent(0, 0, 1));
        assert_eq!(f.tags(102), ["keep/ann", "late/ben", "roots/mirror", "twice/ann"]);

        // Rated anew here
        sql!("UPDATE tags_assign SET tag_id = 2 WHERE tag_id = 1 AND item_id = 2").execute(&st.db).await.unwrap();
        assert_eq!(look(&everyone).await, 0);
        assert_eq!(round(st, &everyone).await.unwrap(), sent(0, 1, 0));
        assert_eq!(f.items.lock().unwrap()[&102].mode, 2);
        look(&everyone).await;
        assert_eq!(here(2).await.iter().filter(|t| t.ends_with("sfw")).collect::<Vec<_>>(), ["nsfw"]);

        // Uploads: none of those from before
        let all = with(Whose::Nobody, Whose::Everyone);
        let now = crate::util::now_secs();
        sql!("UPDATE items SET stamp = ", now - 100).execute(&st.db).await.unwrap();
        assert_eq!(round(st, &all).await.unwrap(), sent(0, 0, 0));
        // 3 is new, 6 is new but private; the file isn't there yet, then the remote refuses, then takes it
        sql!("UPDATE items SET stamp = ", now + 100, " WHERE id IN (3, 6)").execute(&st.db).await.unwrap();
        let dest = sql!("SELECT dest FROM items WHERE id = 3").fetch_scalar::<String, _>(&st.db).await.unwrap().unwrap();
        std::fs::write(st.cfg().paths.b.join(&dest), "THE FILE").unwrap();
        tag(3, "nsfw", 10).await;
        tag(3, "with it", 10).await;
        f.full.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(round(st, &all).await.unwrap(), sent(0, 0, 0));
        assert_eq!(round(st, &with(Whose::Nobody, Whose::Admins)).await.unwrap(), sent(0, 0, 0));
        f.full.store(false, std::sync::atomic::Ordering::SeqCst);
        // refused for good: not tried again
        assert_eq!(round(st, &all).await.unwrap(), sent(0, 0, 0));
        assert!(f.files.lock().unwrap().is_empty());
        sql!("DELETE FROM remote_uploads").execute(&st.db).await.unwrap();
        sql!("UPDATE items SET stamp = ", now + 200, " WHERE id IN (3, 6)").execute(&st.db).await.unwrap();
        assert_eq!(round(st, &all).await.unwrap(), sent(1, 0, 0));
        assert_eq!(round(st, &all).await.unwrap(), sent(0, 0, 0));
        let files = f.files.lock().unwrap().clone();
        assert!(files.len() == 1 && files[0].contains("THE FILE"));
        assert_eq!(f.items.lock().unwrap()[&103].mode, 2);
        assert_eq!(f.tags(103), ["with it/mirror"]);
        assert_eq!(here(3).await, ["nsfw", "with it"]);
        // It isn't mirrored back as a second item, and a purge of the mirror keeps it
        let count = async || sql!("SELECT count(*) FROM items WHERE id IN (2, 3)").fetch_scalar::<i64, _>(&st.db).await.unwrap().unwrap();
        assert_eq!(sql!("SELECT remote_id::bigint FROM remote_items WHERE uploaded AND item_id = 3").fetch_scalar::<i64, _>(&st.db).await.unwrap(), Some(103));
        assert_eq!(count().await, 2);

        // While the server runs: the live event of a new tag sends it right away
        let mut cfg = (*st.cfg()).clone();
        cfg.raw["remote"]["push_tags"] = json!(2);
        st.cfg.store(Arc::new(cfg));
        let server = tokio::spawn(run(st.clone()));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        tag(2, "right away", 10).await;
        wake();
        let mut waited = 0;
        while !f.tags(102).contains(&"right away/mirror".to_string()) {
            assert!(waited < 50, "not sent within 5 seconds");
            waited += 1;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        server.abort();

        purge(st, &base).await.unwrap();
        assert_eq!(count().await, 1);
        assert!(st.cfg().paths.b.join(&dest).exists());
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
