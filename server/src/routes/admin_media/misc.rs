//! Köpfe uploads (src/koepfe_handler.mjs). The navbar brand image lives in routes/profile_media.rs.

use super::{admin_session, csrf_header_ok, read_form, send};
use crate::http::{Req, Res, Router};
use crate::media::multipart::{FilePart, Form};
use crate::session::Session;
use crate::state::AppState;
use axum::http::Method;
use serde_json::json;

pub fn register(r: &mut Router) {
    r.pre(Method::POST, r"^\/api\/v2\/admin\/koepfe\/upload$", None, koepfe_upload);
}

fn msg(code: u16, m: &str) -> Res {
    send(json!({ "success": false, "msg": m }), code)
}

// ── Köpfe ────────────────────────────────────────────────────────────────────

/// One picture, and all of them in one request (without JavaScript the form sends them together).
const MAX_KOPF: u64 = 20 * 1024 * 1024;
const MAX_KOEPFE: u64 = 5 * MAX_KOPF + 64 * 1024;

/// `path.extname(name).toLowerCase()` (a leading dot alone is no extension).
pub(crate) fn extname(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_lowercase(),
        _ => String::new(),
    }
}

/// `file` (one or more): kept unchanged under a random name. The token comes as a header or, without
/// JavaScript, as the form's `csrf_token`; `back` then leads back to the settings page.
async fn koepfe_upload(st: AppState, mut req: Req) -> Res {
    let Some(session) = admin_session(&req) else { return msg(403, "Forbidden") };
    let cfg = st.cfg();
    let ajax = crate::auth::is_ajax(&req);
    let header_ok = csrf_header_ok(&req, &session);
    let form = match read_form(&mut req, &cfg, MAX_KOEPFE, "msg").await {
        Ok(f) => f,
        Err(r) => return Ok(r),
    };
    let field_ok = match (form.text("csrf_token"), session.csrf_token.as_deref().filter(|t| !t.is_empty())) {
        (Some(t), Some(expected)) => crate::util::ct_eq(t, expected),
        _ => false,
    };
    if !header_ok && !field_ok {
        return msg(403, "Invalid CSRF");
    }
    let back = form.text("back").and_then(crate::nojs::safe_back);
    let resp = koepfe_store(&st, &session, &form).await;
    drop(form);
    crate::routes::profile_media::finish_form(&st, ajax, back, resp).await
}

async fn koepfe_store(st: &AppState, session: &Session, form: &Form) -> Res {
    let files: Vec<&FilePart> = form.files("file").into_iter().filter(|f| f.size > 0).collect();
    if files.is_empty() {
        return msg(400, "No picture picked");
    }
    // all checked before the first is kept
    let mut checked = Vec::new();
    for f in files {
        if f.size > MAX_KOPF {
            return msg(413, &format!("{}: too large (20 MB max)", f.filename));
        }
        let ext = match crate::media::mime::detect(&f.path).await?.as_str() {
            "image/png" | "image/apng" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/avif" => "avif",
            _ => return msg(400, &format!("{}: not a PNG, JPG, GIF, WebP or AVIF picture", f.filename)),
        };
        checked.push((f, ext));
    }
    let dir = &st.cfg().paths.koepfe;
    let mut urls = Vec::new();
    for (f, ext) in checked {
        let name = format!("{}.{ext}", crate::util::random_hex(8));
        let dest = dir.join(&name);
        let kept = async {
            tokio::fs::create_dir_all(dir).await?;
            tokio::fs::copy(&f.path, &dest).await
        };
        if let Err(e) = kept.await {
            tracing::error!("[KOEPFE] {}: {e}", dest.display());
            let _ = tokio::fs::remove_file(&dest).await;
            return msg(500, "The picture could not be saved");
        }
        crate::media::make_public(&dest).await;
        urls.push(format!("/s/koepfe/{name}"));
    }
    crate::audit::log(st, session.id, "update_settings", "system", None, json!({ "koepfe_uploaded": urls })).await;
    let done = if urls.len() == 1 { "Picture uploaded".to_string() } else { format!("{} pictures uploaded", urls.len()) };
    send(json!({ "success": true, "file": urls[0], "files": urls, "msg": done }), 200)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_names() {
        assert_eq!(extname("a.PNG"), ".png");
        assert_eq!(extname(".png"), "");
        assert_eq!(extname("noext"), "");
        assert_eq!(extname("x/y.tar.gz"), ".gz");
    }
}
