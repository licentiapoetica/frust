//! Small previews of the whole picture (`t/<name>_pre.webp`, blurred `t/<name>_pre_blur.webp`,
//! [`crate::thumbs`]): what skipping through the items shows until the real file is there (f0ck-core.js
//! f0ckSkim). Unlike the thumbnail they aren't cut to a square, so the file replaces them in place.
//!
//! Made with the thumbnail ([`super::queue::gen_thumbnail`]); one that is missing (older and mirrored
//! items) is made when somebody asks for it ([`ensure`]) or by `f0ckm previews`.

use crate::config::Config;
use crate::db::RowExt;
use crate::media::{TempPath, queue};
use crate::proc;
use crate::sql;
use crate::state::AppState;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The longer side, in pixels
const SIDE: u32 = 640;
const QUALITY: &str = "45";
/// A file that gave no preview isn't tried again for this long.
const RETRY_AFTER: Duration = Duration::from_secs(600);

/// Kinds that have a preview.
pub fn has_one(mime: &str) -> bool {
    mime.starts_with("image/") || (mime.starts_with("video/") && mime != "video/youtube")
}

async fn there(p: &Path) -> bool {
    tokio::fs::metadata(p).await.is_ok_and(|m| m.len() > 0)
}

fn opts() -> proc::Opts {
    proc::Opts { timeout: Duration::from_secs(60), quiet: true, ..Default::default() }
}

/// Is it (nearly) black? A video that fades in says nothing with its first frame.
async fn dark(p: &str) -> bool {
    let out = proc::spawn_with("magick", &[p, "-colorspace", "Gray", "-format", "%[fx:mean]", "info:"], opts()).await;
    out.is_ok_and(|o| o.stdout_str().trim().parse::<f64>().is_ok_and(|m| m < 0.05))
}

/// Write both previews of item `id`, made from `source`, into `t_dir`; the old ones go in any case.
pub async fn make(cfg: &Config, source: &Path, mime: &str, t_dir: &Path, id: i64) -> bool {
    let (sharp, blurred) = (t_dir.join(crate::thumbs::preview_file(id)), t_dir.join(crate::thumbs::preview_blur_file(id)));
    for old in [&sharp, &blurred] {
        let _ = tokio::fs::remove_file(old).await;
    }
    if !has_one(mime) || !there(source).await {
        return false;
    }
    // Under other names until they are complete: a half written one would be served
    let tmp = |what: &str| TempPath::new(cfg.paths.tmp.join(format!("{}.{what}.webp", queue::genuuid())));
    let (new, new_blurred) = (tmp("pre"), tmp("preblur"));
    let _ = tokio::fs::create_dir_all(&cfg.paths.tmp).await;
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let (src, out) = (s(source), s(&new.path));
    if mime.starts_with("image/") && mime != "image/avif" {
        let (first, size) = (format!("{src}[0]"), format!("{SIDE}x{SIDE}>"));
        let _ = proc::spawn_with("magick", &[&first, "-auto-orient", "-resize", &size, "-strip", "-quality", QUALITY, &out], opts()).await;
    } else {
        // A video starts with its first frame, so that is the one it goes over into
        let vf = format!("scale='min({SIDE},iw)':'min({SIDE},ih)':force_original_aspect_ratio=decrease");
        let frame = async |at: Option<f64>| {
            let at = at.map(crate::util::js_num);
            let mut args = vec!["-y"];
            args.extend(at.iter().flat_map(|t| ["-ss", t.as_str()]));
            args.extend(["-i", &src, "-frames:v", "1", "-vf", &vf, "-c:v", "libwebp", "-quality", QUALITY, &out]);
            let _ = tokio::fs::remove_file(&new.path).await;
            let _ = proc::spawn_with("ffmpeg", &args, opts()).await;
            if !there(&new.path).await { None } else { Some(!dark(&out).await) }
        };
        // Some(false): a frame, but a dark one
        if frame(None).await == Some(false) {
            let length = if mime.starts_with("video/") { queue::probe_duration(source).await } else { None };
            let mut later = None;
            for part in [0.2, 0.5] {
                if let (true, Some(d)) = (later != Some(true), length) {
                    later = frame(Some(d * part)).await.or(later);
                }
            }
            match later {
                Some(true) => {}
                // dark all the way: that is what it looks like
                Some(false) => _ = frame(None).await,
                // only its beginning is here: the thumbnail shows more
                None => return false,
            }
        }
    }
    if !there(&new.path).await || proc::spawn_with("magick", &[&out, "-blur", "0x48", &s(&new_blurred.path)], opts()).await.is_err() {
        return false;
    }
    // The blurred one first: where the sharp one is, the other is too
    for (from, to) in [(&new_blurred, &blurred), (&new, &sharp)] {
        if crate::media::move_file(&from.path, to).await.is_err() {
            return false;
        }
        crate::media::make_public(to).await;
    }
    true
}

