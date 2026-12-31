//! The site's own pictures (`/admin/files`): uploaded there or from the editor of the text pages
//! (`/admin/rules`, ...), kept in the files directory and served from `/s/files/`, so a page needs no
//! picture from another site. The directory is the list; there is nothing in the database.
//!
//! Plain forms that also work without JavaScript, like the font manager (fonts.rs): the upload is a
//! `pre` route (multipart; CSRF from the `X-CSRF-Token` header or the form's `csrf_token` field)
//! answering with a redirect to `back`, the delete a normal route.

use super::{admin_session, csrf_header_ok, read_form, send};
use crate::config::Config;
use crate::http::{Guard, Req, Res, Router, html};
use crate::state::AppState;
use axum::http::Method;
use serde_json::{Value, json};

/// Largest upload (all files of one post together).
const MAX_UPLOAD: u64 = 50 * 1024 * 1024;
const URL: &str = "/s/files/";

pub fn register(r: &mut Router) {
    r.get_g(r"^\/admin\/files\/?$", Guard::Auth, files_page);
    r.get_g(r"^\/admin\/files\/list$", Guard::Auth, files_list);
    r.pre(Method::POST, r"^\/admin\/files\/upload$", None, files_upload);
    r.post_g(r"^\/admin\/files\/delete$", Guard::Auth, file_delete);
}

fn fail(code: u16, m: &str) -> Res {
    send(json!({ "success": false, "msg": m }), code)
}

/// The extension a picture is stored with, from its content (never SVG: that can hold scripts).
fn ext_for(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" | "image/apng" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        _ => return None,
    })
}

/// `Our Logo (new).PNG` → `our-logo-new-<random>.png`: readable, and never another file's name.
fn stored_name(original: &str, ext: &str) -> String {
    let base = original.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    let mut name = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
        if name.len() >= 40 {
            break;
        }
    }
    let name = name.trim_end_matches('-');
    format!("{}-{}.{ext}", if name.is_empty() { "picture" } else { name }, crate::util::random_hex(4))
}

fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// Every uploaded file, newest first, with the site texts that show it.
async fn list(st: &AppState, cfg: &Config) -> Vec<Value> {
    let s = st.settings.get();
    let texts = [("About", &s.about_text), ("Rules", &s.rules_text), ("Terms", &s.terms_text), ("Message of the day", &s.motd)];
    let mut files = Vec::new();
    if let Ok(mut dir) = tokio::fs::read_dir(&cfg.paths.files).await {
        while let Ok(Some(e)) = dir.next_entry().await {
            let (Ok(name), Ok(meta)) = (e.file_name().into_string(), e.metadata().await) else { continue };
            if name.starts_with('.') || !meta.is_file() {
                continue;
            }
            let at: chrono::DateTime<chrono::Utc> = meta.modified().unwrap_or(std::time::UNIX_EPOCH).into();
            let url = format!("{URL}{}", crate::util::encode_uri_component(&name));
            let used: Vec<&str> = texts.iter().filter(|(_, t)| t.contains(&url)).map(|(n, _)| *n).collect();
            files.push((at, json!({ "name": name, "url": url, "size": size_label(meta.len()), "date": at.format("%Y-%m-%d").to_string(), "used": used })));
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1["name"].as_str().cmp(&b.1["name"].as_str())));
    files.into_iter().map(|(_, f)| f).collect()
}

async fn files_page(st: AppState, req: Req) -> Res {
    let files = list(&st, &st.cfg()).await;
    Ok(html(crate::tpl::render(&st, Some(&req), "admin/files", json!({ "session": req.session_value(), "files": files, "tmp": null }))))
}

/// For the editor's picture dialog.
async fn files_list(st: AppState, _req: Req) -> Res {
    send(json!({ "success": true, "files": list(&st, &st.cfg()).await }), 200)
}

async fn files_upload(st: AppState, mut req: Req) -> Res {
    let Some(session) = admin_session(&req) else { return fail(401, "Unauthorized") };
    let ajax = crate::auth::is_ajax(&req);
    let header_ok = csrf_header_ok(&req, &session);
    let form = match read_form(&mut req, &st.cfg(), MAX_UPLOAD, "msg").await {
        Ok(f) => f,
        Err(r) => return Ok(r),
    };
    let field_ok = match (form.text("csrf_token"), session.csrf_token.as_deref().filter(|t| !t.is_empty())) {
        (Some(t), Some(expected)) => crate::util::ct_eq(t, expected),
        _ => false,
    };
    if !header_ok && !field_ok {
        tracing::warn!("[CSRF] Blocked file upload for user {}. Invalid token.", session.user);
        return fail(403, "Invalid CSRF token");
    }
    let back = form.text("back").and_then(crate::nojs::safe_back);
    let resp = store(&st, &session, &form).await;
    drop(form);
    crate::routes::profile_media::finish_form(&st, ajax, back, resp).await
}

