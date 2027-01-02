//! Media upload & processing pipeline (old `src/inc/queue.mjs`, `multipart.mjs`, `transcode.mjs`,
//! `lib_delete.mjs`, `autotagger.mjs`).

pub mod autotagger;
pub mod codec;
pub mod delete;
pub mod duration;
pub mod fit;
pub mod mime;
pub mod multipart;
pub mod preview;
pub mod queue;
pub mod regen;
pub mod transcode;
pub mod youtube_cookies;

use crate::config::Config;
use std::path::{Path, PathBuf};

/// `path.relative(from_dir, to)` for absolute paths.
pub fn relative_path(from_dir: &Path, to: &Path) -> PathBuf {
    let f: Vec<_> = from_dir.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(t.iter()).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c.as_os_str());
    }
    out
}

/// Rename, falling back to copy + remove across file systems.
pub async fn move_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if tokio::fs::rename(src, dst).await.is_ok() {
        return Ok(());
    }
    tokio::fs::copy(src, dst).await?;
    let _ = tokio::fs::remove_file(src).await;
    Ok(())
}

/// Media files are served to everyone: 0644 (upload temp files are created 0600).
pub async fn make_public(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).await;
    }
}

/// Move a file that may be a relative symlink (repost) so the link still resolves at `dst`.
pub async fn move_safe(src: &Path, dst: &Path) {
    let r = async {
        let meta = tokio::fs::symlink_metadata(src).await?;
        if meta.file_type().is_symlink() {
            let target = tokio::fs::read_link(src).await?;
            let abs = delete::resolve_link(src, &target);
            let rel = relative_path(dst.parent().unwrap_or(Path::new("/")), &abs);
            tokio::fs::symlink(&rel, dst).await?;
            let _ = tokio::fs::remove_file(src).await;
            Ok(())
        } else {
            move_file(src, dst).await
        }
    }
    .await;
    if let Err(e) = r {
        tracing::error!("[UPLOAD MOVE ERROR] Failed to move {} to {}: {e}", src.display(), dst.display());
    }
}

/// A private scratch directory under `paths.tmp`, removed on drop. Replaces the old fixed names in
/// the shared `/tmp` (`os.tmpdir()/<itemid>.png`), which other local users could pre-create.
pub struct WorkDir {
    pub path: PathBuf,
}

impl WorkDir {
    pub async fn new(cfg: &Config, prefix: &str) -> std::io::Result<WorkDir> {
        let path = cfg.paths.tmp.join(format!("{prefix}_{}", crate::util::random_hex(12)));
        tokio::fs::create_dir_all(&cfg.paths.tmp).await?;
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&path)?;
        Ok(WorkDir { path })
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A temp file path that is deleted on drop unless [`TempPath::keep`] was called.
pub struct TempPath {
    pub path: PathBuf,
    keep: bool,
}

impl TempPath {
    pub fn new(path: PathBuf) -> TempPath {
        TempPath { path, keep: false }
    }

