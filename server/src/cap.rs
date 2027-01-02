//! Cap proof-of-work CAPTCHA (https://trycap.dev), server side. Port of @cap.js/server 4.0.5.
//!
//! The widget (public/s/cap/cap.min.js) POSTs /api/cap/challenge, solves `c` SHA-256 puzzles derived
//! from the challenge token, POSTs the nonces to /api/cap/redeem and puts the token it gets back in
//! the form as `cap-token`. A form handler checks that token once with [`verify`].
//!
//! Challenges and redeemed tokens live in memory (single server process): both are single-use and
//! expire (challenges after 10 minutes, tokens after 20).
//!
//! Settings (admin panel → Site settings → Captcha, `cap.*`): `enabled` (the old
//! `recaptcha.enabled` was taken over once), `challenge_count` (50), `difficulty` (4 hex digits =
//! 16 bits per puzzle), and for uploads and comments `uploads` / `comments`
//! ("off", "anon", "all") with `pass_minutes` (10; 0 = every time) and `pass_minutes_anon`
//! (anonymous accounts).
//!
//! Which captcha ([`Kind`]): Cap's puzzles, or moving letters to type in (cap_image.rs,
//! cap_motion.rs). `cap.kind` is the site's, `cap.kind_guest` the one for visitors who aren't logged in
//! ("default": the site's), `cap.kind_<place>` the one of a [`Place`] for everybody ("default": the
//! guests' or the site's; "off": none there). A form takes only the kind of its place ([`verify_form`]).
//!
//! Login and register: an IP with `security::CAPTCHA_AFTER_FAILURES` failed logins or registrations
//! gets a harder challenge (`hard_challenge_count`, 0: 4x `challenge_count`; `hard_difficulty`,
//! 0: `difficulty`). Login then needs a captcha, register (which always needs one) a hard one.
//! Tokens remember whether their challenge was hard, so easy ones solved earlier don't count.

use crate::config::Config;
use crate::http::{Req, Res, Router, json_resp};
use crate::state::AppState;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};

const CHALLENGE_TTL_MS: i64 = 10 * 60 * 1000;
const TOKEN_TTL_MS: i64 = 20 * 60 * 1000;
/// Hex chars of salt per puzzle. The widget's wasm solver needs salt + nonce digits < 56 bytes.
const SALT_LEN: usize = 32;
/// Upper bound on open challenges/tokens, so a flood can't grow memory without limit.
const MAX_PENDING: usize = 50_000;
/// Challenges one IP may request per minute (the widget also solves speculatively in the background).
const CHALLENGES_PER_IP_MINUTE: u32 = 20;

struct Pending {
    expires: i64,
    count: usize,
    difficulty: usize,
    hard: bool,
}

struct Redeemed {
    expires: i64,
    /// Solved from a hard challenge (see the module docs).
    hard: bool,
}

static CHALLENGES: Lazy<DashMap<String, Pending>> = Lazy::new(DashMap::new);
/// `"<id>:<sha256(vertoken)>"` -> expiry (the plain token is only ever sent to the client).
static TOKENS: Lazy<DashMap<String, Redeemed>> = Lazy::new(DashMap::new);
/// First character of a token for moving letters (the others' start with a hex digit).
const LETTERS: char = 'm';
static IP_HITS: Lazy<DashMap<String, (i64, u32)>> = Lazy::new(DashMap::new);
static LAST_SWEEP: AtomicI64 = AtomicI64::new(0);

/// Cap is switched on (Site settings → Captcha; the old `recaptcha.enabled` was taken over once) and
/// must be solved: by everyone, .onion visitors and localhost included.
pub fn enabled(cfg: &Config) -> bool {
    cfg.truthy("cap.enabled")
}

/// Which captcha a place shows and takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Off,
    /// Cap's puzzles, solved by the browser (a still picture without JavaScript)
    Puzzles,
    /// Moving letters to type in (cap_image.rs)
    Letters,
}

