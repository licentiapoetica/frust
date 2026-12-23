//! Running external tools (ffmpeg, magick, yt-dlp, exiftool…) without a shell.

use anyhow::{Result, bail};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

/// ImageMagick policy for user files (src/magick-policy-uploads.xml, inside the crate so builds of
/// server/ alone, like the Dockerfile's, have it): no SVG/MVG/MSL/TEXT/URL/PS/PDF
/// coders, no `@file` or `/etc` reads, resource limits. A file named `.png` can still be an SVG.
const UPLOAD_MAGICK_POLICY: &str = include_str!("magick-policy-uploads.xml");

static MAGICK_POLICY_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Write the upload policy to `<tmp>/magick-policy-uploads` and use it for every `magick` run from
/// now on (unless the call sets its own `MAGICK_CONFIGURE_PATH` or is `trusted_input`).
pub fn install_magick_policy(tmp: &Path) {
    let dir = tmp.join("magick-policy-uploads");
    let written = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join("policy.xml"), UPLOAD_MAGICK_POLICY));
    match written {
        Ok(()) => {
            let _ = MAGICK_POLICY_DIR.set(dir);
        }
        Err(e) => tracing::error!("[PROC] Could not write the ImageMagick policy to {}: {e}", dir.display()),
    }
}

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub code: Option<i32>,
}

impl Output {
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// A download that outgrew its [`SizeLimit`] and was stopped.
#[derive(Debug)]
pub struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the download is larger than the upload limit")
    }
}

impl std::error::Error for TooLarge {}

/// Stops a download by what has arrived on disk: the size a server announces can be missing or wrong.
#[derive(Clone)]
pub struct SizeLimit {
    pub dir: PathBuf,
    /// The download's files are `<dir>/<prefix>…`
    pub prefix: String,
    /// Biggest size of one file, in bytes
    pub max: u64,
}

impl SizeLimit {
    const CHECK_EVERY: Duration = Duration::from_millis(250);

    /// One file over the limit, or all of them over what a video needs while its sound is merged in
    /// (picture, sound and the merged file).
    fn exceeded(&self) -> bool {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return false };
        let mut total = 0u64;
        for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&self.prefix)) {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            total = total.saturating_add(len);
            if len > self.max || total > self.max.saturating_mul(3) {
                return true;
            }
        }
        false
    }

    /// Returns once the limit is passed.
    pub async fn wait_exceeded(&self) {
        loop {
            tokio::time::sleep(Self::CHECK_EVERY).await;
            if self.exceeded() {
                return;
            }
        }
    }
}

/// Process groups started by [`Group::spawn`] that still run.
static GROUPS: parking_lot::Mutex<Option<HashSet<i32>>> = parking_lot::Mutex::new(None);

fn kill_group(pgid: i32) {
    // SAFETY: plain system call on a process group this process created
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}

/// A tool and everything it starts itself (yt-dlp runs ffmpeg), as one process group: killed
/// together when this is dropped before [`Group::finished`]. Killing only the tool left its ffmpeg
/// running.
pub struct Group(Option<i32>);

impl Group {
    pub fn spawn(c: &mut tokio::process::Command) -> std::io::Result<(tokio::process::Child, Group)> {
        let child = c.process_group(0).kill_on_drop(true).spawn()?;
        let pgid = child.id().and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 1);
        if let Some(p) = pgid {
            GROUPS.lock().get_or_insert_default().insert(p);
        }
        Ok((child, Group(pgid)))
    }

    /// The tool ended by itself.
    pub fn finished(mut self) {
        self.forget();
    }

    fn forget(&mut self) -> Option<i32> {
        let pgid = self.0.take()?;
        if let Some(g) = GROUPS.lock().as_mut() {
            g.remove(&pgid);
        }
        Some(pgid)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pgid) = self.forget() {
            kill_group(pgid);
        }
    }
}

/// Ctrl+C and SIGTERM end the running tools too. Being process groups of their own, they no longer
/// get the terminal's Ctrl+C themselves.
pub fn stop_tools_on_exit() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut int), Ok(mut term)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else {
        tracing::warn!("[PROC] Could not listen for signals");
        return;
    };
    tokio::spawn(async move {
        let code = tokio::select! { _ = int.recv() => 130, _ = term.recv() => 143 };
        if let Some(g) = GROUPS.lock().take() {
            g.into_iter().for_each(kill_group);
        }
        std::process::exit(code);
    });
}

pub struct Opts {
    /// Kill the process after this long (default 10 minutes).
    pub timeout: Duration,
    /// Don't fail on a non-zero exit code.
    pub ignore_exit_code: bool,
    /// Don't log stderr.
    pub quiet: bool,
    pub cwd: Option<std::path::PathBuf>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
    /// The input is the admin's own (favicon SVG): run `magick` without the upload policy.
    pub trusted_input: bool,
    /// Stop the tool with [`TooLarge`] when its files grow past this.
    pub size_limit: Option<SizeLimit>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            timeout: Duration::from_secs(600),
            ignore_exit_code: false,
            quiet: false,
            cwd: None,
            env: vec![],
            stdin: None,
            trusted_input: false,
            size_limit: None,
        }
    }
}

