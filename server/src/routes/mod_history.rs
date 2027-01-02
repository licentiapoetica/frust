//! The post history of whoever wrote a post, for moderators, and bans from there. It starts from a post
//! (`kind`: comment, item, or an entry of the activity log; `id`), because a guest (crate::guest) has no
//! profile: what stands in for one is the address the post came from, and that is in no link. For a
//! passkey's anonymous account and for members it is the account.
//!
//! * `/mod/history/<kind>/<id>`: everything they posted, bans, deleting. Looking is in the audit log.
//! * `/api/v2/posters/ban` (GET: is it banned), `/ban`, `/unban`, `/delete`: the menu next to a name
//!   (crate::name_menu, name-menu.js) and the page's forms.

use crate::db::{Row, RowExt};
use crate::http::{Guard, Req, Res, Router, html, json_resp};
use crate::perms::{self, P};
use crate::routes::admin::bans;
use crate::routes::halls::error_page;
use crate::security;
use crate::social::helpers::notify;
use crate::sql;
use crate::state::AppState;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get_g(r"^\/mod\/history\/(?<kind>comment|item|log)\/(?<id>\d{1,10})$", Guard::Perm(P::ModBan), page);
    r.get_g(r"^\/api\/v2\/posters\/ban$", Guard::Perm(P::ModBan), ban_info);
    r.post_g(r"^\/api\/v2\/posters\/ban$", Guard::Perm(P::ModBan), ban);
    r.post_g(r"^\/api\/v2\/posters\/unban$", Guard::Perm(P::ModBan), unban);
    r.post_g(r"^\/api\/v2\/posters\/delete$", Guard::Perm(P::ModBan), delete);
}

/// Most posts of each kind one request deletes (the files are moved while the moderator waits).
const DELETE_MAX: i64 = 200;
/// Rows of each kind on the page.
const SHOWN: i64 = 200;

const GONE: &str = "This post doesn't exist any more.";

/// Why there is nothing to do about a guest's post.
fn no_address(st: &AppState) -> &'static str {
    if crate::settings::log_user_ips(&st.cfg()) {
        "No address is stored with this post."
    } else {
        "No address is stored with this post: \"Store IP addresses\" is off (Site settings, Privacy and retention), so guests can't be banned or told apart."
    }
}

fn fail(code: u16, msg: &str) -> Res {
    Ok(json_resp(&json!({ "success": false, "msg": msg }), code))
}

fn text(body: &Value, key: &str) -> String {
    match &body[key] {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => (*b as u8).to_string(),
        _ => String::new(),
    }
}

fn ticked(body: &Value, key: &str) -> bool {
    !matches!(text(body, key).as_str(), "" | "0")
}

/// Who wrote a post.
struct Poster {
    account: i32,
    login: String,
    /// The name others see
    name: Option<String>,
    who: Who,
    kind: String,
    id: i32,
}

enum Who {
    /// A guest of the shared account, told apart by their address
    Guest {
        /// As it is stored: a hash, or the address (IPv6: its /64)
        ip: String,
        /// Its subnet, hashed (security::subnet_hash)
        net: Option<String>,
    },
    /// The account of an anonymous passkey
    Passkey,
    /// Somebody with a name and a profile
    Member,
}

enum Found {
    Poster(Poster),
    NoAddress,
    Gone,
}

