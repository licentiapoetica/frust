//! Restarts a hung server (wiki: Decisions, "Monitoring").
//!
//! A task on the async runtime marks a heartbeat every few seconds; a plain OS thread checks it.
//! When the runtime stops running tasks for `F0CKM_WATCHDOG_SECS` (default 60, `0` turns the
//! watchdog off), the process exits with an error and Docker's restart policy starts it again.
//! A database outage doesn't count: the server keeps running and `/healthz` reports it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static BEAT: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Seconds without a heartbeat after which the server exits (None: off).
pub fn limit() -> Option<u64> {
    let secs = std::env::var("F0CKM_WATCHDOG_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60);
    (secs > 0).then_some(secs.max(10))
}

/// Whether the runtime ran the heartbeat within `limit` seconds of `now`.
pub fn alive(beat: u64, now: u64, limit: u64) -> bool {
    beat == 0 || now.saturating_sub(beat) < limit
}

/// Starts the heartbeat and the thread that watches it (server only, not CLI commands).
pub fn start() {
    let Some(limit) = limit() else {
        tracing::info!("[WATCHDOG] off (F0CKM_WATCHDOG_SECS=0)");
        return;
    };
    tokio::spawn(async {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            BEAT.store(now(), Ordering::Relaxed);
        }
    });
    let _ = std::thread::Builder::new().name("watchdog".into()).spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let beat = BEAT.load(Ordering::Relaxed);
            if !alive(beat, now(), limit) {
                // stderr directly: the logging may be what hangs
                eprintln!("[WATCHDOG] the server stopped responding for {}s; exiting so it gets restarted", now() - beat);
                std::process::exit(70);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn alive_until_the_limit() {
        assert!(super::alive(0, 1000, 60), "no beat yet");
        assert!(super::alive(1000, 1059, 60));
        assert!(!super::alive(1000, 1060, 60));
        assert!(super::alive(1000, 990, 60), "clock went back");
    }
}
