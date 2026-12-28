//! MIME decisions for uploads: content detection (libmagic via `file`, like the old code), the
//! allowed list from config, archive classification and quick magic-byte sniffing.

use crate::config::Config;
use std::path::Path;

/// Content-based MIME type (`file --mime-type -b <path>`). The path is always one of our own
/// temp files; `--` keeps it from ever being read as an option.
pub async fn detect(path: &Path) -> anyhow::Result<String> {
    let p = path.to_string_lossy();
    let out = crate::proc::spawn("file", &["--mime-type", "-b", "--", &p]).await?;
    Ok(out.stdout_str().trim().to_string())
}

/// The most pixels a picture may have, and all frames of an animation together.
const MAX_PIXELS: u64 = 100_000_000;
/// The same for ffmpeg: `-max_pixels` before `-i` makes it refuse a bigger picture (cover art).
pub const MAX_PIXELS_ARG: &str = "100000000";
const MAX_ANIMATION_PIXELS: u64 = 4_000_000_000;

pub const TOO_MANY_PIXELS: &str = "This picture is too large (100 megapixels at most).";

/// Whether a picture would unpack to more than the server takes on: a few kilobytes can hold
/// gigabytes of pixels. Reads the sizes in the file's headers only. Ask it before ImageMagick or
/// ffmpeg get the file.
pub async fn too_many_pixels(path: &Path, mime: &str) -> bool {
    let Some(kind) = mime.strip_prefix("image/").filter(|k| !k.contains("svg")) else { return false };
    let coder = match kind {
        "png" | "jpeg" | "gif" | "webp" | "avif" | "heic" | "tiff" | "bmp" => format!("{kind}:"),
        _ => String::new(),
    };
    let file = format!("{coder}{}", path.to_string_lossy());
    let opts = crate::proc::Opts { quiet: true, ignore_exit_code: true, timeout: std::time::Duration::from_secs(20), ..Default::default() };
    match crate::proc::spawn_with("magick", &["identify", "-ping", "-format", "%w %h %W %H\n", &file], opts).await {
        // past the upload policy's own limit there is an error instead of a size
        Ok(o) => exceeds(&o.stdout_str()) || o.stderr.contains("exceeds limit") || o.stderr.contains("exhausted"),
        // no answer in time: not one to unpack either
        Err(_) => true,
    }
}

/// `identify`'s lines (frame width, height, canvas width, height) against the limits.
fn exceeds(lines: &str) -> bool {
    let mut all = 0u64;
    for l in lines.lines() {
        let n: Vec<u64> = l.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        let [w, h, cw, ch] = n[..] else { continue };
        let pixels = w.saturating_mul(h).max(cw.saturating_mul(ch));
        all = all.saturating_add(pixels);
        if pixels > MAX_PIXELS || all > MAX_ANIMATION_PIXELS {
            return true;
        }
    }
    false
}