impl Kind {
    /// For the templates (`captcha_<place>`); empty: none.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Off => "",
            Kind::Puzzles => "puzzles",
            Kind::Letters => "letters",
        }
    }
}

/// Where a captcha is asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    Register,
    /// After repeated failed logins
    Login,
    Report,
    Upload,
    Comment,
    Tag,
    /// Guests posting on a board without a captcha of its own
    Board,
}

impl Place {
    pub const ALL: [Place; 7] = [Place::Register, Place::Login, Place::Report, Place::Upload, Place::Comment, Place::Tag, Place::Board];

    fn config_key(self) -> &'static str {
        match self {
            Place::Register => "cap.kind_register",
            Place::Login => "cap.kind_login",
            Place::Report => "cap.kind_report",
            Place::Upload => "cap.kind_upload",
            Place::Comment => "cap.kind_comment",
            Place::Tag => "cap.kind_tag",
            Place::Board => "cap.kind_board",
        }
    }

    /// Nobody who is asked here is logged in.
    fn guests_only(self) -> bool {
        matches!(self, Place::Register | Place::Login | Place::Board)
    }

    /// The template variable with its kind.
    pub fn template_var(self) -> &'static str {
        match self {
            Place::Register => "captcha_register",
            Place::Login => "captcha_login",
            Place::Report => "captcha_report",
            Place::Upload => "captcha_upload",
            Place::Comment => "captcha_comment",
            Place::Tag => "captcha_tag",
            Place::Board => "captcha_board",
        }
    }
}

/// The captcha a visitor gets in a place; `Off` everywhere while captchas are switched off.
pub fn kind(cfg: &Config, place: Place, session: Option<&crate::session::Session>) -> Kind {
    if enabled(cfg) { chosen(cfg, place, session) } else { Kind::Off }
}

/// What is chosen for a place, whether captchas are on or not. `session`: `None` or a guest's
/// (crate::guest) for visitors who aren't logged in; anonymous accounts are.
pub fn chosen(cfg: &Config, place: Place, session: Option<&crate::session::Session>) -> Kind {
    chosen_for(cfg, place, session.is_none_or(|s| s.guest))
}

fn chosen_for(cfg: &Config, place: Place, guest: bool) -> Kind {
    let named = |key| match cfg.str(key) {
        Some("puzzles") => Some(Kind::Puzzles),
        Some("letters") => Some(Kind::Letters),
        _ => None,
    };
    if cfg.str(place.config_key()) == Some("off") {
        return Kind::Off;
    }
    named(place.config_key())
        .or_else(|| if guest || place.guests_only() { named("cap.kind_guest") } else { None })
        .or_else(|| named("cap.kind"))
        .unwrap_or(Kind::Puzzles)
}

/// Some place of the site asks for this kind, guests or accounts.
pub fn in_use(cfg: &Config, wanted: Kind) -> bool {
    enabled(cfg) && Place::ALL.into_iter().any(|p| [true, false].into_iter().any(|guest| chosen_for(cfg, p, guest) == wanted))
}

pub enum Captcha {
    Ok,
    Missing,
    Failed,
}

/// A form's captcha: its token (`cap-token`, works once) or, from visitors without JavaScript, the
/// picture (`cap-image-id` + `cap-image-answer`, cap_image.rs). `kind`: what the place asks for; with
/// moving letters nothing else passes. `hard`: only one from a hard challenge passes (login / register
/// after repeated failures); an easy one is used up and counts as failed.
pub async fn verify_form(st: &AppState, req: &Req, kind: Kind, token: Option<&str>, image_id: Option<&str>, image_answer: Option<&str>, hard: bool) -> Captcha {
    match verify_token(kind, token, hard) {
        Captcha::Missing => crate::cap_image::check(st, req, image_id, image_answer, kind == Kind::Letters, hard).await,
        r => r,
    }
}

