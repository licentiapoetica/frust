//! `POST /api/v2/items/:id/file` (`file`): another file in place of an upload's own, e.g. a repaired
//! video. The item keeps its number, comments, tags, favs and title; what depends on the file (type,
//! size, checksums, dimensions, play time, pictures) is made again.
//!
//! The new file gets a name of its own, so no cache keeps showing the old one. Open pages change
//! over by the live event `item_file` (f0ck-core.js).

use super::{csrf_header_ok, declared_len, fail, send};
use crate::config::Config;
use crate::db::RowExt;
use crate::http::{Req, Res};
use crate::media::multipart::{self, FilePart, Form, MpError};
use crate::media::{self, TempPath, delete as mdel, duration, mime, queue};
use crate::perms::{self, P};
use crate::session::Session;
use crate::social::helpers::{audit_log, notify};
use crate::sql;
use crate::state::AppState;
use axum::body::Body;
use serde_json::json;

const NOT_CHECKED: &str = "Your uploads are looked at before they go online, so a file can't be swapped afterwards. Please upload it as a new one.";

/// What an item's page shows a file as. A file is only replaced by one of the same kind, so the
/// player on open pages stays the right one. `None`: no file of ours (YouTube), or an unknown type.
fn kind(cfg: &Config, mime: &str) -> Option<&'static str> {
    match mime {
        "video/youtube" => None,
        "application/pdf" => Some("pdf"),
        m if m.starts_with("video/") => Some("video"),
        m if m.starts_with("image/") => Some("image"),
        m if m.starts_with("audio/") => Some("audio"),
        m if mime::is_flash(m) => Some("flash"),
        m if mime::is_archive_mime(cfg, m) => Some("archive"),
        _ => None,
    }
}

/// The [`kind`] of an item whose file can be replaced at all: a single file of our own (no album).
/// Who may do it: [`may_replace`].
pub(crate) fn replaceable(cfg: &Config, mime: &str, is_album: bool, burn: bool) -> Option<&'static str> {
    kind(cfg, mime).filter(|_| !is_album && !burn)
}

/// Whoever may change the item's details, as long as they may upload.
pub(crate) fn may_replace(st: &AppState, s: Option<&Session>, is_owner: bool) -> bool {
    s.is_some_and(|s| !s.is_anon) && perms::may_edit_item(st, s, is_owner) && perms::can(st, s, P::Upload)
}

pub async fn handle_replace(st: AppState, mut req: Req) -> Res {
    let Some(session) = req.session.clone() else { return fail(401, "Unauthorized") };
    // Scripts send the token as a header (checked before the body is read), a plain form as a field
    let by_script = crate::auth::is_ajax(&req) || req.header("x-csrf-token").is_some();
    if by_script && !csrf_header_ok(&req, &session) {
        return fail(403, "Invalid CSRF token");
    }
    if session.is_anon || !perms::can(&st, Some(&session), P::Upload) {
        return Ok(perms::denied(P::Upload));
    }
    let cfg = st.cfg();
    let max = st.settings.upload_limit(&cfg, perms::can(&st, Some(&session), P::UploadLarge));
    let too_large = || format!("File too large (max {})", crate::util::format_size_f(max));
    let ct = req.content_type().to_string();
    let len = declared_len(&req);
    let body = req.take_body().unwrap_or_else(Body::empty);
    let form = match multipart::parse_small(body, &ct, len, &cfg.paths.tmp, max as u64).await {
        Ok(f) => f,
        Err(MpError::TooLarge) => return fail(413, &too_large()),
        Err(MpError::Invalid(_)) => return fail(400, "Invalid form"),
        Err(MpError::Io(e)) => return Err(e.into()),
    };
    if by_script {
        return replace(&st, &req, &session, &form).await;
    }
    let token = session.csrf_token.as_deref().unwrap_or("");
    if token.is_empty() || !form.text("csrf_token").is_some_and(|t| crate::util::ct_eq(t, token)) {
        return fail(403, "Invalid CSRF token");
    }
    let back = form.text("back").and_then(crate::nojs::safe_back).unwrap_or_else(|| "/".into());
    let resp = replace(&st, &req, &session, &form).await;
    crate::routes::profile_media::finish_form(&st, false, Some(back), resp).await
}