    pub fn keep(mut self) -> PathBuf {
        self.keep = true;
        std::mem::take(&mut self.path)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if !self.keep && !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

/// `cfg.main.socks`, unless empty or the string "undefined".
pub fn socks(cfg: &Config) -> Option<String> {
    cfg.str("main.socks").map(str::trim).filter(|s| !s.is_empty() && *s != "undefined").map(str::to_string)
}

/// Configured upstream proxy (`main.socks`): as configured when it has a scheme, else `socks5h://host`.
pub fn configured_proxy(cfg: &Config) -> Option<String> {
    socks(cfg).map(|s| if s.contains("://") { s } else { format!("socks5h://{s}") })
}

/// Proxy for curl/yt-dlp `--proxy` when fetching user-supplied URLs: always the SSRF guard
/// (`crate::net_guard`), which itself connects through `main.socks` when that is set.
pub fn proxy_url(cfg: &Config) -> String {
    crate::net_guard::proxy_url_via(configured_proxy(cfg).as_deref())
}

/// Setting: YouTube is reached without `main.socks`, from the server's own address.
pub const YOUTUBE_DIRECT: &str = "main.youtube_direct";

/// [`proxy_url`] for fetching this link: YouTube refuses Tor, so it can go without `main.socks`
/// ([`YOUTUBE_DIRECT`]), still through the SSRF guard.
pub fn proxy_url_for(cfg: &Config, link: &str) -> String {
    crate::net_guard::proxy_url_via(proxy_behind_guard(cfg, link).as_deref())
}

/// The proxy the guard goes on to for this link, `None` for a direct connection.
fn proxy_behind_guard(cfg: &Config, link: &str) -> Option<String> {
    let direct = cfg.truthy(YOUTUBE_DIRECT) && youtube_cookies::is_youtube(link);
    configured_proxy(cfg).filter(|_| !direct)
}

/// Startup notes about `main.socks`: a value the SSRF guard can't dial through (link uploads fail
/// then), and proxies that aren't Tor, whose host names are resolved here (see `net_guard`).
pub fn check_socks(cfg: &Config) {
    let Some(p) = configured_proxy(cfg) else { return };
    match crate::net_guard::Upstream::parse(&p) {
        None => tracing::error!("[BOOT] main.socks is not usable: only socks5://, socks5h:// and http:// proxies work. Link uploads will fail."),
        Some(u) if !u.is_tor() => {
            tracing::info!("[BOOT] main.socks doesn't look like Tor: host names of fetched URLs are resolved and checked by this server, not by the proxy")
        }
        Some(_) => {}
    }
}

/// `calculateExpiresAt` (routes/apiv2/upload.mjs): expiry value → unix timestamp or `None`.
pub fn calculate_expires_at(cfg: &Config, expiry: Option<&str>, base: i64) -> Option<i64> {
    if !crate::settings::enable_expiring_uploads(cfg) {
        return None;
    }
    let raw = expiry?;
    if raw.is_empty() || raw == "permanent" || raw == "never" || raw == "0" {
        return None;
    }
    let v = raw.trim().to_lowercase();
    let add = match expiry_preset_secs(&v) {
        Some(add) => add,
        None => {
            let n = crate::config::as_int(&serde_json::Value::String(v.clone()))?;
            if n <= 0 {
                return None;
            }
            return Some(if n > 2_000_000_000 { n } else { base + n.max(MIN_EXPIRY) });
        }
    };
    Some(base + add)
}

/// Seconds of the expiry forms' fixed choices (`30minutes`, `1hour`, ...); None for anything else.
pub fn expiry_preset_secs(v: &str) -> Option<i64> {
    Some(match v.trim().to_lowercase().as_str() {
        "30minutes" | "30m" | "1800" => 1800,
        "1hour" | "1h" | "3600" => 3600,
        "24hours" | "24h" | "1day" | "86400" => 86400,
        "1week" | "1w" | "7days" | "604800" => 604800,
        "1month" | "1m" | "30days" | "2592000" => 2592000,
        _ => return None,
    })
}

/// Shortest expiration in seconds (the purger runs every 30 s).
pub const MIN_EXPIRY: i64 = 60;
/// Longest custom expiration, far below the 2e9 where a number counts as a timestamp.
const MAX_CUSTOM_EXPIRY: i64 = 10 * 365 * 86400;

/// The forms' custom expiration: `expiry=custom` with `expiry_amount` and `expiry_unit`
/// (minutes/hours/days/weeks) becomes seconds for [`calculate_expires_at`]; any other value passes
/// through. Err: a custom expiration without a positive amount.
pub fn resolve_custom_expiry(expiry: Option<String>, amount: Option<&str>, unit: Option<&str>) -> Result<Option<String>, &'static str> {
    if !expiry.as_deref().is_some_and(|e| e.trim().eq_ignore_ascii_case("custom")) {
        return Ok(expiry);
    }
    const BAD: &str = "Enter a custom expiration (at least 1 minute)";
    let unit_secs = match unit.unwrap_or("minutes").trim().to_lowercase().as_str() {
        "minutes" | "minute" | "min" | "m" => 60.0,
        "hours" | "hour" | "h" => 3600.0,
        "days" | "day" | "d" => 86400.0,
        "weeks" | "week" | "w" => 604800.0,
        _ => return Err(BAD),
    };
    let n: f64 = amount.map(str::trim).filter(|a| !a.is_empty()).and_then(|a| a.replace(',', ".").parse().ok()).ok_or(BAD)?;
    if !n.is_finite() || n <= 0.0 {
        return Err(BAD);
    }
    let secs = ((n * unit_secs).round() as i64).clamp(MIN_EXPIRY, MAX_CUSTOM_EXPIRY);
    Ok(Some(secs.to_string()))
}

// The admin's settings for link downloads (/admin/settings, "Link downloads"), for the site and the bots.
pub const YTDLP_HEIGHT: &str = "main.ytdlp_height";
pub const YTDLP_FPS: &str = "main.ytdlp_fps";
pub const YTDLP_CODEC: &str = "main.ytdlp_codec";
pub const YTDLP_VBR: &str = "main.ytdlp_video_kbit";
pub const YTDLP_AUDIO: &str = "main.ytdlp_audio_codec";
pub const YTDLP_ABR: &str = "main.ytdlp_audio_kbit";
pub const YTDLP_MAX_MINUTES: &str = "main.ytdlp_max_minutes";
pub const YTDLP_RATE: &str = "main.ytdlp_rate_kb";

/// The video codecs to pick from: value of [`YTDLP_CODEC`], how yt-dlp calls it.
/// (Asked for by name: as a sort order, `-S vcodec:h264`, YouTube's 360p file wins, the only one with sound.)
const VIDEO_CODECS: [(i64, &str); 4] = [(1, "^(avc|h264)"), (2, "^(hev|hvc|h265)"), (3, "^vp0?9"), (4, "^av0?1")];
/// The same for [`YTDLP_AUDIO`].
const AUDIO_CODECS: [(i64, &str); 2] = [(1, "^(mp4a|aac)"), (2, "^opus")];

/// yt-dlp's `-f` for downloads, from the admin's settings: the best within the limits in the codecs
/// picked, else in any codec, else (not with `strict`) the smallest there is. Only formats with an http(s)
/// address: yt-dlp leaves live streams to ffmpeg, which knows the proxy (crate::net_guard) for http
/// only. A playlist naming `tcp://10.0.0.1:5432` or `file:///…` would make it connect past the guard
/// (and past main.socks), or turn a file of this server into the upload.
pub fn ytdlp_format(cfg: &Config, strict: bool) -> String {
    const HTTP: &str = "[url^=http]";
    // (`?`: what the site doesn't tell is fine)
    let most = |field: &str, key: &str, default: i64| match cfg.int(key).unwrap_or(default) {
        n if n > 0 => format!("[{field}<=?{n}]"),
        _ => String::new(),
    };
    let codec = |field: &str, key: &str, all: &[(i64, &str)]| {
        let picked = cfg.int(key).and_then(|v| all.iter().find(|(n, _)| *n == v));
        picked.map(|(_, re)| format!("[{field}~='{re}']"))
    };
    let limits = most("height", YTDLP_HEIGHT, 1080) + &most("fps", YTDLP_FPS, 0) + &most("vbr", YTDLP_VBR, 0);
    let audio_limit = most("abr", YTDLP_ABR, 0);

    let videos: Vec<String> = codec("vcodec", YTDLP_CODEC, &VIDEO_CODECS).into_iter().chain([String::new()]).map(|c| c + &limits).collect();
    let mut audios: Vec<String> = codec("acodec", YTDLP_AUDIO, &AUDIO_CODECS).into_iter().map(|c| c + &audio_limit).collect();
    audios.extend([audio_limit, String::new()]);
    audios.dedup();

    let mut picks = vec![];
    for v in &videos {
        picks.extend(audios.iter().map(|a| format!("bv*{v}{HTTP}+ba{a}{HTTP}")));
        picks.push(format!("b{v}{HTTP}"));
    }
    if !strict {
        picks.push(format!("wv*{HTTP}+ba{HTTP}"));
        picks.push(format!("w{HTTP}"));
    }
    picks.join("/")
}

/// The resolutions to pick from: value of [`YTDLP_HEIGHT`], what the pages call it.
pub const VIDEO_HEIGHTS: &[(i64, &str)] = &[
    (0, "No limit"),
    (4320, "4320p (8K)"),
    (2160, "2160p (4K)"),
    (1440, "1440p"),
    (1080, "1080p"),
    (720, "720p"),
    (480, "480p"),
    (360, "360p"),
    (240, "240p"),
    (144, "144p"),
];

/// What the upload form offers for a link: the site's highest resolution (empty: no limit) and the
/// smaller ones (value, label).
pub fn heights_to_pick(cfg: &Config) -> (&'static str, Vec<(i64, &'static str)>) {
    let max = cfg.int(YTDLP_HEIGHT).unwrap_or(1080);
    let best = VIDEO_HEIGHTS.iter().find(|(h, _)| *h == max && max > 0).map_or("", |(_, l)| *l);
    (best, VIDEO_HEIGHTS.iter().copied().filter(|(h, _)| *h > 0 && (max <= 0 || *h < max)).collect())
}

/// The settings for one link whose uploader picked a resolution (`max_height`): never above the site's.
pub fn at_height(cfg: &Config, picked: Option<i64>) -> std::borrow::Cow<'_, Config> {
    let max = cfg.int(YTDLP_HEIGHT).unwrap_or(1080);
    match picked.filter(|p| *p > 0 && (max <= 0 || *p < max)) {
        None => std::borrow::Cow::Borrowed(cfg),
        Some(p) => {
            let mut c = cfg.clone();
            c.raw["main"]["ytdlp_height"] = serde_json::json!(p);
            std::borrow::Cow::Owned(c)
        }
    }
}