/// [`verify_form`] for the token alone.
pub(crate) fn verify_token(kind: Kind, token: Option<&str>, hard: bool) -> Captcha {
    match token.map(str::trim) {
        _ if kind == Kind::Off => Captcha::Ok,
        Some(t) if kind == Kind::Letters && !t.is_empty() && !t.starts_with(LETTERS) => Captcha::Failed,
        t => check(t, hard),
    }
}

fn check(token: Option<&str>, need_hard: bool) -> Captcha {
    let Some(token) = token.map(str::trim).filter(|t| !t.is_empty()) else { return Captcha::Missing };
    let mut parts = token.split(':');
    let (Some(id), Some(vertoken), None) = (parts.next(), parts.next(), parts.next()) else { return Captcha::Failed };
    if id.is_empty() || vertoken.is_empty() {
        return Captcha::Failed;
    }
    let key = format!("{id}:{}", crate::util::sha256(vertoken));
    match TOKENS.remove(&key) {
        Some((_, t)) if t.expires > crate::util::now_ms() && (t.hard || !need_hard) => Captcha::Ok,
        _ => Captcha::Failed,
    }
}

/// A solved captcha's token, for tests of what asks for one.
#[cfg(test)]
pub(crate) fn test_token(hard: bool) -> String {
    let id = crate::util::random_hex(8);
    TOKENS.insert(format!("{id}:{}", crate::util::sha256("ver")), Redeemed { expires: crate::util::now_ms() + 60_000, hard });
    format!("{id}:ver")
}

pub fn register(r: &mut Router) {
    r.post(r"^\/api\/cap\/challenge\/?$", challenge);
    r.post(r"^\/api\/cap\/redeem\/?$", redeem);
    r.get(r"^\/api\/cap\/pass\/?$", pass_status);
    r.post(r"^\/api\/cap\/pass\/?$", pass_grant);
}

// ── Captcha for uploads, comments and tags ────────────────────────────────────────
//
// `cap.uploads` / `cap.comments` / `cap.tags`: "off" (default), "anon" (anonymous accounts and guests only) or "all".
// Who [`exempt`] names and API-key uploads never need it. Solving one captcha gives the account a
// pass for that action for `cap.pass_minutes` (default 10), so a multi-file upload or a few
// comments in a row don't each need a new one. `pass_minutes: 0` makes every upload and every
// comment need its own captcha: the pass is used up by the request that performs the action
// ([`take`]) and expires after [`SINGLE_PASS_MS`] when unused.

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    Upload,
    Comment,
    /// Adding tags to an item (those given with an upload belong to the upload)
    Tag,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::Upload, Scope::Comment, Scope::Tag];

    pub fn name(self) -> &'static str {
        match self {
            Scope::Upload => "upload",
            Scope::Comment => "comment",
            Scope::Tag => "tag",
        }
    }

    fn parse(s: &str) -> Option<Scope> {
        Scope::ALL.into_iter().find(|sc| sc.name() == s)
    }

    fn config_key(self) -> &'static str {
        match self {
            Scope::Upload => "cap.uploads",
            Scope::Comment => "cap.comments",
            Scope::Tag => "cap.tags",
        }
    }

    pub fn kind(self, cfg: &Config, session: &crate::session::Session) -> Kind {
        kind(
            cfg,
            match self {
                Scope::Upload => Place::Upload,
                Scope::Comment => Place::Comment,
                Scope::Tag => Place::Tag,
            },
            Some(session),
        )
    }
}

/// user id + scope -> pass expiry
static PASSES: Lazy<DashMap<(i64, Scope), i64>> = Lazy::new(DashMap::new);

/// This account solves no captchas once it is logged in (`cap.exempt`): "staff" (admins and moderators,
/// the default), "admins" or "none". Login doesn't know yet who it is, so it asks everyone.
pub fn exempt(cfg: &Config, session: Option<&crate::session::Session>) -> bool {
    session.is_some_and(|s| match cfg.str("cap.exempt") {
        Some("none") => false,
        Some("admins") => s.admin,
        _ => s.is_admin_or_mod(),
    })
}