/// `queue.spawn(cmd, args)` — arguments are passed as-is, never through a shell.
pub async fn spawn(cmd: &str, args: &[&str]) -> Result<Output> {
    spawn_with(cmd, args, Opts::default()).await
}

type Lane = once_cell::sync::Lazy<tokio::sync::Semaphore>;

fn lane(per_core: fn(usize) -> usize) -> tokio::sync::Semaphore {
    tokio::sync::Semaphore::new(per_core(std::thread::available_parallelism().map_or(2, |n| n.get())))
}

/// How many ImageMagick runs may go at the same time on this server.
static PICTURES: Lane = Lane::new(|| lane(|n| (n / 2).clamp(2, 6)));
/// The same for ffmpeg and ffmpegthumbnailer,
static VIDEOS: Lane = Lane::new(|| lane(|n| (n / 2).clamp(2, 6)));
/// for the tools that only read a file's data,
static PROBES: Lane = Lane::new(|| lane(|n| n.clamp(4, 12)));
/// for yt-dlp asking about a page,
static LOOKUPS: Lane = Lane::new(|| tokio::sync::Semaphore::new(6));
/// and for its downloads, apart from the lookups so that neither keeps the other waiting.
static DOWNLOADS: Lane = Lane::new(|| tokio::sync::Semaphore::new(8));
/// yt-dlp runs up to this long are lookups.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(120);

/// Wait for a download's turn; it lasts until the returned value is dropped.
pub async fn download_turn() -> Option<tokio::sync::SemaphorePermit<'static>> {
    DOWNLOADS.acquire().await.ok()
}

/// The downloads of one person at the same time, with the limit they were made for.
static OWN_DOWNLOADS: once_cell::sync::Lazy<dashmap::DashMap<(String, usize), std::sync::Arc<tokio::sync::Semaphore>>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);

/// One of a person's own downloads, over when dropped.
pub struct OwnTurn {
    key: (String, usize),
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Drop for OwnTurn {
    fn drop(&mut self) {
        self.permit = None;
        // Nobody else holds or waits for one: only the map still knows it
        OWN_DOWNLOADS.remove_if(&self.key, |_, s| std::sync::Arc::strong_count(s) == 1);
    }
}

/// Wait until `who` has fewer than `main.downloads_per_user` downloads running on this server (0: no
/// limit), so one person's slow links can't take every place. Taken before [`download_turn`]'s
/// place, never while holding one.
pub async fn own_download_turn(cfg: &crate::config::Config, who: &str) -> Option<OwnTurn> {
    let max = usize::try_from(cfg.int("main.downloads_per_user").unwrap_or(2)).ok().filter(|m| *m > 0)?;
    let key = (who.to_lowercase(), max);
    let lane = OWN_DOWNLOADS.entry(key.clone()).or_insert_with(|| std::sync::Arc::new(tokio::sync::Semaphore::new(max))).clone();
    // Made before waiting: a caller that gives up (the visitor left) cleans up too
    let mut turn = OwnTurn { key, permit: None };
    turn.permit = lane.acquire_owned().await.ok();
    Some(turn)
}

/// Wait for the turn of `cmd` (its timeout counts from then on).
async fn turn(cmd: &str, timeout: Duration) -> Option<tokio::sync::SemaphorePermit<'static>> {
    let lane = match cmd {
        // Pictures unpack in memory
        "magick" => &PICTURES,
        "ffmpeg" | "ffmpegthumbnailer" => &VIDEOS,
        "ffprobe" | "exiftool" => &PROBES,
        "yt-dlp" if timeout <= LOOKUP_TIMEOUT => &LOOKUPS,
        "yt-dlp" => &DOWNLOADS,
        _ => return None,
    };
    lane.acquire().await.ok()
}

