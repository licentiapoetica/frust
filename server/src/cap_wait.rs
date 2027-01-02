//! Waiting after wrong captchas: `cap.wait_after` (5; 0: never) wrong answers in a row from one address
//! and it gets no new picture for `cap.wait_seconds` (60). As many wrong ones again and the next wait is
//! longer ([`STEPS`]). A right answer, or a day without a wrong one, starts over.
//!
//! For the pictures with characters to type in (cap_image.rs), moving or still. Cap's puzzles are solved
//! by the browser, which doesn't get them wrong. While an address waits, answers to pictures it already
//! has aren't taken either, so fetching a pile of them first doesn't help.
//!
//! Counted in the database (`login_attempts`), so every server knows.

use crate::config::Config;
use crate::http::Req;
use crate::state::AppState;

const KIND: &str = "captcha_wrong";
/// How many times `cap.wait_seconds` the first, second, ... wait lasts; the last one stays.
const STEPS: [i64; 4] = [1, 5, 15, 60];
const DAY: i64 = 24 * 60 * 60;

/// Whose wrong answers count together. `None`: .onion visitors Tor doesn't tell apart
/// (crate::tor_listener); they all have one address, and one of them would make all the others wait.
pub fn address(req: &Req) -> Option<String> {
    let ip = req.real_ip();
    let shared = req.is_onion() && crate::security::plain_addr(&ip).is_none_or(|a| a.is_loopback());
    (!shared).then_some(ip)
}

fn after(cfg: &Config) -> usize {
    cfg.int_or("cap.wait_after", 5).clamp(0, 100) as usize
}

/// Seconds left to wait. `ages`: how many seconds ago the wrong answers were, latest first.
fn seconds_left(ages: &[i64], after: usize, seconds: i64) -> i64 {
    // (a day without one in between: what came before is forgotten)
    let in_a_row = ages.windows(2).position(|w| w[1] - w[0] >= DAY).map_or(ages.len(), |i| i + 1);
    let waits = in_a_row.checked_div(after).unwrap_or(0);
    if waits == 0 {
        return 0;
    }
    // From the answer that made it `after` (again); a few more may have been on their way with it
    let since = ages[in_a_row - waits * after];
    ((seconds * STEPS[waits.min(STEPS.len()) - 1]).min(DAY) - since).max(0)
}

/// Seconds until this visitor gets a picture again; 0: now.
pub async fn left(st: &AppState, req: &Req) -> i64 {
    let cfg = st.cfg();
    let after = after(&cfg);
    let Some(ip) = address(req).filter(|_| after > 0) else { return 0 };
    let ages = crate::security::recent_ages(st, &ip, KIND, 7 * DAY).await.unwrap_or_else(|e| {
        tracing::error!("[CAP] wrong answers: {e:#}");
        Vec::new()
    });
    seconds_left(&ages, after, cfg.int_or("cap.wait_seconds", 60).clamp(1, 3600))
}

pub async fn wrong(st: &AppState, req: &Req) {
    let Some(ip) = address(req).filter(|_| after(&st.cfg()) > 0) else { return };
    if let Err(e) = crate::security::remember(st, &ip, KIND).await {
        tracing::error!("[CAP] counting a wrong answer: {e:#}");
    }
}

pub async fn right(st: &AppState, req: &Req) {
    let Some(ip) = address(req) else { return };
    if let Err(e) = crate::security::forget(st, &ip, KIND).await {
        tracing::error!("[CAP] forgetting wrong answers: {e:#}");
    }
}

/// 75 → "1:15"
pub fn clock(seconds: i64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_get_longer() {
        let left = |ages: &[i64]| seconds_left(ages, 5, 60);
        assert_eq!(left(&[]), 0);
        assert_eq!(left(&[1, 2, 3, 4]), 0);
        assert_eq!(left(&[10, 20, 30, 40, 50]), 50);
        assert_eq!(left(&[60, 70, 80, 90, 95]), 0, "over");
        assert_eq!(left(&[5, 10, 20, 30, 40, 50]), 50, "one sent together with the fifth doesn't end it");
        let many = |n: usize| (0..n as i64).collect::<Vec<_>>();
        assert_eq!([10, 15, 20, 25, 500].map(|n| left(&many(n))), [300, 900, 3600, 3600, 3600]);
        assert_eq!(left(&[0, DAY, DAY + 1, DAY + 2, DAY + 3]), 0, "a day without one starts over");
        assert_eq!(seconds_left(&many(20), 5, 3600), DAY, "never more than a day");
        assert_eq!(seconds_left(&many(20), 0, 60), 0, "switched off");
        assert_eq!((clock(60), clock(9), clock(3600)), ("1:00".into(), "0:09".into(), "60:00".into()));
    }
}