/// This account has to solve a captcha for `scope` (ignoring any pass it already has).
pub fn needed(cfg: &Config, session: &crate::session::Session, scope: Scope) -> bool {
    if !enabled(cfg) || session.api_key_auth || exempt(cfg, Some(session)) {
        return false;
    }
    // Also accepts true/false (YAML 1.1 parsers read a bare `off` as false)
    match cfg.get(scope.config_key()) {
        Value::Bool(true) => true,
        Value::String(s) if s == "all" => true,
        Value::String(s) if s == "anon" => crate::settings::is_anon_session(Some(session)),
        _ => false,
    }
}

/// Scopes the current visitor needs a captcha for (for the page, to load the captcha popup).
pub fn scopes_needed(cfg: &Config, req: &Req) -> Vec<&'static str> {
    if !enabled(cfg) {
        return Vec::new();
    }
    let ask = |sc: &Scope| match req.session() {
        Some(s) => needed(cfg, s, *sc),
        None => crate::guest::captcha_scope(cfg, *sc),
    };
    Scope::ALL.into_iter().filter(ask).map(Scope::name).collect()
}

fn has_pass(session: &crate::session::Session, scope: Scope) -> bool {
    PASSES.get(&(session.id, scope)).map(|e| *e > crate::util::now_ms()).unwrap_or(false)
}

/// The request may go ahead: no captcha needed, or the account holds a valid pass. Doesn't use the
/// pass up, so it's for steps that come before the action itself (comment attachments).
pub fn allowed(cfg: &Config, session: &crate::session::Session, scope: Scope) -> bool {
    !enabled(cfg) || !needed(cfg, session, scope) || has_pass(session, scope)
}

/// Like [`allowed`], for the request that performs the action (an upload, posting a comment). With
/// `pass_minutes: 0` this uses up the pass, so the next action needs a new captcha.
pub fn take(cfg: &Config, session: &crate::session::Session, scope: Scope) -> bool {
    if !enabled(cfg) || !needed(cfg, session, scope) {
        return true;
    }
    let minutes = pass_minutes(cfg, session);
    if minutes > 0 {
        return has_pass(session, scope);
    }
    let now = crate::util::now_ms();
    // Atomic, so two parallel requests can't share one pass
    PASSES.remove_if(&(session.id, scope), |_, exp| *exp > now).is_some()
}

/// [`take`] for anyone who may post: a guest's pass (crate::guest) belongs to their address and is
/// kept in the database.
pub async fn take_any(st: &AppState, req: &Req, session: &crate::session::Session, scope: Scope) -> bool {
    let cfg = st.cfg();
    if !session.guest {
        return take(&cfg, session, scope);
    }
    if !needed(&cfg, session, scope) {
        return true;
    }
    let seconds = pass_ms(&cfg, session) / 1000;
    let r = if pass_minutes(&cfg, session) > 0 {
        crate::guest::has_pass(st, req, scope, seconds).await
    } else {
        crate::guest::use_pass(st, req, scope, seconds).await
    };
    r.unwrap_or_else(|e| {
        tracing::error!("[CAP] guest pass: {e:#}");
        false
    })
}

async fn grant_any(st: &AppState, req: &Req, session: &crate::session::Session, scope: Scope) -> bool {
    if !session.guest {
        grant(&st.cfg(), session, scope);
        return true;
    }
    crate::guest::grant_pass(st, req, scope).await.inspect_err(|e| tracing::error!("[CAP] guest pass: {e:#}")).is_ok()
}