pub async fn spawn_with(cmd: &str, args: &[&str], opts: Opts) -> Result<Output> {
    let mut c = tokio::process::Command::new(cmd);
    c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(if opts.stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    if let Some(d) = &opts.cwd {
        c.current_dir(d);
    }
    for (k, v) in &opts.env {
        c.env(k, v);
    }
    if cmd == "magick" && !opts.trusted_input && !opts.env.iter().any(|(k, _)| k == "MAGICK_CONFIGURE_PATH") {
        if let Some(dir) = MAGICK_POLICY_DIR.get() {
            c.env("MAGICK_CONFIGURE_PATH", dir);
        }
    }
    // Only a few at once, the others wait for their turn
    let _turn = turn(cmd, opts.timeout).await;
    let (mut child, group) = Group::spawn(&mut c).map_err(|e| anyhow::anyhow!("failed to start {cmd}: {e}"))?;
    if let Some(input) = opts.stdin {
        use tokio::io::AsyncWriteExt;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&input).await.ok();
        }
    }
    let outgrown = async {
        match &opts.size_limit {
            Some(l) => l.wait_exceeded().await,
            None => std::future::pending().await,
        }
    };
    // `group` kills everything on the way out of the two failures (and when the caller gives up)
    let out = tokio::select! {
        r = child.wait_with_output() => r?,
        _ = tokio::time::sleep(opts.timeout) => bail!("Command '{cmd}' timed out after {:?}", opts.timeout),
        _ = outgrown => return Err(TooLarge.into()),
    };
    group.finished();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() && !opts.ignore_exit_code {
        bail!("Command '{cmd} {}' failed with code {:?}: {}", args.join(" "), out.status.code(), stderr.trim());
    }
    if !stderr.is_empty() && !opts.quiet {
        tracing::debug!("[{cmd}] {}", stderr.trim());
    }
    Ok(Output { stdout: out.stdout, stderr, code: out.status.code() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(pid: &str) -> bool {
        // a killed process whose parent hasn't collected it yet is a zombie (state Z)
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
    }

    async fn gone(pid: &str) -> bool {
        for _ in 0..50 {
            if !running(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// A tool that starts another one, whose process id ends up in `<dir>/child`.
    fn script(dir: &Path, more: &str) -> String {
        format!("sleep 60 & echo $! > {}/child; {more} wait", dir.display())
    }

    #[tokio::test]
    async fn a_timeout_kills_what_the_tool_started() {
        let dir = tempfile_dir();
        let opts = Opts { timeout: Duration::from_millis(500), ..Default::default() };
        let e = spawn_with("sh", &["-c", &script(&dir, "")], opts).await.err().unwrap();
        assert!(e.to_string().contains("timed out"), "{e}");
        let pid = std::fs::read_to_string(dir.join("child")).unwrap();
        assert!(gone(pid.trim()).await, "the child still runs");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_download_is_stopped_at_the_limit() {
        let dir = tempfile_dir();
        let limit = |max| Some(SizeLimit { dir: dir.clone(), prefix: "dl.".into(), max });
        let more = format!("head -c 300000 /dev/zero > {}/dl.part;", dir.display());
        let e = spawn_with("sh", &["-c", &script(&dir, &more)], Opts { size_limit: limit(200_000), ..Default::default() }).await.err().unwrap();
        assert!(e.is::<TooLarge>(), "{e}");
        let pid = std::fs::read_to_string(dir.join("child")).unwrap();
        assert!(gone(pid.trim()).await, "the child still runs");
        // within the limit: untouched (other files in the folder don't count)
        std::fs::write(dir.join("other"), vec![0; 900_000]).unwrap();
        let o = spawn_with("sh", &["-c", "sleep 0.6; echo ok"], Opts { size_limit: limit(300_000), ..Default::default() }).await.unwrap();
        assert_eq!(o.stdout_str().trim(), "ok");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// No more than a lane's tools at once; lookups and downloads don't wait for each other.
    #[tokio::test]
    async fn tools_take_turns() {
        let long = Duration::from_secs(600);
        let mut held = vec![];
        for _ in 0..DOWNLOADS.available_permits() {
            held.push(download_turn().await);
        }
        assert!(tokio::time::timeout(Duration::from_millis(100), turn("yt-dlp", long)).await.is_err(), "downloads are full");
        assert!(tokio::time::timeout(Duration::from_secs(5), turn("yt-dlp", LOOKUP_TIMEOUT)).await.unwrap().is_some());
        assert!(tokio::time::timeout(Duration::from_secs(5), turn("ffprobe", long)).await.unwrap().is_some());
        held.pop();
        assert!(tokio::time::timeout(Duration::from_secs(5), turn("yt-dlp", long)).await.unwrap().is_some());
    }

    /// One person's downloads wait for each other, not for (or before) anyone else's.
    #[tokio::test]
    async fn a_person_has_their_own_queue() {
        let cfg = |n: i64| crate::media::test_cfg(&format!("main:\n  downloads_per_user: {n}\n"));
        let soon = Duration::from_millis(100);
        let two = cfg(2);
        let a = own_download_turn(&two, "queue-Alice").await;
        let b = own_download_turn(&two, "queue-alice").await;
        assert!(tokio::time::timeout(soon, own_download_turn(&two, "queue-alice")).await.is_err(), "a third one waits");
        assert!(tokio::time::timeout(soon, own_download_turn(&two, "queue-bob")).await.is_ok(), "someone else's doesn't");
        drop(a);
        assert!(tokio::time::timeout(soon, own_download_turn(&two, "queue-alice")).await.is_ok());
        drop(b);
        assert!(!OWN_DOWNLOADS.iter().any(|e| e.key().0.starts_with("queue-")), "nothing is left behind");
        assert!(own_download_turn(&cfg(0), "queue-alice").await.is_none(), "0: no limit");
    }

    fn tempfile_dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("f0ckm-proc-{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}