/// MIME types uploads may have: `cfg.mimes` filtered by `cfg.allowedMimes` categories
/// (`image` matches `image/*`, `image/png` matches exactly). No `allowedMimes` → all of `cfg.mimes`.
/// The types of a switched-on kind (PDF, archives, Flash) are always in ([`implied_types`]).
pub fn allowed_mimes(cfg: &Config) -> Vec<String> {
    let mimes: Vec<String> = cfg.mimes().keys().cloned().collect();
    let mut out = allowed_from(&mimes, cfg.get("allowedMimes").as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_lowercase)).collect()));
    for (m, _) in implied_types(cfg) {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

pub const PDF_TYPES: &[(&str, &str)] = &[("application/pdf", "pdf")];
pub const FLASH_TYPES: &[(&str, &str)] = &[("application/x-shockwave-flash", "swf"), ("application/vnd.adobe.flash.movie", "swf")];
pub const ARCHIVE_TYPES: &[(&str, &str)] = &[
    ("application/zip", "zip"),
    ("application/x-zip-compressed", "zip"),
    ("application/x-rar-compressed", "rar"),
    ("application/vnd.rar", "rar"),
    ("application/x-rar", "rar"),
    ("application/rar", "rar"),
    ("application/x-rar-archive", "rar"),
    ("application/x-7z-compressed", "7z"),
    ("application/x-tar", "tar"),
    ("application/gzip", "gz"),
    ("application/x-bzip2", "bz2"),
    ("application/x-xz", "xz"),
];

/// The media types a switched-on kind of upload brings along (`enable_pdf`, `websrv.enable_archive`,
/// `websrv.enable_swf`, set in the admin panel): accepted even when config.yaml's `allowedMimes`
/// (or `mimes`) doesn't list them, so switching a kind on is enough. Archives: the archive types
/// config.yaml's `mimes` lists (an admin can keep it to zip), or all of [`ARCHIVE_TYPES`] when it
/// lists none. Switched off, they're refused by the upload checks as before.
pub fn implied_types(cfg: &Config) -> Vec<(String, String)> {
    let own = |t: &[(&str, &str)]| t.iter().map(|(m, e)| (m.to_string(), e.to_string())).collect::<Vec<_>>();
    let mut out = Vec::new();
    if cfg.truthy("enable_pdf") {
        out.extend(own(PDF_TYPES));
    }
    if cfg.truthy("websrv.enable_archive") {
        // config.yaml's own archive types (application/*, not Flash or PDF), else the standard ones
        let listed: Vec<(String, String)> = cfg
            .get("mimes")
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .filter(|(k, e)| k.starts_with("application/") && e != "swf" && e != "pdf")
                    .collect()
            })
            .unwrap_or_default();
        out.extend(if listed.is_empty() { own(ARCHIVE_TYPES) } else { listed });
    }
    if cfg.truthy("websrv.enable_swf") {
        out.extend(own(FLASH_TYPES));
    }
    out
}

/// The usual pictures, videos and audio files and the extension they are stored with (as the setting
/// `mimes` has them by default).
const MEDIA_TYPES: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/gif", "gif"),
    ("image/jpg", "jpg"),
    ("image/jpeg", "jpeg"),
    ("image/webp", "webp"),
    ("video/webm", "webm"),
    ("video/mp4", "mp4"),
    ("video/quicktime", "mp4"),
    ("video/x-m4v", "mp4"),
    ("video/x-matroska", "mkv"),
    ("video/mpeg", "mp4"),
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/ogg", "ogg"),
    ("audio/opus", "opus"),
    ("audio/flac", "flac"),
    ("audio/x-flac", "flac"),
    ("audio/mp4", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/aac", "m4a"),
];

/// The types of a kind (`image`, `video`, `audio`, `flash`, `pdf`) for a board that asks for it,
/// whatever the site's uploads take: those the uploads take, else those the site knows (`mimes`), else
/// the usual ones. Flash and PDF only when they are switched on for the site.
pub fn kind_types(cfg: &Config, kind: &str) -> Vec<String> {
    let allowed = allowed_mimes(cfg);
    match kind {
        "flash" if cfg.truthy("websrv.enable_swf") => return allowed.into_iter().filter(|m| is_flash(m)).collect(),
        "pdf" if cfg.truthy("enable_pdf") => return allowed.into_iter().filter(|m| m == "application/pdf").collect(),
        "image" | "video" | "audio" => {}
        _ => return vec![],
    }
    let of = |all: Vec<String>| allowed_from(&all, Some(vec![kind.to_string()]));
    [allowed, cfg.mimes().keys().cloned().collect(), MEDIA_TYPES.iter().map(|(m, _)| m.to_string()).collect()]
        .into_iter()
        .map(of)
        .find(|t| !t.is_empty())
        .unwrap_or_default()
}

pub fn allowed_from(mimes: &[String], cats: Option<Vec<String>>) -> Vec<String> {
    match cats {
        None => mimes.to_vec(),
        Some(cats) => mimes.iter().filter(|m| cats.iter().any(|c| if c.contains('/') { *m == c } else { m.starts_with(&format!("{c}/")) })).cloned().collect(),
    }
}