async fn replace(st: &AppState, req: &Req, session: &Session, form: &Form) -> Res {
    let cfg = st.cfg();
    let id = req.param("id").and_then(|i| i.parse::<i32>().ok()).unwrap_or(-1);
    let Some(item) = sql!(
        "SELECT id, dest, mime, size, username, checksum, COALESCE(is_album, false) AS is_album, COALESCE(burn_after_read, false) AS burn, COALESCE(visibility, 0) AS visibility FROM items WHERE id = ",
        id,
        " AND active = true AND is_deleted = false LIMIT 1"
    )
    .fetch_optional(&st.db)
    .await?
    else {
        return fail(404, "Item not found");
    };
    let owner = crate::settings::session_owner_name(Some(session)).unwrap_or_default();
    let is_owner = !owner.is_empty() && owner.to_lowercase() == item.string("username").to_lowercase();
    if !may_replace(st, Some(session), is_owner) {
        return fail(403, "Insufficient permissions");
    }
    if !perms::can(st, Some(session), P::ModEditItems) {
        // taken down: not a way around it for the uploader
        if item.i64("visibility") == Some(3) {
            return fail(403, "This item was made unavailable by a moderator");
        }
        if super::needs_approval(st, session, &owner).await {
            return fail(403, NOT_CHECKED);
        }
    }
    let old = item.string("dest");
    let old_mime = item.string("mime");
    let Some(kind_now) = replaceable(&cfg, &old_mime, item.bool("is_album"), item.bool("burn")).filter(|_| media::is_plain_name(&old)) else {
        return fail(400, "This item's file can't be replaced");
    };
    let Some(file) = form.file("file").filter(|f| f.size > 0) else { return fail(400, "No file provided") };

    // The same checks as for an upload (upload.rs)
    let tmp = TempPath::new(cfg.paths.tmp.join(format!("{}.tmp", queue::genuuid())));
    media::move_file(&file.path, &tmp.path).await?;
    let mut actual = mime::detect(&tmp.path).await?;
    if !mime::allowed_mimes(&cfg).contains(&actual) {
        return fail(400, &format!("Invalid file type detected: {actual}"));
    }
    if actual == "application/pdf" && !st.settings.enable_pdf() {
        return fail(403, "PDF uploads are currently disabled.");
    }
    let archive = mime::is_archive_mime(&cfg, &actual);
    if archive && cfg.is_false("websrv.enable_archive") {
        return fail(403, "Archive uploads are currently disabled.");
    }
    if mime::too_many_pixels(&tmp.path, &actual).await {
        return fail(400, mime::TOO_MANY_PIXELS);
    }
    if mime::needs_transcode(&actual) {
        let converted = TempPath::new(format!("{}.mp4", tmp.path.display()).into());
        if let Err(e) = media::transcode::transcode_to_mp4(&tmp.path, &converted.path).await {
            tracing::error!("[REPLACE] Transcode to mp4 failed: {e}");
            return fail(400, "Could not convert this video to a playable format.");
        }
        media::move_file(&converted.path, &tmp.path).await?;
        actual = "video/mp4".into();
    }
    let tp = tmp.path.clone();
    let (checksum, phash, dims) = tokio::join!(queue::sha256_file(&tp), async { if archive { None } else { queue::generate_phash(&tp).await } }, async {
        if archive { None } else { queue::dimensions(&tp, &actual).await }
    });
    let checksum = checksum?;
    // An MP4 with nothing but sound is a song
    let ext = file.filename.rsplit('.').next().unwrap_or("").to_lowercase();
    if matches!(actual.as_str(), "video/mp4" | "video/quicktime") && (dims.is_none() || ext == "m4a" || ext == "aac") {
        actual = "audio/mp4".into();
    }
    if kind(&cfg, &actual) != Some(kind_now) {
        let what = match kind_now {
            "video" => "a video",
            "image" => "a picture",
            "audio" => "an audio file",
            "flash" => "a Flash file",
            "pdf" => "a PDF",
            _ => "an archive",
        };
        return fail(400, &format!("Please pick {what}: a file can only be replaced by one of the same kind"));
    }
    let secs = if matches!(kind_now, "video" | "audio") { duration::probe(&tmp.path).await } else { None };
    if media::sound_required(&cfg, &actual) && media::video_has_no_sound(&tmp.path).await {
        return fail(400, media::NO_SOUND_MSG);
    }
    if media::broken_timestamps(&tmp.path, &actual).await {
        return fail(400, media::BROKEN_TIMESTAMPS_MSG);
    }
    // ("<sum>_bypass_<time>": uploaded while duplicates were allowed)
    if item.string("checksum").split('_').next() == Some(checksum.as_str()) {
        return fail(409, "That is the file it already has");
    }
    let bypass = st.settings.bypass_duplicate_check();
    if !bypass {
        if let Some(other) = queue::check_repost_sum(st, &checksum).await? {
            return super::upload::already(st, session, "This file already exists", other).await;
        }
        // (a repaired video looks like the one it replaces)
        if let Some(other) = queue::check_repost_phash_except(st, phash.as_deref(), Some(id)).await? {
            return super::upload::already(st, session, "This file is a visual duplicate", other).await;
        }
    }

    let before = Before { dest: old, mime: old_mime, size: item.i64("size").unwrap_or(0) };
    store(st, session, id, before, file, New { tmp, actual, checksum, phash, dims, secs, bypass }).await
}