/// The longest video taken, in minutes.
pub fn ytdlp_max_minutes(cfg: &Config) -> Option<i64> {
    cfg.int(YTDLP_MAX_MINUTES).filter(|m| *m > 0)
}

/// How long and how fast a download may be. Too long: yt-dlp skips it and prints no path.
pub fn ytdlp_limit_args(cfg: &Config) -> Vec<String> {
    let mut a = vec![];
    if let Some(m) = ytdlp_max_minutes(cfg) {
        // (`?`: many sites don't tell)
        a.extend(["--match-filter".into(), format!("duration<=?{}", m * 60)]);
    }
    if let Some(k) = cfg.int(YTDLP_RATE).filter(|k| *k > 0) {
        a.extend(["--limit-rate".into(), format!("{k}K")]);
    }
    a
}

/// What a link upload says when yt-dlp gave no file.
pub fn ytdlp_nothing(cfg: &Config) -> String {
    match ytdlp_max_minutes(cfg) {
        Some(m) => format!("The video is longer than {m} minutes, the file is too large, or the download failed"),
        None => "File too large or download failed".into(),
    }
}

/// `--downloader-args` with them: what ffmpeg may open while downloading (no files, no UDP).
pub const YTDLP_FFMPEG_INPUT: &str = "ffmpeg_i:-protocol_whitelist http,https,tls,tcp,crypto,httpproxy,data";

/// yt-dlp arguments to download `url` for a link upload (after `--proxy` and the like). `preferred`:
/// [`ytdlp_format`] as MP4, otherwise in whatever file type it comes.
pub fn ytdlp_download_args(cfg: &Config, url: &str, out_template: &str, max_filesize: &str, preferred: bool) -> Vec<String> {
    let mut a = vec!["-f".to_string(), ytdlp_format(cfg, false)];
    a.extend(ytdlp_limit_args(cfg));
    let mut more = vec!["--downloader-args", YTDLP_FFMPEG_INPUT];
    // one video, also from a link that names a playlist
    more.extend(["--no-playlist", "-I", "1"]);
    more.extend(["--max-filesize", max_filesize, "-o", out_template, "--print", "after_move:filepath"]);
    if preferred {
        more.extend(["--postprocessor-args", "ffmpeg:-bitexact", "--merge-output-format", "mp4"]);
    }
    more.extend(["--", url]);
    a.extend(more.into_iter().map(str::to_string));
    a
}

/// A form/header flag ("1", "true", "on", "yes").
pub fn truthy_flag(v: Option<&str>) -> bool {
    v.is_some_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// The visibility of a new upload (0 public, 1 unlisted, 2 private). `raw` is what the uploader
/// asked for (the `X-Upload-Visibility` header or the `visibility` field: a number or a name);
/// without it, or when it isn't one, their own default and then the site's. Admins always choose;
/// members only while the site lets them (crate::settings::may_choose_upload_visibility), else
/// the site's default. Without unlisted and private uploads, what nobody chose is public.
pub fn upload_visibility(cfg: &Config, session: &crate::session::Session, raw: Option<String>) -> i64 {
    let site = if crate::settings::private_uploads(cfg) { crate::settings::default_upload_visibility(cfg) } else { 0 };
    if !crate::settings::may_choose_upload_visibility(cfg, Some(session)) {
        return site;
    }
    match raw.unwrap_or_default().trim().to_lowercase().as_str() {
        "private" | "2" => 2,
        "unlisted" | "1" => 1,
        "public" | "0" => 0,
        _ => session.default_upload_visibility.filter(|v| (0..=2).contains(v)).unwrap_or(site),
    }
}

/// The item-id-or-file name must be a plain file name inside a media directory.
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\\') && !name.contains('\0')
}

