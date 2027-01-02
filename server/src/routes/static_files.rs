//! Media and asset files (port of src/inc/routes/static.mjs).

use crate::http::files::{not_found, plain_name, safe_join, serve_dir, serve_file};
use crate::http::{Req, Res, Router, reply};
use crate::sql;
use crate::state::AppState;
use axum::response::Response;

pub fn register(r: &mut Router) {
    // Item media and the files in comments: one plain file name, exactly the one the private/rating
    // gates checked (app.rs). Both are named with 48 random hex digits, so no name is in both folders;
    // an item's file comes first.
    r.get(r"^\/media\/", |st: AppState, req: Req| async move {
        match plain_name(req.path.strip_prefix("/media/").unwrap_or("")) {
            Some(name) => {
                if crate::media::is_comment_file(&st.cfg(), &name) {
                    return Ok(serve_file(&req, &st.cfg().paths.c.join(name), None).await);
                }
                // Items mirrored from a remote f0ck: streamed through, or stored on first request (remote.rs)
                if let Some(r) = crate::remote::serve_file(&st, &req, &name).await {
                    return Ok(r);
                }
                Ok(serve_file(&req, &st.cfg().paths.b.join(name), None).await)
            }
            None => Ok(not_found()),
        }
    });
    r.get(r"^\/s\/emojis\/", |st: AppState, req: Req| async move { Ok(serve_dir(&req, &st.cfg().paths.emojis, "/s/emojis/").await) });
    r.get(r"^\/s\/koepfe\/", |st: AppState, req: Req| async move { Ok(serve_dir(&req, &st.cfg().paths.koepfe, "/s/koepfe/").await) });
    // The site's own pictures (/admin/files)
    r.get(r"^\/s\/files\/", |st: AppState, req: Req| async move { Ok(serve_dir(&req, &st.cfg().paths.files, "/s/files/").await) });
    // Uploaded fonts, falling back to the built-in ones (public/s/fonts-builtin)
    r.get(r"^\/s\/fonts\/", |st: AppState, req: Req| async move {
        let cfg = st.cfg();
        let root = crate::fonts::serve_root(&cfg, req.path.strip_prefix("/s/fonts/").unwrap_or(""));
        Ok(serve_dir(&req, &root, "/s/fonts/").await)
    });
    // /s/ruffle/ and /s/ruffle-z0r/ are served from public/s by the /s/ route (npm run vendor installs it)
    r.get(r"^\/s\/", |st: AppState, req: Req| async move { Ok(serve_dir(&req, &st.cfg().paths.s, "/s/").await) });
    r.get(r"^\/t\/(?<file>.+)$", thumb);
    r.get(r"^\/ca\/(?<file>.+)$", cover);
    r.get(r"^\/memes\/", |st: AppState, req: Req| async move { Ok(serve_dir(&req, &st.cfg().paths.memes, "/memes/").await) });
    r.get(r"^\/a\/", |st: AppState, req: Req| async move {
        // Avatars of users mirrored from a remote f0ck (remote.rs)
        if let Some(name) = plain_name(req.path.strip_prefix("/a/").unwrap_or("")) {
            if let Some(r) = crate::remote::serve_avatar(&st, &req, &name).await {
                return Ok(r);
            }
        }
        Ok(serve_dir(&req, &st.cfg().paths.a, "/a/").await)
    });
    r.get(r"^\/robots\.txt$", |st: AppState, _req: Req| async move { public_file(&st, "robots.txt", "text/plain").await });
    r.get(r"^\/manifest\.json$", |st: AppState, req: Req| async move {
        let (cfg, favicon) = (st.cfg(), st.settings.favicon_url());
        let icons = crate::pwa::ensure_icons(&cfg, &favicon).await;
        let mut m = crate::pwa::manifest(&cfg, &favicon, icons.as_ref());
        if let Some(n) = crate::tor_service::Neutral::of(&cfg, &req) {
            m = crate::pwa::neutral(m, &n);
        }
        Ok(reply(200, "application/manifest+json", m.to_string()))
    });
    // The navbar brand font (admin panel → branding), see crate::fonts::brand_css
    r.get(r"^\/brand-font\.css$", |st: AppState, _req: Req| async move {
        let s = st.settings.get();
        let weight = u16::try_from(s.brand_weight).ok().filter(|w| *w > 0);
        let css = crate::fonts::brand_css(&st.cfg(), &s.brand_font, weight);
        Ok(crate::http::with_header(reply(200, "text/css; charset=utf-8", css), "cache-control", "public, max-age=86400"))
    });
    // The f0ckyou frontend's own brand font (admin panel → f0ckYou brand), see crate::fonts::fy_brand_css
    r.get(r"^\/fy-brand-font\.css$", |st: AppState, _req: Req| async move {
        let s = st.settings.get();
        let weight = u16::try_from(s.fy_brand_weight).ok().filter(|w| *w > 0);
        let css = crate::fonts::fy_brand_css(&st.cfg(), &s.fy_brand_font, weight);
        Ok(crate::http::with_header(reply(200, "text/css; charset=utf-8", css), "cache-control", "public, max-age=86400"))
    });
    // A visitor's chosen font as 'CustomUserFont' (#user-font-css in f0ckm and w0bm; settings.js
    // swaps it live), see crate::fonts::user_css.
    r.get(r"^\/user-font\.css$", |st: AppState, req: Req| async move {
        let weight = req.query("w").and_then(|w| w.parse::<u16>().ok());
        let css = crate::fonts::user_css(&st.cfg(), req.query("f").unwrap_or(""), weight);
        // Short: the admin can replace a family's files (font manager)
        Ok(crate::http::with_header(reply(200, "text/css; charset=utf-8", css), "cache-control", "public, max-age=300"))
    });
    r.get(r"^\/sw\.js$", |st: AppState, _req: Req| async move { public_file(&st, "sw.js", "application/javascript").await });
}