async fn find(st: &AppState, kind: &str, id: i32) -> anyhow::Result<Found> {
    const USER: &str = r#"u.id AS account, u.login, u."user" AS name, EXISTS (SELECT 1 FROM anon_identities ai WHERE ai.user_id = u.id) AS anon"#;
    let mut q = crate::db::Sql::new("SELECT ");
    q.push(USER);
    match kind {
        // (posts on boards have their own page, which keeps quiet about who wrote them)
        "comment" => q.push(
            r#", x.ip FROM comments x JOIN "user" u ON u.id = x.user_id WHERE NOT EXISTS (SELECT 1 FROM board_posts b WHERE b.comment_id = x.id) AND x.id = "#,
        ),
        "item" => q.push(
            r#", x.uploader_ip AS ip FROM items x JOIN "user" u ON u.login = lower(x.username) OR u."user" = x.username
                WHERE NOT EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = x.id) AND x.id = "#,
        ),
        "log" => q.push(r#", x.ip FROM anon_activity_log x JOIN "user" u ON u.id = x.user_id WHERE x.id = "#),
        _ => return Ok(Found::Gone),
    };
    q.bind(id).push(" LIMIT 1");
    let Some(row) = q.fetch_optional(&st.db).await? else { return Ok(Found::Gone) };
    let (account, login) = (row.i64("account").unwrap_or(0) as i32, row.string("login"));
    let who = if login == crate::guest::LOGIN {
        let Some(ip) = row.str("ip").filter(|i| !i.is_empty()).map(str::to_string) else { return Ok(Found::NoAddress) };
        let net: Option<String> = sql!(
            "SELECT subnet FROM anon_activity_log WHERE user_id = ",
            account,
            " AND ip = ",
            ip.as_str(),
            " AND subnet IS NOT NULL ORDER BY id DESC LIMIT 1"
        )
        .fetch_scalar(&st.db)
        .await?;
        let net = net.or_else(|| security::subnet_hash(&st.cfg(), &ip));
        Who::Guest { ip, net }
    } else if crate::boards::is_system_login(&login) {
        return Ok(Found::Gone);
    } else if row.bool("anon") {
        Who::Passkey
    } else {
        Who::Member
    };
    let name = matches!(who, Who::Member).then(|| row.string("name"));
    Ok(Found::Poster(Poster { account, login, name, who, kind: kind.to_string(), id }))
}

/// The poster a form is about (`kind`, `id`), or the refusal.
async fn poster_of(st: &AppState, body: &Value) -> anyhow::Result<Result<Poster, Res>> {
    let id = text(body, "id").parse().unwrap_or(0);
    Ok(match find(st, &text(body, "kind"), id).await? {
        Found::Poster(g) => Ok(g),
        Found::NoAddress => Err(fail(400, no_address(st))),
        Found::Gone => Err(fail(404, GONE)),
    })
}