type Attempt = Arc<tokio::sync::Mutex<Option<Instant>>>;
static ATTEMPTS: once_cell::sync::Lazy<dashmap::DashMap<i64, Attempt>> = once_cell::sync::Lazy::new(dashmap::DashMap::new);
/// Files being fetched from the remote at once.
static FETCHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);

/// The previews of a live item, made now if they aren't there. One run per item however many ask, and
/// it goes on when the visitor has left.
pub async fn ensure(st: &AppState, id: i64) -> bool {
    let t = &st.cfg().paths.t;
    let files = [t.join(crate::thumbs::preview_file(id)), t.join(crate::thumbs::preview_blur_file(id))];
    let both = async move || there(&files[0]).await && there(&files[1]).await;
    if both().await {
        return true;
    }
    let st = st.clone();
    let run = tokio::spawn(async move {
        let attempt = ATTEMPTS.entry(id).or_default().clone();
        let mut failed = attempt.lock().await;
        if both().await {
            return true;
        }
        if failed.is_some_and(|t| t.elapsed() < RETRY_AFTER) {
            return false;
        }
        let made = from_item(&st, id).await.unwrap_or_else(|e| {
            tracing::warn!("[PREVIEW] item {id}: {e:#}");
            false
        });
        if made {
            ATTEMPTS.remove(&id);
        } else {
            *failed = Some(Instant::now());
        }
        made
    });
    run.await.unwrap_or(false)
}

