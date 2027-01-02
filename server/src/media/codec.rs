//! The codec of videos and songs (`items.codec`, `album_items.codec`: "h264", "vp9", "mp3", ...), for
//! the item's info box. Filled by the same task as the play times ([`super::duration::spawn_filler`]),
//! so it covers every way an item comes in and the items from before. NULL means not read yet, ''
//! unknown (no file here, nothing to read), so a file isn't probed again and again.

use crate::db::{RowExt, Sql};
use crate::proc::{self, Opts};
use crate::sql;
use crate::state::AppState;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// Files probed per round and table.
const BATCH: i64 = 40;

/// The codec of a media file: a video's picture, a song's sound.
pub async fn probe(path: &Path, mime: &str) -> Option<String> {
    let p = path.to_string_lossy().into_owned();
    let out = proc::spawn_with(
        "ffprobe",
        &["-v", "error", "-show_entries", "stream=codec_type,codec_name:stream_disposition=attached_pic", "-of", "json", &p],
        Opts { quiet: true, ignore_exit_code: true, timeout: Duration::from_secs(30), ..Opts::default() },
    )
    .await
    .ok()?;
    pick(&serde_json::from_str(&out.stdout_str()).ok()?, mime)
}

/// From ffprobe's JSON: the first video stream that isn't a cover picture, else (and for songs) the
/// first audio stream.
fn pick(v: &Value, mime: &str) -> Option<String> {
    let first = |kind: &str| {
        let streams = v["streams"].as_array()?;
        let stream = streams.iter().find(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0)?;
        stream["codec_name"].as_str().filter(|n| !n.is_empty() && *n != "unknown").map(|n| n.chars().take(40).collect())
    };
    let video = if mime.starts_with("audio/") { None } else { first("video") };
    video.or_else(|| first("audio"))
}

/// One round over both tables, newest first. True when there is more to do right away.
pub async fn fill(st: &AppState) -> bool {
    let items = fill_table(st, "items", " AND active = true AND is_deleted = false").await;
    let albums = fill_table(st, "album_items", "").await;
    items.max(albums) as i64 >= BATCH
}

async fn fill_table(st: &AppState, table: &str, only: &str) -> usize {
    let mut q = Sql::new("SELECT id, dest, mime FROM ");
    q.push(table).push(" WHERE codec IS NULL AND (mime LIKE 'video/%' OR mime LIKE 'audio/%') AND mime <> 'video/youtube'").push(only);
    q.push(" ORDER BY id DESC LIMIT ").bind(BATCH);
    let rows = match q.fetch_all(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[CODEC] {table}: {e}");
            return 0;
        }
    };
    let dir = st.cfg().paths.b.clone();
    for row in &rows {
        let (id, dest) = (row.i64("id").unwrap_or(0) as i32, row.string("dest"));
        let codec = match super::is_plain_name(&dest) {
            true => probe(&dir.join(&dest), &row.string("mime")).await.unwrap_or_default(),
            false => String::new(),
        };
        // (not when the file was replaced in the meantime)
        let mut q = Sql::new("UPDATE ");
        q.push(table).push(" SET codec = ").bind(codec).push(" WHERE codec IS NULL AND id = ").bind(id).push(" AND dest = ").bind(dest);
        if let Err(e) = q.execute(&st.db).await {
            tracing::warn!("[CODEC] {table} {id}: {e}");
        }
    }
    rows.len()
}

/// A mirrored item's file `dest` is here now: read its codec again if it was unknown without it.
pub async fn file_arrived(st: &AppState, dest: &str) {
    let q = sql!("UPDATE items SET codec = NULL WHERE codec = '' AND dest = ", dest.to_string());
    if let Err(e) = q.execute(&st.db).await {
        tracing::warn!("[CODEC] {dest}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::pick;
    use serde_json::json;

    #[test]
    fn picks_the_stream_that_matters() {
        let s = |kind: &str, name: &str, cover: i32| json!({ "codec_type": kind, "codec_name": name, "disposition": { "attached_pic": cover } });
        let of = |streams: Vec<serde_json::Value>, mime: &str| pick(&json!({ "streams": streams }), mime);
        assert_eq!(of(vec![s("audio", "opus", 0), s("video", "vp9", 0)], "video/webm").as_deref(), Some("vp9"));
        assert_eq!(of(vec![s("video", "mjpeg", 1), s("audio", "mp3", 0)], "audio/mpeg").as_deref(), Some("mp3"), "not the cover");
        assert_eq!(of(vec![s("audio", "aac", 0)], "video/mp4").as_deref(), Some("aac"), "only sound");
        assert_eq!(of(vec![s("video", "unknown", 0)], "video/mp4"), None);
        assert_eq!(pick(&json!({}), "video/mp4"), None);
    }
}
