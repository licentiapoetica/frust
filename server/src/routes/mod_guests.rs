//! Guests (crate::guest) for moderators. They have no profile: what stands in for one is the address a
//! post came from. Everything here starts from a post (`kind`: comment, item, or an entry of the activity
//! log; `id`), so the address itself is in no link.
//!
//! * `/mod/guest/<kind>/<id>`: everything from that address, bans, deleting. Looking is in the audit log.
//! * `/api/v2/guests/ban` (GET: is it banned), `/ban`, `/unban`, `/delete`: the arrow next to a guest's name
//!   (snippets/guest-menu.html, guest-menu.js) and the page's forms.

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
    r.get_g(r"^\/mod\/guest\/(?<kind>comment|item|log)\/(?<id>\d{1,10})$", Guard::Perm(P::ModBan), page);
    r.get_g(r"^\/api\/v2\/guests\/ban$", Guard::Perm(P::ModBan), ban_info);
    r.post_g(r"^\/api\/v2\/guests\/ban$", Guard::Perm(P::ModBan), ban);
    r.post_g(r"^\/api\/v2\/guests\/unban$", Guard::Perm(P::ModBan), unban);
    r.post_g(r"^\/api\/v2\/guests\/delete$", Guard::Perm(P::ModBan), delete);
}

/// Most posts of each kind one request deletes (the files are moved while the moderator waits).
const DELETE_MAX: i64 = 200;
/// Rows of each kind on the page.
const SHOWN: i64 = 200;

const GONE: &str = "This post doesn't exist any more.";
const NO_ADDRESS: &str = "No address is stored with this post.";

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

/// A guest, known by one of their posts.
struct Guest {
    /// The shared account
    account: i32,
    kind: String,
    id: i32,
    /// The address as it is stored: a hash, or the address (IPv6: its /64)
    ip: String,
    /// Its subnet, hashed (security::subnet_hash)
    net: Option<String>,
}

enum Found {
    Guest(Guest),
    NoAddress,
    Gone,
}

async fn find(st: &AppState, kind: &str, id: i32) -> anyhow::Result<Found> {
    let Some(account) = crate::guest::account_id(st).await?.map(|a| a as i32) else { return Ok(Found::Gone) };
    let mut q = match kind {
        // (posts on boards have their own page, which keeps quiet about who wrote them)
        "comment" => sql!("SELECT c.ip FROM comments c WHERE NOT EXISTS (SELECT 1 FROM board_posts b WHERE b.comment_id = c.id) AND c.user_id = ", account),
        "item" => sql!("SELECT uploader_ip AS ip FROM items WHERE username = ", crate::guest::LOGIN),
        "log" => sql!("SELECT ip FROM anon_activity_log WHERE user_id = ", account),
        _ => return Ok(Found::Gone),
    };
    q.push(" AND id = ").bind(id);
    let Some(row) = q.fetch_optional(&st.db).await? else { return Ok(Found::Gone) };
    let Some(ip) = row.str("ip").filter(|i| !i.is_empty()).map(str::to_string) else { return Ok(Found::NoAddress) };
    let net: Option<String> =
        sql!("SELECT subnet FROM anon_activity_log WHERE user_id = ", account, " AND ip = ", ip.as_str(), " AND subnet IS NOT NULL ORDER BY id DESC LIMIT 1")
            .fetch_scalar(&st.db)
            .await?;
    let net = net.or_else(|| security::subnet_hash(&st.cfg(), &ip));
    Ok(Found::Guest(Guest { account, kind: kind.to_string(), id, ip, net }))
}

/// The guest a form is about (`kind`, `id`), or the refusal.
async fn guest_of(st: &AppState, body: &Value) -> anyhow::Result<Result<Guest, Res>> {
    let id = text(body, "id").parse().unwrap_or(0);
    Ok(match find(st, &text(body, "kind"), id).await? {
        Found::Guest(g) => Ok(g),
        Found::NoAddress => Err(fail(400, NO_ADDRESS)),
        Found::Gone => Err(fail(404, GONE)),
    })
}

impl Guest {
    /// How the audit log names them.
    fn post(&self) -> String {
        format!("{}/{}", self.kind, self.id)
    }

