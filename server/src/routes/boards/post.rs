//! `POST /api/v2/boards/post`: a new thread (`board`, with a file unless the board takes text-only ones) or a reply (`thread`). One plain
//! form (multipart), so it works without JavaScript: the answer is the way to the new post; a failure
//! goes back to `back` with its message. Scripts get JSON.
//!
//! Fields: `board` or `thread` (a thread's number, with its `board`), `name`, `options` ("sage"), `sub`, `com`, `file`,
//! `spoiler`, `capcode` (staff: show it), the captcha's, `csrf_token` (with a session), `back`.

use super::fail;
use crate::boards::numbers::{self, quoted};
use crate::boards::{self, Author, Board, lifetime, trip};
use crate::cap::{self, Captcha, Kind, Scope};
use crate::config::Config;
use crate::db::{RowExt, Sql};
use crate::http::{Req, Res, Router, json_resp, redirect_code};
use crate::media::mime;
use crate::media::multipart::{self, FilePart, Form, Limits, MpError};
use crate::routes::uploads::upload::{self, Uploaded};
use crate::session::Session;
use crate::social::helpers::notify;
use crate::sql;
use crate::state::AppState;
use axum::body::Body;
use axum::http::Method;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.exact(Method::POST, "/api/v2/boards/post", None, post);
}

const SUBJECT_MAX: usize = 100;

async fn post(st: AppState, mut req: Req) -> Res {
    let plain = !crate::auth::is_ajax(&req);
    let cfg = st.cfg();
    let staff = req.session().is_some_and(Session::is_admin_or_mod);
    let max = st.settings.upload_limit(&cfg, crate::perms::can(&st, req.session(), crate::perms::P::UploadLarge));
    // also in the form's address: a file over the limit is refused before the form is read
    let mut back = req.query("back").and_then(crate::nojs::safe_back);
    let resp = match read_form(&mut req, &cfg, max).await {
        Err(r) => r,
        Ok(form) => {
            back = form.text("back").and_then(crate::nojs::safe_back).or(back);
            match submit(&st, &req, &cfg, &form, max, staff).await {
                Ok(r) => Ok(r),
                Err(e) => {
                    tracing::error!("[BOARDS] Posting failed: {e:#}");
                    fail(500, "Posting failed. Please try again.")
                }
            }
        }
    }?;
    if !plain {
        return Ok(resp);
    }
    if let Some(Posted(url)) = resp.extensions().get::<Posted>() {
        return Ok(redirect_code(url, 303));
    }
    Ok(crate::nojs::finish(&crate::nojs::flash_cookie_attrs(&cfg), back.as_deref().unwrap_or("/"), resp).await)
}

/// Where the new post is, for the plain form.
#[derive(Clone)]
struct Posted(String);

async fn read_form(req: &mut Req, cfg: &Config, max: f64) -> Result<Form, Res> {
    let ct = req.content_type().to_string();
    if ct.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded") {
        let bytes = req.body_bytes(256 * 1024).await.map_err(Err)?;
        return Ok(Form::from_urlencoded(&bytes));
    }
    let Some(boundary) = multipart::boundary(&ct) else { return Err(fail(400, "Invalid content type")) };
    let len = crate::routes::uploads::declared_len(req);
    let body = req.take_body().unwrap_or_else(Body::empty);
    match multipart::parse(body, &boundary, len, &cfg.paths.tmp, Limits::total(max as u64 + 256 * 1024)).await {
        Ok(f) => Ok(f),
        Err(MpError::TooLarge) => Err(fail(413, &format!("File too large (max {})", crate::util::format_size_f(max)))),
        Err(e) => {
            tracing::warn!("[BOARDS] Malformed form: {e}");
            Err(fail(400, "The form couldn't be read. Please try again."))
        }
    }
}

