//! Captchas that are open (drawn or handed out, not answered yet), in memory and bounded, so that nobody
//! can use up the room for everybody else:
//!
//!   * an address has at most [`EACH`] open ones; one more and its oldest goes,
//!   * when all the room is taken, a part of it is freed ([`Open::make_room`]), first from the networks
//!     that hold the most. Somebody with one or two open ones keeps them longest.

use dashmap::DashMap;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};

/// Open captchas of one address. As many as it may ask for in a minute, so the one that goes has been
/// there for a minute at least.
const EACH: usize = 20;

/// Whose a captcha is.
#[derive(Clone)]
pub struct Holder {
    /// The address (`security::rate_key`)
    key: String,
    /// Its network: /24, IPv6 /48; of a Tor circuit the circuit itself
    net: String,
    /// .onion visitors Tor doesn't tell apart: one address for all of them, so it isn't held to [`EACH`]
    shared: bool,
}

impl Holder {
    pub fn of(req: &crate::http::Req) -> Holder {
        let ip = req.real_ip();
        let key = crate::security::rate_key(&ip);
        Holder { net: crate::security::network(&ip).unwrap_or_else(|| key.clone()), shared: crate::cap_wait::address(req).is_none(), key }
    }

    #[cfg(test)]
    pub fn test(key: &str, net: &str) -> Holder {
        Holder { key: key.into(), net: net.into(), shared: false }
    }
}

struct Entry<T> {
    value: T,
    expires: i64,
    holder: Holder,
}

pub struct Open<T> {
    entries: DashMap<String, Entry<T>>,
    /// Address -> its ids, oldest first (used up ones are dropped when the next one comes)
    by_address: DashMap<String, VecDeque<String>>,
    max: usize,
    making_room: AtomicBool,
}

impl<T: Clone> Open<T> {
    pub fn new(max: usize) -> Open<T> {
        Open { entries: DashMap::new(), by_address: DashMap::new(), max, making_room: AtomicBool::new(false) }
    }

    pub fn get(&self, id: &str) -> Option<T> {
        self.entries.get(id).filter(|e| e.expires > crate::util::now_ms()).map(|e| e.value.clone())
    }

    /// Use one up; `None`: no such one, or too old.
    pub fn take(&self, id: &str) -> Option<T> {
        self.entries.remove(id).filter(|(_, e)| e.expires > crate::util::now_ms()).map(|(_, e)| e.value)
    }

    pub fn put(&self, holder: Holder, id: String, value: T, ttl_ms: i64) {
        if self.entries.len() >= self.max {
            self.make_room();
        }
        let (key, shared) = (holder.key.clone(), holder.shared);
        self.entries.insert(id.clone(), Entry { value, expires: crate::util::now_ms() + ttl_ms, holder });
        // (the lock on an address is taken before one on an entry, never the other way round)
        let mut ids = self.by_address.entry(key).or_default();
        ids.retain(|i| *i != id && self.entries.contains_key(i));
        ids.push_back(id);
        while !shared && ids.len() > EACH {
            if let Some(oldest) = ids.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    /// Drop what is too old.
    pub fn sweep(&self) {
        let now = crate::util::now_ms();
        self.entries.retain(|_, e| e.expires > now);
        self.by_address.retain(|_, ids| {
            ids.retain(|i| self.entries.contains_key(i));
            !ids.is_empty()
        });
    }

    /// Free a tenth of the room: of every network's the newest goes last, and among equals the oldest goes
    /// first. All at once, so that a flood doesn't make every request look through everything.
    fn make_room(&self) {
        if self.making_room.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut all: Vec<(String, String, i64)> = self.entries.iter().map(|e| (e.key().clone(), e.holder.net.clone(), e.expires)).collect();
        all.sort_unstable_by_key(|(.., expires)| std::cmp::Reverse(*expires));
        let mut held: HashMap<String, usize> = HashMap::new();
        let mut ranked: Vec<(usize, i64, String)> = all
            .into_iter()
            .map(|(id, net, expires)| {
                let n = held.entry(net).or_default();
                *n += 1;
                (*n, -expires, id)
            })
            .collect();
        ranked.sort_unstable_by(|a, b| b.cmp(a));
        let drop = (self.max / 10).max(1) + ranked.len().saturating_sub(self.max);
        tracing::warn!("[CAP] {} captchas open, dropping {drop} of those who hold the most", ranked.len());
        for (.., id) in ranked.into_iter().take(drop) {
            self.entries.remove(&id);
        }
        self.making_room.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_keeps_its_latest() {
        let open = Open::new(1000);
        let a = Holder::test("a", "net");
        for i in 0..EACH + 3 {
            open.put(a.clone(), format!("a{i}"), i, 60_000);
        }
        assert_eq!((open.get("a2"), open.get("a3"), open.entries.len()), (None, Some(3), EACH));
        // used up ones don't count
        assert_eq!((open.take("a4"), open.take("a4")), (Some(4), None));
        open.put(a.clone(), "x".into(), 0, 60_000);
        assert_eq!(open.get("a3"), Some(3));
        // one address for everybody: not held to it
        let shared = Holder { shared: true, ..Holder::test("s", "s") };
        (0..EACH + 3).for_each(|i| open.put(shared.clone(), format!("s{i}"), i, 60_000));
        assert!(open.get("s0").is_some());
        // too old
        open.put(a, "old".into(), 0, -1);
        assert_eq!(open.get("old"), None);
        open.sweep();
        assert!(!open.entries.contains_key("old"));
    }

    #[test]
    fn a_flood_pushes_out_its_own() {
        let open = Open::new(1000);
        // somebody's only one, older than all of the flood's
        open.put(Holder::test("me", "me"), "mine".into(), 0, 60_000);
        for i in 0..5000 {
            open.put(Holder::test(&format!("bot{}", i % 2500), &format!("net{}", i % 50)), format!("b{i}"), i, 120_000);
        }
        assert!(open.entries.len() <= 1000, "{}", open.entries.len());
        assert_eq!(open.get("mine"), Some(0));
        assert!(open.get("b4999").is_some(), "the newest gets in");
    }
}