/// [`take_any`] for a plain form: without JavaScript its picture captcha (cap_image.rs) stands in for the popup.
pub async fn take_form(st: &AppState, req: &mut Req, session: &crate::session::Session, scope: Scope) -> bool {
    let (id, answer) = (req.post_str("cap-image-id").await, req.post_str("cap-image-answer").await);
    take_answer(st, req, session, scope, id.as_deref(), answer.as_deref()).await
}

/// [`take_form`] with the form's `cap-image-id` and `cap-image-answer` (an upload's form isn't read by [`Req`]).
pub async fn take_answer(st: &AppState, req: &Req, session: &crate::session::Session, scope: Scope, id: Option<&str>, answer: Option<&str>) -> bool {
    if id.is_some() && matches!(verify_form(st, req, scope.kind(&st.cfg(), session), None, id, answer, false).await, Captcha::Ok) {
        grant_any(st, req, session, scope).await;
    }
    take_any(st, req, session, scope).await
}

/// How long a pass from `pass_minutes: 0` stays usable when nothing uses it.
const SINGLE_PASS_MS: i64 = 5 * 60 * 1000;

/// Pass length for this account: `cap.pass_minutes_anon` for anonymous accounts (falls back to
/// `cap.pass_minutes`), `cap.pass_minutes` for everyone else. 0 = one captcha per upload / comment.
fn pass_minutes(cfg: &Config, session: &crate::session::Session) -> i64 {
    pass_minutes_for(cfg, Some(session))
}

/// `None`: a guest, as an anonymous account.
pub fn pass_minutes_for(cfg: &Config, session: Option<&crate::session::Session>) -> i64 {
    let all = cfg.int_or("cap.pass_minutes", 10);
    let minutes = if session.is_none() || crate::settings::is_anon_session(session) { cfg.int_or("cap.pass_minutes_anon", all) } else { all };
    minutes.clamp(0, 24 * 60)
}

fn pass_ms(cfg: &Config, session: &crate::session::Session) -> i64 {
    match pass_minutes(cfg, session) {
        0 => SINGLE_PASS_MS,
        m => m * 60_000,
    }
}

/// Give the account its pass for `scope`, as a solved captcha does (POST /api/cap/pass); for the
/// image captcha in the no-JavaScript comment form.
pub fn grant(cfg: &Config, session: &crate::session::Session, scope: Scope) {
    let now = crate::util::now_ms();
    sweep(now);
    PASSES.insert((session.id, scope), now + pass_ms(cfg, session));
}

/// GET /api/cap/pass?scope=upload → { required }: whether the client must show the captcha first.
async fn pass_status(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let Some(scope) = req.query("scope").and_then(Scope::parse) else { return reply(json!({ "success": false, "error": "Unknown scope" })) };
    let required = match req.session() {
        Some(s) => !allowed(&cfg, s, scope),
        None if crate::guest::captcha_scope(&cfg, scope) => {
            !crate::guest::has_pass(&st, &req, scope, pass_ms(&cfg, &crate::guest::blank()) / 1000).await.unwrap_or(false)
        }
        None => false,
    };
    reply(json!({ "success": true, "required": required }))
}

/// POST /api/cap/pass { "cap-token", scope } → grants the pass for this account.
async fn pass_grant(st: AppState, mut req: Req) -> Res {
    let cfg = st.cfg();
    let body = req.post_value().await;
    let Some(scope) = body.get("scope").and_then(Value::as_str).and_then(Scope::parse) else {
        return reply(json!({ "success": false, "error": "Unknown scope" }));
    };
    let session = match req.session().cloned() {
        Some(s) => s,
        None if crate::guest::captcha_scope(&cfg, scope) => crate::guest::blank(),
        None => return reply(json!({ "success": false, "error": "Not logged in" })),
    };
    match verify_token(scope.kind(&cfg, &session), body.get("cap-token").and_then(Value::as_str), false) {
        Captcha::Ok => {}
        Captcha::Missing => return reply(json!({ "success": false, "error": "Please complete the captcha." })),
        Captcha::Failed => return reply(json!({ "success": false, "error": "Captcha expired or invalid. Please try again." })),
    }
    if !grant_any(&st, &req, &session, scope).await {
        return reply(json!({ "success": false, "error": "Something went wrong. Please try again." }));
    }
    let expires = crate::util::now_ms() + pass_ms(&cfg, &session);
    reply(json!({ "success": true, "expires": expires }))
}

