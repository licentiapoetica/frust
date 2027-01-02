//! Image captcha for visitors without JavaScript: Cap (cap.rs) is a proof of work that runs in the
//! browser, so the login / register modals show this instead when JavaScript is off.
//!
//! The page carries a random id (`nojs_captcha_id`, tpl.rs) in a hidden `cap-image-id` field and
//! in the URL of a small frame, GET /api/cap/image/<id>/frame (views/cap-image-frame.html), which
//! shows GET /api/cap/image/<id>. That picks the characters for the id on first request and draws
//! them; the form sends them back as `cap-image-answer`, checked once by [`check`] (through
//! `cap::verify_form`). Only the answer and a drawing seed are kept, in memory, so asking for the
//! same id again gives the same picture (no averaging over many distortions).
//!
//! Clicking the picture loads the frame with `?new`, which drops the id's characters, so the image
//! comes with new ones. Only the frame reloads: what the visitor typed in the form stays, and the
//! form's id stays valid.
//!
//! The frame only loads without JavaScript: it sits in `.lm-imgcap`, hidden (f0ckm.css) when
//! JavaScript runs, and is `loading="lazy"`, which browsers don't fetch while hidden.
//!
//! After several wrong answers in a row there is no new picture for a while (cap_wait.rs): the frame says
//! how long and comes back by itself (a refresh, no script), the widget counts down.
//!
//! Drawing takes the processor a few milliseconds, every time a picture is loaded. So that nobody can
//! keep the server busy with it, an address may load only so many ([`LOADS_PER_IP_MINUTE`]), known
//! pictures included, and only a few are drawn at a time, on threads that don't answer requests
//! ([`drawn`]). Open pictures are bounded as well (cap_open.rs).
//!
//! Where moving letters are chosen (`cap::Kind::Letters`), the picture is the moving one
//! ([`crate::cap_motion`]) and everybody gets it: with JavaScript the widget is `<cap-letters>`
//! (public/s/cap/human.js), which asks GET /api/cap/human for a picture and trades the characters for
//! a form token (POST /api/cap/human). Cap's puzzles, which any program solves, are refused in those
//! places (cap.rs). A board can ask for moving letters on its own (`boards.captcha`). The frame and
//! the picture carry `?letters`, and the id is another one than the still picture's
//! (views/snippets/cap-image-id.html), so forms with either kind can be on one page.
//!
//! IPs with repeated failed logins / registrations (`security::needs_hard_captcha`) get 7
//! characters instead of 5 and need such an image where a hard Cap challenge is needed. The moving
//! picture has as many as the settings say (`cap.letters_min`, `cap.letters_max`), and two more then.

use crate::cap::Captcha;
use crate::http::{Req, Res, Router, json_resp, raw};
use crate::state::AppState;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::sync::Semaphore;

const TTL_MS: i64 = 10 * 60 * 1000;
/// Upper bound on open images (cap_open.rs), so a flood can't grow memory without limit.
const MAX_PENDING: usize = 20_000;
/// New images one IP may request per minute.
const IMAGES_PER_IP_MINUTE: u32 = 20;
/// Images one IP may load per minute: the new ones, and again in other colours (the theme's).
const LOADS_PER_IP_MINUTE: u32 = 60;
/// How long a picture waits for its turn to be drawn before its visitor is sent away.
const DRAW_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// No look-alikes (0/O, 1/I/L, 2/Z, 5/S, 6/G, 8/B)
const CHARS: &[u8] = b"ACDEFHJKMNPRTUVWXY345679";
/// Most characters in a moving picture: two full rows.
const MAX_LETTERS: i64 = 8;
const W: usize = 340;
const H: usize = 100;

#[derive(Clone)]
struct Pending {
    answer: String,
    seed: u64,
    hard: bool,
    /// Moving letters
    moving: bool,
}

static PENDING: Lazy<crate::cap_open::Open<Pending>> = Lazy::new(|| crate::cap_open::Open::new(MAX_PENDING));
static IP_HITS: Lazy<DashMap<String, (i64, u32)>> = Lazy::new(DashMap::new);
static IP_LOADS: Lazy<DashMap<String, (i64, u32)>> = Lazy::new(DashMap::new);
/// A quarter of the processor's cores may draw at the same time.
static DRAWING: Lazy<Arc<Semaphore>> = Lazy::new(|| Arc::new(Semaphore::new(std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).max(1)))));
static LAST_SWEEP: AtomicI64 = AtomicI64::new(0);