async fn submit(st: &AppState, req: &Req, cfg: &Config, form: &Form, max: f64, staff: bool) -> anyhow::Result<axum::response::Response> {
    macro_rules! refuse {
        ($code:expr, $msg:expr) => {
            return Ok(json_resp(&json!({ "success": false, "msg": $msg }), $code))
        };
    }
    let session = req.session().filter(|s| s.id > 0);
    // This endpoint is exempt from the global check (app.rs CSRF_EXEMPT; other sites are refused there)
    if let Some(expected) = session.and_then(|s| s.csrf_token.as_deref()).filter(|t| !t.is_empty()) {
        let given = req.header("x-csrf-token").or_else(|| form.text("csrf_token")).unwrap_or("");
        if !crate::util::ct_eq(given, expected) {
            refuse!(403, "Invalid CSRF token. Reload the page and try again.");
        }
    }

    // Where
    let thread = match form.text("thread").map(str::trim).filter(|t| !t.is_empty()) {
        Some(no) => match thread_by_no(st, form.text("board").unwrap_or(""), no.parse().unwrap_or(0)).await? {
            Some((t, _)) if t.live => Some(t),
            _ => refuse!(404, "This thread doesn't exist any more."),
        },
        None => None,
    };
    let board = match &thread {
        Some(t) => t.board.clone(),
        None => match form.text("board").and_then(|b| boards::find(st, b)) {
            Some(b) => b,
            None => refuse!(404, "There is no such board."),
        },
    };

    // Who
    if let Some(why) = boards::post_problem(st, cfg, session, &board) {
        refuse!(403, why);
    }
    if let Some(t) = &thread {
        if t.archived {
            refuse!(403, "This thread is archived. You can't reply any more.");
        }
        if t.locked && !staff {
            refuse!(403, "This thread is closed. You can't reply.");
        }
    }
    let who = match session {
        Some(s) => Author::User(s.id),
        None => boards::guest_author(cfg, req),
    };
    let ip = req.real_ip();
    if let Author::Guest(key) = &who {
        if let Some(resp) = guest_banned(st, req, Some(key)).await? {
            return Ok(resp);
        }
    }

    // What
    let raw = form.joined("com").unwrap_or_default().replace("\r\n", "\n");
    let content = crate::wordfilter::apply_word_filter(st, raw.trim_end()).await;
    let subject: String = form.joined("sub").unwrap_or_default().trim().chars().filter(|c| !c.is_control()).take(SUBJECT_MAX).collect();
    let subject = crate::wordfilter::apply_word_filter(st, &subject).await;
    if let Some(limit) = cfg.get("main.comment_max_length").as_f64() {
        if content.encode_utf16().count() as f64 > limit {
            refuse!(400, format!("Comment too long (max {} characters)", crate::util::js_num(limit)));
        }
    }
    let file = form.file("file").filter(|f| f.size > 0).cloned();
    if thread.is_none() && file.is_none() && !board.text_threads {
        refuse!(400, "A new thread needs a file.");
    }
    if thread.is_none() && subject.is_empty() && content.trim().is_empty() {
        refuse!(400, "A new thread needs a subject or a comment.");
    }
    if thread.is_some() && content.trim().is_empty() && file.is_none() {
        refuse!(400, "Write something or pick a file.");
    }
    let mut file_mime = String::new();
    if let Some(f) = &file {
        match check_file(st, cfg, &board, f, max, thread.as_ref().map(|t| t.item_id), staff).await? {
            Ok(m) => file_mime = m,
            Err(msg) => refuse!(400, msg),
        }
    }

    // The captcha comes last of the checks: a refused post doesn't use one up
    let scope = if thread.is_some() { Scope::Comment } else { Scope::Upload };
    let image = (form.text("cap-image-id"), form.text("cap-image-answer"));
    let verify = async |kind| matches!(cap::verify_form(st, req, kind, form.text("cap-token"), image.0, image.1, false).await, Captcha::Ok);
    let kind = board.captcha_kind(cfg);
    let letters = kind == Kind::Letters;
    let solved = match session {
        // the board's own: only moving letters count
        _ if board.wants_letters() => {
            !board.letters_needed(cfg, session) || boards::has_pass(st, req, &who, true) || {
                let ok = verify(kind).await;
                if ok {
                    boards::give_pass(st, cfg, req, &who, true);
                }
                ok
            }
        }
        Some(s) => {
            if !cap::allowed(cfg, s, scope) && verify(scope.kind(cfg, s)).await {
                cap::grant(cfg, s, scope);
            }
            cap::take(cfg, s, scope)
        }
        None => {
            kind == Kind::Off || boards::has_pass(st, req, &who, letters) || {
                let ok = verify(kind).await;
                if ok {
                    boards::give_pass(st, cfg, req, &who, letters);
                }
                ok
            }
        }
    };
    if !solved {
        // ("board": in the form itself, not in the popup for accounts)
        let kind = if board.wants_letters() { "board" } else { scope.name() };
        return Ok(json_resp(&json!({ "success": false, "msg": "Please solve the captcha.", "captcha_required": kind }), 403));
    }

    let (kind, seconds) = if thread.is_some() { ("board_reply", board.reply_cooldown) } else { ("board_thread", board.thread_cooldown) };
    let turn = if staff || seconds <= 0 {
        None
    } else {
        match crate::security::cooldown(st, &ip, &who.key(), kind, seconds, session.is_none()).await? {
            Ok(id) => Some(id),
            Err(left) => {
                return Ok(json_resp(&json!({ "success": false, "msg": format!("You must wait {left} seconds before posting again."), "wait": left }), 429));
            }
        }
    };

    let name = match session {
        // (an admin's form has a field with the account's name in it, to write under any other)
        Some(s) if board.account_names() => match form.joined("name") {
            Some(n) if s.admin && Some(n.trim()) != boards::account_name(s).as_deref() => trip::parse(st, &n),
            _ => account_name(s),
        },
        _ if board.names => trip::parse(st, &form.joined("name").unwrap_or_default()),
        _ => trip::Name::default(),
    };
    // to delete the post with from any browser (accounts log in for that)
    let password = form.text("password").filter(|p| session.is_none() && !p.is_empty() && p.len() <= PASSWORD_MAX);
    let password_hash = match password {
        Some(p) => Some(crate::util::hash_password(p.to_string()).await).filter(|h| !h.is_empty()),
        None => None,
    };
    let post = NewPost {
        content: numbers::stored(st, &board, &content).await?,
        sage: form.text("options").is_some_and(|o| o.to_lowercase().split_whitespace().any(|w| w == "sage")),
        name,
        capcode: session.filter(|s| form.truthy("capcode") && s.is_admin_or_mod()).map(|s| if s.admin { "Admin" } else { "Mod" }),
        file_ids: vec![],
        parent: None,
        password_hash,
    };
    let spoiler = form.truthy("spoiler");
    // (after the captcha: this can take a while; a new thread's file goes through the upload, which does it)
    let playable = match &file {
        Some(f) if thread.is_some() => crate::media::repair_timestamps(&f.path, &file_mime).await,
        _ => true,
    };
    let r = match &thread {
        _ if !playable => Ok(json_resp(&json!({ "success": false, "msg": crate::media::BROKEN_TIMESTAMPS_MSG }), 400)),
        Some(t) => reply(st, req, &who, t, post, file.map(|f| (f, file_mime, spoiler))).await,
        None => new_thread(st, req, cfg, session, &who, &board, subject, post, file, spoiler, max).await,
    };
    if !matches!(&r, Ok(resp) if resp.status().is_success()) {
        crate::security::settle_attempt(st, turn, crate::security::Settle::Withdraw).await;
    }
    r
}