/// `/media/<name>` is a file in a comment (`paths.c`), not an item's.
pub fn is_comment_file(cfg: &Config, name: &str) -> bool {
    is_plain_name(name) && !cfg.paths.b.join(name).exists() && cfg.paths.c.join(name).is_file()
}

/// Upload error when `websrv.require_video_sound` is on and a video has no sound.
pub const NO_SOUND_MSG: &str = "This video has no sound.";

/// Below this peak level (dB) an audio track counts as silent (digital silence reads -91 dB).
const SILENCE_DB: f64 = -90.0;

/// `websrv.require_video_sound`: a video upload (not a YouTube embed) needs an audible audio track.
pub fn sound_required(cfg: &Config, mime: &str) -> bool {
    cfg.truthy("websrv.require_video_sound") && mime.starts_with("video/") && mime != "video/youtube"
}

/// True when the video has no audio stream, or only a silent one. When ffprobe/ffmpeg can't tell,
/// the file is let through.
pub async fn video_has_no_sound(path: &Path) -> bool {
    use crate::proc::{Opts, spawn_with};
    let p = path.to_string_lossy().into_owned();
    let probe = spawn_with(
        "ffprobe",
        &["-v", "error", "-select_streams", "a", "-show_entries", "stream=codec_type", "-of", "csv=p=0", &p],
        Opts { quiet: true, ..Default::default() },
    )
    .await;
    match probe {
        Ok(o) if o.stdout_str().trim().is_empty() => return true,
        Ok(_) => {}
        Err(_) => return false,
    }
    let detect = spawn_with(
        "ffmpeg",
        &["-hide_banner", "-nostats", "-i", &p, "-map", "0:a", "-vn", "-sn", "-dn", "-af", "volumedetect", "-f", "null", "-"],
        Opts { quiet: true, ignore_exit_code: true, ..Default::default() },
    )
    .await;
    match detect {
        Ok(o) => max_volume_db(&o.stderr).is_some_and(|db| db <= SILENCE_DB),
        Err(_) => false,
    }
}

/// Upload error for a video that [`repair_timestamps`] couldn't save. The pages turn `/encoding`
/// into a link (`f0ckLinkHelp`, f0ck-core.js).
pub const BROKEN_TIMESTAMPS_MSG: &str =
    "This video has broken timestamps, would freeze or stutter, and could not be repaired automatically. How to fix it: /encoding";

/// From this share of frames on that are shown at the same time as another one, a video is broken.
/// Of 1496 ordinary MP4s none had more than 0.2 %; the file that froze Firefox had 18 %.
const MAX_SHARED_TIMES: f64 = 0.01;

/// True when an MP4/MOV shows several frames at the same moment (wrong `ctts` table): browsers drop
/// them, and Firefox can show a still picture for seconds. Only these containers: in WebM, VP8/VP9
/// have hidden frames that share a time on purpose. Reads the packets of the first two minutes,
/// decodes nothing. When ffprobe can't tell, the file is let through.
pub async fn broken_timestamps(path: &Path, mime: &str) -> bool {
    use crate::proc::{Opts, spawn_with};
    if !matches!(mime, "video/mp4" | "video/quicktime") {
        return false;
    }
    let p = path.to_string_lossy().into_owned();
    let args = ["-v", "error", "-select_streams", "V:0", "-read_intervals", "%+120", "-show_entries", "packet=pts,flags", "-of", "csv=p=0", &p];
    match spawn_with("ffprobe", &args, Opts { quiet: true, timeout: std::time::Duration::from_secs(20), ..Default::default() }).await {
        Ok(o) => times_are_shared(&o.stdout_str()),
        Err(_) => false,
    }
}

/// From this share of frames on that come out of the decoder no later than the one before, a
/// repaired video isn't good enough. (A few around a cut are fine, a broken one has 18 %.)
const MAX_LATE_FRAMES: f64 = 0.02;

/// The ways to repair a video's frame times, in the order they are tried.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Repair {
    /// Without loss, in moments: the frames' real order is in the H.264/H.265 data, so ffmpeg can
    /// work out the times again.
    Times,
    /// Encoded again, every frame kept and spread evenly over the length.
    Spread,
    /// Encoded again at a fixed frame rate, the sound too: for clips joined from different videos,
    /// and sound that can't be copied.
    FixedRate,
}

/// Repairs a video with [`broken_timestamps`] in place; its type stays the same, its size and
/// checksum don't. `false`: it is broken and could not be repaired, `path` is as it was.
pub async fn repair_timestamps(path: &Path, mime: &str) -> bool {
    if !broken_timestamps(path, mime).await {
        return true;
    }
    let fixed = TempPath::new(format!("{}.fix", path.display()).into());
    let mut reasons = vec![];
    for how in [Repair::Times, Repair::Spread, Repair::FixedRate] {
        let done = async {
            rewrite_times(path, &fixed.path, mime, how).await?;
            check_repaired(path, &fixed.path, mime, how).await?;
            tokio::fs::rename(&fixed.path, path).await?;
            anyhow::Ok(())
        };
        match done.await {
            Ok(()) => {
                tracing::info!("[MEDIA] Repaired broken timestamps ({how:?}): {}", path.display());
                return true;
            }
            Err(e) => reasons.push(format!("{how:?}: {e:#}")),
        }
    }
    // (an error, so that the admins' error page has the reasons)
    tracing::error!("[MEDIA] Broken timestamps could not be repaired. {}", reasons.join(" | "));
    false
}