pub fn register(r: &mut Router) {
    r.get(r"^\/api\/cap\/image\/(?<id>[0-9a-f]{16,64})\/?$", image);
    r.get(r"^\/api\/cap\/image\/(?<id>[0-9a-f]{16,64})\/frame\/?$", frame);
    r.get(r"^\/api\/cap\/human\/?$", human_new);
    r.post(r"^\/api\/cap\/human\/?$", human_answer);
}

fn no_store(v: Value) -> Res {
    let mut r = json_resp(&v, 200);
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(r)
}

/// Moving letters are asked for somewhere: in some place of the site, or by a board.
fn letters_used(st: &AppState) -> bool {
    crate::cap::in_use(&st.cfg(), crate::cap::Kind::Letters) || crate::boards::list(st).iter().any(crate::boards::Board::wants_letters)
}

/// GET /api/cap/human → { id, length, rows }: a picture for the widget, at /api/cap/image/<id>.
async fn human_new(st: AppState, req: Req) -> Res {
    if !letters_used(&st) {
        return Ok(raw(404, ""));
    }
    let wait = crate::cap_wait::left(&st, &req).await;
    if wait > 0 {
        return no_store(json!({ "success": false, "error": "wait", "wait": wait }));
    }
    let id = new_id();
    match open(&st, &req, &id, true).await {
        Some((answer, ..)) => no_store(json!({ "success": true, "id": id, "length": answer.len(), "rows": letter_rows(answer.len()) })),
        None => no_store(json!({ "success": false, "error": "Too many requests, try again in a minute" })),
    }
}

/// POST /api/cap/human { id, answer } → { token } for the form's `cap-token`. One try per picture.
async fn human_answer(st: AppState, mut req: Req) -> Res {
    if !letters_used(&st) {
        return Ok(raw(404, ""));
    }
    let body = req.post_value().await;
    let field = |k: &str| body.get(k).and_then(Value::as_str);
    let hard = field("id").and_then(|id| PENDING.get(id).map(|p| p.hard)).unwrap_or(false);
    if !matches!(check(&st, &req, field("id"), field("answer"), false, false).await, Captcha::Ok) {
        return no_store(json!({ "success": false, "error": "wrong" }));
    }
    match crate::cap::issue(hard, true) {
        Some(token) => no_store(json!({ "success": true, "token": token })),
        None => no_store(json!({ "success": false, "error": "Server busy, try again later" })),
    }
}

/// The picture as a link to itself with `?new` (see the module docs).
async fn frame(st: AppState, req: Req) -> Res {
    let letters = req.query("letters").is_some() && letters_used(&st);
    if !letters && !crate::cap::enabled(&st.cfg()) {
        return Ok(raw(404, ""));
    }
    let id = req.param("id").unwrap_or("").to_string();
    let wait = crate::cap_wait::left(&st, &req).await;
    if wait == 0 && req.query("new").is_some() {
        PENDING.take(&id);
    }
    // In both URLs, so neither the frame nor the picture comes from the browser's cache
    let v = crate::util::random_hex(4);
    let mut data = json!({ "id": id, "v": v, "letters": letters });
    if wait > 0 {
        data["wait"] = json!(crate::cap_wait::clock(wait));
        // Often enough that the time shown is about right
        data["refresh"] = json!(wait.min(if wait > 60 { 15 } else { 5 }));
    }
    let mut r = crate::http::html(crate::tpl::render(&st, Some(&req), "cap-image-frame", data));
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(r)
}

/// A fresh id for a page's image captcha.
pub fn new_id() -> String {
    crate::util::random_hex(16)
}

enum Answer {
    Missing,
    /// No such picture (any more)
    Gone,
    Wrong,
    Right {
        hard: bool,
        moving: bool,
    },
}

/// Compare an answer with its picture, which is used up either way.
fn take(id: Option<&str>, answer: Option<&str>) -> Answer {
    let Some((id, answer)) = given(id, answer) else { return Answer::Missing };
    match PENDING.take(id) {
        Some(p) if crate::util::ct_eq(&p.answer, &answer) => Answer::Right { hard: p.hard, moving: p.moving },
        Some(_) => Answer::Wrong,
        None => Answer::Gone,
    }
}