async fn public_file(st: &AppState, name: &str, ct: &str) -> Res {
    let p = st.cfg().paths.s.join("..").join(name);
    let body = tokio::fs::read_to_string(p).await?;
    Ok(reply(200, ct, body))
}

fn img_mime(f: &str) -> &'static str {
    if f.ends_with(".webp") {
        "image/webp"
    } else if f.ends_with(".png") {
        "image/png"
    } else if f.ends_with(".gif") {
        "image/gif"
    } else if f.ends_with(".jpg") || f.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        "application/octet-stream"
    }
}

fn not_found_plain() -> Response {
    reply(404, "text/plain", "404 - file not found.")
}

/// The thumbnail or cover art ([`crate::thumbs`]) of an item that isn't live is never public.
async fn is_hidden_media(st: &AppState, file: &str) -> bool {
    let stem = file.strip_suffix(".webp").unwrap_or(file);
    match crate::thumbs::id_of(crate::thumbs::base_of(stem)) {
        Some(id) => crate::hidden_items::is_hidden(st, id).await,
        None => false,
    }
}

/// Cache-Control comes from the middleware (public 1 h, or private for gated/protected files).
async fn image(req: &Req, path: &std::path::Path, file: &str) -> Response {
    serve_file(req, path, Some(img_mime(file))).await
}

/// The file name of a /t/ or /ca/ request, decoded once: the hidden check and the file served
/// use the same name (`%31.webp` is `1.webp` for both).
fn media_file(req: &Req) -> Option<String> {
    plain_name(req.param("file").unwrap_or(""))
}

async fn cover(st: AppState, req: Req) -> Res {
    let Some(file) = media_file(&req) else { return Ok(not_found_plain()) };
    if is_hidden_media(&st, &file).await {
        return Ok(not_found_plain());
    }
    if let Some(r) = crate::remote::serve_cover(&st, &req, &file).await {
        return Ok(r);
    }
    let p = st.cfg().paths.ca.join(&file);
    if p.is_file() { Ok(image(&req, &p, &file).await) } else { Ok(not_found_plain()) }
}

/// Album entries whose thumbnail is being made, or couldn't be: when that was.
type Attempt = std::sync::Arc<tokio::sync::Mutex<Option<std::time::Instant>>>;
static ATTEMPTS: once_cell::sync::Lazy<dashmap::DashMap<String, Attempt>> = once_cell::sync::Lazy::new(dashmap::DashMap::new);
/// A file that gave no thumbnail isn't tried again for this long.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(3600);

/// The thumbnail `<base>.webp` of an album entry, made from its file `src` if it isn't there. One run
/// per file however many visitors ask for it, and a file that can't be read isn't tried on every view.
async fn album_thumb(dir: &std::path::Path, base: &str, src: &std::path::Path, mime: &str) -> Option<std::path::PathBuf> {
    let there = async |p: &std::path::Path| tokio::fs::metadata(p).await.is_ok_and(|m| m.len() > 0);
    let dest = dir.join(format!("{base}.webp"));
    if there(&dest).await {
        return Some(dest);
    }
    if !there(src).await {
        return None;
    }
    let attempt = ATTEMPTS.entry(base.to_string()).or_default().clone();
    let mut failed = attempt.lock().await;
    if there(&dest).await {
        return Some(dest);
    }
    if failed.is_some_and(|t| t.elapsed() < RETRY_AFTER) {
        return None;
    }
    // Under another name until it's complete: a half written one would be served. Always the same
    // name, so a run cut off (the visitor left) leaves nothing that piles up.
    let tmp = dir.join(format!("{base}.tmp.webp"));
    let (s, d) = (src.to_string_lossy().into_owned(), tmp.to_string_lossy().into_owned());
    let opts = || crate::proc::Opts { timeout: std::time::Duration::from_secs(60), quiet: true, ..Default::default() };
    if mime.starts_with("image/") {
        let first = format!("{s}[0]");
        let _ = crate::proc::spawn_with("magick", &[&first, "-resize", "256x256^", "-gravity", "center", "-crop", "256x256+0+0", "+repage", &d], opts()).await;
    } else if mime.starts_with("video/") && crate::proc::spawn_with("ffmpegthumbnailer", &["-i", &s, "-s", "256", "-o", &d], opts()).await.is_err() {
        let vf = "scale=256:256:force_original_aspect_ratio=increase,crop=256:256";
        let _ = crate::proc::spawn_with("ffmpeg", &["-y", "-ss", "00:00:01", "-i", &s, "-vframes", "1", "-vf", vf, &d], opts()).await;
    }
    if there(&tmp).await && crate::media::move_file(&tmp, &dest).await.is_ok() {
        ATTEMPTS.remove(base);
        return Some(dest);
    }
    let _ = tokio::fs::remove_file(&tmp).await;
    *failed = Some(std::time::Instant::now());
    None
}