/// The account's own name, as it is now: later changes don't touch the posts there are.
fn account_name(s: &Session) -> trip::Name {
    trip::Name { name: boards::account_name(s), ..Default::default() }
}

/// The answer for a guest whose address or key is banned. (Accounts with a banned address never get here: app.rs)
pub(super) async fn guest_banned(st: &AppState, req: &Req, key: Option<&str>) -> anyhow::Result<Option<axum::response::Response>> {
    if let Some(b) = crate::security::is_ip_banned(st, &req.real_ip()).await {
        return Ok(Some(banned(req, b.str("reason"), b.str("expires"))));
    }
    let Some(key) = key else { return Ok(None) };
    Ok(key_banned(st, key).await?.map(|b| banned(req, b.str("reason"), b.str("expires_at"))))
}

/// The ban of a guest's key, if there is one now.
pub(super) async fn key_banned(st: &AppState, key: &str) -> anyhow::Result<Option<crate::db::Row>> {
    let q = sql!("SELECT reason, expires_at FROM board_bans WHERE guest_key = ", key, " AND (expires_at IS NULL OR expires_at > now())");
    q.fetch_optional(&st.db).await
}

/// A banned guest goes to `/banned`, which says why and until when; scripts are told to go there.
fn banned(req: &Req, reason: Option<&str>, until: Option<&str>) -> axum::response::Response {
    if !crate::auth::is_ajax(req) {
        return redirect_code("/banned", 303);
    }
    json_resp(&json!({ "success": false, "banned": true, "msg": banned_msg(reason, until), "redirect": "/banned" }), 403)
}