/// The id and the characters as they are compared; `None`: one of them is empty.
fn given<'a>(id: Option<&'a str>, answer: Option<&str>) -> Option<(&'a str, String)> {
    let id = id.map(str::trim).filter(|i| !i.is_empty())?;
    let answer = answer?.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    (!answer.is_empty()).then_some((id, answer))
}

/// Check the image captcha of a form once. `letters`: only moving ones pass. `need_hard`: only an image
/// drawn for a hard captcha passes. Wrong answers are counted, and none is taken from a visitor who has
/// to wait for them (cap_wait.rs).
pub async fn check(st: &AppState, req: &Req, id: Option<&str>, answer: Option<&str>, letters: bool, need_hard: bool) -> Captcha {
    if given(id, answer).is_some() && crate::cap_wait::left(st, req).await > 0 {
        return Captcha::Failed;
    }
    match take(id, answer) {
        Answer::Missing => Captcha::Missing,
        Answer::Right { hard, moving } if (hard || !need_hard) && (moving || !letters) => {
            crate::cap_wait::right(st, req).await;
            Captcha::Ok
        }
        Answer::Wrong => {
            crate::cap_wait::wrong(st, req).await;
            Captcha::Failed
        }
        _ => Captcha::Failed,
    }
}

/// `?c=<ground><dots>`: the colours of the moving picture, two times RRGGBB (human.js: the theme's).
fn picture_colors(c: Option<&str>) -> [[u8; 3]; 2] {
    let parsed = c.filter(|c| c.len() == 12).and_then(|c| hex::decode(c).ok());
    match parsed.as_deref() {
        Some(&[a, b, c, d, e, f]) => [[a, b, c], [d, e, f]],
        _ => crate::cap_motion::GREYS,
    }
}

async fn image(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let id = req.param("id").unwrap_or("").to_string();
    // The widget's (known already), or the frame's
    let known = PENDING.get(&id).is_some();
    let letters = req.query("letters").is_some() && letters_used(&st);
    if !known && !letters && !crate::cap::enabled(&cfg) {
        return Ok(raw(404, ""));
    }
    if over(&IP_LOADS, &req.real_ip(), crate::util::now_ms(), LOADS_PER_IP_MINUTE) {
        return Ok(raw(429, ""));
    }
    let Some((answer, seed, moving)) = open(&st, &req, &id, letters).await else { return Ok(raw(429, "")) };
    let colors = picture_colors(req.query("c"));
    let body = drawn(move || {
        if moving {
            let mut rng = Rng(seed);
            let mask = moving_mask(&answer, &mut rng);
            crate::cap_motion::gif(&mask, colors, move || rng.next())
        } else {
            encode_png(&draw(&answer, seed), W, H)
        }
    });
    let Some(body) = body.await else { return Ok(raw(503, "")) };
    let kind = if moving { "image/gif" } else { "image/png" };
    let mut r = raw(200, body);
    let h = r.headers_mut();
    h.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static(kind));
    h.insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(r)
}

/// Draw a picture when it is its turn. `None`: too many are waiting.
async fn drawn(draw: impl FnOnce() -> Vec<u8> + Send + 'static) -> Option<Vec<u8>> {
    let turn = tokio::time::timeout(DRAW_WAIT, DRAWING.clone().acquire_owned()).await.ok()?.ok()?;
    let draw = move || {
        // Held until it is drawn, also when the visitor has gone meanwhile
        let _turn = turn;
        draw()
    };
    tokio::task::spawn_blocking(draw).await.inspect_err(|e| tracing::error!("[CAP] drawing: {e}")).ok()
}

/// How many characters a moving picture gets: `cap.letters_min`, or one of the numbers from there to
/// `cap.letters_max`, picked by `random`. Two more when `hard`.
fn letter_count(cfg: &crate::config::Config, hard: bool, random: u8) -> usize {
    let least = cfg.int_or("cap.letters_min", 4).clamp(3, MAX_LETTERS);
    let most = cfg.int_or("cap.letters_max", 0).clamp(least, MAX_LETTERS);
    let count = least + i64::from(random) % (most - least + 1);
    (count + if hard { 2 } else { 0 }).min(MAX_LETTERS) as usize
}

