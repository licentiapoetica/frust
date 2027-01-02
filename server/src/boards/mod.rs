//! Boards of the `chan` frontend: the site as an anonymous imageboard (wiki: Boards).
//!
//! * A **board** (`boards`) is made in the admin panel (`/admin/boards`) and lives at `/<slug>`.
//! * A **thread** is an item on a board (`board_threads`): its title is the subject. Every other
//!   frontend, the API and the feeds show it as a normal upload, unless the boards are apart ([`apart`]).
//! * A **post** is a comment of that item. The first one is the opening post's text (`is_op`). Its
//!   number is its board's ([`numbers`]): every board counts from 1.
//!
//! **Who wrote a post** is only in `board_posts` (an account, or the key of a guest's cookie). The item
//! and the comments belong to one shared account ([`anon_user`]), so nothing else (pages, API, live
//! events, notifications, chat bots) can give an author away: it doesn't know them. Only the staff page
//! `/mod/boards/post/<board>/<no>` reads the author, and looking is recorded in the audit log.
//!
//! **Next to a site with another frontend** (`websrv.boards_everywhere`, [`apart`]): the board pages are
//! open to everyone in chan's look, with `/boards` as their front page, while the chan frontend itself
//! can't be picked. Threads are then no uploads of the site: a new listing of items has to leave them out
//! ([`apart_sql`]; `compute_base_mode` already does).
//!
//! How long threads live: [`lifetime`]. Posting: [`crate::routes::boards`].

pub mod lifetime;
pub mod numbers;
#[cfg(test)]
mod tests;
pub mod trip;
pub mod unused;

use crate::config::Config;
use crate::http::Req;
use crate::session::Session;
use crate::sql;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

/// Login of the shared account every board post belongs to. Not `anonymous`: anonymous accounts'
/// sessions carry that name, and would own the posts. Registration refuses it (`auth` pages), nobody
/// can log in to it.
pub const ANON_LOGIN: &str = "board_anonymous";
/// The name an account's posts have on a board with [`Board::account_names`]. Anonymous logins have none.
pub fn account_name(s: &Session) -> Option<String> {
    if s.is_anonymous_user() {
        return None;
    }
    let name = s.display_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&s.user);
    Some(name.chars().take(60).collect())
}

/// The poster's name where none was given.
pub const ANON_NAME: &str = "Anonymous";
/// Guest cookie: a random token; the database only has its hash.
pub const GUEST_COOKIE: &str = "board_guest";
/// Guest cookie: a solved captcha counts for a while.
const PASS_COOKIE: &str = "board_pass";
const SECRET: &str = "secret:boards";