fn banned_msg(reason: Option<&str>, until: Option<&str>) -> String {
    let mut m = "You are banned from posting".to_string();
    if let Some(u) = until.and_then(|u| chrono::DateTime::parse_from_rfc3339(u).ok()) {
        m += &format!(" for another {}", crate::routes::banned::left(u.with_timezone(&chrono::Utc), chrono::Utc::now()));
    }
    match reason.filter(|r| !r.is_empty()) {
        Some(r) => m + ": " + r,
        None => m + ".",
    }
}

/// The post's file against the board's rules: its real type, or why it can't be posted.
async fn check_file(
    st: &AppState,
    cfg: &Config,
    b: &Board,
    f: &FilePart,
    max: f64,
    thread: Option<i64>,
    staff: bool,
) -> anyhow::Result<Result<String, String>> {
    let max = if b.max_file_mb > 0 && !staff { max.min(b.max_file_mb as f64 * 1024.0 * 1024.0) } else { max };
    if f.size as f64 > max {
        return Ok(Err(format!("File too large (max {})", crate::util::format_size_f(max))));
    }
    let m = mime::detect(&f.path).await?;
    let allowed = b.mimes(cfg);
    // a reply's file is kept as it is: nothing that would have to be converted first
    if !allowed.contains(&m) || (thread.is_some() && mime::needs_transcode(&m)) {
        return Ok(Err(format!("This board doesn't take files of this type ({m}).")));
    }
    if m == "application/pdf" && !st.settings.enable_pdf() {
        return Ok(Err("PDF uploads are switched off.".into()));
    }
    if mime::too_many_pixels(&f.path, &m).await {
        return Ok(Err(mime::TOO_MANY_PIXELS.into()));
    }
    if let (Some(item), false) = (thread, staff) {
        if file_count(st, item).await? >= b.image_limit {
            return Ok(Err("This thread has reached its file limit.".into()));
        }
    }
    Ok(Ok(m))
}

/// Files in a thread, its first one included (as the limit is explained in the admin panel).
async fn file_count(st: &AppState, item: i64) -> anyhow::Result<i64> {
    let replies = sql!(
        "SELECT count(*) FROM comment_files f JOIN comments c ON c.id = f.comment_id WHERE c.item_id = ",
        item as i32,
        " AND NOT COALESCE(c.is_deleted, false)"
    );
    let text_only = sql!("SELECT text_only FROM board_threads WHERE item_id = ", item as i32).fetch_scalar::<bool, _>(&st.db).await?.unwrap_or(false);
    Ok(i64::from(!text_only) + replies.fetch_scalar::<i64, _>(&st.db).await?.unwrap_or(0))
}

/// The thread post `no` of a board belongs to (its opening post's or a reply's), and the post. The thread
/// can be on another board by now.
pub(crate) async fn thread_by_no(st: &AppState, board: &str, no: i64) -> anyhow::Result<Option<(boards::Thread, numbers::Found)>> {
    let Some(b) = boards::find(st, board) else { return Ok(None) };
    let Some(p) = numbers::find(st, &b, no).await? else { return Ok(None) };
    Ok(boards::thread_of(st, p.item_id).await?.map(|t| (t, p)))
}

