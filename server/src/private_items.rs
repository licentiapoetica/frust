//! In-memory index of private (visibility 2) and unavailable (visibility 3) items, used to gate
//! direct media URLs (port of src/inc/private_items.mjs).

use crate::db::RowExt;
use crate::http::{Req, json_raw, raw};
use crate::sql;
use crate::state::{AppState, PrivateItems};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde_json::json;

pub struct PrivateHit {
    pub is_unavailable: bool,
    pub owner: String,
}

async fn query(st: &AppState, only: Option<i64>) -> anyhow::Result<PrivateItems> {
    // Deleted items stay gated until they're purged: their files may not be in the trash yet
    let mut q = sql!("SELECT id, dest, LOWER(username) as username, visibility FROM items WHERE visibility IN (2, 3) AND is_purged = false");
    let mut a = sql!("SELECT a.item_id, a.dest FROM album_items a JOIN items i ON i.id = a.item_id WHERE i.visibility IN (2, 3) AND i.is_purged = false");
    if let Some(id) = only {
        q.push(" AND id = ").bind(id as i32);
        a.push(" AND i.id = ").bind(id as i32);
    }
    let mut p = PrivateItems::default();
    for r in q.fetch_all(&st.db).await? {
        let Some(id) = r.i64("id") else { continue };
        let ids = if r.i64("visibility") == Some(3) { &mut p.unavailable_ids } else { &mut p.private_ids };
        ids.insert(id, r.string("username"));
        if let Some(d) = r.str("dest").filter(|d| !d.is_empty()) {
            p.files.insert(d.to_string(), id);
        }
    }
    for r in a.fetch_all(&st.db).await? {
        let (Some(id), dest) = (r.i64("item_id"), r.string("dest")) else { continue };
        if !dest.is_empty() {
            p.thumbs.insert(crate::media::mime::file_stem(&dest).to_string(), id);
            p.files.insert(dest, id);
        }
    }
    Ok(p)
}

/// Load every private/unavailable item (boot, then every 30 s).
pub async fn init(st: &AppState) {
    match query(st, None).await {
        Ok(p) => *st.caches.private_items.write() = p,
        Err(e) => tracing::error!("[BOOT] Failed to load private/unavailable items into cache: {e}"),
    }
}

/// (Re)load one item after its visibility, files or album entries changed, or it was purged.
pub async fn reload_item(st: &AppState, id: i64) {
    match query(st, Some(id)).await {
        Ok(new) => {
            let mut p = st.caches.private_items.write();
            p.private_ids.remove(&id);
            p.unavailable_ids.remove(&id);
            p.files.retain(|_, i| *i != id);
            p.thumbs.retain(|_, i| *i != id);
            p.private_ids.extend(new.private_ids);
            p.unavailable_ids.extend(new.unavailable_ids);
            p.files.extend(new.files);
            p.thumbs.extend(new.thumbs);
        }
        Err(e) => tracing::error!("[PRIVATE ITEMS] Failed to load item #{id}: {e}"),
    }
}

/// The id at the start of `<id>.webp` / `<id>_blur.webp` (album entries' names are hex and may
/// start with digits too).
fn leading_id(file: &str) -> Option<i64> {
    let end = file.find(|c: char| !c.is_ascii_digit()).unwrap_or(file.len());
    if !matches!(file.as_bytes().get(end), None | Some(b'.' | b'_')) {
        return None;
    }
    file[..end].parse().ok()
}

/// Private/unavailable lookup for /b/<dest>, /t/<id>…, /ca/<id>…, and /t/ and /ca/ of album entries
/// (`<entry's file name>.webp`).
pub fn from_path(st: &AppState, path: &str) -> Option<PrivateHit> {
    let p = st.caches.private_items.read();
    let clean = |s: &str| {
        let d = crate::util::decode_lossy(s);
        d.split(['?', '#']).next().unwrap_or("").to_string()
    };
    let id = if let Some(rest) = path.strip_prefix("/b/") {
        *p.files.get(&clean(rest))?
    } else {
        let name = clean(path.strip_prefix("/t/").or_else(|| path.strip_prefix("/ca/"))?);
        let entry = crate::media::mime::file_stem(&name);
        match p.thumbs.get(entry.strip_suffix("_blur").unwrap_or(entry)) {
            Some(id) => *id,
            None => leading_id(&name)?,
        }
    };
    if let Some(o) = p.private_ids.get(&id) {
        return Some(PrivateHit { is_unavailable: false, owner: o.clone() });
    }
    p.unavailable_ids.get(&id).map(|o| PrivateHit { is_unavailable: true, owner: o.clone() })
}

pub fn is_private_path(st: &AppState, path: &str) -> bool {
    from_path(st, path).is_some()
}

fn no_cache(mut r: Response) -> Response {
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store, must-revalidate"));
    r
}

pub fn render_502(st: &AppState, req: &Req) -> Response {
    if req.is_xhr() {
        return no_cache(json_raw(&json!({ "success": false, "msg": "Bad Gateway" }), 502));
    }
    let mut r = raw(502, crate::gate::gate_or_nginx(st, req));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    no_cache(r)
}

pub fn render_451(req: &Req) -> Response {
    if req.is_xhr() || req.accepts_json() {
        return no_cache(json_raw(&json!({ "success": false, "is_unavailable": true, "msg": "451 - Unavailable For Legal Reasons" }), 451));
    }
    let body = "<html>\r\n<head><title>451 Unavailable For Legal Reasons</title></head>\r\n<body>\r\n<center><h1>451 Unavailable For Legal Reasons</h1></center>\r\n<hr><center>nginx</center>\r\n</body>\r\n</html>\r\n";
    let mut r = raw(451, body);
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    no_cache(r)
}

/// 401 (guest) / 403 (signed in, rating not allowed) for gated item media (crate::media_gate).
/// Private society: guests keep getting the gate's 502, which hides that the site exists.
pub fn render_denied(st: &AppState, req: &Req, status: u16) -> Response {
    if status == 401 && st.cfg().truthy("websrv.private_society") {
        return render_502(st, req);
    }
    let msg = if status == 401 { "401 Unauthorized" } else { "403 Forbidden" };
    if req.is_xhr() || req.accepts_json() {
        return no_cache(json_raw(&json!({ "success": false, "msg": msg }), status));
    }
    let body = format!(
        "<html>\r\n<head><title>{msg}</title></head>\r\n<body>\r\n<center><h1>{msg}</h1></center>\r\n<hr><center>nginx</center>\r\n</body>\r\n</html>\r\n"
    );
    let mut r = raw(status, body);
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    no_cache(r)
}