fn is_hash(ip: &str) -> bool {
    ip.len() == 64 && ip.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Poster {
    /// How the audit log names them.
    fn post(&self) -> String {
        format!("{}/{}", self.kind, self.id)
    }

    fn ip(&self) -> Option<&str> {
        match &self.who {
            Who::Guest { ip, .. } => Some(ip),
            _ => None,
        }
    }

    fn net(&self) -> Option<&str> {
        match &self.who {
            Who::Guest { net, .. } => net.as_deref(),
            _ => None,
        }
    }

    /// The moderator's own post.
    fn own(&self, st: &AppState, req: &Req) -> bool {
        match self.ip() {
            Some(ip) => security::is_own_ip(&st.cfg(), req, ip) || security::rate_key(&req.real_ip()) == ip,
            None => req.session().is_some_and(|s| s.id == i64::from(self.account)),
        }
    }

    /// Deleting everything at once is for the nameless: a member's posts are deleted one by one, or by an
    /// admin (/admin/users).
    fn bulk(&self) -> bool {
        !matches!(self.who, Who::Member)
    }

    /// Adds the condition on rows of comments or the activity log (`x`).
    fn rows(&self, q: &mut crate::db::Sql, x: &str) {
        q.push(&format!(" {x}.user_id = ")).bind(self.account);
        if let Some(ip) = self.ip() {
            q.push(&format!(" AND {x}.ip = ")).bind(ip);
        }
    }

    /// The same for items.
    fn items(&self, q: &mut crate::db::Sql, x: &str) {
        q.push(&format!(" lower({x}.username) = ")).bind(self.login.as_str());
        if let Some(ip) = self.ip() {
            q.push(&format!(" AND {x}.uploader_ip = ")).bind(ip);
        }
        // (a private upload stays private)
        q.push(&format!(" AND {x}.visibility <> 2 AND NOT EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = {x}.id)"));
    }

    /// The bans that keep them out now: of the account; or on the address, its subnet (`range`), or on a
    /// range that an address stored as it is lies in (`other`: made, and lifted, in the ban list).
    async fn bans(&self, st: &AppState) -> anyhow::Result<Vec<Row>> {
        let Who::Guest { ip, net } = &self.who else {
            let q = sql!(
                r#"SELECT id, ban_reason AS reason, ban_expires AS expires_at, false AS range, false AS other FROM "user" WHERE id = "#,
                self.account,
                " AND banned AND (ban_expires IS NULL OR ban_expires > now())"
            );
            return q.fetch_all(&st.db).await;
        };
        let hash = if is_hash(ip) { ip.clone() } else { security::hash_ip(&st.cfg(), ip) };
        let plain = (!is_hash(ip)).then(|| ip.clone());
        let q = sql!(
            "SELECT id, reason, expires_at, (ip = ",
            net.clone(),
            ") IS TRUE AS range, (subnet IS NOT NULL AND subnet::inet IS DISTINCT FROM ",
            plain.clone(),
            "::text::inet) AS other, ip FROM banned_ips WHERE (ip = ",
            ip.as_str(),
            " OR ip_hash = ",
            hash,
            " OR ip = ",
            net.clone(),
            " OR subnet >>= ",
            plain,
            "::text::inet) AND (expires_at IS NULL OR expires_at > now()) ORDER BY id"
        );
        q.fetch_all(&st.db).await
    }
}

/// The bans in words, for the menu and the page; `None`: not banned.
fn ban_state(bans: &[Row]) -> Option<Value> {
    let lines: Vec<String> = bans
        .iter()
        .map(|b| {
            let left = b
                .str("expires_at")
                .and_then(|u| chrono::DateTime::parse_from_rfc3339(u).ok())
                .map(|u| crate::routes::banned::left(u.with_timezone(&chrono::Utc), chrono::Utc::now()));
            let what = if b.bool("other") {
                format!("Range {} banned", b.string("ip"))
            } else if b.bool("range") {
                "Subnet banned".to_string()
            } else {
                "Banned".to_string()
            };
            let mut t = left.map_or(format!("{what} forever"), |l| format!("{what} for another {l}"));
            if let Some(r) = b.str("reason").filter(|r| !r.is_empty()) {
                t += &format!(": {r}");
            }
            t
        })
        .collect();
    (!lines.is_empty()).then(|| json!({ "lines": lines, "can_lift": bans.iter().any(|b| !b.bool("other")) }))
}

/// `GET /api/v2/posters/ban?kind=&id=`, when the menu opens.
async fn ban_info(st: AppState, req: Req) -> Res {
    let id = req.query("id").and_then(|i| i.parse().ok()).unwrap_or(0);
    match find(&st, req.query("kind").unwrap_or(""), id).await? {
        Found::Poster(g) => Ok(json_resp(
            &json!({
                "success": true,
                "stored": true,
                "own": g.own(&st, &req),
                "guest": g.ip().is_some(),
                "bulk": g.bulk(),
                "range": g.net().is_some(),
                "ban": ban_state(&g.bans(&st).await?),
            }),
            200,
        )),
        Found::NoAddress => Ok(json_resp(&json!({ "success": true, "stored": false, "msg": no_address(&st) }), 200)),
        Found::Gone => fail(404, GONE),
    }
}

/// `duration`, `reason`; `range`: the subnet too; `delete`: their posts as well (see [`Span`]).
async fn ban(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let g = match poster_of(&st, &body).await? {
        Ok(g) => g,
        Err(r) => return r,
    };
    let duration = bans::requested_duration(&body);
    if duration.as_deref().unwrap_or("").is_empty() {
        return fail(400, "Pick how long.");
    }
    let session = req.session().cloned().unwrap_or_default();
    if let Some(why) = bans::mod_duration_error(session.admin, duration.as_deref()) {
        return fail(403, why);
    }
    let span = match text(&body, "delete").as_str() {
        "" | "0" => None,
        s => match Span::parse(s) {
            Some(s) => Some(s),
            None => return fail(400, "Pick what to delete."),
        },
    };
    if span.is_some() && !(g.bulk() && may_delete(&st, &session)) {
        return fail(403, "You can't delete posts.");
    }
    let reason: String = text(&body, "reason").chars().take(300).collect();
    let reason = (!reason.is_empty()).then_some(reason);
    let range = ticked(&body, "range");
    if range && g.net().is_none() {
        return fail(400, "No subnet is known for this address.");
    }
    // (the subnet first: when it is the moderator's own, nothing is banned yet)
    for ip in g.net().filter(|_| range).into_iter().chain(g.ip()) {
        if let Err(e) = bans::ban_address(&st, &req, ip, reason.clone(), duration.as_deref(), Some(&g.post())).await {
            return fail(400, &crate::routes::admin::err_msg(&e));
        }
    }
    if g.ip().is_none() {
        match bans::ban_account(&st, &session, &body, g.account).await {
            Ok(Ok(())) => {}
            Ok(Err(why)) => return fail(403, why),
            Err(e) => return fail(400, &crate::routes::admin::err_msg(&e)),
        }
    }
    let mut msg = "Banned.".to_string();
    if let Some(span) = span {
        msg = format!("Banned. {}", remove(&st, &session, &g, &span).await?);
    }
    Ok(json_resp(&json!({ "success": true, "msg": msg }), 200))
}

/// Lifts the bans of the address and of its subnet.
async fn unban(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let g = match poster_of(&st, &body).await? {
        Ok(g) => g,
        Err(r) => return r,
    };
    let (mine, other): (Vec<Row>, Vec<Row>) = g.bans(&st).await?.into_iter().partition(|b| !b.bool("other"));
    if mine.is_empty() {
        return fail(404, if other.is_empty() { "Not banned." } else { "A range is banned: lift it in the ban list." });
    }
    let by = req.session().map(|s| s.id).unwrap_or(0);
    if g.ip().is_none() {
        bans::unban_account(&st, by, g.account).await?;
        return Ok(json_resp(&json!({ "success": true, "msg": "Unbanned." }), 200));
    }
    for b in mine {
        sql!("DELETE FROM banned_ips WHERE id = ", b.i64("id").unwrap_or(0) as i32).execute(&st.db).await?;
        crate::audit::log(&st, by, "unban_ip", "ip", None, json!({ "ip": security::kept_ip(&st.cfg(), &b.string("ip")), "post": g.post() })).await;
    }
    Ok(json_resp(&json!({ "success": true, "msg": "Unbanned." }), 200))
}

/// Which of their posts to delete.
#[derive(Debug, PartialEq)]
enum Span {
    Hours(i32),
    All,
    /// Ticked on the page: comments, uploads, tags (rows of the activity log)
    These {
        comments: Vec<i32>,
        items: Vec<i32>,
        tags: Vec<i32>,
    },
}

impl Span {
    /// `all`, or a number of hours.
    fn parse(s: &str) -> Option<Span> {
        match s {
            "all" => Some(Span::All),
            h => h.parse::<i32>().ok().filter(|h| (1..=24 * 365).contains(h)).map(Span::Hours),
        }
    }

    /// `c12,i7,t9` (the boxes of a plain form come joined).
    fn ticked(s: &str) -> Option<Span> {
        let (mut comments, mut items, mut tags) = (vec![], vec![], vec![]);
        for p in s.split(',').map(str::trim).filter(|p| p.is_ascii() && p.len() > 1) {
            let (kind, id) = p.split_at(1);
            let id = id.parse().ok()?;
            match kind {
                "c" => comments.push(id),
                "i" => items.push(id),
                "t" => tags.push(id),
                _ => return None,
            }
        }
        (comments.len() + items.len() + tags.len() > 0).then_some(Span::These { comments, items, tags })
    }

    /// Adds the condition on a row's time, or its number.
    fn limit(&self, q: &mut crate::db::Sql, time: &str, id: &str, these: fn(&Span) -> Vec<i32>) {
        match self {
            Span::All => {}
            Span::Hours(h) => {
                q.push(&format!(" AND {time} > now() - ")).bind(*h).push(" * interval '1 hour'");
            }
            Span::These { .. } => {
                q.push(&format!(" AND {id} = ANY(")).bind(these(self)).push(")");
            }
        }
    }
}

fn may_delete(st: &AppState, s: &crate::session::Session) -> bool {
    [P::ModComments, P::ModDeleteItems, P::ModTags].iter().any(|p| perms::can(st, Some(s), *p))
}

/// `hours` (a number, or `all`), or `posts` (the ticked ones).
async fn delete(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let g = match poster_of(&st, &body).await? {
        Ok(g) => g,
        Err(r) => return r,
    };
    let session = req.session().cloned().unwrap_or_default();
    if !(g.bulk() && may_delete(&st, &session)) {
        return fail(403, "You can't delete these posts here.");
    }
    let hours = text(&body, "hours");
    let Some(span) = (if hours.is_empty() { Span::ticked(&text(&body, "posts")) } else { Span::parse(&hours) }) else {
        return fail(400, "Pick what to delete.");
    };
    let msg = remove(&st, &session, &g, &span).await?;
    Ok(json_resp(&json!({ "success": true, "msg": msg }), 200))
}

/// Deletes what came from the address, as far as the moderator may: comments, uploads, tags. What was
/// done, in words.
async fn remove(st: &AppState, by: &crate::session::Session, g: &Poster, span: &Span) -> anyhow::Result<String> {
    const WHY: &str = "Everything from one poster";
    let can = |p| perms::can(st, Some(by), p);
    let (mut comments, mut items, mut tags) = (0, 0, 0);
    let mut more = false;

    if can(P::ModComments) {
        let mut q = crate::db::Sql::new("SELECT c.id, c.item_id, c.content FROM comments c WHERE");
        g.rows(&mut q, "c");
        q.push(" AND NOT COALESCE(c.is_deleted, false) AND NOT EXISTS (SELECT 1 FROM board_posts b WHERE b.comment_id = c.id)");
        span.limit(&mut q, "c.created_at", "c.id", |s| if let Span::These { comments, .. } = s { comments.clone() } else { vec![] });
        q.push(" ORDER BY c.id DESC LIMIT ").bind(DELETE_MAX);
        for c in q.fetch_all(&st.db).await? {
            let id = c.i64("id").unwrap_or(0) as i32;
            crate::routes::comments::delete_files(st, id, None).await?;
            sql!("UPDATE comments SET is_deleted = true, content = '[deleted]' WHERE id = ", id).execute(&st.db).await?;
            let details = json!({ "item_id": c.val("item_id"), "reason": WHY, "old_content": c.val("content") });
            crate::audit::log(st, by.id, "delete_comment", "comment", id.to_string(), details).await;
            notify(st, "comments", &json!({ "type": "delete", "item_id": c.val("item_id"), "comment_id": id.to_string() })).await;
            comments += 1;
        }
        more |= comments == DELETE_MAX;
    }

    // (a pending upload is denied in the approval queue, a live one deleted)
    let (live, pending) = (can(P::ModDeleteItems), can(P::ModApprove));
    if live || pending {
        let mut q = crate::db::Sql::new("SELECT i.id, i.dest, i.active FROM items i WHERE");
        g.items(&mut q, "i");
        q.push(" AND NOT COALESCE(i.is_deleted, false) AND ((i.active AND ");
        q.bind(live).push(") OR (NOT i.active AND ").bind(pending).push("))");
        span.limit(&mut q, "to_timestamp(i.stamp)", "i.id", |s| if let Span::These { items, .. } = s { items.clone() } else { vec![] });
        q.push(" ORDER BY i.id DESC LIMIT ").bind(DELETE_MAX);
        for i in q.fetch_all(&st.db).await? {
            crate::routes::apiv2::index::remove_item(st, by.id, i.i64("id").unwrap_or(0) as i32, &i.string("dest"), WHY).await?;
            items += 1;
        }
        more |= items == DELETE_MAX;
    }

    if can(P::ModTags) {
        let mut q = crate::db::Sql::new("SELECT l.target_id, l.details FROM anon_activity_log l JOIN items i ON i.id = l.target_id AND i.active WHERE");
        g.rows(&mut q, "l");
        q.push(" AND l.action = 'tag'");
        span.limit(&mut q, "l.created_at", "l.id", |s| if let Span::These { tags, .. } = s { tags.clone() } else { vec![] });
        // (only those still there: otherwise the same ones would fill every round)
        q.push(TAG_STANDS).push(" ORDER BY l.id DESC LIMIT ").bind(DELETE_MAX);
        for l in q.fetch_all(&st.db).await? {
            let tag = l.val("details")["tag"].as_str().unwrap_or("");
            if crate::routes::apiv2::tags::remove_as(st, by.id, l.i64("target_id").unwrap_or(0) as i32, tag, g.account, WHY).await? {
                tags += 1;
            }
        }
        more |= tags == DELETE_MAX;
    }

    let said: Vec<String> = [(comments, "comment"), (items, "upload"), (tags, "tag")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}{}", if *n == 1 { "" } else { "s" }))
        .collect();
    let mut msg = if said.is_empty() { "Nothing to delete.".to_string() } else { format!("Deleted: {}.", said.join(", ")) };
    if more {
        msg += " There is more, delete again.";
    }
    Ok(msg)
}

/// The tag of an entry `l` of the activity log is still on its item, from the guests' account.
const TAG_STANDS: &str = " AND EXISTS (SELECT 1 FROM tags_assign ta JOIN tags t ON t.id = ta.tag_id
      WHERE ta.item_id = l.target_id AND ta.user_id = l.user_id AND lower(t.tag) = lower(l.details->>'tag'))";