/// Longest password for a post, in bytes.
pub(super) const PASSWORD_MAX: usize = 200;

pub(crate) struct NewPost {
    pub content: String,
    pub sage: bool,
    pub name: trip::Name,
    pub capcode: Option<&'static str>,
    /// Files uploaded before (the other frontends' comment form)
    pub file_ids: Vec<i32>,
    pub parent: Option<i32>,
    /// of the password that deletes it
    pub password_hash: Option<String>,
}

/// `id`: the comment's; `no`: its number on the board.
fn answer(b: &Board, thread: i64, (id, no): (i64, i64), msg: &str, pending: bool) -> axum::response::Response {
    let url = if pending { b.path() } else { b.post_path(thread, no) };
    let mut r = json_resp(&json!({ "success": true, "id": id, "no": no, "thread": thread, "board": b.slug, "url": url, "msg": msg, "pending": pending }), 200);
    // (a waiting thread has no page yet: the plain form goes back with the message)
    if !pending {
        r.extensions_mut().insert(Posted(url));
    }
    r
}

/// The picture of a thread that starts without a file. Its item needs one (every item has a file); the
/// boards' pages don't show it (`board_threads.text_only`), the approval queue and the trash do.
const TEXT_THREAD: &[u8] = include_bytes!("../../boards/text-thread.png");

async fn text_thread_file(cfg: &Config) -> anyhow::Result<FilePart> {
    tokio::fs::create_dir_all(&cfg.paths.tmp).await?;
    let path = cfg.paths.tmp.join(format!("thread-{}.png", crate::util::random_hex(12)));
    tokio::fs::write(&path, TEXT_THREAD).await?;
    Ok(FilePart { filename: "text-thread.png".into(), content_type: "image/png".into(), path, size: TEXT_THREAD.len() as u64 })
}

#[allow(clippy::too_many_arguments)]
async fn new_thread(
    st: &AppState,
    req: &Req,
    cfg: &Config,
    session: Option<&Session>,
    who: &Author,
    b: &Board,
    subject: String,
    mut post: NewPost,
    file: Option<FilePart>,
    spoiler: bool,
    max: f64,
) -> anyhow::Result<axum::response::Response> {
    let anon = boards::anon_session(st)?;
    // The approval queue applies as to every upload; a guest has no trust to go by
    let pending = match session {
        Some(s) => {
            let owner = crate::settings::session_owner_name(Some(s)).unwrap_or_else(|| s.user.clone());
            crate::routes::uploads::needs_approval(st, s, &owner).await
        }
        None => st.settings.manual_approval() || st.settings.trusted_uploads() > 0,
    };
    let thread = upload::BoardThread { board: b.id as i32, text_only: file.is_none(), spoiler: spoiler && file.is_some() };
    let file = match file {
        Some(f) => f,
        None => text_thread_file(cfg).await?,
    };
    let title = (!subject.is_empty()).then(|| subject.clone());
    let u = upload::BoardUpload { session: anon, file, title, rating: b.rating.clone(), pending, max_bytes: max, thread };
    let resp = upload::board_upload(st, req, cfg, u).await.map_err(|e| e.0)?;
    let Some(up) = resp.extensions().get::<Uploaded>().cloned() else { return Ok(resp) };

    let item = up.item_id as i32;
    // The other frontends show the opening post as the first comment, which can't be empty
    if post.content.trim().is_empty() {
        post.content = subject;
    }
    let (id, no) = insert_post(st, req, who, b, up.item_id, true, &post).await?;
    let from = if pending { cfg.paths.pending.clone() } else { std::path::PathBuf::new() };
    let (media, thumbs) = if pending { (from.join("b"), from.join("t")) } else { (cfg.paths.b.clone(), cfg.paths.t.clone()) };
    if let Err(e) =
        crate::routes::comment_upload::whole_thumbnail(cfg, &media.join(&up.dest), &up.mime, &thumbs.join(crate::thumbs::board_file(up.item_id))).await
    {
        tracing::warn!("[BOARDS] No whole thumbnail for item {}: {e:#}", up.item_id);
    }
    if let Author::User(id) = who {
        // told about every reply, as with a normal upload (private to them)
        sql!("INSERT INTO comment_subscriptions (user_id, item_id) VALUES (", *id as i32, ", ", item, ") ON CONFLICT DO NOTHING").execute(&st.db).await?;
    }
    if pending {
        return Ok(answer(b, no, (id, no), "Thread posted. It will show up when a moderator has approved it.", true));
    }
    lifetime::enforce(st, b).await?;
    live(st, req, up.item_id, id, &post, vec![]).await;
    Ok(answer(b, no, (id, no), "Thread posted.", false))
}