/// The file the item has until now.
struct Before {
    dest: String,
    mime: String,
    size: i64,
}

/// The checked file.
struct New {
    tmp: TempPath,
    actual: String,
    checksum: String,
    phash: Option<String>,
    dims: Option<(i32, i32)>,
    secs: Option<f64>,
    bypass: bool,
}

async fn store(st: &AppState, session: &Session, id: i32, before: Before, file: &FilePart, new: New) -> Res {
    let cfg = st.cfg();
    let old = before.dest.as_str();
    let ext = mime::stored_ext(&cfg, &new.tmp.path, &new.actual).await.unwrap_or_else(|| mime::usual_ext(&new.actual).into());
    let dest = format!("{}.{ext}", queue::genuuid());
    let path = cfg.paths.b.join(&dest);
    let size = tokio::fs::metadata(&new.tmp.path).await?.len() as i64;
    media::move_file(&new.tmp.path, &path).await?;
    media::make_public(&path).await;

    let checksum = if new.bypass { format!("{}_bypass_{}", new.checksum, crate::util::now_ms()) } else { new.checksum };
    let name = Some(multipart::sanitize_filename(&file.filename)).filter(|n| !n.is_empty());
    // (only if it still has the file from above: of two at the same time one wins, and no file is left over)
    let done = sql!(
        "UPDATE items SET dest = ",
        dest.clone(),
        ", mime = ",
        new.actual.clone(),
        ", size = ",
        size.min(i32::MAX as i64) as i32,
        ", checksum = ",
        checksum,
        ", phash = ",
        new.phash,
        ", width = ",
        new.dims.map(|d| d.0),
        ", height = ",
        new.dims.map(|d| d.1),
        ", duration = (",
        new.secs.map(|s| s.to_string()),
        ")::real, original_filename = ",
        name.clone(),
        " WHERE id = ",
        id,
        " AND dest = ",
        old,
        " AND active = true AND is_deleted = false"
    )
    .execute(&st.db)
    .await;
    match done {
        Ok(1) => {}
        other => {
            let _ = tokio::fs::remove_file(&path).await;
            return match other {
                Ok(_) => fail(409, "The item changed in the meantime. Please try again."),
                Err(e) => Err(e.into()),
            };
        }
    }

    // (the old song's cover isn't the new one's)
    let cover = cfg.paths.ca.join(crate::thumbs::file(id));
    let _ = tokio::fs::remove_file(&cover).await;
    let made = queue::gen_thumbnail(&cfg, &dest, &new.actual, id as i64, "", false, 512).await;
    let has_cover = new.actual.starts_with("audio/") && made.cover_extracted;
    sql!("UPDATE items SET has_coverart = ", has_cover, " WHERE id = ", id).execute(&st.db).await?;
    queue::gen_blurred_thumbnail(&cfg, id as i64, false).await;
    let board_thumb = cfg.paths.t.join(crate::thumbs::board_file(id));
    if tokio::fs::try_exists(&board_thumb).await.unwrap_or(false) {
        if let Err(e) = crate::routes::comment_upload::whole_thumbnail(&cfg, &path, &new.actual, &board_thumb).await {
            tracing::error!("[REPLACE] The board thumbnail of item {id} stays the old one: {e:#}");
        }
    }
    // Private items are known by their file's name: at once here, everywhere else by the live event
    crate::private_items::reload_item(st, id as i64).await;
    mdel::safe_delete_media_file(st, old, id as i64).await;

    audit_log(
        st,
        session.id,
        "replace_file",
        "item",
        &id.to_string(),
        Some(json!({
            "old_file": old, "old_type": before.mime, "old_size": before.size,
            "file": dest, "type": new.actual, "size": size, "filename": name,
        })),
    )
    .await;
    let changed = json!({
        "item_id": id, "old": old, "file": dest, "mime": new.actual, "size": crate::util::format_size_f(size as f64),
        "width": new.dims.map(|d| d.0), "height": new.dims.map(|d| d.1), "name": name,
        "thumb": crate::thumbs::url(id), "cover": has_cover.then(|| format!("{}/{}", cfg.str_or("websrv.paths.coverarts", "/ca"), crate::thumbs::file(id))),
    });
    notify(st, "item_file", &changed).await;
    notify(st, "rethumb", &json!({ "item_id": id, "has_coverart": has_cover })).await;
    send(json!({ "success": true, "msg": "File replaced", "itemid": id, "file": changed }), 200)
}