/// Check and store every uploaded `file`; all are checked before any is written.
async fn store(st: &AppState, s: &crate::session::Session, form: &crate::media::multipart::Form) -> Res {
    let cfg = st.cfg();
    let files: Vec<_> = form.files("file").into_iter().filter(|f| f.size > 0).collect();
    if files.is_empty() {
        return fail(400, "No file provided");
    }
    let mut plan = Vec::new();
    for f in &files {
        let mime = crate::media::mime::detect(&f.path).await.unwrap_or_default();
        let Some(ext) = ext_for(&mime) else {
            return fail(400, &format!("{}: not a picture (png, jpg, gif, webp or avif)", f.filename));
        };
        plan.push((&f.path, stored_name(&f.filename, ext)));
    }
    if let Err(e) = tokio::fs::create_dir_all(&cfg.paths.files).await {
        tracing::error!("[FILES] {e}");
        return fail(500, "Upload failed");
    }
    let mut stored = Vec::new();
    for (src, name) in &plan {
        let dest = cfg.paths.files.join(name);
        if let Err(e) = tokio::fs::copy(src, &dest).await {
            tracing::error!("[FILES] {name}: {e}");
            let _ = tokio::fs::remove_file(&dest).await;
            return fail(500, "Upload failed");
        }
        crate::media::make_public(&dest).await;
        stored.push(json!({ "name": name, "url": format!("{URL}{name}") }));
    }
    let names: Vec<&String> = plan.iter().map(|(_, n)| n).collect();
    crate::social::helpers::audit_log(st, s.id, "upload_file", "system", "0", Some(json!({ "files": names }))).await;
    let msg = match names.as_slice() {
        [one] => format!("Uploaded: {one}"),
        many => format!("{} files uploaded", many.len()),
    };
    send(json!({ "success": true, "files": stored, "msg": msg }), 200)
}

/// `POST /admin/files/delete` (`file`: its name).
async fn file_delete(st: AppState, mut req: Req) -> Res {
    let Some(s) = req.session.clone() else { return fail(401, "Unauthorized") };
    let file = req.post_str("file").await.unwrap_or_default();
    let path = st.cfg().paths.files.join(&file);
    if !crate::media::is_plain_name(&file) || file.starts_with('.') || !path.is_file() {
        return fail(404, "This file doesn't exist (any more)");
    }
    if let Err(e) = tokio::fs::remove_file(&path).await {
        tracing::error!("[FILES] delete {file}: {e}");
        return fail(500, "Delete failed");
    }
    crate::social::helpers::audit_log(&st, s.id, "delete_file", "system", "0", Some(json!({ "file": file }))).await;
    send(json!({ "success": true, "msg": format!("Deleted: {file}") }), 200)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let stem = |n: &str| stored_name(n, "png").rsplit_once('-').unwrap().0.to_string();
        assert_eq!(stem("Our Logo (new).PNG"), "our-logo-new");
        assert_eq!(stem("../../etc/pass wd"), "pass-wd");
        assert_eq!(stem("日本.png"), "picture");
        assert!(stem(&"a b".repeat(90)).len() <= 40);
        assert_eq!((size_label(900), size_label(2048), size_label(3 << 20)), ("900 B".into(), "2 KB".into(), "3.0 MB".into()));
        assert!(ext_for("image/svg+xml").is_none() && ext_for("text/html").is_none());
    }

    /// Upload, list, serve (also to visitors), delete; nobody but admins, nothing but pictures.
    #[tokio::test]
    async fn upload_use_and_delete() {
        const GIF: &[u8] =
            b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
        let Some(t) = crate::testdb::open(|c| c["websrv"]["admin_confirm"] = "off".into()).await else { return };
        let dir = t.scratch_storage();
        let (root, alice) = (format!("session={}", t.login(12).await), format!("session={}", t.login(10).await));
        let up = |ck: String, data: &'static [u8], token: &'static str| {
            let t = &t;
            async move { t.multipart("/admin/files/upload", &[("csrf_token", token)], Some(("file", "My Pic.gif", data)), &ck, true).await }
        };
        assert_eq!(up(alice.clone(), GIF, "testcsrf").await.status, 401);
        assert_eq!(up(root.clone(), GIF, "wrong").await.status, 403);
        let p = up(root.clone(), b"<svg xmlns='http://www.w3.org/2000/svg'><script>1</script></svg>", "testcsrf").await;
        assert!(p.status == 400 && p.body.contains("not a picture"), "{}", p.body);
        let p = up(root.clone(), GIF, "testcsrf").await;
        assert_eq!(p.status, 200, "{}", p.body);
        let v: Value = serde_json::from_str(&p.body).unwrap();
        let (name, url) = (v["files"][0]["name"].as_str().unwrap().to_string(), v["files"][0]["url"].as_str().unwrap().to_string());
        assert!(name.starts_with("my-pic-") && name.ends_with(".gif"), "{name}");
        assert_eq!(t.get(&url, None).await.status, 200);

        t.st.settings.update(|s| s.rules_text = format!("![x]({url})"));
        let l: Value = serde_json::from_str(&t.get("/admin/files/list", Some(&root)).await.body).unwrap();
        assert_eq!((&l["files"][0]["name"], &l["files"][0]["used"]), (&json!(name), &json!(["Rules"])));
        let page = t.get("/admin/files", Some(&root)).await.body;
        assert!(page.contains(&name) && page.contains("Used in: Rules"));
        assert!(!t.get("/admin/files/list", Some(&alice)).await.body.contains(&name));

        // without JavaScript: back to the page
        let p = t.multipart("/admin/files/upload", &[("csrf_token", "testcsrf"), ("back", "/admin/files")], Some(("file", "b.gif", GIF)), &root, false).await;
        assert!(p.location.as_deref().is_some_and(|l| l.starts_with("/admin/files")), "{:?}", p.location);

        let del = |f: String, ck: String| {
            let t = &t;
            async move { t.post("/admin/files/delete", &[("csrf_token", "testcsrf"), ("file", &f)], &ck, true).await }
        };
        assert_eq!(del("../../../config.yaml".into(), root.clone()).await.status, 404);
        assert!(!del(name.clone(), alice).await.body.contains("Deleted"));
        assert_eq!(del(name.clone(), root.clone()).await.status, 200);
        assert_eq!(t.get(&url, None).await.status, 404);
        assert_eq!(del(name, root).await.status, 404);
        let _ = std::fs::remove_dir_all(dir);
        t.finish().await;
    }
}