/// Any `application/*` in `cfg.mimes` that isn't swf or pdf counts as an archive.
pub fn is_archive_mime(cfg: &Config, mime: &str) -> bool {
    mime.starts_with("application/") && cfg.mimes().get(mime).and_then(|e| e.as_str()).map(|e| e != "swf" && e != "pdf").unwrap_or(false)
}

pub fn is_flash(mime: &str) -> bool {
    mime == "application/x-shockwave-flash" || mime == "application/vnd.adobe.flash.movie"
}

/// What the upload forms list as accepted files: the allowed MIME types as the extensions people
/// pick (not `cfg.mimes`' stored extension: a .mov is stored as mp4), grouped by kind in the order
/// video, image, audio, flash, pdf, archive. Flash and archives only with `websrv.enable_swf` /
/// `websrv.enable_archive` on, PDF only when `pdf` (the admin setting), like the upload form's checks.
pub fn upload_types(cfg: &Config, pdf: bool) -> Vec<(&'static str, Vec<String>)> {
    let swf = cfg.truthy("websrv.enable_swf");
    let archive = cfg.truthy("websrv.enable_archive");
    let mut groups: Vec<(&'static str, Vec<String>)> = ["video", "image", "audio", "flash", "pdf", "archive"].into_iter().map(|k| (k, Vec::new())).collect();
    for m in allowed_mimes(cfg) {
        let kind = if is_flash(&m) {
            if !swf {
                continue;
            }
            "flash"
        } else if m == "application/pdf" {
            if !pdf {
                continue;
            }
            "pdf"
        } else if is_archive_mime(cfg, &m) {
            if !archive {
                continue;
            }
            "archive"
        } else {
            match m.split('/').next() {
                Some("video") => "video",
                Some("image") => "image",
                Some("audio") => "audio",
                _ => continue,
            }
        };
        let picked: Vec<String> = match m.as_str() {
            "image/jpeg" | "image/jpg" => vec!["jpg".into(), "jpeg".into()],
            "video/quicktime" => vec!["mov".into()],
            "video/x-m4v" => vec!["m4v".into()],
            "video/mpeg" => vec!["mpg".into(), "mpeg".into()],
            "audio/mpeg" | "audio/mp3" => vec!["mp3".into()],
            "audio/aac" => vec!["aac".into()],
            _ => ext_for(cfg, &m).into_iter().collect(),
        };
        let group = &mut groups.iter_mut().find(|(k, _)| *k == kind).expect("known kind").1;
        for e in picked {
            if !group.contains(&e) {
                group.push(e);
            }
        }
    }
    groups.retain(|(_, exts)| !exts.is_empty());
    groups
}

/// `file --mime-type` results that get re-encoded to MP4 (transcode.mjs).
pub fn needs_transcode(mime: &str) -> bool {
    mime == "video/mpeg"
}

/// The extension of a type the site doesn't know (a board may take it all the same: [`kind_types`]).
pub fn usual_ext(mime: &str) -> &'static str {
    MEDIA_TYPES.iter().find(|(m, _)| *m == mime).map_or("bin", |(_, e)| e)
}

/// Extension for a MIME type from `cfg.mimes`.
pub fn ext_for(cfg: &Config, mime: &str) -> Option<String> {
    cfg.mimes().get(mime).and_then(|e| e.as_str()).map(str::to_string)
}

/// Two-part extensions of compressed tar archives.
const TAR_EXTS: [&str; 3] = ["tar.gz", "tar.bz2", "tar.xz"];

