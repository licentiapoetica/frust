//! Cookies of a YouTube account for yt-dlp (set at /admin/chatbots): YouTube refuses servers it takes
//! for bots, Tor above all, unless someone is logged in. Kept in `site_settings` (`config:youtube_cookies`)
//! next to the bots' logins and laid over the config the same way (crate::site_config). They never
//! come back out in a page, an answer or a log.

use crate::config::Config;
use std::path::{Path, PathBuf};

/// Config key: the cookies as a Netscape cookie file, empty for none.
pub const KEY: &str = "youtube_cookies";
const MAX_LEN: usize = 64 * 1024;

/// Whether cookies are saved.
pub fn saved(cfg: &Config) -> bool {
    cfg.str(KEY).is_some_and(|c| !c.is_empty())
}

/// What a browser extension exported (cookies.txt), checked: only YouTube's cookies are kept.
pub fn parse(text: &str) -> Result<String, &'static str> {
    if text.len() > MAX_LEN {
        return Err("That is too long. Export only the cookies of youtube.com.");
    }
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    let (mut any, mut login) = (false, false);
    for line in text.lines().map(str::trim) {
        // (HttpOnly cookies look like comments)
        if line.is_empty() || line.starts_with('#') && !line.starts_with("#HttpOnly_") {
            continue;
        }
        // pasting can turn the tabs into spaces
        let mut f: Vec<&str> = line.split('\t').collect();
        if f.len() != 7 {
            f = line.split_whitespace().collect();
        }
        if f.len() != 7 || f[4].parse::<f64>().is_err() {
            continue;
        }
        any = true;
        let domain = f[0].trim_start_matches("#HttpOnly_").trim_start_matches('.').to_lowercase();
        if domain != "youtube.com" && !domain.ends_with(".youtube.com") {
            continue;
        }
        login |= matches!(f[5], "LOGIN_INFO" | "SID" | "__Secure-1PSID" | "__Secure-3PSID");
        out.push_str(&f.join("\t"));
        out.push('\n');
    }
    match (any, login) {
        (false, _) => Err("That is no cookies.txt. Export it in the Netscape format."),
        (_, false) => Err("There is no YouTube login in it. Log in on youtube.com first, then export its cookies."),
        _ => Ok(out),
    }
}

pub fn is_youtube(link: &str) -> bool {
    let Ok(u) = url::Url::parse(link) else { return false };
    let host = u.host_str().unwrap_or("").to_lowercase();
    ["youtube.com", "youtu.be"].iter().any(|d| host == *d || host.strip_suffix(d).is_some_and(|h| h.ends_with('.')))
}

/// Why YouTube gave no video, from what yt-dlp printed. `cookies`: it had an account's.
pub fn refusal(err: &str, cookies: bool) -> Option<String> {
    let line = err.lines().map(str::trim).find_map(|l| l.strip_prefix("ERROR: [youtube] ").or_else(|| l.split_once("ERROR: [youtube] ").map(|(_, r)| r)))?;
    // ("<video id>: <reason>")
    let why = line.split_once(": ").map_or(line, |(_, w)| w);
    if why.contains("not a bot") {
        let hint = if cookies {
            "the YouTube cookies on /admin/chatbots don't help (any more)"
        } else {
            "it does that to Tor and many proxies; an admin can let YouTube go without the proxy (/admin/settings) or add YouTube cookies (/admin/chatbots)"
        };
        return Some(format!("it takes this server for a bot ({hint})"));
    }
    let why = why.split("; please report").next().unwrap_or(why).trim();
    Some(why.chars().take(300).collect::<String>()).filter(|w| !w.is_empty())
}

/// The cookies as a file for one run of yt-dlp, which writes to it: each run gets its own, gone
/// with this value.
pub struct CookieFile(PathBuf);

impl CookieFile {
    /// `None`: no cookies are saved, or the link isn't YouTube's.
    pub fn for_link(cfg: &Config, link: &str) -> Option<Self> {
        let text = cfg.str(KEY).filter(|c| !c.is_empty() && is_youtube(link))?;
        let file = Self(cfg.paths.tmp.join(format!("yt-cookies-{}.txt", crate::util::random_hex(12))));
        if let Err(e) = write_private(&file.0, text) {
            tracing::error!("[YOUTUBE] writing the cookies for yt-dlp failed: {e}");
            return None;
        }
        Some(file)
    }

    /// yt-dlp's arguments for it.
    pub fn args(&self) -> [String; 2] {
        ["--cookies".into(), self.0.to_string_lossy().into_owned()]
    }
}

impl Drop for CookieFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_youtube_cookies_only() {
        let c = parse("# Netscape HTTP Cookie File\r\n.youtube.com\tTRUE\t/\tTRUE\t1893456000\tPREF\ta=b\r\n#HttpOnly_.youtube.com TRUE / TRUE 1893456000 LOGIN_INFO x:y\n.google.com\tTRUE\t/\tTRUE\t1\tSID\tGOOGLE\n.notyoutube.com\tTRUE\t/\tTRUE\t1\tSID\tOTHER\n").unwrap();
        assert_eq!(
            c,
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t1893456000\tPREF\ta=b\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1893456000\tLOGIN_INFO\tx:y\n"
        );
        assert!(parse("{\"json\": 1}").unwrap_err().contains("Netscape"));
        assert!(parse(".youtube.com\tTRUE\t/\tTRUE\t1\tPREF\ta").unwrap_err().contains("no YouTube login"));
    }

    #[test]
    fn says_why_youtube_refused() {
        let err = |l: &str| format!("Command 'yt-dlp --proxy http://u:p@127.0.0.1:1' failed with code Some(1): WARNING: [youtube] x: hm\n{l}");
        let bot = refusal(&err("ERROR: [youtube] jNQXAC9IVRw: Sign in to confirm you’re not a bot. Use --cookies"), false).unwrap();
        assert!(bot.contains("without the proxy") && !bot.contains("127.0.0.1"), "{bot}");
        assert_eq!(
            refusal(&err("ERROR: [youtube] x: No video formats found!; please report this issue on  https://e.org"), false).unwrap(),
            "No video formats found!"
        );
        assert_eq!(refusal("Command 'yt-dlp' failed with code Some(1): ERROR: [youtube] x: Video unavailable", true).unwrap(), "Video unavailable");
        assert_eq!(refusal("Command 'yt-dlp' timed out", false), None);
    }

    #[test]
    fn only_youtube_links_get_them() {
        for l in ["https://www.youtube.com/watch?v=x", "https://youtu.be/x", "https://music.youtube.com/watch?v=x"] {
            assert!(is_youtube(l), "{l}");
        }
        for l in ["https://evil.example/youtube.com", "https://notyoutube.com/x", "https://youtube.com.evil.example/", "https://youtube.com@evil.example/"] {
            assert!(!is_youtube(l), "{l}");
        }
    }
}