/// The characters and drawing seed of a picture, chosen the first time its id is asked for. `None`:
/// too many of them. `moving` counts for a new one; one that is there stays what it is.
async fn open(st: &AppState, req: &Req, id: &str, moving: bool) -> Option<(String, u64, bool)> {
    let now = crate::util::now_ms();
    sweep(now);
    let existing = PENDING.get(id).map(|p| (p.answer, p.seed, p.moving));
    match existing {
        Some(a) => Some(a),
        None => {
            if crate::cap_wait::left(st, req).await > 0 || over(&IP_HITS, &req.real_ip(), now, IMAGES_PER_IP_MINUTE) {
                return None;
            }
            let hard = crate::security::needs_hard_captcha(st, &req.real_ip()).await;
            let count = match (moving, hard) {
                (true, _) => letter_count(&st.cfg(), hard, crate::util::random_bytes(1)[0]),
                (false, false) => 5,
                (false, true) => 7,
            };
            let bytes = crate::util::random_bytes(count + 8);
            let (chars, seed) = bytes.split_at(bytes.len() - 8);
            let answer: String = chars.iter().map(|b| CHARS[*b as usize % CHARS.len()] as char).collect();
            let seed = u64::from_le_bytes(seed.try_into().unwrap_or([7; 8])) | 1;
            PENDING.put(crate::cap_open::Holder::of(req), id.to_string(), Pending { answer: answer.clone(), seed, hard, moving }, TTL_MS);
            Some((answer, seed, moving))
        }
    }
}

fn sweep(now: i64) {
    let last = LAST_SWEEP.load(Ordering::Relaxed);
    if now - last < 60_000 || LAST_SWEEP.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    PENDING.sweep();
    for hits in [&IP_HITS, &IP_LOADS] {
        hits.retain(|_, (start, _)| now - *start < 60_000);
    }
}

/// One more from this IP; whether that is more than `max` within a minute.
fn over(hits: &DashMap<String, (i64, u32)>, ip: &str, now: i64, max: u32) -> bool {
    let mut e = hits.entry(crate::security::rate_key(ip)).or_insert((now, 0));
    if now - e.0 >= 60_000 {
        *e = (now, 0);
    }
    e.1 += 1;
    e.1 > max
}

// ── Drawing ─────────────────────────────────────────────────────────────────

/// xorshift64*, seeded per image (drawing only; the answer comes from the OS RNG)
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// 0.0 .. 1.0
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

/// 5x7 bitmaps of [`CHARS`], rows top to bottom, bit 4 = left column
fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        b'C' => [0x0f, 0x10, 0x10, 0x10, 0x10, 0x10, 0x0f],
        b'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        b'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        b'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        b'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        b'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0c],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        b'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        b'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        b'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        b'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        b'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1b, 0x11],
        b'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        b'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        b'3' => [0x1e, 0x01, 0x01, 0x0e, 0x01, 0x01, 0x1e],
        b'4' => [0x11, 0x11, 0x11, 0x1f, 0x01, 0x01, 0x01],
        b'5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        b'6' => [0x0e, 0x10, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        b'7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        b'9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x01, 0x0e],
        _ => [0; 7],
    }
}

/// Rows of characters in a moving picture: two from six on, so they don't have to get smaller.
fn letter_rows(count: usize) -> usize {
    if count > 5 { 2 } else { 1 }
}

/// Where the characters of the moving picture are: big and bold, a little turned.
fn moving_mask(text: &str, rng: &mut Rng) -> Vec<bool> {
    use crate::cap_motion::{H, W};
    let rows = letter_rows(text.len());
    let per_row = text.len().div_ceil(rows).max(1);
    let mut mask = vec![false; W * H * rows];
    let step = (W as f32 - 8.0) / per_row as f32;
    let (sx, sy) = ((step / 6.2).min(6.2), 6.2);
    for (i, c) in text.bytes().enumerate() {
        let bits = glyph(c);
        let (row, col) = (i / per_row, i % per_row);
        // A shorter last row is centred
        let in_row = per_row.min(text.len() - row * per_row);
        let left = (W as f32 - step * in_row as f32) / 2.0;
        let (cx, cy) = (left + step * (col as f32 + 0.5) + rng.range(-1.0, 1.0), H as f32 * (row as f32 + 0.5) + rng.range(-1.5, 1.5));
        let (sin, cos) = rng.range(-0.12, 0.12).sin_cos();
        for (p, m) in mask.iter_mut().enumerate() {
            let (dx, dy) = ((p % W) as f32 - cx, (p / W) as f32 - cy);
            let on = |ox: f32, oy: f32| {
                let u = (dx * cos + dy * sin + ox) / sx + 2.5;
                let v = (-dx * sin + dy * cos + oy) / sy + 3.5;
                u >= 0.0 && v >= 0.0 && (u as usize) < 5 && (v as usize) < 7 && bits[v as usize] & (0x10 >> u as usize) != 0
            };
            // Thickened by a dot, so diagonal strokes stay joined
            *m |= on(0.0, 0.0) || on(1.0, 0.0) || on(-1.0, 0.0) || on(0.0, 1.0) || on(0.0, -1.0);
        }
    }
    mask
}