/// Write `src` with new frame times to `dest`.
async fn rewrite_times(src: &Path, dest: &Path, mime: &str, how: Repair) -> anyhow::Result<()> {
    let (s, d) = (src.to_string_lossy(), dest.to_string_lossy());
    let mut args = vec!["-y", "-hide_banner", "-loglevel", "error", "-i", &*s, "-map", "0:V:0", "-map", "0:a?"];
    let filter;
    if how == Repair::Times {
        args.extend(["-c", "copy", "-bsf:v", "dts2pts"]);
    } else {
        let probed = probe_entry(src, "stream=avg_frame_rate").await.unwrap_or_default();
        let rate = frame_rate(&probed);
        let (times, sound, mode) = match how {
            Repair::FixedRate => (format!("fps={rate}"), "aac", "cfr"),
            _ => (format!("setpts=N/({rate})/TB"), "copy", "passthrough"),
        };
        filter = format!("{times},scale=trunc(iw/2)*2:trunc(ih/2)*2");
        args.extend(["-vf", &filter, "-fps_mode", mode, "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", sound]);
    }
    args.extend(["-movflags", "+faststart", "-f", if mime == "video/quicktime" { "mov" } else { "mp4" }, &*d]);
    crate::proc::spawn("ffmpeg", &args).await?;
    Ok(())
}

/// ffprobe's frame rate (`30000/1001`), or 30 when it makes no sense.
fn frame_rate(probed: &str) -> &str {
    let fps = probed.split_once('/').and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?));
    if fps.is_some_and(|f| (1.0..=240.0).contains(&f)) { probed } else { "30" }
}

/// Whether `fixed` can take the place of `src`.
async fn check_repaired(src: &Path, fixed: &Path, mime: &str, how: Repair) -> anyhow::Result<()> {
    anyhow::ensure!(!broken_timestamps(fixed, mime).await, "frames still share their time");
    let late = late_frames(fixed).await?;
    anyhow::ensure!(late <= MAX_LATE_FRAMES, "{:.1} % of the frames are out of order", late * 100.0);
    if how == Repair::Times {
        let (was, is) = (probe_entry(src, "stream=nb_frames").await?, probe_entry(fixed, "stream=nb_frames").await?);
        anyhow::ensure!(was == is, "{is} of {was} frames are left");
    } else {
        // (not the number of frames: those before a cut are in the file, but never shown)
        let secs = async |p: &Path| anyhow::Ok(probe_entry(p, "format=duration").await?.parse::<f64>()?);
        let (was, is) = (secs(src).await?, secs(fixed).await?);
        anyhow::ensure!(is >= was * 0.9 - 1.0, "{is} of {was} seconds are left");
    }
    Ok(())
}

/// One value ffprobe has about the file or its video stream (`stream=nb_frames`).
async fn probe_entry(path: &Path, entry: &str) -> anyhow::Result<String> {
    use crate::proc::{Opts, spawn_with};
    let p = path.to_string_lossy();
    let args = ["-v", "error", "-select_streams", "V:0", "-show_entries", entry, "-of", "default=nw=1:nk=1", &*p];
    let out = spawn_with("ffprobe", &args, Opts { quiet: true, ..Default::default() }).await?.stdout_str();
    out.lines().next().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).ok_or_else(|| anyhow::anyhow!("ffprobe has no {entry}"))
}

/// Share of the frames in the first 30 seconds that the decoder doesn't give out later than the
/// one before.
async fn late_frames(path: &Path) -> anyhow::Result<f64> {
    use crate::proc::{Opts, spawn_with};
    let p = path.to_string_lossy();
    let args = ["-v", "error", "-select_streams", "V:0", "-read_intervals", "%+30", "-show_entries", "frame=pts", "-of", "default=nw=1:nk=1", &*p];
    let opts = Opts { quiet: true, timeout: std::time::Duration::from_secs(60), ..Default::default() };
    let out = spawn_with("ffprobe", &args, opts).await?.stdout_str();
    let times: Vec<i64> = out.lines().filter_map(|l| l.trim().parse().ok()).collect();
    anyhow::ensure!(!times.is_empty(), "no frame can be decoded");
    Ok(times.windows(2).filter(|w| w[0] >= w[1]).count() as f64 / times.len() as f64)
}

/// Whether too many of ffprobe's `pts,flags` lines have the same time. A few are always fine.
fn times_are_shared(packets: &str) -> bool {
    let mut seen = std::collections::HashSet::new();
    let (mut frames, mut shared) = (0u32, 0u32);
    for line in packets.lines() {
        let (pts, flags) = line.trim().split_once(',').unwrap_or((line.trim(), ""));
        // (D: not shown, cut off by an edit list)
        let Ok(pts) = pts.parse::<i64>() else { continue };
        if flags.contains('D') {
            continue;
        }
        frames += 1;
        shared += u32::from(!seen.insert(pts));
    }
    shared >= 3 && f64::from(shared) > f64::from(frames) * MAX_SHARED_TIMES
}

/// Peak level from ffmpeg's `volumedetect` output (`max_volume: -91.0 dB`; `-inf` for no samples).
fn max_volume_db(stderr: &str) -> Option<f64> {
    let v = stderr.lines().rev().find_map(|l| l.split("max_volume:").nth(1))?.trim().trim_end_matches("dB").trim();
    if v == "-inf" {
        return Some(f64::NEG_INFINITY);
    }
    v.parse().ok()
}