    fn is_hash(&self) -> bool {
        self.ip.len() == 64 && self.ip.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// The bans that keep them out now: on the address, its subnet (`range`), or on a range that an
    /// address stored as it is lies in (`other`: made, and lifted, in the ban list).
    async fn bans(&self, st: &AppState) -> anyhow::Result<Vec<Row>> {
        let hash = if self.is_hash() { self.ip.clone() } else { security::hash_ip(&st.cfg(), &self.ip) };
        let plain = (!self.is_hash()).then(|| self.ip.clone());
        let q = sql!(
            "SELECT id, reason, expires_at, (ip = ",
            self.net.clone(),
            ") IS TRUE AS range, (subnet IS NOT NULL AND subnet::inet IS DISTINCT FROM ",
            plain.clone(),
            "::text::inet) AS other, ip FROM banned_ips WHERE (ip = ",
            self.ip.as_str(),
            " OR ip_hash = ",
            hash,
            " OR ip = ",
            self.net.clone(),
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

/// `GET /api/v2/guests/ban?kind=&id=`, when the menu opens.
async fn ban_info(st: AppState, req: Req) -> Res {
    let id = req.query("id").and_then(|i| i.parse().ok()).unwrap_or(0);
    match find(&st, req.query("kind").unwrap_or(""), id).await? {
        Found::Guest(g) => Ok(json_resp(
            &json!({
                "success": true,
                "stored": true,
                "own": security::is_own_ip(&st.cfg(), &req, &g.ip) || security::rate_key(&req.real_ip()) == g.ip,
                "range": g.net.is_some(),
                "ban": ban_state(&g.bans(&st).await?),
            }),
            200,
        )),
        Found::NoAddress => Ok(json_resp(&json!({ "success": true, "stored": false, "msg": NO_ADDRESS }), 200)),
        Found::Gone => fail(404, GONE),
    }
}

/// `duration`, `reason`; `range`: the subnet too; `delete`: their posts as well (see [`Span`]).
async fn ban(st: AppState, mut req: Req) -> Res {
    let body = req.post().await?.clone();
    let g = match guest_of(&st, &body).await? {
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
    if span.is_some() && !may_delete(&st, &session) {
        return fail(403, "You can't delete posts.");
    }
    let reason: String = text(&body, "reason").chars().take(300).collect();
    let reason = (!reason.is_empty()).then_some(reason);
    let range = ticked(&body, "range");
    if range && g.net.is_none() {
        return fail(400, "No subnet is known for this address.");
    }
    // (the subnet first: when it is the moderator's own, nothing is banned yet)
    for ip in g.net.iter().filter(|_| range).chain([&g.ip]) {
        if let Err(e) = bans::ban_address(&st, &req, ip, reason.clone(), duration.as_deref(), Some(&g.post())).await {
            return fail(400, &crate::routes::admin::err_msg(&e));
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
    let g = match guest_of(&st, &body).await? {
        Ok(g) => g,
        Err(r) => return r,
    };
    let (mine, other): (Vec<Row>, Vec<Row>) = g.bans(&st).await?.into_iter().partition(|b| !b.bool("other"));
    if mine.is_empty() {
        return fail(404, if other.is_empty() { "This address isn't banned." } else { "A range is banned: lift it in the ban list." });
    }
    let by = req.session().map(|s| s.id).unwrap_or(0);
    for b in mine {
        sql!("DELETE FROM banned_ips WHERE id = ", b.i64("id").unwrap_or(0) as i32).execute(&st.db).await?;
        crate::audit::log(&st, by, "unban_ip", "ip", None, json!({ "ip": b.string("ip"), "post": g.post() })).await;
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
    let g = match guest_of(&st, &body).await? {
        Ok(g) => g,
        Err(r) => return r,
    };
    let session = req.session().cloned().unwrap_or_default();
    if !may_delete(&st, &session) {
        return fail(403, "You can't delete posts.");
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
async fn remove(st: &AppState, by: &crate::session::Session, g: &Guest, span: &Span) -> anyhow::Result<String> {
    const WHY: &str = "Everything from a guest's address";
    let can = |p| perms::can(st, Some(by), p);
    let (mut comments, mut items, mut tags) = (0, 0, 0);
    let mut more = false;

    if can(P::ModComments) {
        let mut q = sql!("SELECT c.id, c.item_id, c.content FROM comments c WHERE c.user_id = ", g.account, " AND c.ip = ", g.ip.as_str());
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
        let mut q = sql!("SELECT i.id, i.dest, i.active FROM items i WHERE i.username = ", crate::guest::LOGIN, " AND i.uploader_ip = ", g.ip.as_str());
        q.push(" AND NOT COALESCE(i.is_deleted, false) AND NOT EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = i.id) AND ((i.active AND ");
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
        let mut q =
            sql!("SELECT l.target_id, l.details FROM anon_activity_log l JOIN items i ON i.id = l.target_id AND i.active WHERE l.user_id = ", g.account);
        q.push(" AND l.action = 'tag' AND l.ip = ").bind(g.ip.as_str());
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

async fn page(st: AppState, req: Req) -> Res {
    let (kind, id) = (req.param("kind").unwrap_or("").to_string(), req.param("id").and_then(|i| i.parse().ok()).unwrap_or(0));
    let g = match find(&st, &kind, id).await? {
        Found::Guest(g) => g,
        Found::NoAddress => return Ok(error_page(&st, &req, NO_ADDRESS, 404)),
        Found::Gone => return Ok(error_page(&st, &req, "Not found", 404)),
    };
    let comments = sql!(
        "SELECT c.id, c.item_id, c.content, c.created_at, c.guest_name, COALESCE(c.is_deleted, false) AS is_deleted FROM comments c WHERE c.user_id = ",
        g.account,
        " AND c.ip = ",
        g.ip.as_str(),
        " AND NOT EXISTS (SELECT 1 FROM board_posts b WHERE b.comment_id = c.id) ORDER BY c.id DESC LIMIT ",
        SHOWN
    )
    .fetch_all(&st.db)
    .await?;
    let mut items = sql!(
        "SELECT i.id, i.title, i.mime, i.active, i.chat_name, COALESCE(i.is_deleted, false) AS is_deleted, to_timestamp(i.stamp) AS created_at FROM items i WHERE i.username = ",
        crate::guest::LOGIN,
        " AND i.uploader_ip = ",
        g.ip.as_str(),
        " AND NOT EXISTS (SELECT 1 FROM board_threads b WHERE b.item_id = i.id) ORDER BY i.id DESC LIMIT ",
        SHOWN
    )
    .fetch_all(&st.db)
    .await?;
    for i in &mut items {
        let thumb = (i.bool("active") && !i.bool("is_deleted")).then(|| crate::thumbs::url(i.i64("id").unwrap_or(0)));
        i.insert("thumb".into(), json!(thumb));
    }
    let mut q = sql!("SELECT l.id, l.target_id AS item_id, l.details->>'tag' AS tag, l.created_at, (true");
    q.push(TAG_STANDS).push(") AS stands FROM anon_activity_log l WHERE l.action = 'tag' AND l.user_id = ").bind(g.account);
    q.push(" AND l.ip = ").bind(g.ip.as_str()).push(" ORDER BY l.id DESC LIMIT ").bind(SHOWN);
    let tags = q.fetch_all(&st.db).await?;
    let seen = sql!(
        "SELECT min(t) AS first, max(t) AS last FROM (SELECT created_at AS t FROM comments WHERE user_id = ",
        g.account,
        " AND ip = ",
        g.ip.as_str(),
        " UNION ALL SELECT to_timestamp(stamp) FROM items WHERE username = ",
        crate::guest::LOGIN,
        " AND uploader_ip = ",
        g.ip.as_str(),
        " UNION ALL SELECT created_at FROM anon_activity_log WHERE user_id = ",
        g.account,
        " AND ip = ",
        g.ip.as_str(),
        ") x"
    )
    .fetch_optional(&st.db)
    .await?
    .unwrap_or_default();
    let neighbours: i64 = match &g.net {
        Some(net) => {
            sql!("SELECT count(DISTINCT ip) FROM anon_activity_log WHERE user_id = ", g.account, " AND subnet = ", net.as_str(), " AND ip <> ", g.ip.as_str())
                .fetch_scalar(&st.db)
                .await?
                .unwrap_or(0)
        }
        None => 0,
    };
    let name = comments.iter().find_map(|c| c.str("guest_name")).or_else(|| items.iter().find_map(|i| i.str("chat_name"))).map(str::to_string);
    let short = if g.is_hash() { g.ip[..8].to_string() } else { g.ip.clone() };
    let title = name.clone().unwrap_or_else(|| format!("Guest {short}"));
    let session = req.session().cloned().unwrap_or_default();
    let can = |p| perms::can(&st, Some(&session), p);
    crate::audit::log(&st, session.id, "guest_address", "guest", g.post(), json!({})).await;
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
        "ip": g.ip,
        "hashed": g.is_hash(),
        "range": g.net.is_some(),
        "neighbours": neighbours,
        "own": security::is_own_ip(&st.cfg(), &req, &g.ip) || security::rate_key(&req.real_ip()) == g.ip,
        "ban": ban_state(&g.bans(&st).await?),
        "seen": seen,
        "comments": comments,
        "items": items,
        "tags": tags,
        "shown": SHOWN,
        "can_comments": can(P::ModComments),
        "can_items": can(P::ModDeleteItems),
        "can_pending": can(P::ModApprove),
        "can_tags": can(P::ModTags),
        "post_url": post_url,
        "page_meta": { "title": title },
        "tmp": null,
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "mod/guest", data)))
}

/// `guest_upload` for an item page: the upload came from a guest whose address is known, and the viewer
/// may ban.
pub(crate) async fn mark_item(st: &AppState, data: &mut Value, session: Option<&crate::session::Session>) {
    if data["item"]["username"].as_str() != Some(crate::guest::LOGIN) || !perms::can(st, session, P::ModBan) {
        return;
    }
    let Some(id) = data["item"]["id"].as_i64().and_then(|i| i32::try_from(i).ok()) else { return };
    if matches!(find(st, "item", id).await, Ok(Found::Guest(_))) {
        data["guest_upload"] = json!(true);
    }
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
