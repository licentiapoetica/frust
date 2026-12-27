//! What the board pages and their API show: threads and posts as the templates get them. Nothing here
//! says who wrote a post, except to the one who did (`you`).

use crate::boards::{self, Author, Board};
use crate::config::Config;
use crate::db::{Row, RowExt, Sql};
use crate::http::Req;
use crate::session::Session;
use crate::sql;
use crate::state::AppState;
use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Replies shown under a thread on the board's pages.
const LAST_REPLIES: i64 = 5;
const LAST_REPLIES_STICKY: i64 = 1;

/// The visitor, once per request.
pub struct Viewer {
    pub cfg: Arc<Config>,
    pub author: Option<Author>,
    pub staff: bool,
    /// Guests don't see replies with `main.hide_comments_from_public`
    pub replies: bool,
    where_sql: Sql,
    site_hosts: Vec<String>,
    media_hosts: Vec<String>,
}

impl Viewer {
    pub fn new(st: &AppState, req: &Req) -> Viewer {
        let cfg = st.cfg();
        let session = req.session();
        // As for every listing: ratings and hidden tags of guests and anonymous accounts
        // (notifications.rs Audience); a member who opens a board wants to see it
        let mut w = Sql::new("items.active AND NOT items.is_deleted AND COALESCE(items.visibility, 0) = 0 AND ");
        w.push(&crate::f0cklib::rating_mode(&cfg, session.map(|_| 3), None, session)).push(" ");
        w.append(&crate::f0cklib::global_filter_sql(st, &cfg, session));
        let (site_hosts, media_hosts) = crate::routes::comments::render_hosts(&cfg, &req.host_without_port());
        Viewer {
            author: Author::of(req),
            staff: session.is_some_and(Session::is_admin_or_mod),
            replies: session.is_some() || !cfg.truthy("main.hide_comments_from_public"),
            where_sql: w,
            site_hosts,
            media_hosts,
            cfg,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Which {
    Live,
    Archived,
    One(i64),
}

/// How the catalog and the index are ordered.
#[derive(Clone, Copy, PartialEq)]
pub enum Order {
    Bump,
    LastReply,
    Created,
    Replies,
    Files,
}

impl Order {
    pub fn parse(s: Option<&str>) -> Order {
        match s {
            Some("last") => Order::LastReply,
            Some("created") => Order::Created,
            Some("replies") => Order::Replies,
            Some("files") => Order::Files,
            _ => Order::Bump,
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Order::Bump => "bump",
            Order::LastReply => "last",
            Order::Created => "created",
            Order::Replies => "replies",
            Order::Files => "files",
        }
    }
}

/// Threads of one board, or of all (`board: None`, newest bump first), with their numbers.
pub async fn threads(
    st: &AppState,
    v: &Viewer,
    board: Option<&Board>,
    which: Which,
    order: Order,
    search: &str,
    page: Option<(i64, i64)>,
) -> anyhow::Result<Vec<Row>> {
    let mut q = Sql::new(
        "SELECT x.*, count(*) OVER () AS total FROM (SELECT t.item_id, t.board_id, p.comment_id AS no, items.title, t.text_only, t.sticky, t.spoiler, t.archived_at, t.bumped_at,
            COALESCE(items.is_comments_locked, false) AS locked, items.expires_at, c.content,
            (SELECT count(*) FROM comments r WHERE r.item_id = t.item_id AND NOT COALESCE(r.is_deleted, false)) - 1 AS replies,
            (SELECT count(*) FROM comment_files f JOIN comments r ON r.id = f.comment_id WHERE r.item_id = t.item_id AND NOT COALESCE(r.is_deleted, false)) AS files,
            (SELECT max(r.id) FROM comments r WHERE r.item_id = t.item_id AND NOT COALESCE(r.is_deleted, false)) AS last_no,
            (SELECT count(DISTINCT COALESCE(b.author_id::text, b.guest_key)) FROM board_posts b JOIN comments r ON r.id = b.comment_id WHERE b.item_id = t.item_id AND NOT COALESCE(r.is_deleted, false)) AS posters
           FROM board_threads t JOIN items ON items.id = t.item_id
           JOIN board_posts p ON p.item_id = t.item_id AND p.is_op
           JOIN comments c ON c.id = p.comment_id
          WHERE ",
    );
    q.append(&v.where_sql);
    if let Some(b) = board {
        q.push(" AND t.board_id = ").bind(b.id as i32);
    }
    match which {
        Which::Live => q.push(" AND t.archived_at IS NULL"),
        Which::Archived => q.push(" AND t.archived_at IS NOT NULL"),
        Which::One(item) => q.push(" AND t.item_id = ").bind(item as i32),
    };
    let search = search.trim();
    if !search.is_empty() {
        let like = format!("%{}%", crate::util::escape_like(search));
        q.push(" AND (items.title ILIKE ").bind(like.clone()).push(" OR c.content ILIKE ").bind(like).push(")");
    }
    q.push(") x ORDER BY ");
    q.push(match (which, order) {
        (Which::Archived, _) => "archived_at DESC, item_id DESC",
        (_, Order::Bump) => "sticky DESC, bumped_at DESC, item_id DESC",
        (_, Order::LastReply) => "sticky DESC, last_no DESC",
        (_, Order::Created) => "sticky DESC, no DESC",
        (_, Order::Replies) => "sticky DESC, replies DESC, no DESC",
        (_, Order::Files) => "sticky DESC, files DESC, no DESC",
    });
    if let Some((limit, offset)) = page {
        q.push(" LIMIT ").bind(limit).push(" OFFSET ").bind(offset);
    }
    q.fetch_all(&st.db).await
}

/// A thread's place on its board: page (1 …) and whether it is on the last one.
pub async fn page_of(st: &AppState, b: &Board, item_id: i64) -> anyhow::Result<i64> {
    let n: i64 = sql!(
        "SELECT count(*) FROM board_threads t JOIN items i ON i.id = t.item_id, board_threads me WHERE me.item_id = ",
        item_id as i32,
        " AND t.board_id = me.board_id AND t.archived_at IS NULL AND i.active AND NOT i.is_deleted
          AND (t.sticky, t.bumped_at, t.item_id) > (me.sticky, me.bumped_at, me.item_id)"
    )
    .fetch_scalar(&st.db)
    .await?
    .unwrap_or(0);
    Ok(n / b.threads_per_page.max(1) + 1)
}

fn thread_json(st: &AppState, r: &Row) -> Option<Value> {
    let b = boards::by_id(st, r.i64("board_id")?)?;
    let no = r.i64("no")?;
    Some(json!({
        "no": no,
        "item_id": r.i64("item_id"),
        "board": b.slug,
        "board_name": b.name,
        "nsfw": b.is_nsfw(),
        "url": b.thread_path(no),
        "title": r.str("title").unwrap_or(""),
        "sticky": r.bool("sticky"),
        "locked": r.bool("locked"),
        "archived": r.str("archived_at").is_some(),
        "archived_at": r.str("archived_at"),
        "expires_at": r.i64("expires_at"),
        "replies": r.i64("replies").unwrap_or(0),
        "files": r.i64("files").unwrap_or(0),
        "posters": r.i64("posters").unwrap_or(0),
        "last_no": r.i64("last_no").unwrap_or(no),
        "bumped": epoch(r.str("bumped_at")),
        "bump_limit": r.i64("replies").unwrap_or(0) >= b.bump_limit,
        "text_only": r.bool("text_only"),
        "image_limit": r.i64("files").unwrap_or(0) + i64::from(!r.bool("text_only")) >= b.image_limit,
        "teaser": teaser(r.str("content").unwrap_or(""), r.str("title").unwrap_or("")),
    }))
}

fn epoch(t: Option<&str>) -> i64 {
    t.and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp()).unwrap_or(0)
}

/// The start of a thread's text for the catalog, as plain text.
fn teaser(content: &str, title: &str) -> String {
    if content == title {
        return String::new();
    }
    static TAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[/?[a-z]{1,10}\]").expect("tag regex"));
    // hidden text stays hidden in the catalog
    static SPOILER: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)\[spoiler\].*?(\[/spoiler\]|$)").expect("spoiler regex"));
    let t = SPOILER.replace_all(content, "█████");
    let t = TAGS.replace_all(&t, "");
    let mut out: String = t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(320).collect();
    if t.chars().count() > 320 {
        out.push('…');
    }
    out
}

/// Threads with their opening post and, for the board's pages, their last replies.
pub async fn with_posts(st: &AppState, v: &Viewer, rows: &[Row], replies: bool) -> anyhow::Result<Vec<Value>> {
    let items: Vec<i32> = rows.iter().filter_map(|r| r.i64("item_id")).map(|i| i as i32).collect();
    let mut q = post_query();
    if replies && v.replies {
        q.push(" JOIN (SELECT id, row_number() OVER (PARTITION BY item_id ORDER BY id DESC) AS place FROM comments WHERE item_id = ANY(");
        q.bind(items.clone()).push("::int[]) AND NOT COALESCE(is_deleted, false)) z ON z.id = c.id");
        q.push(" WHERE (p.is_op OR z.place <= CASE WHEN t.sticky THEN ").bind(LAST_REPLIES_STICKY).push(" ELSE ").bind(LAST_REPLIES).push(" END)");
    } else {
        q.push(" WHERE p.is_op");
    }
    q.push(" AND c.item_id = ANY(").bind(items).push("::int[]) AND (p.is_op OR NOT COALESCE(c.is_deleted, false)) ORDER BY c.id");
    let posts = posts_json(st, v, q.fetch_all(&st.db).await?).await?;
    let mut by_item: HashMap<i64, Vec<Value>> = HashMap::new();
    for p in posts {
        by_item.entry(p["item_id"].as_i64().unwrap_or(0)).or_default().push(p);
    }
    let mut out = Vec::new();
    for r in rows {
        let Some(mut t) = thread_json(st, r) else { continue };
        let posts = r.i64("item_id").and_then(|i| by_item.remove(&i)).unwrap_or_default();
        let (op, last): (Vec<Value>, Vec<Value>) = posts.into_iter().partition(|p| p["op"] == true);
        let shown_files = last.iter().map(|p| p["files"].as_array().map_or(0, Vec::len) as i64).sum::<i64>();
        t["omitted"] = json!((t["replies"].as_i64().unwrap_or(0) - last.len() as i64).max(0));
        t["omitted_files"] = json!((t["files"].as_i64().unwrap_or(0) - shown_files).max(0));
        t["op"] = op.into_iter().next().unwrap_or(Value::Null);
        t["last"] = Value::Array(last);
        out.push(t);
    }
    Ok(out)
}

/// The posts of a thread, all or those after a number.
pub async fn posts(st: &AppState, v: &Viewer, item_id: i64, after: i64) -> anyhow::Result<Vec<Value>> {
    let mut q = post_query();
    q.push(" WHERE c.item_id = ").bind(item_id as i32).push(" AND (p.is_op OR NOT COALESCE(c.is_deleted, false)) AND c.id > ").bind(after as i32);
    if !v.replies {
        q.push(" AND p.is_op");
    }
    q.push(" ORDER BY c.id");
    posts_json(st, v, q.fetch_all(&st.db).await?).await
}

pub async fn post(st: &AppState, v: &Viewer, no: i64) -> anyhow::Result<Option<Value>> {
    let mut q = post_query();
    q.push(" WHERE c.id = ").bind(no as i32).push(" AND NOT COALESCE(c.is_deleted, false)");
    if !v.replies {
        q.push(" AND p.is_op");
    }
    Ok(posts_json(st, v, q.fetch_all(&st.db).await?).await?.into_iter().next())
}

/// Numbers of a thread's posts that are there (what isn't was deleted).
pub async fn live_numbers(st: &AppState, item_id: i64) -> anyhow::Result<Vec<i32>> {
    sql!("SELECT id FROM comments WHERE item_id = ", item_id as i32, " AND NOT COALESCE(is_deleted, false) ORDER BY id").fetch_scalar_list(&st.db).await
}

/// Ends before its WHERE: `c` the comment, `p` its board post, `t` its thread, `i` its item. A
/// comment from before its item came to the board (none yet) has no `p`.
fn post_query() -> Sql {
    Sql::new(
        "SELECT c.id, c.item_id, c.content, c.created_at, COALESCE(p.is_op, false) AS is_op, p.author_id, p.guest_key, p.poster_id, p.name, p.tripcode, p.capcode,
            t.board_id, t.spoiler AS op_spoiler, t.text_only, i.title, i.dest, i.mime, i.size, i.width, i.height, i.original_filename, i.checksum,
            (SELECT o.comment_id FROM board_posts o WHERE o.item_id = c.item_id AND o.is_op) AS thread_no
           FROM comments c JOIN board_threads t ON t.item_id = c.item_id JOIN items i ON i.id = c.item_id LEFT JOIN board_posts p ON p.comment_id = c.id",
    )
}

async fn posts_json(st: &AppState, v: &Viewer, rows: Vec<Row>) -> anyhow::Result<Vec<Value>> {
    let ids: Vec<i32> = rows.iter().filter_map(|r| r.i64("id")).map(|i| i as i32).collect();
    let mut files: HashMap<i64, Vec<Value>> = HashMap::new();
    let q = sql!(
        "SELECT id, comment_id, dest, mime, size, checksum, original_filename, width, height, spoiler FROM comment_files WHERE comment_id = ANY(",
        ids,
        "::int[]) ORDER BY id"
    );
    for f in q.fetch_all(&st.db).await? {
        let thumb = format!("/t/cf_{}.webp", crate::media::mime::file_stem(f.str("dest").unwrap_or("")));
        let j = file_json(&f, &format!("/media/{}", f.string("dest")), &thumb, f.bool("spoiler"), 125.0);
        files.entry(f.i64("comment_id").unwrap_or(0)).or_default().push(j);
    }
    let quotes = quote_targets(st, &rows).await?;
    Ok(rows.iter().filter_map(|r| post_json(st, v, r, files.remove(&r.i64("id")?).unwrap_or_default(), &quotes)).collect())
}

fn file_json(f: &Row, url: &str, thumb: &str, spoiler: bool, max: f64) -> Value {
    let (w, h) = (f.i64("width").unwrap_or(0), f.i64("height").unwrap_or(0));
    // the box the thumbnail takes, so nothing moves when it arrives
    let scale = if w > 0 && h > 0 { (max / w as f64).min(max / h as f64).min(1.0) } else { 0.0 };
    let dest = f.str("dest").unwrap_or("");
    let ext = dest.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let name = f.str("original_filename").filter(|n| !n.is_empty()).unwrap_or(dest);
    let mime = f.str("mime").unwrap_or("");
    json!({
        "id": f.i64("id"),
        "url": url,
        "thumb": thumb,
        "name": name,
        "ext": ext,
        "size": crate::util::format_size_f(f.i64("size").unwrap_or(0) as f64),
        "bytes": f.i64("size"),
        "mime": mime,
        "kind": mime.split('/').next().unwrap_or(""),
        "w": w, "h": h,
        "tw": (w as f64 * scale).round() as i64,
        "th": (h as f64 * scale).round() as i64,
        "hash": f.str("checksum").unwrap_or(""),
        "spoiler": spoiler,
    })
}

/// Where the posts quoted here are: number → (address, in which thread).
type Targets = HashMap<i64, (String, i64)>;

async fn quote_targets(st: &AppState, rows: &[Row]) -> anyhow::Result<Targets> {
    let ids: HashSet<i32> = rows.iter().flat_map(|r| super::post::quoted(r.str("content").unwrap_or(""))).collect();
    if ids.is_empty() {
        return Ok(Targets::new());
    }
    let q = sql!(
        "SELECT p.comment_id, p.item_id, t.board_id, o.comment_id AS thread_no FROM board_posts p JOIN comments c ON c.id = p.comment_id JOIN board_threads t ON t.item_id = p.item_id JOIN items i ON i.id = p.item_id JOIN board_posts o ON o.item_id = p.item_id AND o.is_op
          WHERE NOT COALESCE(c.is_deleted, false) AND i.active AND NOT i.is_deleted AND p.comment_id = ANY(",
        ids.into_iter().collect::<Vec<_>>(),
        "::int[])"
    );
    Ok(q.fetch_all(&st.db)
        .await?
        .iter()
        .filter_map(|r| {
            let (no, thread) = (r.i64("comment_id")?, r.i64("thread_no")?);
            Some((no, (format!("{}#c{no}", boards::by_id(st, r.i64("board_id")?)?.thread_path(thread)), thread)))
        })
        .collect())
}

fn post_json(st: &AppState, v: &Viewer, r: &Row, mut files: Vec<Value>, quotes: &Targets) -> Option<Value> {
    let no = r.i64("id")?;
    let item_id = r.i64("item_id")?;
    let b = boards::by_id(st, r.i64("board_id")?)?;
    let thread = r.i64("thread_no").unwrap_or(no);
    let op = r.bool("is_op");
    let content = r.str("content").unwrap_or("");
    let title = r.str("title").unwrap_or("");
    // (a thread started without a file only has a stand-in for its item)
    if op && !r.bool("text_only") {
        // an audio file's own picture, or none: the thread's thumbnail is there for all of them
        let thumb = format!("/t/{}", crate::thumbs::board_file(item_id));
        let mut row = r.clone();
        row.insert("id".into(), Value::Null);
        files.insert(0, file_json(&row, &format!("/media/{}", r.string("dest")), &thumb, r.bool("op_spoiler"), 250.0));
    }
    let time = r.str("created_at").and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    let opts = crate::comment_render::Opts { site_hosts: &v.site_hosts, media_hosts: &v.media_hosts, youtube: false, own_files: &[], attachment_delete: None };
    // (a thread with only a subject keeps it as its first comment for the other frontends)
    let html = if op && content == title { String::new() } else { link_quotes(st, &crate::comment_render::render(content, &opts), thread, quotes) };
    let (name, trip) = if b.names { (r.str("name"), r.str("tripcode")) } else { (None, None) };
    Some(json!({
        "no": no,
        "thread": thread,
        "item_id": item_id,
        "board": b.slug,
        "op": op,
        "subject": if op { title } else { "" },
        "name": name.unwrap_or(boards::ANON_NAME),
        "trip": trip.unwrap_or(""),
        "capcode": r.str("capcode").unwrap_or(""),
        "poster_id": if b.poster_ids { r.str("poster_id").unwrap_or("") } else { "" },
        "time": time.map(|t| t.timestamp()).unwrap_or(0),
        "iso": r.str("created_at").unwrap_or(""),
        "date": time.map(|t| t.with_timezone(&chrono::Local).format("%m/%d/%y(%a)%H:%M:%S").to_string()).unwrap_or_default(),
        "html": html,
        "quotes": super::post::quoted(content),
        "files": files,
        "you": v.author.as_ref().is_some_and(|a| a.wrote(r)),
        "url": format!("{}#c{no}", b.thread_path(thread)),
    }))
}

/// `>>123` to where the post is: this thread's stay `#c123`, others get their thread's address, one
/// that is gone is struck through. `>>>/board/` and `>>>/board/123` become links too.
fn link_quotes(st: &AppState, html: &str, thread: i64, quotes: &Targets) -> String {
    static LINK: Lazy<Regex> =
        Lazy::new(|| Regex::new(r##"<a href="#c(\d+)" class="comment-context-link" data-id="\d+">&gt;&gt;\d+</a>"##).expect("quote link regex"));
    static BOARD: Lazy<Regex> = Lazy::new(|| Regex::new(r"&gt;&gt;&gt;/([a-z0-9]{1,16})/(\d{1,10})?").expect("board link regex"));
    let out = LINK.replace_all(html, |c: &Captures| {
        let id: i64 = c[1].parse().unwrap_or(0);
        match quotes.get(&id) {
            Some((url, t)) => {
                let kind = if *t == thread { "" } else { " ch-cross" };
                format!(r#"<a href="{url}" class="ch-quote{kind}" data-no="{id}">&gt;&gt;{id}</a>"#)
            }
            None => format!(r#"<span class="ch-dead" data-no="{id}">&gt;&gt;{id}</span>"#),
        }
    });
    BOARD
        .replace_all(&out, |c: &Captures| match (boards::find(st, &c[1]), c.get(2)) {
            (Some(b), None) => format!(r#"<a href="/{0}" class="ch-boardlink">&gt;&gt;&gt;/{0}/</a>"#, b.slug),
            (Some(b), Some(n)) => format!(r#"<a href="/{0}/thread/{1}" class="ch-boardlink">&gt;&gt;&gt;/{0}/{1}</a>"#, b.slug, n.as_str()),
            _ => c[0].to_string(),
        })
        .into_owned()
}

/// `backlinks` on every post: who quotes it, of the posts given.
pub fn add_backlinks(posts: &mut [Value]) {
    let mut by: HashMap<i64, Vec<i64>> = HashMap::new();
    for p in posts.iter() {
        for q in p["quotes"].as_array().into_iter().flatten().filter_map(Value::as_i64) {
            by.entry(q).or_default().push(p["no"].as_i64().unwrap_or(0));
        }
    }
    for p in posts.iter_mut() {
        p["backlinks"] = json!(p["no"].as_i64().and_then(|n| by.remove(&n)).unwrap_or_default());
    }
}

pub fn threads_json(st: &AppState, rows: &[Row]) -> Vec<Value> {
    rows.iter().filter_map(|r| thread_json(st, r)).collect()
}