fn reply(v: Value) -> Res {
    let mut r = json_resp(&v, 200);
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(r)
}

/// (puzzle count, difficulty) of a challenge; `hard` for IPs with repeated login/register failures.
fn settings(cfg: &Config, hard: bool) -> (usize, usize) {
    let count = cfg.int_or("cap.challenge_count", 50).clamp(1, 500);
    let difficulty = cfg.int_or("cap.difficulty", 4).clamp(1, 8);
    if !hard {
        return (count as usize, difficulty as usize);
    }
    // Never easier than the normal challenge
    // 0 (or left out): 4x the puzzles, the same size
    let hard_count = Some(cfg.int_or("cap.hard_challenge_count", 0)).filter(|n| *n > 0).unwrap_or(count * 4).clamp(count, 2000);
    let hard_difficulty = Some(cfg.int_or("cap.hard_difficulty", 0)).filter(|n| *n > 0).unwrap_or(difficulty).clamp(difficulty, 8);
    (hard_count as usize, hard_difficulty as usize)
}

/// Drop expired entries, at most once a minute.
fn sweep(now: i64) {
    let last = LAST_SWEEP.load(Ordering::Relaxed);
    if now - last < 60_000 || LAST_SWEEP.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    CHALLENGES.retain(|_, p| p.expires > now);
    TOKENS.retain(|_, t| t.expires > now);
    PASSES.retain(|_, exp| *exp > now);
    IP_HITS.retain(|_, (start, _)| now - *start < 60_000);
}

fn rate_limited(ip: &str, now: i64) -> bool {
    let mut e = IP_HITS.entry(crate::security::rate_key(ip)).or_insert((now, 0));
    if now - e.0 >= 60_000 {
        *e = (now, 0);
    }
    e.1 += 1;
    e.1 > CHALLENGES_PER_IP_MINUTE
}

async fn challenge(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    if !in_use(&cfg, Kind::Puzzles) {
        return reply(json!({ "error": "Captcha is disabled" }));
    }
    let now = crate::util::now_ms();
    sweep(now);
    if rate_limited(&req.real_ip(), now) {
        return reply(json!({ "error": "Too many requests, try again in a minute" }));
    }
    if CHALLENGES.len() >= MAX_PENDING {
        tracing::warn!("[CAP] Too many open challenges, refusing new ones");
        return reply(json!({ "error": "Server busy, try again later" }));
    }
    let hard = crate::security::needs_hard_captcha(&st, &req.real_ip()).await;
    let (count, difficulty) = settings(&cfg, hard);
    let token = crate::util::random_hex(25);
    let expires = now + CHALLENGE_TTL_MS;
    CHALLENGES.insert(token.clone(), Pending { expires, count, difficulty, hard });
    reply(json!({ "challenge": { "c": count, "s": SALT_LEN, "d": difficulty }, "token": token, "expires": expires }))
}

async fn redeem(st: AppState, mut req: Req) -> Res {
    let body = req.post_value().await;
    let fail = |msg: &str| reply(json!({ "success": false, "error": msg }));
    if !in_use(&st.cfg(), Kind::Puzzles) {
        return fail("Challenge invalid or expired");
    }
    let Some(token) = body.get("token").and_then(Value::as_str) else { return fail("Invalid body") };
    let Some(solutions) = body.get("solutions").and_then(Value::as_array) else { return fail("Invalid body") };
    let Some(solutions) = solutions.iter().map(Value::as_u64).collect::<Option<Vec<u64>>>() else { return fail("Invalid body") };

    let now = crate::util::now_ms();
    // Single use: removed before checking, so a wrong answer burns the challenge too
    let Some((_, pending)) = CHALLENGES.remove(token) else { return fail("Challenge invalid or expired") };
    if pending.expires < now {
        return fail("Challenge invalid or expired");
    }
    if !check_solutions(token, pending.count, SALT_LEN, pending.difficulty, &solutions) {
        return fail("Invalid solution");
    }
    match issue(pending.hard, false) {
        Some(token) => reply(json!({ "success": true, "token": token, "expires": now + TOKEN_TTL_MS })),
        None => fail("Server busy, try again later"),
    }
}