/// Config built from YAML for unit tests (storage paths point into the system temp dir).
#[cfg(test)]
pub fn test_cfg(yaml: &str) -> Config {
    let raw: serde_json::Value = serde_yaml::from_str(yaml).unwrap();
    let d = std::env::temp_dir().join("f0ckm_media_tests");
    let p = |s: &str| d.join(s);
    let paths = crate::config::Paths {
        a: p("a"),
        b: p("b"),
        c: p("c"),
        t: p("t"),
        ca: p("ca"),
        s: p("s"),
        emojis: p("emojis"),
        koepfe: p("koepfe"),
        fonts: p("fonts"),
        files: p("files"),
        memes: p("memes"),
        e: p("e"),
        pending: p("pending"),
        deleted: p("deleted"),
        logs: p("logs"),
        tmp: p("tmp"),
        import: p("import"),
    };
    Config { raw, paths, base: d }
}

/// JavaScript runtime yt-dlp uses for YouTube (`--js-runtimes`): `main.ytdlp_js_runtime`, default
/// `deno` (installed in the Docker image; set `node`, `bun` or `quickjs` for hosts without deno).
pub fn ytdlp_js_runtime(cfg: &Config) -> String {
    cfg.str_or("main.ytdlp_js_runtime", "deno").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(yaml: &str) -> Config {
        test_cfg(yaml)
    }

    #[test]
    fn upload_visibility_follows_the_site_settings() {
        let member = |default| crate::session::Session { default_upload_visibility: default, ..Default::default() };
        let vis = |yaml: &str, s: &crate::session::Session, raw: Option<&str>| upload_visibility(&cfg(yaml), s, raw.map(str::to_string));
        let on = "enable_private_uploads: true\nallow_user_upload_visibility: true\ndefault_upload_visibility: 1";
        // members choose: the field or header (number or name), else their default, else the site's
        assert_eq!(vis(on, &member(None), Some("2")), 2);
        assert_eq!(vis(on, &member(None), Some(" Private ")), 2);
        assert_eq!(vis(on, &member(Some(2)), Some("public")), 0);
        assert_eq!(vis(on, &member(Some(2)), Some("")), 2);
        assert_eq!(vis(on, &member(Some(2)), None), 2);
        assert_eq!(vis(on, &member(None), Some("nonsense")), 1);
        assert_eq!(vis(on, &member(Some(7)), None), 1, "a broken own default falls back to the site's");
        // members may not choose: always the site's default
        let fixed = "enable_private_uploads: true\nallow_user_upload_visibility: false\ndefault_upload_visibility: 2";
        assert_eq!(vis(fixed, &member(Some(0)), Some("0")), 2);
        // no unlisted/private uploads: public, whatever the rest says
        let off = "enable_private_uploads: false\nallow_user_upload_visibility: true\ndefault_upload_visibility: 2";
        assert_eq!(vis(off, &member(Some(2)), Some("2")), 0);
        // admins always choose, with either switch off; what they don't choose follows the site
        let admin = |default| crate::session::Session { admin: true, ..member(default) };
        assert_eq!(vis(fixed, &admin(None), Some("unlisted")), 1);
        assert_eq!(vis(fixed, &admin(Some(1)), None), 1);
        assert_eq!(vis(fixed, &admin(None), None), 2);
        assert_eq!(vis(off, &admin(None), Some("private")), 2);
        assert_eq!(vis(off, &admin(None), None), 0);
        // config.yaml's old websrv spelling no longer overrides the panel (it was taken over once)
        let legacy = "enable_private_uploads: true\nallow_user_upload_visibility: true\nwebsrv: { allow_user_upload_visibility: false }";
        assert_eq!(vis(legacy, &member(None), Some("2")), 2);
    }

    /// Every download, of the bot too, takes http(s) formats only, in each alternative
    #[test]
    fn ytdlp_follows_the_settings() {
        let f = |yaml: &str| ytdlp_format(&cfg(yaml), true);
        assert_eq!(f("main: {}"), "bv*[height<=?1080][url^=http]+ba[url^=http]/b[height<=?1080][url^=http]");
        assert_eq!(f("main: { ytdlp_height: 0, ytdlp_video_kbit: 900 }"), "bv*[vbr<=?900][url^=http]+ba[url^=http]/b[vbr<=?900][url^=http]");
        let all = f("main: { ytdlp_height: 720, ytdlp_fps: 30, ytdlp_codec: 4, ytdlp_audio_codec: 2, ytdlp_audio_kbit: 128 }");
        let picks: Vec<&str> = all.split('/').collect();
        assert_eq!(picks[0], "bv*[vcodec~='^av0?1'][height<=?720][fps<=?30][url^=http]+ba[acodec~='^opus'][abr<=?128][url^=http]");
        assert_eq!(picks[1], "bv*[vcodec~='^av0?1'][height<=?720][fps<=?30][url^=http]+ba[abr<=?128][url^=http]");
        assert_eq!((picks.len(), picks[7]), (8, "b[height<=?720][fps<=?30][url^=http]"), "any codec comes last, within the limits");
        assert!(ytdlp_limit_args(&cfg("main: {}")).is_empty());
        assert_eq!(ytdlp_limit_args(&cfg("main: { ytdlp_max_minutes: 10, ytdlp_rate_kb: 500 }")), ["--match-filter", "duration<=?600", "--limit-rate", "500K"]);
    }

    #[test]
    fn uploaders_pick_up_to_the_sites_resolution() {
        let f = |max: i64, picked: Option<i64>| ytdlp_format(&at_height(&cfg(&format!("main: {{ ytdlp_height: {max} }}")), picked), true);
        assert!(f(1080, Some(480)).starts_with("bv*[height<=?480]"));
        for p in [None, Some(0), Some(-1), Some(4320)] {
            assert!(f(1080, p).starts_with("bv*[height<=?1080]"), "{p:?}");
        }
        assert!(f(0, Some(4320)).starts_with("bv*[height<=?4320]") && f(0, None).starts_with("bv*[url^=http]"));
        let (best, less) = heights_to_pick(&cfg("main: { ytdlp_height: 480 }"));
        assert_eq!((best, less), ("480p", vec![(360, "360p"), (240, "240p"), (144, "144p")]));
        assert_eq!(heights_to_pick(&cfg("main: { ytdlp_height: 0 }")).1.len(), 9);
    }

    #[test]
    fn youtube_can_go_around_the_proxy() {
        let via = |direct: bool, link: &str| {
            proxy_behind_guard(&cfg(&format!("main: {{ socks: 'socks5h://127.0.0.1:9050', youtube_direct: {direct} }}")), link).is_some()
        };
        assert!(via(false, "https://youtu.be/x") && !via(true, "https://youtu.be/x"));
        assert!(via(true, "https://imgur.com/x") && via(true, "https://youtube.com.evil.example/x"));
    }

    #[test]
    fn ytdlp_downloads_take_http_formats_only() {
        use crate::bot::parser::{Site, download_args};
        let c = cfg("main: {}");
        let sites = [Site::Pornhub, Site::Instagram, Site::FourChan, Site::Imgur, Site::YouTube, Site::Generic, Site::Mxc];
        let mut all: Vec<Vec<String>> = sites.into_iter().map(|s| download_args(&c, s, "https://e.test/a", 1e6, "/tmp/x")).collect();
        for preferred in [true, false] {
            all.push(ytdlp_download_args(&c, "https://e.test/a", "/tmp/x", "1k", preferred));
        }
        for a in all {
            let after = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone()).unwrap_or_else(|| panic!("no {flag}: {a:?}"));
            for part in after("-f").split(['+', '/']) {
                assert!(part.contains("[url^=http]"), "{part:?} in {a:?}");
            }
            assert_eq!(after("--downloader-args"), YTDLP_FFMPEG_INPUT);
            assert_eq!(a[a.len() - 2], "--");
        }
    }

    #[test]
    fn expiry() {
        let c = cfg("main: {}");
        assert_eq!(calculate_expires_at(&c, None, 1000), None);
        assert_eq!(calculate_expires_at(&c, Some("permanent"), 1000), None);
        assert_eq!(calculate_expires_at(&c, Some("1h"), 1000), Some(4600));
        assert_eq!(calculate_expires_at(&c, Some(" 1Week "), 0), Some(604800));
        assert_eq!(calculate_expires_at(&c, Some("120"), 1000), Some(1120));
        assert_eq!(calculate_expires_at(&c, Some("2100000000"), 1000), Some(2100000000));
        assert_eq!(calculate_expires_at(&c, Some("-5"), 1000), None);
        assert_eq!(calculate_expires_at(&c, Some("soon"), 1000), None);
        let off = cfg("enable_expiring_uploads: false");
        assert_eq!(calculate_expires_at(&off, Some("1h"), 1000), None);
        // a relative number of seconds is at least a minute
        assert_eq!(calculate_expires_at(&c, Some("5"), 1000), Some(1060));
    }

    #[test]
    fn custom_expiry() {
        let r = |e: &str, a: Option<&str>, u: Option<&str>| resolve_custom_expiry(Some(e.to_string()), a, u);
        assert_eq!(r("1hour", Some("5"), Some("minutes")), Ok(Some("1hour".into())));
        assert_eq!(r("custom", Some("5"), Some("minutes")), Ok(Some("300".into())));
        assert_eq!(r("Custom", Some("1,5"), Some("hours")), Ok(Some("5400".into())));
        assert_eq!(r("custom", Some("2"), Some("days")), Ok(Some("172800".into())));
        assert_eq!(r("custom", Some("0.1"), Some("minutes")), Ok(Some("60".into())));
        assert_eq!(r("custom", Some("99999"), Some("weeks")), Ok(Some(MAX_CUSTOM_EXPIRY.to_string())));
        assert!(r("custom", Some(""), Some("minutes")).is_err());
        assert!(r("custom", Some("-3"), Some("minutes")).is_err());
        assert!(r("custom", Some("NaN"), Some("minutes")).is_err());
        assert!(r("custom", Some("5"), Some("years")).is_err());
        assert_eq!(resolve_custom_expiry(None, Some("5"), None), Ok(None));
        let c = cfg("main: {}");
        let secs = r("custom", Some("10"), Some("minutes")).unwrap();
        assert_eq!(calculate_expires_at(&c, secs.as_deref(), 1000), Some(1600));
    }

    #[test]
    fn relative() {
        assert_eq!(relative_path(Path::new("/d/pending/b"), Path::new("/d/b/x.webm")), PathBuf::from("../../b/x.webm"));
        assert_eq!(relative_path(Path::new("/d/b"), Path::new("/d/b/x.webm")), PathBuf::from("x.webm"));
    }

    #[test]
    fn plain_names() {
        assert!(is_plain_name("abc.webm"));
        assert!(!is_plain_name("../x"));
        assert!(!is_plain_name("a/b"));
        assert!(!is_plain_name(".."));
    }

    #[test]
    fn proxies() {
        assert_eq!(configured_proxy(&cfg("main: { socks: '127.0.0.1:9050' }")).as_deref(), Some("socks5h://127.0.0.1:9050"));
        assert_eq!(configured_proxy(&cfg("main: { socks: 'socks5://h:1' }")).as_deref(), Some("socks5://h:1"));
        assert_eq!(configured_proxy(&cfg("main: { socks: 'undefined' }")), None);
    }

    #[test]
    fn sound_requirement() {
        let on = cfg("websrv: { require_video_sound: true }");
        assert!(sound_required(&on, "video/mp4"));
        assert!(sound_required(&on, "video/webm"));
        assert!(!sound_required(&on, "video/youtube"));
        assert!(!sound_required(&on, "image/gif"));
        assert!(!sound_required(&on, "audio/mpeg"));
        assert!(!sound_required(&cfg("websrv: {}"), "video/mp4"));
    }

    #[test]
    fn shared_frame_times() {
        // every keyframe's successor has the keyframe's time (a real upload looked like this)
        let broken: String = (0..200).map(|i| format!("{},{}\n", if i % 5 == 1 { i - 1 } else { i } * 3000, if i % 5 == 0 { "K__" } else { "___" })).collect();
        assert!(times_are_shared(&broken));
        // B-frames: out of order, but every time once
        let good: String = (0..200).map(|i| format!("{},___\n", (i ^ 1) * 3000)).collect();
        assert!(!times_are_shared(&good));
        // a single slip in a long video, hidden packets, no times at all
        assert!(!times_are_shared(&format!("{good}0,___\n3000,___\n")));
        assert!(!times_are_shared(&"0,_D_\n".repeat(50)));
        assert!(!times_are_shared(&"N/A,K__\n".repeat(50)));
        assert!(!times_are_shared(""));
    }

    /// Broken videos come out playable, with the same type and their sound.
    #[tokio::test]
    async fn broken_videos_are_repaired() {
        let dir = std::env::temp_dir().join(format!("f0ckm-repair-{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let ffmpeg = async |args: &[&str]| crate::proc::spawn("ffmpeg", &[&["-v", "error", "-y"], args].concat()).await;
        let (good, small, cut, joined, list) = (file("good.mp4"), file("small.mp4"), file("cut.mp4"), file("joined.mp4"), file("list"));
        let x264 = ["-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-pix_fmt", "yuv420p", "-c:a", "aac"];
        let source = ["-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=4", "-f", "lavfi", "-i", "sine=440:d=4"];
        if ffmpeg(&[&source[..], &x264, &[&good]].concat()).await.is_err() {
            // (no ffmpeg with x264 on this machine)
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        // cut without encoding: the frames before the cut are still in the file
        ffmpeg(&["-ss", "1.7", "-i", &good, "-c", "copy", &cut]).await.unwrap();
        // two videos of different sizes in one
        ffmpeg(&[&["-i", &good, "-s", "160x90"], &x264[..], &[&small]].concat()).await.unwrap();
        std::fs::write(&list, "file good.mp4\nfile small.mp4\n").unwrap();
        ffmpeg(&["-f", "concat", "-i", &list, "-c", "copy", &joined]).await.unwrap();
        // every fifth frame gets the time of the one before it in the file
        let wrong = "setts=pts='if(eq(mod(N,5),1),PREV_INPTS,PTS)':dts=DTS";
        for (from, mime, format) in [(&good, "video/mp4", "mp4"), (&good, "video/quicktime", "mov"), (&cut, "video/mp4", "mp4"), (&joined, "video/mp4", "mp4")]
        {
            let (broken, again) = (dir.join("upload.tmp"), dir.join("again.tmp"));
            ffmpeg(&["-i", from, "-c", "copy", "-bsf:v", wrong, "-f", format, &broken.to_string_lossy()]).await.unwrap();
            assert!(broken_timestamps(&broken, mime).await, "{from}");
            for how in [Repair::Times, Repair::Spread, Repair::FixedRate] {
                rewrite_times(&broken, &again, mime, how).await.unwrap();
                let r = check_repaired(&broken, &again, mime, how).await;
                // (spreading starts over at the join)
                assert_eq!(r.is_ok(), !(from == &joined && how == Repair::Spread), "{from} {how:?}: {r:?}");
            }
            assert!(repair_timestamps(&broken, mime).await, "{from}");
            assert!(!broken_timestamps(&broken, mime).await, "{from}");
            assert_eq!(crate::media::mime::detect(&broken).await.unwrap(), mime);
            assert!(!video_has_no_sound(&broken).await);
            assert!(!dir.join("upload.tmp.fix").exists());
        }
        // a good one isn't touched
        let before = std::fs::read(&good).unwrap();
        assert!(repair_timestamps(Path::new(&good), "video/mp4").await);
        assert_eq!(std::fs::read(&good).unwrap(), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nonsense_frame_rates() {
        assert_eq!(frame_rate("30000/1001"), "30000/1001");
        for bad in ["0/0", "90000/1", "", "x"] {
            assert_eq!(frame_rate(bad), "30", "{bad}");
        }
    }

    /// Set F0CKM_TEST_BROKEN_VIDEO / F0CKM_TEST_GOOD_VIDEO to check real files.
    #[tokio::test]
    async fn real_videos_timestamps() {
        for (var, broken) in [("F0CKM_TEST_BROKEN_VIDEO", true), ("F0CKM_TEST_GOOD_VIDEO", false)] {
            if let Ok(f) = std::env::var(var) {
                assert_eq!(broken_timestamps(Path::new(&f), "video/mp4").await, broken, "{f}");
                assert!(!broken_timestamps(Path::new(&f), "video/webm").await);
                let copy = TempPath::new(std::env::temp_dir().join(format!("f0ckm-real-{}", crate::util::random_hex(6))));
                std::fs::copy(&f, &copy.path).unwrap();
                assert!(repair_timestamps(&copy.path, "video/mp4").await, "{f}");
                assert!(!broken_timestamps(&copy.path, "video/mp4").await, "{f}");
            }
        }
    }

    #[test]
    fn volumedetect_output() {
        let out = "[Parsed_volumedetect_0 @ 0x1] n_samples: 88200\n[Parsed_volumedetect_0 @ 0x1] mean_volume: -91.0 dB\n[Parsed_volumedetect_0 @ 0x1] max_volume: -91.0 dB\n";
        assert_eq!(max_volume_db(out), Some(-91.0));
        assert_eq!(max_volume_db("[x] max_volume: -3.5 dB"), Some(-3.5));
        assert_eq!(max_volume_db("[x] max_volume: -inf dB"), Some(f64::NEG_INFINITY));
        assert_eq!(max_volume_db("nothing here"), None);
    }
}