/// Accounts of the site itself: never banned for inactivity, renamed, deleted or logged in to.
pub fn is_system_login(login: &str) -> bool {
    login == "deleted_user" || login == ANON_LOGIN || login == crate::guest::LOGIN
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Board {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub sort_order: i64,
    /// Rating new threads get: `sfw`, `nsfw`, `nsfl`
    pub rating: String,
    /// Who may post: see [`ACCESS`]
    pub post_access: String,
    /// Whether posting here takes the site's captcha or moving letters: see [`CAPTCHA`]
    pub captcha: String,
    /// Names and tripcodes are shown (off: everyone is Anonymous)
    pub names: bool,
    /// An ID per poster and thread
    pub poster_ids: bool,
    /// Read only
    pub closed: bool,
    /// `image`, `video`, `audio`, `flash`, ... (empty: all the site takes)
    pub file_types: Vec<String>,
    /// 0: the site's limit
    pub max_file_mb: i64,
    pub threads_per_page: i64,
    pub max_threads: i64,
    pub bump_limit: i64,
    pub image_limit: i64,
    pub thread_cooldown: i64,
    pub reply_cooldown: i64,
    /// Hours without a bump until a thread is archived (0: only when it falls off the last page)
    pub archive_hours: i64,
    /// Days an archived thread is kept (0: forever)
    pub purge_days: i64,
    /// A thread may start without a file ([`crate::routes::boards::post`])
    pub text_threads: bool,
    /// Addresses of its pictures; one of them, at random, is above the board
    pub banners: Vec<String>,
    /// Its own rules, one per line
    pub rules: String,
    /// The style for visitors who picked none ([`crate::chan_style`]; empty: the usual one)
    pub style: String,
}

/// `boards.post_access` and its label.
pub const ACCESS: [(&str, &str); 4] = [
    ("everyone", "Everyone, also without an account"),
    ("accounts", "Accounts, anonymous ones too"),
    ("members", "Members (no anonymous accounts)"),
    ("staff", "Moderators and admins"),
];

/// `boards.captcha` and its label. Not for whom `cap::exempt` names.
pub const CAPTCHA: [(&str, &str); 3] =
    [("site", "Like the rest of the site"), ("anon", "Moving letters: guests and anonymous accounts"), ("all", "Moving letters: everyone, members too")];

impl Board {
    /// It asks for moving letters, whatever the site does.
    pub fn wants_letters(&self) -> bool {
        self.captcha != "site"
    }

    /// The captcha in its posting form: its own, else the site's for boards.
    pub fn captcha_kind(&self, cfg: &Config) -> crate::cap::Kind {
        if self.wants_letters() { crate::cap::Kind::Letters } else { crate::cap::kind(cfg, crate::cap::Place::Board, None) }
    }

    /// This visitor has to solve them to post.
    pub fn letters_needed(&self, cfg: &Config, session: Option<&Session>) -> bool {
        self.wants_letters()
            && match session {
                None => true,
                Some(s) if s.api_key_auth || crate::cap::exempt(cfg, session) => false,
                Some(_) => self.captcha == "all" || crate::settings::is_anon_session(session),
            }
    }

    pub fn pages(&self) -> i64 {
        (self.max_threads + self.threads_per_page - 1) / self.threads_per_page.max(1)
    }

    pub fn is_nsfw(&self) -> bool {
        self.rating != "sfw"
    }

    pub fn path(&self) -> String {
        format!("/{}", self.slug)
    }

    pub fn thread_path(&self, no: i64) -> String {
        format!("/{}/thread/{no}", self.slug)
    }

    /// A post in its thread. (`#c<comment id>` leads to it too: the site's own links to comments.)
    pub fn post_path(&self, thread: i64, no: i64) -> String {
        format!("{}#p{no}", self.thread_path(thread))
    }

    /// Posts show the name of the account that wrote them (and only admins can type another): on a board with
    /// names that takes no guests.
    pub fn account_names(&self) -> bool {
        self.names && self.post_access != "everyone"
    }

    /// The MIME types a post here may have: what the site's uploads take, or the kinds picked for the
    /// board, also those the uploads don't take.
    pub fn mimes(&self, cfg: &Config) -> Vec<String> {
        if self.file_types.is_empty() {
            return crate::media::mime::allowed_mimes(cfg);
        }
        self.file_types.iter().flat_map(|k| crate::media::mime::kind_types(cfg, k)).collect()
    }
}

const COLUMNS: &str = "id, slug, name, description, category, sort_order, rating, post_access, captcha, names, poster_ids, closed, file_types, max_file_mb, threads_per_page, max_threads, bump_limit, image_limit, thread_cooldown, reply_cooldown, archive_hours, purge_days, text_threads, banners, rules, style";

/// The boards are a part of their own next to the site (`websrv.boards_everywhere`): their pages open in
/// every frontend, always in chan's look, nobody has to (or can) pick chan for them, and threads are kept
/// out of the site's listings. Not when chan is the only frontend: there the boards are the site.
pub fn apart(cfg: &Config) -> bool {
    if !cfg.truthy("websrv.boards_everywhere") {
        return false;
    }
    let only_chan = cfg.str("websrv.frontend") == Some("chan")
        && (!crate::tpl::frontend_switch_enabled(cfg) || cfg.str_list("websrv.frontends").is_some_and(|f| !f.is_empty() && f.iter().all(|f| f == "chan")));
    !only_chan
}

/// ` and …` that keeps threads out of a listing of the site while the boards are [`apart`]; `id`: the
/// listing's column with the item's number. Most listings have it from `compute_base_mode`.
pub fn apart_sql(cfg: &Config, id: &str) -> String {
    if apart(cfg) { format!(" and {id} not in (select item_id from board_threads) ") } else { String::new() }
}

/// What every process keeps of the boards; reloaded on `pg_notify('boards')`.
#[derive(Default)]
pub struct Cache {
    pub list: Arc<Vec<Board>>,
    secret: String,
    anon_id: i64,
}

/// Every board, in the order they are shown (category, order, address).
pub fn list(st: &AppState) -> Arc<Vec<Board>> {
    st.caches.boards.read().list.clone()
}

pub fn find(st: &AppState, slug: &str) -> Option<Board> {
    st.caches.boards.read().list.iter().find(|b| b.slug == slug).cloned()
}

pub fn by_id(st: &AppState, id: i64) -> Option<Board> {
    st.caches.boards.read().list.iter().find(|b| b.id == id).cloned()
}

/// Read the boards from the database (at the start and when they changed).
pub async fn load(st: &AppState) {
    let r: anyhow::Result<()> = async {
        let mut q = crate::db::Sql::new("SELECT ");
        q.push(COLUMNS).push(" FROM boards WHERE NOT deleted ORDER BY category = '' DESC, category, sort_order, slug");
        let rows = q.fetch_all(&st.db).await?;
        let list: Vec<Board> = rows.into_iter().map(|r| serde_json::from_value(Value::Object(r))).collect::<Result<_, _>>()?;
        sql!("INSERT INTO site_settings (key, value) VALUES (", SECRET, ", ", crate::util::random_hex(32), ") ON CONFLICT (key) DO NOTHING")
            .execute(&st.db)
            .await?;
        let secret: Option<String> = sql!("SELECT value FROM site_settings WHERE key = ", SECRET).fetch_scalar(&st.db).await?;
        let anon_id = if list.is_empty() { 0 } else { anon_user(st).await? };
        *st.caches.boards.write() = Cache { list: Arc::new(list), secret: secret.unwrap_or_default(), anon_id };
        Ok(())
    }
    .await;
    if let Err(e) = r {
        tracing::error!("[BOARDS] Loading the boards failed: {e:#}");
    }
}

/// After a change: this process at once, the others through `pg_notify`.
pub async fn changed(st: &AppState) {
    load(st).await;
    if let Err(e) = sql!("SELECT pg_notify('boards', '{}')").execute(&st.db).await {
        tracing::error!("[BOARDS] notify failed: {e}");
    }
}

/// The shared account of all board posts (made with the first board). It can't be logged in to: the
/// password `!` matches no hash.
async fn anon_user(st: &AppState) -> anyhow::Result<i64> {
    let find = || sql!(r#"SELECT id FROM "user" WHERE login = "#, ANON_LOGIN, " AND password = '!' LIMIT 1");
    if let Some(id) = find().fetch_scalar::<i32, _>(&st.db).await? {
        return Ok(id.into());
    }
    sql!(
        r#"INSERT INTO "user" (login, "user", password, admin, is_moderator, activated, banned, created_at) VALUES ("#,
        ANON_LOGIN,
        ", ",
        ANON_LOGIN,
        ", '!', false, false, true, false, now()) ON CONFLICT (login) DO NOTHING"
    )
    .execute(&st.db)
    .await?;
    let id = find()
        .fetch_scalar::<i32, _>(&st.db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("an account named {ANON_LOGIN} exists already; rename it, the boards need that name"))?;
    sql!(
        "INSERT INTO user_options (user_id, mode, theme, fullscreen, avatar, avatar_file, display_name) VALUES (",
        id,
        ", 0, 'amoled', 0, null, 'default.png', ",
        ANON_NAME,
        ") ON CONFLICT (user_id) DO NOTHING"
    )
    .execute(&st.db)
    .await?;
    Ok(id.into())
}

/// The shared account as a session, for the code that stores uploads and comments.
pub fn anon_session(st: &AppState) -> anyhow::Result<Session> {
    let id = st.caches.boards.read().anon_id;
    anyhow::ensure!(id > 0, "the boards' shared account is missing");
    Ok(Session {
        id,
        login: ANON_LOGIN.into(),
        user: ANON_LOGIN.into(),
        display_name: Some(ANON_NAME.into()),
        avatar_file: Some("default.png".into()),
        ..Default::default()
    })
}

pub fn is_anon_user(st: &AppState, user_id: i64) -> bool {
    let id = st.caches.boards.read().anon_id;
    id > 0 && id == user_id
}

pub(crate) fn hmac(st: &AppState, what: &str, data: &str) -> String {
    crate::util::hmac_sha256_hex(st.caches.boards.read().secret.as_bytes(), format!("{what}:{data}").as_bytes())
}

// ── Addresses ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Index(i64),
    Catalog,
    Archive(i64),
    Thread(i64),
}

/// The board page behind a path: `/<slug>`, `/<slug>/2`, `/<slug>/catalog`, `/<slug>/archive[/2]`,
/// `/<slug>/thread/<no>`. Only of boards that exist, so a board can have the name of a folder of
/// files (`/a/`, `/c/`, `/s/`, `/t/`): their files all have an extension, these paths never do.
pub fn page_of(st: &AppState, path: &str) -> Option<(Board, Page)> {
    let mut parts = path.strip_prefix('/')?.split('/');
    let slug = parts.next().filter(|s| valid_slug(s))?;
    let num = |s: &str| (!s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<i64>().ok()).flatten().filter(|n| *n > 0);
    let page = match (parts.next(), parts.next(), parts.next()) {
        (None, ..) => Page::Index(1),
        (Some("catalog"), None, _) => Page::Catalog,
        (Some("archive"), None, _) => Page::Archive(1),
        (Some("archive"), Some(n), None) => Page::Archive(num(n)?),
        (Some("thread"), Some(n), None) => Page::Thread(num(n)?),
        (Some(n), None, _) => Page::Index(num(n)?),
        _ => return None,
    };
    Some((find(st, slug)?, page))
}

pub fn is_page_path(st: &AppState, path: &str) -> bool {
    page_of(st, path).is_some()
}

fn valid_slug(s: &str) -> bool {
    (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Addresses other parts use that the router doesn't know (or only below them).
const RESERVED: &[&str] = &[
    "api", "admin", "mod", "media", "memes", "tag", "tags", "user", "list", "lists", "login", "logout", "register", "banned", "healthz", "public", "pending",
    "random", "video", "audio", "image", "flash", "search", "board", "boards", "thread", "catalog", "archive", "frontend", "scheme", "abyss", "sfw", "nsfw",
    "nsfl",
];

/// Why a board can't have this address, if it can't.
pub fn slug_problem(st: &AppState, slug: &str) -> Option<String> {
    if !valid_slug(slug) {
        return Some("The address has 1 to 16 lower case letters and digits.".into());
    }
    if slug.bytes().all(|b| b.is_ascii_digit()) {
        return Some("An address of digits only is an upload's number.".into());
    }
    if slug.len() == 11 {
        return Some("Addresses of 11 characters are uploads' links; pick a shorter or longer one.".into());
    }
    let taken = RESERVED.contains(&slug)
        || st.router.get().is_some_and(|r| {
            let get = axum::http::Method::GET;
            r.find(&format!("/{slug}"), &get).is_some() || (slug.len() > 1 && r.find(&format!("/{slug}/catalog"), &get).is_some())
        });
    taken.then(|| format!("/{slug} is a page of the site already."))
}

// ── Who ─────────────────────────────────────────────────────────────────────

/// Who is asking: the only thing that ties a visitor to their posts.
#[derive(Debug, Clone, PartialEq)]
pub enum Author {
    User(i64),
    /// Hash of the guest cookie
    Guest(String),
}

impl Author {
    /// `None`: a guest who never posted (no cookie).
    pub fn of(req: &Req) -> Option<Author> {
        match req.session() {
            Some(s) => Some(Author::User(s.id)),
            None => guest_of(req).map(Author::Guest),
        }
    }

    /// One string per author, for limits and poster IDs.
    pub fn key(&self) -> String {
        match self {
            Author::User(id) => format!("u:{id}"),
            Author::Guest(k) => format!("g:{k}"),
        }
    }

    pub fn wrote(&self, post: &crate::db::Row) -> bool {
        use crate::db::RowExt;
        match self {
            Author::User(id) => post.i64("author_id") == Some(*id),
            Author::Guest(k) => post.str("guest_key") == Some(k.as_str()),
        }
    }
}

/// The key this browser posts under as a guest, also while it is logged in.
pub fn guest_of(req: &Req) -> Option<String> {
    req.cookie(GUEST_COOKIE).filter(|c| c.len() == 48).map(guest_key)
}

fn guest_key(token: &str) -> String {
    crate::util::sha256(&format!("board-guest:{token}"))
}

/// The guest's key; a new cookie for a first post.
pub fn guest_author(cfg: &Config, req: &Req) -> Author {
    if let Some(a @ Author::Guest(_)) = Author::of(req) {
        return a;
    }
    let token = crate::util::random_hex(24);
    req.set_cookie(format!("{GUEST_COOKIE}={token}; {}", crate::http::cookie_options(cfg, crate::http::CookieExpiry::MaxAge(365 * 24 * 3600), true)));
    Author::Guest(guest_key(&token))
}

/// The poster solved a captcha (`letters`: moving letters): no new one for `cap.pass_minutes_anon`
/// minutes (members: `cap.pass_minutes`). A signed cookie, so it counts on every server.
pub fn give_pass(st: &AppState, cfg: &Config, req: &Req, who: &Author, letters: bool) {
    let minutes = crate::cap::pass_minutes_for(cfg, req.session());
    if minutes > 0 {
        let until = crate::util::now_secs() + minutes * 60;
        let sig = hmac(st, if letters { "letters" } else { "pass" }, &format!("{until}:{}", who.key()));
        req.set_cookie(format!("{PASS_COOKIE}={until}.{sig}; {}", crate::http::cookie_options(cfg, crate::http::CookieExpiry::MaxAge(minutes * 60), true)));
    }
}

/// `letters`: only one for moving letters counts (which counts everywhere).
pub fn has_pass(st: &AppState, req: &Req, who: &Author, letters: bool) -> bool {
    let Some((until, sig)) = req.cookie(PASS_COOKIE).and_then(|c| c.split_once('.')) else { return false };
    let signed = |kind: &str| crate::util::ct_eq(sig, &hmac(st, kind, &format!("{until}:{}", who.key())));
    until.parse::<i64>().is_ok_and(|u| u > crate::util::now_secs()) && (signed("letters") || (!letters && signed("pass")))
}

/// Whether the board's threads are for this visitor: its rating, as for every listing (guests:
/// `websrv.public_nsfw`, anonymous accounts: their allowed modes).
pub fn may_view(cfg: &Config, session: Option<&Session>, b: &Board) -> bool {
    match session {
        None => b.rating == "sfw" || (b.rating == "nsfw" && cfg.truthy("websrv.public_nsfw")),
        Some(_) if crate::settings::is_anon_session(session) => crate::settings::anon_allowed_modes(cfg).contains(&b.rating),
        Some(_) => true,
    }
}

/// Why this visitor can't post here, if they can't.
pub fn post_problem(st: &AppState, cfg: &Config, session: Option<&Session>, b: &Board) -> Option<&'static str> {
    let staff = session.is_some_and(Session::is_admin_or_mod);
    if !cfg.enabled("enable_comments") {
        return Some("Posting is switched off on this site.");
    }
    if b.closed && !staff {
        return Some("This board is closed.");
    }
    if !may_view(cfg, session, b) {
        return Some("You can't see this board.");
    }
    let Some(s) = session else {
        return (b.post_access != "everyone").then_some("You need an account to post on this board.");
    };
    if !crate::perms::can(st, Some(s), crate::perms::P::BoardPost) {
        return Some("You don't have the permission to post on boards.");
    }
    match b.post_access.as_str() {
        "staff" if !staff => Some("Only moderators and admins post on this board."),
        "members" if crate::settings::is_anon_session(session) => Some("Anonymous accounts can't post on this board."),
        _ => None,
    }
}

/// The poster's ID in one thread: the same person, another thread, another ID.
pub fn poster_id(st: &AppState, item_id: i64, who: &Author) -> String {
    use base64::Engine;
    let raw = hex::decode(hmac(st, "id", &format!("{item_id}:{}", who.key()))).unwrap_or_default();
    base64::engine::general_purpose::STANDARD.encode(raw).chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect()
}

/// Which of these items are threads: their rating is their board's and isn't changed on its own.
pub async fn threads_among(st: &AppState, items: &[i32]) -> anyhow::Result<Vec<i32>> {
    if list(st).is_empty() {
        return Ok(Vec::new());
    }
    sql!("SELECT item_id FROM board_threads WHERE item_id = ANY(", items.to_vec(), "::int[])").fetch_scalar_list(&st.db).await
}

/// Said when somebody tries.
pub const RATED_BY_BOARD: &str = "This is a thread on a board: it has the board's rating.";

/// The board thread an item is, if it is one.
pub async fn thread_of(st: &AppState, item_id: i64) -> anyhow::Result<Option<Thread>> {
    if list(st).is_empty() {
        return Ok(None);
    }
    use crate::db::RowExt;
    let row = sql!(
        "SELECT t.board_id, t.archived_at, t.sticky, p.no, COALESCE(i.is_comments_locked, false) AS locked, i.active, i.is_deleted
           FROM board_threads t JOIN items i ON i.id = t.item_id JOIN board_posts p ON p.item_id = t.item_id AND p.is_op
          WHERE t.item_id = ",
        i32::try_from(item_id).unwrap_or(0)
    )
    .fetch_optional(&st.db)
    .await?;
    Ok(row.and_then(|r| {
        Some(Thread {
            item_id,
            no: r.i64("no")?,
            board: by_id(st, r.i64("board_id")?)?,
            archived: r.str("archived_at").is_some(),
            locked: r.bool("locked"),
            sticky: r.bool("sticky"),
            live: r.bool("active") && !r.bool("is_deleted"),
        })
    }))
}

#[derive(Debug, Clone)]
pub struct Thread {
    pub item_id: i64,
    /// The opening post's number on the board
    pub no: i64,
    pub board: Board,
    pub archived: bool,
    pub locked: bool,
    pub sticky: bool,
    /// Not deleted and not waiting for approval
    pub live: bool,
}

impl Thread {
    pub fn path(&self) -> String {
        self.board.thread_path(self.no)
    }
}

/// Boards as the pages list them, by category; `locked`: not for this visitor (their rating).
pub fn grouped(st: &AppState, cfg: &Config, session: Option<&Session>) -> Value {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();
    for b in list(st).iter() {
        let mut v = serde_json::to_value(b).unwrap_or(Value::Null);
        v["locked"] = json!(!may_view(cfg, session, b));
        v["nsfw"] = json!(b.is_nsfw());
        match out.iter_mut().find(|(c, _)| *c == b.category) {
            Some((_, l)) => l.push(v),
            None => out.push((b.category.clone(), vec![v])),
        }
    }
    Value::Array(out.into_iter().map(|(name, boards)| json!({ "name": name, "boards": boards })).collect())
}