/// The extension to store a file under: [`ext_for`], except that a compressed tar keeps its full
/// `.tar.gz` / `.tar.bz2` / `.tar.xz`. Decided from the content, so it works on every upload route.
pub async fn stored_ext(cfg: &Config, path: &Path, mime: &str) -> Option<String> {
    let ext = ext_for(cfg, mime)?;
    let wrapped = match mime {
        "application/gzip" => Some(("zcat", TAR_EXTS[0])),
        "application/x-bzip2" => Some(("bzcat", TAR_EXTS[1])),
        "application/x-xz" => Some(("xzcat", TAR_EXTS[2])),
        _ => None,
    };
    if let Some((tool, tar_ext)) = wrapped {
        if holds_tar(path, tool).await {
            return Some(tar_ext.to_string());
        }
    }
    Some(ext)
}

/// Does the compressed file start with a tar header? Only the first block is decompressed: the
/// tool is killed when `child` drops, so a decompression bomb costs nothing.
async fn holds_tar(path: &Path, tool: &str) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(file) = tokio::fs::File::open(path).await else { return false };
    let Ok(mut child) = tokio::process::Command::new(tool)
        .stdin(file.into_std().await)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return false;
    };
    let Some(mut out) = child.stdout.take() else { return false };
    let mut block = [0u8; 512];
    let read = tokio::time::timeout(std::time::Duration::from_secs(10), out.read_exact(&mut block)).await;
    matches!(read, Ok(Ok(_))) && block[257..262] == *b"ustar"
}

/// A stored file name without its extension, two-part tar extensions included.
pub fn file_stem(name: &str) -> &str {
    TAR_EXTS.iter().find_map(|e| name.strip_suffix(e)?.strip_suffix('.')).unwrap_or_else(|| name.rsplit_once('.').map_or(name, |(stem, _)| stem))
}