async fn from_item(st: &AppState, id: i64) -> anyhow::Result<bool> {
    let q = sql!("SELECT dest, mime, width FROM items WHERE active AND NOT is_deleted AND id = ", id as i32);
    let Some(r) = q.fetch_optional(&st.db).await? else { return Ok(false) };
    let (dest, mime) = (r.string("dest"), r.string("mime"));
    if !has_one(&mime) || !crate::media::is_plain_name(&dest) {
        return Ok(false);
    }
    let cfg = st.cfg();
    let local = cfg.paths.b.join(&dest);
    let fetched;
    let source = if there(&local).await {
        &local
    } else {
        let _turn = FETCHES.acquire().await?;
        match crate::remote::file_for_preview(st, id, &mime).await? {
            Some(f) => fetched = f,
            None => return Ok(false),
        }
        &fetched.path
    };
    if r.i64("width").unwrap_or(0) <= 0 {
        if let Some((w, h)) = queue::dimensions(source, &mime).await {
            let q = sql!("UPDATE items SET width = ", w, ", height = ", h, " WHERE id = ", id as i32, " AND dest = ", dest, " AND coalesce(width, 0) = 0");
            q.execute(&st.db).await?;
        }
    }
    Ok(make(&cfg, source, &mime, &cfg.paths.t, id).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumbs::{file, preview_blur_file, preview_file};

    /// Needs ffmpeg and ImageMagick (skipped without).
    #[tokio::test]
    async fn previews_in_every_variant() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let (st, p) = (&t.st, t.st.cfg().paths.clone());
        let b = |f: &str| p.b.join(f).to_string_lossy().into_owned();
        let run = async |cmd: &str, args: &[&str]| proc::spawn_with(cmd, args, opts()).await.is_ok();
        let fade = ["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc=size=800x400:rate=10", "-t", "4", "-vf", "fade=in:0:10", "-pix_fmt", "yuv420p"];
        if !run("magick", &["-size", "1600x700", "plasma:red-blue", &b("edge13.jpg")]).await
            || !run("magick", &[&b("edge13.jpg"), "-resize", "300x200!", &b("edge2.jpg")]).await
            || !run("ffmpeg", &[&fade[..], &["-c:v", "libvpx", &b("edge1.mp4").replace(".mp4", ".webm")]].concat()).await
        {
            eprintln!("skipped: no ffmpeg / magick");
            return;
        }
        std::fs::rename(b("edge1.webm"), b("edge1.mp4")).unwrap();
        std::fs::write(b("edge6.mp4"), "no video").unwrap();
        let url = |f: String| format!("/t/{f}");
        let size = async |id: i64| queue::dimensions(&p.t.join(preview_file(id)), "image/webp").await;

        // Asked for, it is made: the whole picture, never larger than it is; the size comes along
        sql!("UPDATE items SET width = NULL, height = NULL WHERE id IN (2, 13)").execute(&st.db).await.unwrap();
        assert_eq!(t.get(&url(preview_file(2)), None).await.status, 200);
        assert_eq!(size(2).await, Some((300, 200)));
        let near: serde_json::Value = serde_json::from_str(&t.get("/ajax/near/2", None).await.body).unwrap();
        let own = near["near"].as_array().unwrap().iter().find(|e| e["id"] == 2).unwrap().clone();
        assert!(own["preview"].as_str().unwrap().starts_with(&format!("{}?v=", url(preview_file(2)))) && own["made"] == true, "{own}");
        assert_eq!((own["w"].as_i64(), own["h"].as_i64()), (Some(300), Some(200)), "{own}");

        // NSFW: the blurred one for everybody, the sharp one for those who may see the thumbnail
        queue::gen_thumbnail(&st.cfg(), "edge13.jpg", "image/jpeg", 13, "", false, 128).await;
        assert_eq!(size(13).await, Some((640, 280)));
        let (sharp, blurred) = (std::fs::read(p.t.join(preview_file(13))).unwrap(), std::fs::read(p.t.join(preview_blur_file(13))).unwrap());
        assert!(sharp != blurred && blurred.len() < sharp.len());
        let bob = format!("session={}", t.login(11).await);
        for who in [None, Some(bob.as_str())] {
            let thumb = t.get(&url(file(13)), who).await.status;
            assert_eq!(t.get(&url(preview_file(13)), who).await.status, thumb, "{who:?}");
            assert_eq!(t.get(&url(preview_blur_file(13)), who).await.status, 200, "{who:?}");
        }
        assert_ne!(t.get(&url(preview_file(13)), None).await.status, 200, "sharp NSFW for a guest");

        // A video that fades in: not the black first frame. A broken one has none
        assert_eq!(t.get(&url(preview_file(1)), None).await.status, 200);
        assert!(!dark(&p.t.join(preview_file(1)).to_string_lossy()).await);
        assert!(!ensure(st, 6).await && !p.t.join(preview_file(6)).exists());
        // one that is dark from beginning to end looks like that
        let black = ["-y", "-v", "error", "-f", "lavfi", "-i", "color=black:size=320x180:rate=10", "-t", "2", "-c:v", "libvpx", "-f", "webm"];
        assert!(run("ffmpeg", &[&black[..], &[&b("edge0.mp4")]].concat()).await && ensure(st, 0).await);

        // Private: closed like its thumbnail
        for f in [preview_file(6), preview_blur_file(6)] {
            assert_ne!(t.get(&url(f), None).await.status, 200);
        }

        // The trash takes them along and gives them back; a deleted item gets no new ones
        sql!("UPDATE items SET active = false, is_deleted = true WHERE id = 2").execute(&st.db).await.unwrap();
        crate::media::delete::trash_item(st, 2, "edge2.jpg").await.unwrap();
        for f in [preview_file(2), preview_blur_file(2)] {
            assert!(!p.t.join(&f).exists() && p.deleted.join("t").join(&f).exists());
            assert_eq!(t.get(&url(f), None).await.status, 404);
        }
        sql!("UPDATE items SET active = true, is_deleted = false WHERE id = 2").execute(&st.db).await.unwrap();
        crate::media::delete::publish_item(st, 2, "edge2.jpg").await.unwrap();
        assert_eq!(t.get(&url(preview_file(2)), None).await.status, 200);

        // An upload waiting for approval has its previews in the queue, not in public
        std::fs::copy(b("edge13.jpg"), p.pending.join("b").join("wait.jpg")).unwrap();
        queue::gen_thumbnail(&st.cfg(), "wait.jpg", "image/jpeg", 4000, "", true, 128).await;
        for f in [preview_file(4000), preview_blur_file(4000)] {
            assert!(p.pending.join("t").join(&f).exists() && !p.t.join(&f).exists());
        }

        // Another file: the old picture's previews don't stay
        queue::gen_thumbnail(&st.cfg(), "gone.mp3", "audio/mpeg", 2, "", false, 128).await;
        assert!(!p.t.join(preview_file(2)).exists() && !p.t.join(preview_blur_file(2)).exists());
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }
}