/// Reply to a thread. The caller has checked who may ([`boards::post_problem`]) and the thread's state.
pub(crate) async fn reply(
    st: &AppState,
    req: &Req,
    who: &Author,
    t: &boards::Thread,
    mut post: NewPost,
    file: Option<(FilePart, String, bool)>,
) -> anyhow::Result<axum::response::Response> {
    let anon = boards::anon_session(st)?;
    if let Some((f, mime, spoiler)) = file {
        let id = crate::routes::comment_upload::store_board_file(st, anon.id, &f, mime, spoiler).await?;
        post.file_ids.push(id as i32);
    }
    let (id, no) = insert_post(st, req, who, &t.board, t.item_id, false, &post).await?;
    lifetime::bump(st, &t.board, t.item_id, post.sage).await?;
    let files = sql!("SELECT id, comment_id, dest, mime, size, original_filename FROM comment_files WHERE comment_id = ", id as i32, " ORDER BY id")
        .fetch_all(&st.db)
        .await?
        .into_iter()
        .map(Value::Object)
        .collect();
    notify_people(st, who, t.item_id, id, &post).await?;
    live(st, req, t.item_id, id, &post, files).await;
    Ok(answer(&t.board, t.no, (id, no), "Posted.", false))
}

/// The comment and who really wrote it, together or not at all. Returns the comment's id and its number.
async fn insert_post(st: &AppState, req: &Req, who: &Author, b: &Board, item_id: i64, is_op: bool, p: &NewPost) -> anyhow::Result<(i64, i64)> {
    let anon = boards::anon_session(st)?.id as i32;
    let ip = crate::security::storable_ip(&st.cfg(), &req.real_ip());
    let (author, guest) = match who {
        Author::User(id) => (Some(*id as i32), None),
        Author::Guest(k) => (None, Some(k.clone())),
    };
    let pid = b.poster_ids.then(|| boards::poster_id(st, item_id, who));
    let item = item_id as i32;
    let mut tx = st.db.begin().await?;
    let id: i32 = sql!(
        "INSERT INTO comments (item_id, user_id, parent_id, content) VALUES (",
        item,
        ", ",
        anon,
        ", ",
        p.parent,
        ", ",
        p.content.as_str(),
        ") RETURNING id"
    )
    .fetch_scalar(&mut *tx)
    .await?
    .ok_or_else(|| anyhow::anyhow!("insert returned nothing"))?;
    // (the database gives it its board and number: boards::numbers)
    let no: Option<i32> = sql!(
        "INSERT INTO board_posts (comment_id, item_id, is_op, author_id, guest_key, poster_id, name, tripcode, capcode, sage, ip, password_hash) VALUES (",
        id,
        ", ",
        item,
        ", ",
        is_op,
        ", ",
        author,
        ", ",
        guest,
        ", ",
        pid,
        ", ",
        p.name.name.clone(),
        ", ",
        p.name.trip.clone(),
        ", ",
        p.capcode,
        ", ",
        p.sage,
        ", ",
        ip,
        ", ",
        p.password_hash.clone(),
        ") RETURNING no"
    )
    .fetch_scalar(&mut *tx)
    .await?;
    let no = no.ok_or_else(|| anyhow::anyhow!("item {item} isn't on a board any more"))?;
    if !p.file_ids.is_empty() {
        // the poster's own waiting files (uploaded through another frontend) or the ones just stored;
        // they belong to the shared account from now on
        sql!(
            "UPDATE comment_files SET comment_id = ",
            id,
            ", user_id = ",
            anon,
            " WHERE id = ANY(",
            p.file_ids.clone(),
            "::int[]) AND comment_id IS NULL AND user_id IN (",
            anon,
            ", ",
            author.unwrap_or(anon),
            ")"
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok((id.into(), no.into()))
}

/// Tell the authors of the quoted posts (a reply) and those who follow the thread; the notification
/// says Anonymous, like the post.
async fn notify_people(st: &AppState, who: &Author, item_id: i64, id: i64, p: &NewPost) -> anyhow::Result<()> {
    let me = if let Author::User(id) = who { *id } else { 0 };
    let mut notes: Vec<(i64, &str)> = Vec::new();
    let mut quotes = quoted(&p.content);
    quotes.extend(p.parent); // an answer in another frontend's comment tree
    if !quotes.is_empty() {
        let q = sql!("SELECT DISTINCT author_id FROM board_posts WHERE author_id IS NOT NULL AND comment_id = ANY(", quotes, "::int[])");
        notes.extend(q.fetch_scalar_list::<i32, _>(&st.db).await?.into_iter().map(|id| (id.into(), "comment_reply")));
    }
    let subs = sql!("SELECT user_id FROM comment_subscriptions WHERE is_subscribed = true AND item_id = ", item_id as i32);
    for user in subs.fetch_scalar_list::<i32, _>(&st.db).await? {
        if !notes.iter().any(|(u, _)| *u == i64::from(user)) {
            notes.push((user.into(), "subscription"));
        }
    }
    notes.retain(|(id, _)| *id != me);
    if notes.is_empty() {
        return Ok(());
    }
    let mut q = Sql::new("INSERT INTO notifications (user_id, type, item_id, reference_id) VALUES ");
    for (i, (uid, kind)) in notes.iter().enumerate() {
        q.push(if i > 0 { ", (" } else { "(" });
        q.bind(*uid as i32).push(", ").bind(*kind).push(", ").bind(item_id as i32).push(", ").bind(id as i32).push(")");
    }
    q.execute(&st.db).await?;
    Ok(())
}

/// The live events of a normal comment, from the shared account.
async fn live(st: &AppState, _req: &Req, item_id: i64, id: i64, p: &NewPost, files: Vec<Value>) {
    let Ok(anon) = boards::anon_session(st) else { return };
    let body = if p.content.chars().count() > 500 { format!("{}…", p.content.chars().take(500).collect::<String>()) } else { p.content.clone() };
    let common = json!({
        "type": "comment", "id": id, "item_id": item_id, "item_slug": null, "body": body,
        "username": anon.user, "user_id": anon.id, "avatar": null, "avatar_file": "default.png",
        "banner_file": null, "banner_position": null, "banner_size": null, "banner_repeat": null,
        "username_color": null, "display_name": boards::ANON_NAME, "files": files, "is_anon": false, "anon_short_fingerprint": null,
    });
    let mut ev = common.clone();
    ev["parent_id"] = json!(p.parent);
    ev["created_at"] = json!(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
    ev["video_time"] = Value::Null;
    ev["poll_id"] = Value::Null;
    notify(st, "comments", &ev).await;
    // (the listener adds the item's file and rating: enrich_activity)
    notify(st, "activity", &common).await;
}

/// Files uploaded with another frontend's comment form, against the board's rules.
async fn waiting_files_problem(st: &AppState, t: &boards::Thread, user: i64, ids: &[i32]) -> anyhow::Result<Option<String>> {
    let files = sql!("SELECT mime, size FROM comment_files WHERE comment_id IS NULL AND user_id = ", user as i32, " AND id = ANY(", ids.to_vec(), "::int[])")
        .fetch_all(&st.db)
        .await?;
    let allowed = t.board.mimes(&st.cfg());
    let max = t.board.max_file_mb * 1024 * 1024;
    for f in &files {
        let m = f.str("mime").unwrap_or("");
        if !allowed.iter().any(|a| a == m) {
            return Ok(Some(format!("This board doesn't take files of this type ({m}).")));
        }
        if max > 0 && f.i64("size").unwrap_or(0) > max {
            return Ok(Some(format!("File too large (max {})", crate::util::format_size_f(max as f64))));
        }
    }
    if file_count(st, t.item_id).await? + files.len() as i64 > t.board.image_limit {
        return Ok(Some("This thread has reached its file limit.".into()));
    }
    Ok(None)
}

/// A comment written in another frontend (`POST /api/comments`) on an item that is a board's thread:
/// a reply there, by the same rules and with the same name (none, or the account's). `None`: a normal item.
pub(crate) async fn from_comment_form(
    st: &AppState,
    req: &Req,
    session: &Session,
    item_id: i32,
    parent_id: Option<i32>,
    content: &str,
    file_ids: &[i32],
    poll: bool,
) -> anyhow::Result<Option<axum::response::Response>> {
    let Some(t) = boards::thread_of(st, item_id.into()).await? else { return Ok(None) };
    let refuse = |code: u16, msg: &str| Ok(Some(json_resp(&json!({ "success": false, "message": msg }), code)));
    // (without an account: a guest of the board, by its rules for those)
    let member = (!session.guest).then_some(session);
    if let Some(why) = boards::post_problem(st, &st.cfg(), member, &t.board) {
        return refuse(403, why);
    }
    if t.archived || (t.locked && !session.is_admin_or_mod()) {
        return refuse(403, "This thread is locked");
    }
    if poll {
        return refuse(400, "Boards have no polls.");
    }
    if !file_ids.is_empty() && !session.is_admin_or_mod() {
        if let Some(why) = waiting_files_problem(st, &t, session.id, file_ids).await? {
            return refuse(400, &why);
        }
    }
    let who = match member {
        Some(s) => Author::User(s.id),
        None => boards::guest_author(&st.cfg(), req),
    };
    if let Author::Guest(key) = &who
        && let Some(r) = guest_banned(st, req, Some(key)).await?
    {
        return Ok(Some(r));
    }
    // A guest solves the board's captcha, which the comment form's stands in for when there is one
    let asked = session.guest && !crate::cap::needed(&st.cfg(), session, Scope::Comment) && t.board.captcha_kind(&st.cfg()) != Kind::Off;
    if asked && !boards::has_pass(st, req, &who, false) {
        return refuse(403, &format!("This board asks for a captcha. Please reply on the thread's own page: {}", t.path()));
    }
    // (the other frontends' comment form has no moving letters)
    if t.board.letters_needed(&st.cfg(), member) && !boards::has_pass(st, req, &who, true) {
        return refuse(403, &format!("This board asks for a captcha. Please reply on the thread's own page: {}", t.path()));
    }
    if !session.is_admin_or_mod() && t.board.reply_cooldown > 0 {
        if let Err(left) = crate::security::cooldown(st, &req.real_ip(), &who.key(), "board_reply", t.board.reply_cooldown, session.guest).await? {
            return refuse(429, &format!("You must wait {left} seconds before posting again."));
        }
    }
    let name = if t.board.account_names() && !session.guest { account_name(session) } else { trip::Name::default() };
    let p = NewPost { content: content.to_string(), sage: false, name, capcode: None, file_ids: file_ids.to_vec(), parent: parent_id, password_hash: None };
    let resp = reply(st, req, &who, &t, p, None).await?;
    let posted = http_body_util::BodyExt::collect(resp.into_body()).await.ok().and_then(|b| serde_json::from_slice::<Value>(&b.to_bytes()).ok());
    let id = posted.and_then(|v| v["id"].as_i64()).unwrap_or(0);
    let comment = crate::social::comments::get_comment(st, id, false).await.map(Value::Object).unwrap_or_else(|| json!({ "id": id, "content": content }));
    Ok(Some(json_resp(&json!({ "success": true, "comment": comment, "is_new_subscription": false }), 200)))
}