/// Image detection from the first bytes (meta_extract_handler): JPEG, PNG, WebP, GIF, TIFF.
pub fn sniff_image(magic: &[u8]) -> bool {
    let b = |i: usize| magic.get(i).copied();
    let jpeg = b(0) == Some(0xFF) && b(1) == Some(0xD8);
    let png = b(0) == Some(0x89) && b(1) == Some(0x50);
    let webp = b(8) == Some(0x57) && b(9) == Some(0x45) && b(10) == Some(0x42) && b(11) == Some(0x50);
    let gif = b(0) == Some(0x47) && b(1) == Some(0x49);
    let tiff = (b(0) == Some(0x49) && b(1) == Some(0x49)) || (b(0) == Some(0x4D) && b(1) == Some(0x4D));
    jpeg || png || webp || gif || tiff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_a_board_asks_for() {
        let cfg = |y: &str| crate::media::test_cfg(y);
        let png = "mimes: { image/png: png, image/gif: gif, video/mp4: mp4 }\n";
        assert_eq!(kind_types(&cfg(&format!("{png}allowedMimes: [image/png]\n")), "image"), ["image/png"], "the uploads' own choice stays");
        let mut known = kind_types(&cfg(&format!("{png}allowedMimes: [video]\n")), "image");
        known.sort();
        assert_eq!(known, ["image/gif", "image/png"]);
        let video = cfg("mimes: { video/mp4: mp4 }\nallowedMimes: [video]\n");
        assert!(kind_types(&video, "image").contains(&"image/webp".to_string()) && kind_types(&video, "audio").contains(&"audio/mpeg".to_string()));
        assert!(kind_types(&video, "flash").is_empty() && kind_types(&video, "pdf").is_empty(), "switched off");
        let on = cfg("mimes: { video/mp4: mp4 }\nallowedMimes: [video]\nenable_pdf: true\nwebsrv: { enable_swf: true }\n");
        assert_eq!(kind_types(&on, "pdf"), ["application/pdf"]);
        assert_eq!(kind_types(&on, "flash").len(), 2);
    }

    #[test]
    fn pixel_limits() {
        assert!(!exceeds("9984 9984 9984 9984\n") && exceeds("30016 30016 30016 30016\n"));
        assert!(exceeds("1 1 60000 60000\n"), "a small frame on a huge canvas");
        assert!(!exceeds(&"800 600 800 600\n".repeat(1000)) && exceeds(&"3000 3000 3000 3000\n".repeat(1200)));
        assert!(!exceeds("") && !exceeds("nonsense\n"));
    }

    /// 110 KB that unpack to 900 megapixels.
    #[tokio::test]
    async fn a_picture_bomb_is_seen_from_its_header() {
        if std::process::Command::new("magick").arg("-version").output().is_err() {
            return;
        }
        let chunk = |kind: &[u8], data: &[u8]| {
            let mut crc = !0u32;
            for b in kind.iter().chain(data) {
                crc ^= u32::from(*b);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
                }
            }
            [&(data.len() as u32).to_be_bytes()[..], kind, data, &(!crc).to_be_bytes()].concat()
        };
        for (side, too_many) in [(30_000u32, true), (64, false)] {
            let head = [&side.to_be_bytes()[..], &side.to_be_bytes(), &[1, 0, 0, 0, 0]].concat();
            let png = [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"IHDR", &head), chunk(b"IDAT", &[0x78, 0x9c, 3, 0, 0, 0, 0, 1]), chunk(b"IEND", b"")].concat();
            let p = std::env::temp_dir().join(format!("f0ckm-px-{}", crate::util::random_hex(6)));
            std::fs::write(&p, png).unwrap();
            assert_eq!(too_many_pixels(&p, "image/png").await, too_many, "{side}");
            let _ = std::fs::remove_file(&p);
        }
        assert!(!too_many_pixels(Path::new("/nonexistent"), "video/mp4").await);
    }

    /// Switching PDF, archives or Flash on is enough: their media types come along, even when
    /// config.yaml lists none of them; switched off they aren't there. Archive types config.yaml
    /// lists are kept to (zip only stays zip only).
    #[test]
    fn switched_on_kinds_bring_their_types() {
        let base = "mimes: { image/png: png }\nallowedMimes: [image]\n";
        let off = crate::media::test_cfg(base);
        assert_eq!(allowed_mimes(&off), ["image/png"]);
        assert!(!is_archive_mime(&off, "application/zip"));
        let on = crate::media::test_cfg(&format!("{base}enable_pdf: true\nwebsrv: {{ enable_archive: true, enable_swf: true }}\n"));
        let allowed = allowed_mimes(&on);
        for m in ["image/png", "application/pdf", "application/zip", "application/x-7z-compressed", "application/x-shockwave-flash"] {
            assert!(allowed.iter().any(|a| a == m), "{m} in {allowed:?}");
        }
        assert!(is_archive_mime(&on, "application/zip"), "an archive, with its extension");
        assert_eq!(on.mimes().get("application/pdf"), Some(&serde_json::json!("pdf")));
        let kinds: Vec<&str> = upload_types(&on, true).into_iter().map(|(k, _)| k).collect();
        assert!(kinds.contains(&"pdf") && kinds.contains(&"archive") && kinds.contains(&"flash"), "{kinds:?}");
        // only zip in config.yaml, not allowed there: archives on means zip, nothing else
        let zip = crate::media::test_cfg("mimes: { image/png: png, application/zip: zip }\nallowedMimes: [image]\nwebsrv: { enable_archive: true }\n");
        let allowed = allowed_mimes(&zip);
        assert!(allowed.iter().any(|a| a == "application/zip") && !allowed.iter().any(|a| a == "application/x-7z-compressed"), "{allowed:?}");
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn upload_types_lists_picked_extensions_of_enabled_kinds() {
        let mimes = "mimes: { video/webm: webm, video/quicktime: mp4, video/mp4: mp4, image/jpeg: jpeg, image/png: png, \
                     audio/mpeg: mpg, application/x-shockwave-flash: swf, application/pdf: pdf, application/zip: zip }";
        let names = |t: Vec<(&'static str, Vec<String>)>| t.into_iter().map(|(k, e)| format!("{k}: {}", e.join(" "))).collect::<Vec<_>>();
        let off = crate::media::test_cfg(mimes);
        assert_eq!(names(upload_types(&off, false)), ["video: webm mov mp4", "image: jpg jpeg png", "audio: mp3"]);
        let on = crate::media::test_cfg(&format!("{mimes}\nwebsrv: {{ enable_swf: true, enable_archive: true }}"));
        assert_eq!(names(upload_types(&on, true)), ["video: webm mov mp4", "image: jpg jpeg png", "audio: mp3", "flash: swf", "pdf: pdf", "archive: zip"]);
    }

    #[test]
    fn mp3_is_stored_as_mp3() {
        for stored in ["mpg", "mp3"] {
            let cfg = crate::media::test_cfg(&format!("mimes: {{ audio/mpeg: {stored}, video/mpeg: mp4 }}"));
            assert_eq!(ext_for(&cfg, "audio/mpeg").as_deref(), Some("mp3"), "config says {stored}");
            assert_eq!(ext_for(&cfg, "video/mpeg").as_deref(), Some("mp4"));
        }
    }

    #[test]
    fn stems_drop_the_whole_extension() {
        assert_eq!(file_stem("abc.tar.gz"), "abc");
        assert_eq!(file_stem("abc.tar.bz2"), "abc");
        assert_eq!(file_stem("abc.tar.xz"), "abc");
        assert_eq!(file_stem("abc.gz"), "abc");
        assert_eq!(file_stem("abc.webp"), "abc");
        assert_eq!(file_stem("abc"), "abc");
    }

    #[tokio::test]
    async fn compressed_tars_keep_their_full_extension() {
        let dir = std::env::temp_dir().join(format!("f0ckm_tar_test_{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        let script = "tar czf t.gz a.txt && tar cjf t.bz2 a.txt && tar cJf t.xz a.txt && \
                      gzip -c a.txt > p.gz && bzip2 -c a.txt > p.bz2 && xz -c a.txt > p.xz";
        let made = std::process::Command::new("sh").args(["-c", script]).current_dir(&dir).status().unwrap();
        assert!(made.success(), "needs tar, gzip, bzip2 and xz");
        let cfg = crate::media::test_cfg("mimes: { application/gzip: gz, application/x-bzip2: bz2, application/x-xz: xz, image/png: png }");
        for (ext, mime) in [("gz", "application/gzip"), ("bz2", "application/x-bzip2"), ("xz", "application/x-xz")] {
            assert_eq!(stored_ext(&cfg, &dir.join(format!("t.{ext}")), mime).await, Some(format!("tar.{ext}")));
            assert_eq!(stored_ext(&cfg, &dir.join(format!("p.{ext}")), mime).await.as_deref(), Some(ext), "not a tar");
        }
        assert_eq!(stored_ext(&cfg, &dir.join("a.txt"), "image/png").await.as_deref(), Some("png"));
        assert_eq!(stored_ext(&cfg, &dir.join("a.txt"), "text/plain").await, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn allowed_categories() {
        let mimes = s(&["image/png", "image/gif", "video/mp4", "audio/mpeg", "application/pdf", "application/zip"]);
        assert_eq!(allowed_from(&mimes, None), mimes);
        assert_eq!(allowed_from(&mimes, Some(s(&["image", "application/pdf"]))), s(&["image/png", "image/gif", "application/pdf"]));
        // a category must match the type prefix exactly, not a substring
        assert!(allowed_from(&mimes, Some(s(&["imag"]))).is_empty());
    }

    #[test]
    fn sniff() {
        assert!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(sniff_image(b"\x89PNG\r\n\x1a\n"));
        assert!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "));
        assert!(sniff_image(b"GIF89a"));
        assert!(!sniff_image(b"\x1aE\xdf\xa3")); // webm
        assert!(!sniff_image(b""));
    }

    #[test]
    fn flags() {
        assert!(is_flash("application/x-shockwave-flash"));
        assert!(needs_transcode("video/mpeg"));
        assert!(!needs_transcode("video/mp4"));
    }
}