/// A form token for a solved captcha; `letters`: for moving letters. `None`: too many are open.
pub fn issue(hard: bool, letters: bool) -> Option<String> {
    let now = crate::util::now_ms();
    sweep(now);
    if TOKENS.len() >= MAX_PENDING {
        return None;
    }
    let id = format!("{}{}", if letters { LETTERS.to_string() } else { String::new() }, crate::util::random_hex(8));
    let vertoken = crate::util::random_hex(15);
    TOKENS.insert(format!("{id}:{}", crate::util::sha256(&vertoken)), Redeemed { expires: now + TOKEN_TTL_MS, hard });
    Some(format!("{id}:{vertoken}"))
}

/// Every puzzle `i` (1-based) has salt `prng(token + i, s)` and target `prng(token + i + "d", d)`;
/// nonce `n` solves it when hex(sha256(salt + n)) starts with the target.
fn check_solutions(token: &str, count: usize, salt_len: usize, difficulty: usize, solutions: &[u64]) -> bool {
    if solutions.len() < count {
        return false;
    }
    (1..=count).all(|i| {
        let salt = prng(&format!("{token}{i}"), salt_len);
        let target = prng(&format!("{token}{i}d"), difficulty);
        crate::util::sha256(&format!("{salt}{}", solutions[i - 1])).starts_with(&target)
    })
}