/// Grayscale pixels (W x H): light, rotated, wobbling characters with crossing curves and specks
/// on a noisy dark ground.
fn draw(text: &str, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    let mut px: Vec<u8> = (0..W * H).map(|_| 18 + (rng.next() % 14) as u8).collect();
    let plot = |px: &mut Vec<u8>, x: i32, y: i32, v: u8| {
        if (0..W as i32).contains(&x) && (0..H as i32).contains(&y) {
            px[y as usize * W + x as usize] = v;
        }
    };

    let wave_amp = rng.range(3.0, 6.0);
    let wave_freq = rng.range(0.03, 0.06);
    let wave_phase = rng.range(0.0, std::f32::consts::TAU);
    let n = text.len().max(1);
    let step = (W as f32 - 40.0) / n as f32;
    for (i, c) in text.bytes().enumerate() {
        let bits = glyph(c);
        let cx = 20.0 + step * (i as f32 + 0.5) + rng.range(-4.0, 4.0);
        let cy = H as f32 / 2.0 + rng.range(-10.0, 10.0);
        let angle = rng.range(-0.45, 0.45);
        let (sin, cos) = angle.sin_cos();
        let sx = rng.range(6.0, 7.5);
        let sy = rng.range(6.5, 8.0);
        let shade = 190 + (rng.next() % 60) as u8;
        for y in (cy as i32 - 45)..(cy as i32 + 45) {
            for x in (cx as i32 - 40)..(cx as i32 + 40) {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy + wave_amp * (x as f32 * wave_freq + wave_phase).sin();
                let u = (dx * cos + dy * sin) / sx + 2.5;
                let v = (-dx * sin + dy * cos) / sy + 3.5;
                // Thickened a little, so diagonal strokes (cells touching at corners) stay joined
                let on = |u: f32, v: f32| u >= 0.0 && v >= 0.0 && (u as usize) < 5 && (v as usize) < 7 && bits[v as usize] & (0x10 >> u as usize) != 0;
                const R: f32 = 0.3;
                if on(u, v) || on(u - R, v - R) || on(u + R, v - R) || on(u - R, v + R) || on(u + R, v + R) {
                    plot(&mut px, x, y, shade);
                }
            }
        }
    }

    // Curves through the text, about as bright as it
    for _ in 0..3 {
        let (amp, freq, phase) = (rng.range(8.0, 25.0), rng.range(0.01, 0.04), rng.range(0.0, std::f32::consts::TAU));
        let base = rng.range(25.0, H as f32 - 25.0);
        let tilt = rng.range(-0.15, 0.15);
        let shade = 150 + (rng.next() % 80) as u8;
        for x in 0..W as i32 {
            let y = base + tilt * x as f32 + amp * (x as f32 * freq + phase).sin();
            plot(&mut px, x, y as i32, shade);
            plot(&mut px, x, y as i32 + 1, shade);
        }
    }
    // Specks
    for _ in 0..W * H / 25 {
        let (x, y) = ((rng.next() % W as u64) as i32, (rng.next() % H as u64) as i32);
        let v = if rng.next().is_multiple_of(2) { 30 + (rng.next() % 40) as u8 } else { 120 + (rng.next() % 100) as u8 };
        plot(&mut px, x, y, v);
    }
    px
}

// ── PNG (8-bit grayscale, uncompressed deflate: ~34 KB, no image crate needed) ──