/// `<base>_blur.webp` of an album entry, made from its thumbnail (like
/// `queue::gen_blurred_thumbnail` for an item's own).
async fn album_blur(dir: &std::path::Path, base: &str, thumb: &std::path::Path) -> Option<std::path::PathBuf> {
    let dest = dir.join(format!("{base}_blur.webp"));
    if tokio::fs::metadata(&dest).await.is_ok_and(|m| m.len() > 0) {
        return Some(dest);
    }
    // (a name of its own per run: two visitors at once each make one, the last stays)
    let tmp = dir.join(format!("{base}_blur.{}.tmp.webp", crate::util::random_hex(6)));
    let (s, d) = (thumb.to_string_lossy(), tmp.to_string_lossy());
    let opts = crate::proc::Opts { timeout: std::time::Duration::from_secs(60), quiet: true, ..Default::default() };
    let made = crate::proc::spawn_with("magick", &[&s, "-blur", "0x48", &d], opts).await.is_ok() && crate::media::move_file(&tmp, &dest).await.is_ok();
    if !made {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    made.then_some(dest)
}

async fn thumb(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let Some(file) = media_file(&req) else { return Ok(not_found_plain()) };
    if is_hidden_media(&st, &file).await {
        return Ok(not_found_plain());
    }
    if let Some(r) = crate::remote::serve_thumb(&st, &req, &file).await {
        return Ok(r);
    }
    let path = cfg.paths.t.join(&file);
    if path.is_file() {
        return Ok(image(&req, &path, &file).await);
    }
    // A preview that isn't there yet is made now
    if file.ends_with("_pre.webp") || file.ends_with("_pre_blur.webp") {
        let id = crate::thumbs::id_of(crate::thumbs::base_of(file.trim_end_matches(".webp")));
        let made = match id {
            Some(id) => crate::media::preview::ensure(&st, id).await && path.is_file(),
            None => false,
        };
        return Ok(if made { image(&req, &path, &file).await } else { not_found_plain() });
    }
    // The whole picture of a board's thread is missing: the square one
    if let Some(stem) = file.strip_suffix("_board.webp") {
        let square = cfg.paths.t.join(format!("{stem}.webp"));
        return Ok(if square.is_file() { image(&req, &square, "x.webp").await } else { not_found_plain() });
    }

    // Album entries: generate the thumbnail on demand, or fall back to the album's own.
    let base = {
        static EXT: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"\.[^.]+$").unwrap());
        let b = EXT.replace(&file, "").into_owned();
        b.strip_suffix("_blur").map(str::to_string).unwrap_or(b)
    };
    if base.contains('/') || base.contains("..") {
        return Ok(not_found_plain());
    }
    let like = format!("{}.%", crate::util::escape_like(&base));
    let sub = sql!("SELECT id, item_id, dest, mime FROM album_items WHERE dest LIKE ", like, " LIMIT 1").fetch_optional(&st.db).await;
    if let Ok(Some(sub)) = sub {
        use crate::db::RowExt;
        if let Some(src) = safe_join(&cfg.paths.b, &sub.string("dest")) {
            if let Some(made) = album_thumb(&cfg.paths.t, &base, &src, &sub.string("mime")).await {
                if !file.ends_with("_blur.webp") {
                    return Ok(image(&req, &made, "x.webp").await);
                }
                // never the sharp one for a blurred address
                return Ok(match album_blur(&cfg.paths.t, &base, &made).await {
                    Some(blurred) => image(&req, &blurred, "x.webp").await,
                    None => not_found_plain(),
                });
            }
        }
        if file.ends_with("_blur.webp") {
            return Ok(not_found_plain());
        }
        let parent = cfg.paths.t.join(crate::thumbs::file(sub.i64("item_id").unwrap_or(0)));
        if tokio::fs::metadata(&parent).await.map(|m| m.len() > 0).unwrap_or(false) {
            return Ok(image(&req, &parent, "x.webp").await);
        }
    }
    Ok(not_found_plain())
}