/// Whether a guest's address is Tor's: `way` (`onion`: a circuit of the .onion service, `exit`), how many
/// of their posts were marked when they were made (crate::tor_exits::way), and whether the address is a
/// known exit `now`. Null: no sign of Tor.
async fn tor_state(st: &AppState, g: &Poster, ip: &str) -> anyhow::Result<Value> {
    let row = sql!(
        "SELECT count(*) AS posts, count(tor) AS marked, COALESCE(bool_or(tor = 'onion'), false) AS onion FROM anon_activity_log WHERE user_id = ",
        g.account,
        " AND ip = ",
        ip
    )
    .fetch_optional(&st.db)
    .await?
    .unwrap_or_default();
    let circuit = ip.parse().is_ok_and(crate::tor_listener::is_circuit_addr);
    let now = crate::tor_exits::is_stored_exit(st, ip);
    let marked = row.i64("marked").unwrap_or(0);
    if marked == 0 && !circuit && !now {
        return Ok(Value::Null);
    }
    let way = if circuit || row.bool("onion") { "onion" } else { "exit" };
    Ok(json!({ "way": way, "marked": marked, "posts": row.i64("posts").unwrap_or(0), "now": now }))
}

async fn page(st: AppState, req: Req) -> Res {
    let (kind, id) = (req.param("kind").unwrap_or("").to_string(), req.param("id").and_then(|i| i.parse().ok()).unwrap_or(0));
    let g = match find(&st, &kind, id).await? {
        Found::Poster(g) => g,
        Found::NoAddress => return Ok(error_page(&st, &req, no_address(&st), 404)),
        Found::Gone => return Ok(error_page(&st, &req, "Not found", 404)),
    };
    let mut q = crate::db::Sql::new(
        "SELECT c.id, c.item_id, c.content, c.created_at, c.guest_name, COALESCE(c.is_deleted, false) AS is_deleted,
                (SELECT l.tor FROM anon_activity_log l WHERE l.action = 'comment' AND l.target_id = c.id AND l.user_id = c.user_id AND l.ip = c.ip LIMIT 1) AS tor
           FROM comments c JOIN items i ON i.id = c.item_id AND i.visibility <> 2 WHERE",
    );
    g.rows(&mut q, "c");
    q.push(" AND NOT EXISTS (SELECT 1 FROM board_posts b WHERE b.comment_id = c.id) ORDER BY c.id DESC LIMIT ").bind(SHOWN);
    let comments = q.fetch_all(&st.db).await?;
    let mut q = crate::db::Sql::new(
        "SELECT i.id, i.title, i.mime, i.active, i.chat_name, COALESCE(i.is_deleted, false) AS is_deleted, to_timestamp(i.stamp) AS created_at,
                (SELECT l.tor FROM anon_activity_log l WHERE l.action = 'upload' AND l.target_id = i.id AND l.ip = i.uploader_ip LIMIT 1) AS tor
           FROM items i WHERE",
    );
    g.items(&mut q, "i");
    q.push(" ORDER BY i.id DESC LIMIT ").bind(SHOWN);
    let mut items = q.fetch_all(&st.db).await?;
    for i in &mut items {
        let thumb = (i.bool("active") && !i.bool("is_deleted")).then(|| crate::thumbs::url(i.i64("id").unwrap_or(0)));
        i.insert("thumb".into(), json!(thumb));
    }
    let tags = if g.bulk() {
        let mut q = crate::db::Sql::new("SELECT l.id, l.target_id AS item_id, l.details->>'tag' AS tag, l.created_at, l.tor, (true");
        q.push(TAG_STANDS).push(") AS stands FROM anon_activity_log l WHERE");
        g.rows(&mut q, "l");
        q.push(" AND l.action = 'tag' ORDER BY l.id DESC LIMIT ").bind(SHOWN);
        q.fetch_all(&st.db).await?
    } else {
        // (when a member tagged something isn't kept: by item)
        sql!(
            "SELECT ta.item_id, t.tag, true AS stands FROM tags_assign ta JOIN tags t ON t.id = ta.tag_id JOIN items i ON i.id = ta.item_id AND i.visibility <> 2
              WHERE NOT EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = ta.item_id) AND ta.user_id = ",
            g.account,
            " ORDER BY ta.item_id DESC LIMIT ",
            SHOWN
        )
        .fetch_all(&st.db)
        .await?
    };
    let mut q = crate::db::Sql::new("SELECT min(t) AS first, max(t) AS last FROM (SELECT created_at AS t FROM comments c WHERE");
    g.rows(&mut q, "c");
    q.push(" UNION ALL SELECT to_timestamp(stamp) FROM items i WHERE");
    g.items(&mut q, "i");
    q.push(" UNION ALL SELECT created_at FROM anon_activity_log l WHERE");
    g.rows(&mut q, "l");
    q.push(") x");
    let seen = q.fetch_optional(&st.db).await?.unwrap_or_default();
    let neighbours: i64 = match (g.net(), g.ip()) {
        (Some(net), Some(ip)) => sql!("SELECT count(DISTINCT ip) FROM anon_activity_log WHERE user_id = ", g.account, " AND subnet = ", net, " AND ip <> ", ip)
            .fetch_scalar(&st.db)
            .await?
            .unwrap_or(0),
        _ => 0,
    };
    let tor = match g.ip() {
        Some(ip) => tor_state(&st, &g, ip).await?,
        None => Value::Null,
    };
    let name = match &g.who {
        Who::Member => g.name.clone(),
        Who::Passkey => Some(g.login.clone()),
        Who::Guest { .. } => comments.iter().find_map(|c| c.str("guest_name")).or_else(|| items.iter().find_map(|i| i.str("chat_name"))).map(str::to_string),
    };
    let short = g.ip().map(|ip| if is_hash(ip) { ip[..8].to_string() } else { ip.to_string() }).unwrap_or_default();
    let title = name.clone().unwrap_or_else(|| format!("Guest {short}"));
    let session = req.session().cloned().unwrap_or_default();
    let can = |p| perms::can(&st, Some(&session), p);
    crate::audit::log(&st, session.id, "post_history", "poster", g.post(), json!({})).await;
    let post_url = match kind.as_str() {
        "item" => Some(format!("/{id}")),
        "comment" => comments.iter().find(|c| c.i64("id") == Some(i64::from(id))).and_then(|c| c.i64("item_id")).map(|i| format!("/{i}#c{id}")),
        _ => None,
    };
    let data = json!({
        "session": req.session_value(),
        "kind": kind,
        "post_id": id,
        "title": title,
        "name": name,
        "who": match g.who { Who::Guest { .. } => "guest", Who::Passkey => "passkey", Who::Member => "member" },
        "login": g.login,
        "ip": g.ip(),
        "hashed": g.ip().is_some_and(is_hash),
        "range": g.net().is_some(),
        "neighbours": neighbours,
        "tor": tor,
        "own": g.own(&st, &req),
        "ban": ban_state(&g.bans(&st).await?),
        "seen": seen,
        "comments": comments,
        "items": items,
        "tags": tags,
        "shown": SHOWN,
        "can_comments": g.bulk() && can(P::ModComments),
        "can_items": g.bulk() && can(P::ModDeleteItems),
        "can_pending": g.bulk() && can(P::ModApprove),
        "can_tags": g.bulk() && can(P::ModTags),
        "post_url": post_url,
        "page_meta": { "title": title },
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "mod/history", data)))
}

#[cfg(test)]
mod tests {
    use super::Span;

    #[test]
    fn spans() {
        assert_eq!(Span::parse("all"), Some(Span::All));
        assert_eq!(Span::parse("24"), Some(Span::Hours(24)));
        for bad in ["", "0", "-1", "x", "999999"] {
            assert_eq!(Span::parse(bad), None, "{bad}");
        }
        assert_eq!(Span::ticked("c1,i2, t3,c4"), Some(Span::These { comments: vec![1, 4], items: vec![2], tags: vec![3] }));
        for bad in ["", "c", "x1", "cx", "1"] {
            assert_eq!(Span::ticked(bad), None, "{bad}");
        }
    }
}