fn encode_png(px: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut rows = Vec::with_capacity((w + 1) * h);
    for row in px.chunks(w) {
        rows.push(0); // filter: none
        rows.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = rows.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let len = b.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&rows).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", &ihdr[..]), (b"IDAT", &z[..]), (b"IEND", &[][..])] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &d in data {
        a = (a + d as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &d in data {
        crc ^= d as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
pub fn answer_of(id: &str) -> String {
    PENDING.get(id).map(|p| p.answer.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_takes_the_themes_colours() {
        assert_eq!(picture_colors(Some("ffffff0a0b0c")), [[255; 3], [10, 11, 12]]);
        for bad in [None, Some(""), Some("fff000"), Some("zzzzzz000000"), Some("é1234567890")] {
            assert_eq!(picture_colors(bad), crate::cap_motion::GREYS, "{bad:?}");
        }
    }

    #[test]
    fn png_checksums() {
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        let png = encode_png(&draw("AC3", 42), W, H);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.ends_with(&[0xae, 0x42, 0x60, 0x82]));
    }

    #[test]
    fn same_seed_same_picture() {
        assert_eq!(draw("AC3", 42), draw("AC3", 42));
        assert_ne!(draw("AC3", 42), draw("AC3", 43));
    }

    #[test]
    fn answer_works_once() {
        let put = |id: &str| {
            let p = Pending { answer: "AC3K7".into(), seed: 1, hard: false, moving: false };
            PENDING.put(crate::cap_open::Holder::test("test", "test"), id.into(), p, 60_000);
        };
        put("aa");
        assert!(matches!(take(Some("aa"), Some(" ac3 k7 ")), Answer::Right { hard: false, moving: false }));
        assert!(matches!(take(Some("aa"), Some("AC3K7")), Answer::Gone));
        put("bb");
        assert!(matches!(take(Some("bb"), Some("AC3K8")), Answer::Wrong));
        assert!(matches!(take(Some("bb"), Some("AC3K7")), Answer::Gone), "one try");
        assert!(matches!(take(Some("cc"), Some("")), Answer::Missing));
        assert!(matches!(take(None, Some("X")), Answer::Missing));
    }

    #[test]
    fn as_many_letters_as_set() {
        let counts = |cap: Value, hard: bool| {
            let cfg =
                crate::config::Config { raw: json!({ "cap": cap }), paths: crate::config::resolve_paths(std::path::Path::new("/tmp")), base: "/tmp".into() };
            (0..=255).map(|r| letter_count(&cfg, hard, r)).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>()
        };
        assert_eq!(counts(json!({}), false), [4]);
        assert_eq!(counts(json!({}), true), [6]);
        assert_eq!(counts(json!({ "letters_min": 4, "letters_max": 6 }), false), [4, 5, 6]);
        assert_eq!(counts(json!({ "letters_min": 4, "letters_max": 6 }), true), [6, 7, 8]);
        assert_eq!(counts(json!({ "letters_min": 6, "letters_max": 5 }), false), [6], "up to less than at least");
        assert_eq!(counts(json!({ "letters_min": 7, "letters_max": 8 }), true), [8]);
    }

    /// install.sh takes the limit for an own nginx from the example; the bundled one has the same.
    #[test]
    fn both_nginx_files_limit_captchas() {
        let (own, bundled) = (include_str!("../../config/nginx/own-proxy.example.conf"), include_str!("../../config/nginx/f0ck.conf"));
        let from = own.find("map $remote_addr").unwrap();
        let to = own.find("limit_req_zone $captcha_client").unwrap();
        let end = to + own[to..].find('\n').unwrap();
        assert!(bundled.contains(&own[from..end]));
        for line in ["limit_req zone=captcha burst=40 nodelay;", "limit_req_status 429;"] {
            assert!(own.contains(line) && bundled.contains(line), "{line}");
        }
    }

    #[test]
    fn every_char_has_a_glyph() {
        assert!(CHARS.iter().all(|c| glyph(*c).iter().any(|r| *r != 0)));
    }

    /// `F0CKM_DUMP_CAPTCHA=out.png cargo test cap_image` writes a sample (and the moving one as .gif)
    #[test]
    fn dump_sample() {
        if let Ok(out) = std::env::var("F0CKM_DUMP_CAPTCHA") {
            std::fs::write(&out, encode_png(&draw("KX7MP", 99), W, H)).unwrap();
            let mut rng = Rng(99);
            let mask = moving_mask("KX7MWN3", &mut rng);
            let eight = moving_mask("KX7MWNH4", &mut Rng(99)).iter().map(|m| if *m { 220 } else { 30 }).collect::<Vec<u8>>();
            std::fs::write(format!("{out}.mask.png"), encode_png(&eight, crate::cap_motion::W, eight.len() / crate::cap_motion::W)).unwrap();
            std::fs::write(format!("{out}.gif"), crate::cap_motion::gif(&mask, crate::cap_motion::GREYS, move || rng.next())).unwrap();
        }
    }
}