/// Cap's PRNG: FNV-1a seed, xorshift32 stream, rendered as hex.
fn prng(seed: &str, length: usize) -> String {
    let mut state = seed.encode_utf16().fold(0x811c9dc5u32, |h, c| (h ^ c as u32).wrapping_mul(16777619));
    let mut out = String::with_capacity(length + 8);
    while out.len() < length {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out.push_str(&format!("{state:08x}"));
    }
    out.truncate(length);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors computed with the original JavaScript implementation
    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef01";

    #[test]
    fn prng_matches_js() {
        assert_eq!(prng(&format!("{TOKEN}1"), 32), "2b5c4ca2fbc3e5066b0fb0573da6c475");
        assert_eq!(prng(&format!("{TOKEN}1d"), 4), "b948");
        assert_eq!(prng(&format!("{TOKEN}2"), 32), "a252484e802441830a9094a918b2adcb");
        assert_eq!(prng(&format!("{TOKEN}2d"), 4), "105e");
        assert_eq!(prng(&format!("{TOKEN}3"), 32), "7d5187daf8f6c0ef3d8d23daa733cb01");
        assert_eq!(prng(&format!("{TOKEN}3d"), 4), "6399");
    }

    #[test]
    fn known_solutions_pass() {
        assert!(check_solutions(TOKEN, 3, 32, 4, &[20759, 12490, 71352]));
        assert!(!check_solutions(TOKEN, 3, 32, 4, &[20759, 12490, 71353]));
        assert!(!check_solutions(TOKEN, 3, 32, 4, &[20759, 12490]));
    }

    #[test]
    fn redeemed_token_works_once() {
        let key = format!("abcd:{}", crate::util::sha256("secret"));
        TOKENS.insert(key, Redeemed { expires: crate::util::now_ms() + 60_000, hard: false });
        let verify = |t| check(Some(t), false);
        assert!(matches!(verify("abcd:secret"), Captcha::Ok));
        assert!(matches!(verify("abcd:secret"), Captcha::Failed));
        assert!(matches!(verify(""), Captcha::Missing));
        assert!(matches!(verify("a:b:c"), Captcha::Failed));
    }

    #[test]
    fn hard_check_needs_hard_token() {
        let easy = format!("e1:{}", crate::util::sha256("easy"));
        TOKENS.insert(easy, Redeemed { expires: crate::util::now_ms() + 60_000, hard: false });
        assert!(matches!(check(Some("e1:easy"), true), Captcha::Failed));
        // Used up by the failed check
        assert!(matches!(check(Some("e1:easy"), false), Captcha::Failed));
        let hard = format!("h1:{}", crate::util::sha256("hard"));
        TOKENS.insert(hard, Redeemed { expires: crate::util::now_ms() + 60_000, hard: true });
        assert!(matches!(check(Some("h1:hard"), true), Captcha::Ok));
    }

    #[test]
    fn every_place_has_its_kind() {
        let cfg = |cap: Value| {
            let base = std::path::PathBuf::from("/");
            Config { raw: json!({ "cap": cap }), paths: crate::config::resolve_paths(&base), base }
        };
        let c = cfg(json!({ "enabled": true, "kind": "letters", "kind_report": "puzzles", "kind_login": "off", "kind_comment": "default" }));
        let kinds: Vec<_> = Place::ALL.into_iter().map(|p| kind(&c, p, None).name()).collect();
        assert_eq!(kinds, ["letters", "", "puzzles", "letters", "letters", "letters", "letters"]);
        assert!(in_use(&c, Kind::Puzzles) && in_use(&c, Kind::Letters));
        // nothing chosen: puzzles; switched off: none anywhere
        assert!(Place::ALL.into_iter().all(|p| kind(&cfg(json!({ "enabled": true })), p, None) == Kind::Puzzles));
        assert!(Place::ALL.into_iter().all(|p| kind(&cfg(json!({ "enabled": false, "kind_report": "letters" })), p, None) == Kind::Off));
    }

    #[test]
    fn guests_have_their_own_default() {
        let base = std::path::PathBuf::from("/");
        let raw = json!({ "cap": { "enabled": true, "kind": "puzzles", "kind_guest": "letters", "kind_report": "puzzles", "kind_login": "off" } });
        let c = Config { raw, paths: crate::config::resolve_paths(&base), base };
        let member = crate::session::Session { id: 5, ..Default::default() };
        let anon_account = crate::session::Session { id: 6, is_anon: true, ..Default::default() };
        let guest = crate::guest::blank();
        let kinds = |s: Option<&crate::session::Session>| Place::ALL.map(|p| kind(&c, p, s).name());
        // a place's own choice goes before it
        assert_eq!(kinds(None), ["letters", "", "puzzles", "letters", "letters", "letters", "letters"]);
        assert_eq!(kinds(Some(&guest)), kinds(None));
        // accounts keep the site's; only guests are asked at registration and on boards
        assert_eq!(kinds(Some(&member)), ["letters", "", "puzzles", "puzzles", "puzzles", "puzzles", "letters"]);
        assert_eq!(kinds(Some(&anon_account)), kinds(Some(&member)));
        assert!(in_use(&c, Kind::Puzzles) && in_use(&c, Kind::Letters));
    }

    #[test]
    fn letters_take_only_letters() {
        let ok = |kind, token: &str, hard| matches!(verify_token(kind, Some(token), hard), Captcha::Ok);
        assert!(!ok(Kind::Letters, &test_token(false), false));
        assert!(ok(Kind::Puzzles, &test_token(false), false));
        assert!(ok(Kind::Letters, &issue(false, true).unwrap(), false));
        assert!(!ok(Kind::Letters, &issue(false, true).unwrap(), true), "an easy one where a hard one is due");
        assert!(ok(Kind::Letters, &issue(true, true).unwrap(), true));
    }
}
