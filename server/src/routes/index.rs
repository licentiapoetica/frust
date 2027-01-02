//! Feed, item and profile pages plus the small static pages (port of src/inc/routes/index.mjs).

use crate::db::{Row, RowExt};
use crate::f0cklib::{self, FeedOpts};
use crate::http::{CookieExpiry, Req, Res, Router, cookie_options, html, html_code, raw, redirect, reply};
use crate::session::Session;
use crate::settings as s;
use crate::sql;
use crate::state::AppState;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get(r"^\/user\/(?<user>[^/]+)\/?$", user_profile);
    r.get(r"^\/(?:users\/.+|tags\/.+|f0cks(?:\/.*)?)$", old_f0ck_url);
    r.get(r"^\/favs(?:\/p\/(?<page>\d+))?\/?(?:\?.*)?$", favs_redirect);
    r.get(r"^\/favs\/(?<itemid>[a-zA-Z0-9_-]{11}|\d+)$", favs_item);
    r.get(r"^\/user\/(?<user>[^/]+)\/(?<itemid>(?!(?:f0cks|uploads|favs|comments|tags|halls|lists)$)[a-zA-Z0-9_-]+)$", generic);
    r.get(
        r"^(?!\/(s|b|media|t|ca|a|4|login|register|settings|about|terms|rules|api|logout|auth|admin|comments|notifications|feed)\/)\/?(?:\/tag\/(?<tag>.+?))?(?:\/list\/(?<hall>.+?))?(?:\/user\/(?<user>.+?)\/(?<mode>f0cks|uploads|favs))?(?:\/(?<mime>(?:video|audio|image)(?:,(?:video|audio|image))*))?(?:\/p\/(?<page>\d+))?(?:\/(?<itemid>[a-zA-Z0-9_-]{11}|\d+))?\/?(?:\?.*)?$",
        generic,
    );
    // a f0ck in a search: walks through the results (routes/search.rs nav)
    r.get(r"^\/search\/(?<itemid>[a-zA-Z0-9_-]{11}|\d+)\/?$", generic);
    r.get(r"^\/(about)$", about);
    r.get(r"^\/(terms)$", terms);
    r.get(r"^\/privacy\/?$", privacy);
    r.get(r"^\/encoding\/?$", encoding);
    r.get(r"^\/(rules)$", rules);
    r.get(r"^\/help\/?$", how_search_works);
    r.get(r"^\/api\/v2\/tos\/?$", tos_texts);
    r.get(r"^\/mode\/(\d)", mode);
    r.get(r"^\/strict\/(0|1)$", strict);
    r.get(r"^\/mime\/?$", mime_pick);
}

/// `301` from an address of f0ck-rs (a site moved here with `f0ckm import-f0ck-rs`) to the one here.
async fn old_f0ck_url(_st: AppState, req: Req) -> Res {
    Ok(crate::http::redirect_code(&f0ck_rs_url(&req.path), 301))
}

/// `/users/<name>/favorites/<id>` → `/user/<name>/favs/<id>`, `/tags/<tag>` → `/tag/<tag>`,
/// `/f0cks/video/<id>` → `/video/<id>`.
fn f0ck_rs_url(path: &str) -> String {
    let p = path.trim_end_matches('/');
    if let Some(user) = p.strip_prefix("/users/") {
        return match user.split_once("/favorites") {
            Some((name, rest)) if !name.contains('/') => format!("/user/{name}/favs{rest}"),
            _ => format!("/user/{user}"),
        };
    }
    if let Some(tag) = p.strip_prefix("/tags/") {
        return format!("/tag/{tag}");
    }
    // One slash in front, so that no address leads to another site
    format!("/{}", p.trim_start_matches("/f0cks").trim_start_matches('/'))
}

// ── helpers ─────────────────────────────────────────────────────────────────

/// Page language, as the template renderer resolves it.
pub fn req_lang(st: &AppState, req: &Req) -> String {
    let cfg = st.cfg();
    let dflt = cfg.str_or("websrv.language", "en").to_string();
    let raw = req
        .session()
        .and_then(|s| s.language.as_deref())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .or_else(|| req.cookie("language").map(str::trim).filter(|l| !l.is_empty()))
        .map(str::to_string)
        .unwrap_or_else(|| dflt.clone());
    if crate::i18n::is_selectable(&cfg, &raw) || raw == dflt { raw } else { dflt }
}

/// `createI18n(req.session?.language || req.lang || 'en')` — note: no cookie / config fallback.
fn err_lang(req: &Req) -> String {
    req.session().and_then(|s| s.language.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| "en".into())
}

/// `ratings` cookie → list of valid ratings (`None` when absent/empty).
fn ratings_cookie(req: &Req) -> Option<Vec<String>> {
    let r = req.cookie("ratings").filter(|r| !r.is_empty())?;
    Some(crate::util::decode_lossy(r).split(['|', ',']).filter(|x| matches!(*x, "sfw" | "nsfw" | "nsfl" | "untagged")).map(str::to_string).collect())
}

fn session_value(session: Option<&Session>) -> Value {
    session.map(Session::to_value).unwrap_or(Value::Bool(false))
}

fn truthy_q(req: &Req, k: &str) -> bool {
    req.query(k).map(|v| !v.is_empty()).unwrap_or(false)
}

/// `req.cookies.mime !== undefined ? req.cookies.mime : (query mime || params.mime || null)`
fn feed_mime(req: &Req) -> Option<String> {
    if let Some(m) = req.cookie("mime") {
        // percent-encoded commas ("video%2Cflash") must filter like "video,flash"
        return Some(crate::util::decode_lossy(m));
    }
    req.query("mime").filter(|m| !m.is_empty()).or_else(|| req.param("mime").filter(|m| !m.is_empty())).map(str::to_string)
}

fn error_page(st: &AppState, req: &Req, code: u16, data: Value) -> Response {
    html_code(crate::tpl::render(st, Some(req), "error", data), code)
}

// ── /user/:user ─────────────────────────────────────────────────────────────

async fn user_profile(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let session = req.session();
    let raw_user = req.param("user").unwrap_or("");
    if s::is_anonymize_session(&cfg, session) {
        let requested = crate::util::decode_lossy(raw_user).to_lowercase();
        let is_self = session.map(|s| s.is_called(&requested) || requested == s.login.to_lowercase()).unwrap_or(false);
        if !is_self {
            return Ok(redirect(if session.is_some() { "/" } else { "/login" }));
        }
    }
    let user = crate::util::decode_lossy(raw_user);
    // the name itself: `_` and `%` are no wildcards
    let user_like = crate::util::escape_like(&user);
    let mime = match req.cookie("mime") {
        Some(m) => Some(crate::util::decode_lossy(m)),
        None => req.query("mime").filter(|m| !m.is_empty()).map(str::to_string),
    };

    let row = sql!(
        r#"select "user".id, "user".login, "user".user, "user".admin, "user".is_moderator, "user".banned, "user".ban_expires, "user".created_at, user_options.*, user_options.display_name
      from "user"
      left join user_options on "user".id = user_options.user_id
      where "user".user ilike "#,
        user_like.as_str(),
        r#" OR "user".login ilike "#,
        user_like.as_str(),
        " limit 1"
    )
    .fetch_optional(&st.db)
    .await?;

    let mut user_data: Row = match row {
        Some(r) => r,
        None => {
            let ghost = sql!(
                "SELECT username, MIN(stamp) as first_upload, (array_agg(chat_name ORDER BY id DESC))[1] as chat_name FROM items WHERE username ILIKE ",
                user_like.as_str(),
                " AND active = true GROUP BY username LIMIT 1"
            )
            .fetch_optional(&st.db)
            .await?;
            match ghost {
                Some(g) => {
                    let first = g.i64("first_upload").unwrap_or(0);
                    let created = chrono::DateTime::from_timestamp(first, 0).unwrap_or_default();
                    let mut m = Row::new();
                    m.insert("id".into(), Value::Null);
                    m.insert("user".into(), json!(user));
                    // uploads from a chat: the name there, without the network in front
                    if user.contains(':') {
                        m.insert("display_name".into(), g.val("chat_name").clone());
                    }
                    m.insert("created_at".into(), json!(created.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()));
                    m.insert("activated".into(), json!(true));
                    m.insert("banned".into(), json!(false));
                    m.insert("is_ghost".into(), json!(true));
                    m
                }
                None => {
                    return Ok(error_page(&st, &req, 404, json!({ "message": "this user does not exists", "tmp": null })));
                }
            }
        }
    };
    let is_ghost = user_data.bool("is_ghost");

    let random = req.cookie("random_mode") == Some("1");
    let ratings = if req.mode == 3 { None } else { ratings_cookie(&req) };
    let mut count = serde_json::Map::new();
    count.insert("f0cks".into(), json!(0));
    count.insert("favs".into(), json!(0));
    count.insert("tags".into(), json!(0));

    let base = FeedOpts {
        user: Some(user.clone()),
        mode: Some(req.mode),
        ratings: ratings.clone(),
        mime: mime.clone(),
        session,
        user_id: session.map(|s| s.id),
        random,
        ..Default::default()
    };
    // The profile shows the first 12 items of each list.
    let first12 = |mut v: Value, key: &str, count: &mut serde_json::Map<String, Value>| -> Value {
        if let Some(items) = v.get("items").and_then(Value::as_array).cloned() {
            let total = v.get("total").filter(|t| !t.is_null()).cloned().unwrap_or(json!(items.len()));
            count.insert(key.into(), total);
            v["items"] = Value::Array(items.into_iter().take(12).collect());
        }
        v
    };
    let f0cks = match f0cklib::getf0cks(&st, &base).await {
        Ok(v) => first12(v, "f0cks", &mut count),
        Err(e) => {
            tracing::error!("[PROFILE] getf0cks failed for user: {user} {e}");
            count.insert("f0cks".into(), json!(0));
            json!(false)
        }
    };
    let mut favs = Value::Null;
    if !is_ghost {
        let o = FeedOpts { fav: true, is_admin: session.map(|s| s.admin), ..base.clone() };
        favs = match f0cklib::getf0cks(&st, &o).await {
            Ok(v) => first12(v, "favs", &mut count),
            Err(_) => {
                count.insert("favs".into(), json!(0));
                json!(false)
            }
        };
        let uid = user_data.i64("id").unwrap_or(0) as i32;
        let q_comments = sql!(
            "select count(*) from comments c join items i on c.item_id = i.id where c.user_id = ",
            uid,
            " and c.is_deleted = false and i.active = true and i.is_deleted = false"
        );
        let q_tags = sql!("select count(*) from tags_assign where user_id = ", uid, " and tag_id > 2");
        let q_halls = sql!("select count(*) from user_halls where user_id = ", uid);
        let res = tokio::try_join!(q_comments.fetch_scalar::<i64, _>(&st.db), q_tags.fetch_scalar::<i64, _>(&st.db), q_halls.fetch_scalar::<i64, _>(&st.db));
        match res {
            Ok((c, t, h)) => {
                count.insert("comments".into(), json!(c.unwrap_or(0)));
                count.insert("tags".into(), json!(t.unwrap_or(0)));
                count.insert("halls".into(), json!(h.unwrap_or(0)));
            }
            Err(_) => {
                let c = count.get("comments").cloned().filter(crate::config::truthy).unwrap_or(json!(0));
                count.insert("comments".into(), c);
                count.insert("tags".into(), json!(0));
            }
        }
    }

    let created = user_data.str("created_at").and_then(|c| chrono::DateTime::parse_from_rfc3339(c).ok()).map(|d| d.with_timezone(&chrono::Utc));
    let lang = req_lang(&st, &req);
    let now = chrono::Utc::now();
    match created {
        Some(c) => {
            let ago = crate::util::time_ago(&st.i18n.translator(&lang), (now - c).num_seconds());
            user_data.insert("timestamp".into(), json!({ "timeago": ago, "timefull": c.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() }));
            user_data.insert("age_days".into(), json!((now - c).num_milliseconds().div_euclid(86_400_000)));
        }
        None => {
            // new Date(null) is the epoch in JS
            let c = chrono::DateTime::<chrono::Utc>::from_timestamp(0, 0).unwrap_or_default();
            let ago = crate::util::time_ago(&st.i18n.translator(&lang), (now - c).num_seconds());
            user_data.insert("timestamp".into(), json!({ "timeago": ago, "timefull": c.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() }));
            user_data.insert("age_days".into(), json!((now - c).num_milliseconds().div_euclid(86_400_000)));
        }
    }

    if session.is_none() {
        user_data.insert("banned".into(), json!(false));
        user_data.shift_remove("ban_expires");
        user_data.shift_remove("ban_duration");
    } else if user_data.bool("banned") {
        let dur = match user_data.str("ban_expires").and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok()) {
            None if user_data.val("ban_expires").is_null() => "Permanent".to_string(),
            None => "Expiration pending refresh".to_string(),
            Some(exp) => {
                let diff = (exp.with_timezone(&chrono::Utc) - now).num_milliseconds() / 1000;
                if diff <= 0 {
                    "Expiration pending refresh".to_string()
                } else {
                    const EPOCHS: [(&str, i64); 7] =
                        [("year", 31536000), ("month", 2592000), ("week", 604800), ("day", 86400), ("hour", 3600), ("minute", 60), ("second", 1)];
                    let mut out = "Expires in ".to_string();
                    for (name, secs) in EPOCHS {
                        let n = diff / secs;
                        if n >= 1 {
                            out.push_str(&format!("{n} {name}{}", if n == 1 { "" } else { "s" }));
                            break;
                        }
                    }
                    out
                }
            }
        };
        user_data.insert("ban_duration".into(), json!(dur));
    }

    let domain = cfg.str_or("main.url.domain", "").to_string();
    let uname = user_data.string("user");
    let image = if user_data.bool("avatar_file") {
        format!("https://{domain}/a/{}", user_data.string("avatar_file"))
    } else if user_data.bool("avatar") {
        format!("https://{domain}{}", crate::thumbs::url(user_data.i64("avatar").unwrap_or(0)))
    } else {
        format!("https://{domain}/a/default.png")
    };
    let n = |k: &str| crate::tpl::js_to_string(&crate::tpl::to_jvalue(count.get(k).unwrap_or(&Value::Null)));
    let description = if is_ghost { format!("{} legacy uploads", n("f0cks")) } else { format!("{} uploads, {} favorites", n("f0cks"), n("favs")) };
    let mut data = json!({
        "user": Value::Object(user_data),
        "f0cks": f0cks,
        "count": Value::Object(count),
        "favs": favs,
        "tmp": null,
        "session": session_value(session),
        "page_meta": {
            "title": uname,
            "description": description,
            "url": format!("https://{domain}/user/{}", crate::util::encode_uri_component(&uname)),
            "image": image,
        }
    });
    if is_ghost {
        // favs stayed undefined for ghosts
        data.as_object_mut().map(|m| m.shift_remove("favs"));
    }
    let view = if req.is_xhr() { "user-partial" } else { "user" };
    Ok(html(crate::tpl::render(&st, Some(&req), view, data)))
}

// ── favourites shortcuts ────────────────────────────────────────────────────

fn location_302(target: &str) -> Response {
    let mut r = raw(302, "");
    if let Ok(v) = HeaderValue::from_str(target) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

async fn favs_redirect(_st: AppState, req: Req) -> Res {
    if let Some(s) = req.session().filter(|s| !s.user.is_empty()) {
        let target = if s.is_anon && !s.login.is_empty() { &s.login } else { &s.user };
        return Ok(location_302(&format!("/user/{}/favs", crate::util::encode_uri_component(&target.to_lowercase()))));
    }
    Ok(location_302("/login"))
}

async fn favs_item(st: AppState, mut req: Req) -> Res {
    req.params.insert("mode".into(), "favs".into());
    generic(st, req).await
}

// ── feed / item pages ───────────────────────────────────────────────────────

fn no_store(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store, no-cache, must-revalidate, proxy-revalidate"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::EXPIRES, HeaderValue::from_static("0"));
    h.insert("surrogate-control", HeaderValue::from_static("no-store"));
    r
}

async fn generic(st: AppState, req: Req) -> Res {
    // The boards and other frontends link to /?register=1. These two have a modal for it, which opens on
    // the hash, without JavaScript too
    if req.path == "/" && req.session().is_none() && req.query("register").is_some_and(|v| !v.is_empty()) {
        let fe = crate::tpl::frontend_for(&st, &st.cfg(), Some(&req));
        if fe == "f0ckm" || fe == "w0bm" {
            return Ok(super::register::to_modal(req.query("token")));
        }
    }
    let cfg = st.cfg();
    let p = |k: &str| req.param(k).filter(|v| !v.is_empty()).map(str::to_string);
    let is_item = p("itemid").is_some();
    // /search/<f0ck>?q=<search>: the f0ck with the results around it instead of a feed
    let search = search_context(&req);

    if cfg.is_false("websrv.halls_enabled") && p("hall").is_some() {
        return Ok(error_page(&st, &req, 404, json!({ "message": "Not found", "tmp": null })));
    }

    let mut session: Option<Session> = req.session.clone();
    let fav = p("mode").as_deref() == Some("favs");
    if fav && p("user").map(|u| u.to_lowercase() == "anonymous").unwrap_or(false) {
        if let Some(s) = session.as_ref().filter(|s| s.is_anon && !s.login.is_empty()) {
            return Ok(location_302(&format!("/user/{}/favs", crate::util::encode_uri_component(&s.login.to_lowercase()))));
        }
    }
    if s::is_anonymize_session(&cfg, session.as_ref()) && p("user").is_some() && p("mode").is_some() {
        let target = crate::util::decode_lossy(&p("user").unwrap_or_default()).to_lowercase();
        let is_self = session
            .as_ref()
            .filter(|s| !s.user.is_empty())
            .map(|s| s.is_called(&target) || (!s.login.is_empty() && target == s.login.to_lowercase()))
            .unwrap_or(false);
        if !is_self {
            return Ok(redirect(if session.is_some() { "/" } else { "/login" }));
        }
    }
    // ?strict in the URL updates the session's strict mode (for this request)
    if let Some(sess) = session.as_mut() {
        if let Some(v) = req.query("strict") {
            sess.strict_mode = Some(v == "1");
        }
    }
    let sref = session.as_ref();
    let req_tag = p("tag").map(|t| crate::util::decode_lossy(&t));

    if let (Some(tag), Some(s)) = (&req_tag, sref) {
        if s.id != 0 && !tag.starts_with("title:") {
            f0cklib::recommend::spawn_update_user_tag_affinity(&st, s.id, tag, 2.0);
        }
    }

    // a search already limits what a visitor finds (its own `rating:`, not the feed mode)
    let bypass = ["force", "allow", "bypass", "see_anyways"].iter().any(|k| req.query(k) == Some("1")) || search.is_some();
    let ratings = if req.mode == 2 || req.mode == 3 { None } else { ratings_cookie(&req) };
    let strict = truthy_q(&req, "strict") || sref.and_then(|s| s.strict_mode).unwrap_or(false);
    let random = req.cookie("random_mode") == Some("1");
    let lang = req_lang(&st, &req);
    let page = p("page").map(|pg| pg.parse::<i64>().unwrap_or(i64::MAX));
    let opts = FeedOpts {
        user: p("user"),
        tag: req_tag.clone(),
        mime: feed_mime(&req),
        page,
        itemid: p("itemid"),
        hall: p("hall"),
        fav,
        mode: Some(req.mode),
        bypass_filter: bypass,
        ratings: ratings.clone(),
        session: sref,
        user_id: sref.map(|s| s.id),
        is_admin: sref.map(|s| s.admin),
        exclude: sref.map(|s| s.excluded_tags.clone()).unwrap_or_default(),
        strict,
        random,

        lang: Some(lang),
        // a page loaded ahead of a click, or again by a frontend to swap parts of it, isn't a view
        prefetch: req.is_prefetch(),
        req: Some(&req),
        tagger: req.query("tagger").filter(|t| !t.is_empty()).map(str::to_string),
        subf0ck: req.query("subf0ck").filter(|t| !t.is_empty()).map(str::to_string),
        ..Default::default()
    };
    let mut data = if is_item { f0cklib::getf0ck(&st, &opts).await? } else { f0cklib::getf0cks(&st, &opts).await? };

    // NSFP items: no link preview, neither on the item page nor on the "not visible" one
    let no_preview = match data["item"]["id"].as_i64() {
        Some(id) if is_item && sref.is_none() => f0cklib::no_link_preview(&st, id).await,
        _ => false,
    };

    if !data["success"].as_bool().unwrap_or(false) {
        let is_private = crate::config::truthy(&data["is_private"]);
        let message = data["message"].as_str().unwrap_or("").to_string();
        // Someone else's private upload: the private-society gate for guests (who otherwise never get
        // this far), else the "not visible" page below, the same as for an item that doesn't exist
        let private_upload = is_private && message == "403 - private upload";
        if private_upload && sref.is_none() && cfg.truthy("websrv.private_society") {
            return Ok(crate::gate::response(&st, &req));
        }
        let tr = st.i18n.translator(&err_lang(&req));
        if is_private && !private_upload && (message == "private favorites" || fav) {
            return Ok(error_page(
                &st,
                &req,
                403,
                json!({
                    "message": tr.t("profile.private_favorites"),
                    "domain": cfg.str_or("main.url.domain", ""),
                    "tmp": null,
                    "session": session_value(sref),
                    "error_filter_hint": null,
                    "error_filter_hint_link": null,
                }),
            ));
        }
        if !is_item {
            // Empty grid instead of an error page
            data["items"] = json!([]);
            data["pagination"] = json!({ "start": 1, "end": 1, "current": 1, "page": 1, "cheat": [1], "prev": null, "next": null });
            data["total"] = json!(0);
            data["success"] = json!(true);
            if !crate::config::truthy(&data["link"]) {
                data["link"] = if let Some(h) = p("hall") {
                    json!({ "main": format!("/list/{}/", crate::util::encode_uri_component(&h)), "path": "p/", "suffix": "" })
                } else if let Some(t) = &req_tag {
                    json!({ "main": format!("/tag/{}/", crate::util::encode_uri_component(t)), "path": "p/", "suffix": "" })
                } else {
                    json!({ "main": "/", "path": "p/", "suffix": "" })
                };
            }
            if !data["tmp"].is_object() {
                data["tmp"] = json!({});
            }
            if let Some(h) = p("hall") {
                if !crate::config::truthy(&data["tmp"]["hall"]) {
                    let row = sql!("SELECT id, name, slug, description FROM halls WHERE slug = ", h.as_str(), " LIMIT 1").fetch_optional(&st.db).await?;
                    data["tmp"]["hall"] = row.map(Value::Object).unwrap_or(json!(h));
                }
            }
            if let Some(t) = &req_tag {
                if !crate::config::truthy(&data["tmp"]["tag"]) {
                    data["tmp"]["tag"] = json!(t);
                }
            }
        } else {
            let code = if data["item"].is_null() { 404 } else { 200 };
            let label = match req.mode {
                3 => None,
                1 => Some("NSFW"),
                2 => Some("Untagged"),
                4 => Some("NSFL"),
                _ => Some("SFW"),
            };
            let item = data["item"].clone();
            let item_id = if crate::config::truthy(&item["id"]) { item["id"].clone() } else { json!(p("itemid")) };
            let item_slug = if crate::config::truthy(&item["slug"]) { item["slug"].clone() } else { json!(p("itemid")) };
            let mut d = json!({
                "message": tr.t("error.post_not_visible"),
                "item": item,
                "item_id": item_id,
                "item_slug": item_slug,
                "no_preview": no_preview,
                "domain": cfg.str_or("main.url.domain", ""),
                "tmp": null,
                "session": session_value(sref),
                "error_mode_label": label,
                "error_filter_hint": label.map(|l| tr.t_with("error.filter_hint", &[("mode", &format!("<strong>{l}</strong>"))])),
                "error_filter_hint_link": tr.t("error.filter_hint_link"),
                "error_see_anyways": if crate::config::truthy(&data["locked"]) { Value::Null } else { json!(tr.t("error.see_anyways")) },
            });
            if d["item"].is_null() {
                d.as_object_mut().map(|m| m.shift_remove("item"));
            }
            return Ok(error_page(&st, &req, code, d));
        }
    }

    if is_item {
        data["no_preview"] = json!(no_preview);
        data["hidePagination"] = json!(true);
        let item = &mut data["item"];
        if let Some(halls) = item["halls"].as_array().filter(|h| !h.is_empty()).cloned() {
            let cur = match &data["tmp"]["hall"] {
                Value::Object(m) => m.get("slug").cloned(),
                v if crate::config::truthy(v) => Some(v.clone()),
                _ => None,
            };
            let item = &mut data["item"];
            let primary = halls.iter().find(|h| cur.as_ref().map(|c| &h["slug"] == c).unwrap_or(false)).unwrap_or(&halls[0]).clone();
            let others: Vec<Value> = halls.iter().filter(|h| h["slug"] != primary["slug"]).cloned().collect();
            item["primaryHall"] = primary;
            item["otherHalls"] = json!(others);
        } else if item.is_object() {
            item["primaryHall"] = Value::Null;
            item["otherHalls"] = json!([]);
        }
        let item_id = data["item"]["id"].as_i64().unwrap_or(0);
        if sref.is_some() || !cfg.truthy("main.hide_comments_from_public") {
            let prefetch = [req.header("x-purpose"), req.header("purpose"), req.header("sec-purpose")].contains(&Some("prefetch"));
            if let Some(s) = sref.filter(|s| s.id != 0) {
                if !prefetch {
                    let (db, uid) = (st.db.clone(), s.id);
                    tokio::spawn(async move {
                        let q =
                            sql!("UPDATE notifications SET is_read = true WHERE user_id = ", uid, " AND item_id = ", item_id as i32, " AND is_read = false");
                        if let Err(e) = q.execute(&db).await {
                            tracing::error!("[F0CKLIB] Error marking notifications as read: {e}");
                        }
                    });
                }
            }
            data["isSubscribed"] = json!(match sref {
                Some(s) => subscription_status(&st, s.id, item_id).await,
                None => false,
            });
        } else {
            data["isSubscribed"] = json!(false);
        }
        data["commentsJSON"] = Value::Null;
        data["comments"] = json!([]);
        if let Some((q, strict)) = &search {
            apply_search_nav(&st, &req, &mut data, q, *strict).await?;
        }
    } else if data.get("total").map(Value::is_null).unwrap_or(true) {
        data["total"] = json!(0);
    }

    // An item that is a board's thread is read there, in the frontend that has boards
    if is_item && !req.is_xhr() && crate::routes::boards::pages::has_boards(&st, &req) {
        if let Some(t) = crate::boards::thread_of(&st, data["item"]["id"].as_i64().unwrap_or(0)).await? {
            return Ok(no_store(location_302(&t.path())));
        }
    }

    // Only regular sessions get the member UI
    let page_session = sref.filter(|s| !s.user.is_empty());
    data["session"] = session_value(page_session);

    if is_item && data["item"].is_object() {
        item_template_flags(&st, &mut data, page_session, req.session());
        crate::name_menu::for_item(&st, &mut data, &req_lang(&st, &req), sref).await;
        // ?meta=1: the "extract metadata" tool's tag suggestions rendered with the page, so the
        // frontends' edit dialogs (f0ckgle, f0ckyou) offer them without JavaScript too
        // (meta_fields, or meta_error with the reason). Only for whoever may manage the item.
        if req.query("meta") == Some("1") && crate::config::truthy(&data["can_manage_item"]) && crate::config::truthy(&data["can_extract_meta"]) {
            if let Some(id) = data["item"]["id"].as_i64() {
                match crate::routes::apiv2::index::meta::item_fields(&st, req.session(), id as i32).await {
                    Ok(fields) => data["meta_fields"] = json!(fields),
                    Err((_, msg)) => data["meta_error"] = json!(msg),
                }
            }
        }
        add_hall_choices(&st, &req, &mut data, page_session).await;
        data["share_menu"] = crate::share::item_menu(&st, page_session, &data["item"]).await;
        add_recommendations(&st, &req, &mut data).await;
        // The comments (views/snippets/comments/), rendered here for every frontend, with and without
        // JavaScript; the shared script swaps in updates from /api/comments/<id>/html
        if cfg.enabled("enable_comments") && (sref.is_some() || !cfg.truthy("main.hide_comments_from_public")) {
            if let Some(item_id) = data["item"]["id"].as_i64() {
                let lang = req_lang(&st, &req);
                let host = req.host_without_port();
                let back = req.path.clone();
                let r = crate::routes::comments::SectionReq {
                    page_session,
                    session: req.session(),
                    lang: &lang,
                    host: &host,
                    sort: req.query("csort"),
                    back: &back,
                };
                data["comment_section"] = crate::routes::comments::comment_section(&st, &r, item_id).await;
            }
        }
    }

    if !is_item && !req.is_xhr() {
        add_list_user(&st, &mut data).await;
        if req.path == "/" && crate::tpl::frontend_has_view(&st, Some(&req), "board") {
            data["boards_home"] = crate::routes::boards::pages::home(&st, &req).await?;
        }
    }

    let tpl_req = req_with_session(&req, session.clone());
    if req.is_xhr() && !is_item {
        return Ok(no_store(html(crate::tpl::render(&st, Some(&tpl_req), "index-partial", data))));
    }

    let onara = s::is_onara_enabled_for(&cfg, &req.cookies, sref, false) && search.is_none();
    if is_item && onara && crate::tpl::frontend_has_onara(&st, Some(&req)) {
        return Ok(no_store(onara_page(&st, &req, &tpl_req, &opts, data).await?));
    }
    let view = if is_item { "item" } else { "index" };
    Ok(no_store(html(crate::tpl::render(&st, Some(&tpl_req), view, data))))
}

/// The search of a f0ck's page in one (`?q=<search>`, `&match=all` for a strict one: routes/search.rs
/// item_query): on /search/<f0ck>, and for the item loads of f0ckm.js (`search=`, `match=all`).
pub(crate) fn search_context(req: &Req) -> Option<(String, bool)> {
    let q = if req.path.starts_with("/search/") { req.query("q") } else { req.query("search") };
    q.filter(|q| !q.trim().is_empty()).map(|q| (q.to_string(), req.query("match") == Some("all")))
}

/// An item page in a search: prev/next through its results (routes/search.rs nav). Stays a plain
/// item page when the search doesn't find the f0ck.
pub(crate) async fn apply_search_nav(st: &AppState, req: &Req, data: &mut Value, q: &str, strict: bool) -> anyhow::Result<()> {
    let Some(id) = data["item"]["id"].as_i64() else { return Ok(()) };
    let page_id = data["pagination"]["page"].clone();
    if let Some(Value::Object(nav)) = super::search::nav(st, req, q, strict, id, &page_id).await? {
        if let Some(m) = data.as_object_mut() {
            m.extend(nav)
        }
    }
    Ok(())
}

/// The template renderer reads the session from the request; use the one with this request's
/// strict-mode update.
pub(crate) fn req_with_session(req: &Req, session: Option<Session>) -> Req {
    let mut r = Req::new(
        req.method.clone(),
        &req.original_url.parse().unwrap_or_else(|_| axum::http::Uri::from_static("/")),
        req.headers.clone(),
        axum::body::Body::empty(),
        req.remote,
    );
    r.path = req.path.clone();
    r.trust_cdn_headers = req.trust_cdn_headers;
    r.tor_circuit = req.tor_circuit;
    r.cookies = req.cookies.clone();
    r.params = req.params.clone();
    r.session = session;
    r.mode = req.mode;
    r.theme = req.theme.clone();
    r.fullscreen = req.fullscreen.clone();
    r.out = req.out.clone();
    r.csp_nonce = req.csp_nonce.clone();
    r
}

/// Booleans the item templates use (precomputed in the old route).
/// The halls to pick from in an item's halls dialog, rendered with the page so the dialog also works
/// without JavaScript (every frontend's item page; f0ckm: snippets/footer.html). Site halls for staff
/// (`hall_choices`), the visitor's own halls for members (`my_hall_choices`, with `is_private` and
/// `total_items`); each with `has_item`: whether the item is in it already. Full page loads only.
pub(crate) async fn add_hall_choices(st: &AppState, req: &Req, data: &mut Value, page_session: Option<&Session>) {
    if req.is_xhr() {
        return;
    }
    let Some(item_id) = data["item"]["id"].as_i64().and_then(|i| i32::try_from(i).ok()) else { return };
    let Some(s) = page_session.filter(|s| !s.is_anonymous_user()) else { return };
    if let Value::Object(m) = data {
        m.extend(hall_choices(st, s, item_id).await);
    }
}

/// `hall_choices` / `my_hall_choices` of [`add_hall_choices`] for a member and an item.
pub(crate) async fn hall_choices(st: &AppState, s: &Session, item_id: i32) -> serde_json::Map<String, Value> {
    let cfg = st.cfg();
    let mut out = serde_json::Map::new();
    if (s.admin || s.is_moderator) && cfg.enabled("websrv.halls_enabled") {
        let rows = sql!(
            "SELECT h.slug, h.name, EXISTS (SELECT 1 FROM halls_assign ha WHERE ha.hall_id = h.id AND ha.item_id = ",
            item_id,
            ") AS has_item FROM halls h ORDER BY h.name ASC"
        )
        .fetch_all(&st.db)
        .await
        .unwrap_or_default();
        out.insert("hall_choices".into(), json!(rows));
    }
    if cfg.enabled("websrv.userhalls_enabled") {
        let rows = sql!(
            "SELECT uh.slug, uh.name, uh.is_private, EXISTS (SELECT 1 FROM user_halls_assign a WHERE a.hall_id = uh.id AND a.item_id = ",
            item_id,
            ") AS has_item, (SELECT COUNT(*) FROM user_halls_assign a WHERE a.hall_id = uh.id) AS total_items FROM user_halls uh WHERE uh.user_id = ",
            s.id as i32,
            " ORDER BY uh.name ASC"
        )
        .fetch_all(&st.db)
        .await
        .unwrap_or_default();
        out.insert("my_hall_choices".into(), json!(rows));
    }
    out
}

pub(crate) fn item_template_flags(st: &AppState, data: &mut Value, session: Option<&Session>, real_session: Option<&Session>) {
    let cfg = &st.cfg();
    let item_user = data["item"]["username"].as_str().unwrap_or("").to_string();
    let is_mod_or_admin = session.map(|s| s.admin || s.is_moderator).unwrap_or(false);
    let owns = session.is_some_and(|s| s.is_called(&item_user));
    let can_manage = crate::perms::may_edit_item(st, session, owns);
    let owner_name = s::session_owner_name(session);
    let owns_as = owner_name.map(|n| !item_user.is_empty() && n.to_lowercase() == item_user.to_lowercase()).unwrap_or(false);
    let can_rate = crate::perms::may_rate_item(st, session, owns_as);
    let mime = data["item"]["mime"].as_str().unwrap_or("").to_string();
    let mimes = cfg.mimes();
    let ext = mimes.get(&mime).and_then(Value::as_str);
    let is_archive = mime.starts_with("application/") && ext.map(|e| !e.is_empty() && e != "swf" && e != "pdf").unwrap_or(false);
    data["is_mod_or_admin"] = json!(is_mod_or_admin);
    data["can_manage_item"] = json!(can_manage);
    data["can_rate_item"] = json!(can_rate);
    // "Replace video / image / …" (admins) in the item's tools (snippets/replace-file.html)
    let flag = |k: &str| crate::config::truthy(&data["item"][k]);
    let kind = crate::routes::uploads::replace::replaceable(cfg, &mime, flag("is_album"), flag("burn_after_read"));
    data["can_replace_file"] = json!(kind.filter(|_| crate::routes::uploads::replace::may_replace(session)));
    data["can_extract_meta"] = json!(!mime.is_empty() && !mime.contains("flash") && !is_archive);
    let favs = data["item"]["favorites"].as_array().cloned().unwrap_or_default();
    data["user_has_favorited"] = json!(crate::util::user_has_favorited(session, &favs));
    let slugs = |k: &str| {
        data["item"][k].as_array().map(|a| a.iter().map(|h| crate::tpl::js_to_string(&crate::tpl::to_jvalue(&h["slug"]))).collect::<Vec<_>>().join(","))
    };
    let (hs, uhs) = (slugs("halls").unwrap_or_default(), slugs("user_halls").unwrap_or_default());
    data["halls_slugs"] = json!(hs);
    data["user_halls_slugs"] = json!(uhs);

    if s::is_anonymize_session(cfg, real_session) {
        let item = &mut data["item"];
        if crate::config::truthy(&item["src"]) {
            item["src"] = Value::Null;
        }
        item["username"] = json!("anonymous");
        for k in [
            "author_banner_file",
            "author_banner_position",
            "author_banner_size",
            "author_avatar",
            "author_avatar_file",
            "author_color",
            "author_description",
            "author_display_name",
            "author_id",
        ] {
            item[k] = Value::Null;
        }
        if let Some(favs) = item["favorites"].as_array_mut() {
            for f in favs.iter_mut() {
                let is_self = session.filter(|s| s.id != 0).map(|s| crate::config::as_int(&f["user_id"]).filter(|&u| u != 0) == Some(s.id)).unwrap_or(false);
                if !is_self {
                    *f = json!({
                        "user_id": null, "user": "anonymous", "login": "anonymous", "display_name": "Anonymous",
                        "avatar": null, "avatar_file": null, "username_color": null,
                        "hide_fav_badge": f.get("hide_fav_badge").cloned().unwrap_or(Value::Null), "is_anon": true
                    });
                }
            }
        }
    }
    let item = &data["item"];
    let t = |k: &str| crate::config::truthy(&item[k]);
    let (class, label) = if t("is_nsfl") {
        ("is-nsfl", "NSFL")
    } else if t("is_nsfw") {
        ("is-nsfw", "NSFW")
    } else if t("is_sfw") {
        ("is-sfw", "SFW")
    } else {
        ("is-untagged", "?")
    };
    let username_lower = item["username"].as_str().unwrap_or("").to_lowercase();
    let is_flash = mime.contains("flash") || mime.contains("shockwave");
    let has_dims = t("width") && t("height");
    let show_repost = (session.is_some() || cfg.truthy("websrv.expose_repost_links_to_guests") || cfg.truthy("websrv.expose_repost_links"))
        && item["reposts"].as_array().is_some_and(|r| !r.is_empty());
    let hall_slug = match &data["tmp"]["hall"] {
        Value::Object(m) => m.get("slug").cloned().unwrap_or(Value::Null),
        v if crate::config::truthy(v) => v.clone(),
        _ => json!(""),
    };
    let user_hall_slug = match &data["tmp"]["userHall"] {
        Value::Object(m) => m.get("slug").cloned().unwrap_or(Value::Null),
        v if crate::config::truthy(v) => v.clone(),
        _ => json!(""),
    };
    let owner = data["tmp"]["userHallOwner"].clone();
    data["item_rating_class"] = json!(class);
    data["item_rating_label"] = json!(label);
    data["item_username_lower"] = json!(username_lower);
    data["is_flash_item"] = json!(is_flash);
    data["is_archive_item"] = json!(is_archive);
    data["current_hall_slug"] = hall_slug;
    data["current_user_hall_slug"] = user_hall_slug;
    data["current_user_hall_owner"] = if crate::config::truthy(&owner) { owner } else { json!("") };
    data["item_has_dimensions"] = json!(has_dims);
    data["show_repost_row"] = json!(show_repost);
    data["item"]["show_repost_row"] = json!(show_repost);
}

/// Onara viewer: the item rendered into the feed grid page that contains it.
async fn onara_page(st: &AppState, req: &Req, tpl_req: &Req, opts: &FeedOpts<'_>, data: Value) -> anyhow::Result<Response> {
    let cfg = st.cfg();
    let item_html = crate::tpl::render(st, Some(tpl_req), "ajax-item", data.clone());
    let is_random = req.cookie("random_mode") == Some("1") || req.query("random") == Some("1");
    let mut item_page = 1;
    if let Some(pg) = req.param("page").filter(|p| !p.is_empty()) {
        item_page = pg.parse::<i64>().ok().filter(|&n| n != 0).unwrap_or(1);
    } else if !is_random && data["item"].is_object() {
        let o = FeedOpts {
            target_item_id: Some(crate::tpl::js_to_string(&crate::tpl::to_jvalue(&data["item"]["id"]))),
            target_item_pinned: Some(crate::config::truthy(&data["item"]["is_pinned"])),
            itemid: None,
            ..opts.clone()
        };
        item_page = match f0cklib::get_item_page(st, &o).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("[ONARA] getItemPage error: {e}");
                1
            }
        };
    }
    let o = FeedOpts { page: Some(item_page), itemid: None, random: is_random, ..opts.clone() };
    let mut grid = f0cklib::getf0cks(st, &o).await?;
    if !grid["success"].as_bool().unwrap_or(false) {
        grid = json!({
            "items": [],
            "pagination": { "start": 1, "end": 1, "current": 1, "page": 1, "cheat": [1], "prev": null, "next": null },
            "total": 0,
            "success": true,
            "link": { "main": "/", "path": "p/", "suffix": "" },
            "tmp": {}
        });
    }
    let item = &data["item"];
    let active_id = item["id"].clone();
    let active_slug = item["slug"].clone();
    let mut found = false;
    if let Some(items) = grid["items"].as_array_mut() {
        for it in items.iter_mut() {
            let hit = (crate::config::truthy(&active_slug) && it["slug"] == active_slug) || it["id"] == active_id;
            it["is_onara_active"] = json!(hit);
            found |= hit;
        }
        if !found && item.is_object() {
            let nsfl = cfg.nsfl_tag_id();
            let tag_id = if crate::config::truthy(&item["tag_id"]) {
                item["tag_id"].clone()
            } else if crate::config::truthy(&item["is_nsfl"]) {
                json!(nsfl)
            } else if crate::config::truthy(&item["is_nsfw"]) {
                json!(2)
            } else if crate::config::truthy(&item["is_sfw"]) {
                json!(1)
            } else {
                Value::Null
            };
            let first = |keys: &[&str]| keys.iter().map(|k| &item[*k]).find(|v| crate::config::truthy(v)).cloned();
            let thumb =
                first(&["thumb", "thumbnail"]).or_else(|| crate::config::as_int(&item["id"]).map(|id| json!(crate::thumbs::url(id)))).unwrap_or(Value::Null);
            let dest = item["dest"].as_str().map(|d| d.strip_prefix("/media/").unwrap_or(d).to_string()).unwrap_or_default();
            let mut g = item.clone();
            g["tag_id"] = tag_id;
            g["thumb"] = thumb;
            g["dest"] = json!(dest);
            g["display_name"] = first(&["author_display_name", "display_name", "username"]).unwrap_or(Value::Null);
            g["mime"] = first(&["matching_sub_mime"]).unwrap_or_else(|| item["mime"].clone());
            g["thumb_size"] = first(&["thumb_size"]).unwrap_or(json!(1));
            g["is_onara_active"] = json!(true);
            if is_random && !items.is_empty() {
                use rand::RngExt;
                let idx = rand::rng().random_range(0..=items.len());
                items.insert(idx, g);
            } else {
                items.insert(0, g);
            }
        }
    }
    grid["session"] = data["session"].clone();
    grid["is_onara_item"] = json!(true);
    grid["onara"] = json!(true);
    grid["onara_item_html"] = json!(item_html);
    grid["item"] = data["item"].clone();
    // page data of the item on screen (f0ckv2's footer: the rating toggle)
    grid["can_rate_item"] = data["can_rate_item"].clone();
    grid["hidePagination"] = json!(false);
    Ok(html(crate::tpl::render(st, Some(tpl_req), "index", grid)))
}

/// A user's listing (/user/x/uploads, /user/x/favs): the user's public profile bits as `list_user`
/// (name, display name, avatar, banner, colour, role, description), so a frontend can head the
/// listing with them (f0ckyou: the channel header). A name without an account: only `tmp.user_name`,
/// the name to show for someone who uploads from a chat (`tg:name`).
async fn add_list_user(st: &AppState, data: &mut Value) {
    let Some(name) = data["tmp"]["user"].as_str().filter(|n| !n.is_empty()).map(str::to_string) else { return };
    let row = sql!(
        r#"select "user".id as user_id, "user".user, "user".admin, "user".is_moderator, uo.display_name, uo.avatar, uo.avatar_file,
            uo.banner_file, uo.banner_position, uo.banner_size, uo.username_color, uo.description
      from "user" left join user_options uo on uo.user_id = "user".id
      where "user".user ilike "#,
        crate::util::escape_like(&name),
        r#" or "user".login ilike "#,
        crate::util::escape_like(&name),
        " limit 1"
    )
    .fetch_optional(&st.db)
    .await;
    match row {
        Ok(Some(r)) => data["list_user"] = Value::Object(r),
        Ok(None) if name.contains(':') => {
            let shown = sql!(
                "SELECT chat_name FROM items WHERE username ILIKE ",
                crate::util::escape_like(&name),
                " AND active = true AND chat_name IS NOT NULL ORDER BY id DESC LIMIT 1"
            );
            if let Ok(Some(shown)) = shown.fetch_scalar::<String, _>(&st.db).await {
                data["tmp"]["user_name"] = json!(shown);
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("[INDEX] list user {name}: {e}"),
    }
}

/// The recommendations under / beside the item, for a frontend that lists them on its item page
/// (tpl::frontend_has_recommendations): the first page of /api/v2/recommendations for this
/// visitor without the item itself, as `recommendations`. Full page loads only.
pub async fn add_recommendations(st: &AppState, req: &Req, data: &mut Value) {
    if req.is_xhr() || !crate::tpl::frontend_has_recommendations(st, Some(req)) {
        return;
    }
    let Some(item_id) = data["item"]["id"].as_i64() else { return };
    let q = crate::routes::apiv2::index::RecQuery { limit: 20.0, exclude_ids: vec![item_id], ..Default::default() };
    match crate::routes::apiv2::index::recommendation_items(st, req, q).await {
        Ok(items) => data["recommendations"] = json!(items),
        Err(e) => tracing::warn!("[ITEM] recommendations for {item_id}: {e}"),
    }
    // on a page in a tag (/tag/x/<id>): the tag's own list too (`tag_recommendations`, at random)
    let tag = data["tmp"]["tag"].as_str().map(str::trim).filter(|t| !t.is_empty() && !t.contains(':')).map(str::to_string);
    if let Some(tag) = tag {
        let strict = req.session().and_then(|s| s.strict_mode).unwrap_or(false);
        let q = crate::routes::apiv2::index::RecQuery { limit: 20.0, exclude_ids: vec![item_id], tag: Some(tag.clone()), strict, ..Default::default() };
        match crate::routes::apiv2::index::recommendation_items(st, req, q).await {
            Ok(items) => {
                data["tag_recommendations"] = json!(items);
                data["upnext_tag"] = json!(tag);
            }
            Err(e) => tracing::warn!("[ITEM] tag recommendations for {item_id} in {tag}: {e}"),
        }
    }
}

/// `getSubscriptionStatus(userId, itemId)`
async fn subscription_status(st: &AppState, user_id: i64, item_id: i64) -> bool {
    if st.cfg().is_false("enable_comments") || user_id == 0 || item_id == 0 {
        return false;
    }
    sql!("SELECT 1 FROM comment_subscriptions WHERE user_id = ", user_id as i32, " AND item_id = ", item_id as i32, " AND is_subscribed = true")
        .fetch_optional(&st.db)
        .await
        .map(|r| r.is_some())
        .unwrap_or(false)
}

// ── static pages ────────────────────────────────────────────────────────────

fn member_session(req: &Req) -> Value {
    session_value(req.session().filter(|s| !s.user.is_empty()))
}

fn page_meta(cfg: &crate::config::Config, title: &str, description: &str, path: &str) -> Value {
    json!({ "title": title, "description": description, "url": format!("https://{}/{path}", cfg.str_or("main.url.domain", "")) })
}

async fn about(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let data = json!({ "tmp": null, "mail": cfg.get("main.mail"), "session": member_session(&req), "page_meta": page_meta(&cfg, "about", "About", "about") });
    Ok(html(crate::tpl::render(&st, Some(&req), "about", data)))
}

async fn terms(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let data = json!({ "tmp": null, "session": member_session(&req), "page_meta": page_meta(&cfg, "terms", "Terms of service", "terms") });
    Ok(html(crate::tpl::render(&st, Some(&req), "terms", data)))
}

/// How the search works: a page only f0ckgle has (the "How Search works" link in its footer,
/// views/frontends/f0ckgle/howsearch.html); 404 in the other frontends.
async fn how_search_works(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    if !crate::tpl::frontend_has_view(&st, Some(&req), "howsearch") {
        return Ok(error_page(&st, &req, 404, json!({ "message": "Not found", "tmp": null })));
    }
    let data = json!({
        "tmp": null,
        "session": member_session(&req),
        "page_meta": page_meta(&cfg, "How Search works", "How the search finds f0cks", "help"),
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "howsearch", data)))
}

/// The admin-edited rules and terms (Markdown), for the dialog that has them read before
/// registering (snippets/tos-consent.html, tos-consent.js).
async fn tos_texts(st: AppState, req: Req) -> Res {
    let s = st.settings.get();
    let member = crate::page_vars::is_member(&req.session_value());
    let text = |t: &str| crate::page_vars::visible(t, member);
    Ok(crate::http::json_resp(
        &json!({ "success": true, "rules": text(&s.rules_text), "terms": text(&s.terms_text), "version": st.settings.tos_version() }),
        200,
    ))
}

async fn rules(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let data = json!({
        "tmp": null,
        "domain": cfg.str_or("main.url.domain", ""),
        "session": session_value(req.session()),
        "page_meta": page_meta(&cfg, "rules", "Rules and guidelines", "rules"),
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "rules", data)))
}

/// Retention periods in days (`getRetention()` of retention.mjs).
/// TODO(port): use the retention job's port once it exists.
fn retention_days(cfg: &crate::config::Config, key: &str, default: i64) -> i64 {
    let v = cfg.get(&format!("websrv.retention_{key}_days"));
    match v {
        Value::Null => default,
        Value::String(s) if s.is_empty() => default,
        _ => f0cklib_parse_int(v).filter(|&n| n > 0).unwrap_or(0),
    }
}

fn f0cklib_parse_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_f64().map(|f| f.trunc() as i64),
        Value::String(s) => {
            let t = s.trim_start();
            let end = t.char_indices().find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))).map(|(i, _)| i).unwrap_or(t.len());
            t[..end].parse().ok()
        }
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
        Value::Null => None,
    }
}

/// How to repair or encode a video with ffmpeg; `media::BROKEN_TIMESTAMPS_MSG` sends people here.
/// Its form (`?size=<at most MB>&len=<m:ss>&…`, all optional) asks for the command for one video.
async fn encoding(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let text = |k: &str| req.query(k).unwrap_or_default().trim().chars().take(12).collect::<String>();
    let limit = req.session().map(|s| s.max_file_size_bytes).filter(|m| *m > 0).map_or_else(|| crate::routes::uploads::max_size(&st, &cfg, None), |m| m as f64);
    let ask = crate::media::fit::Ask {
        size: text("size"),
        len: text("len"),
        pic: text("pic"),
        mute: req.query("mute") == Some("1"),
        width: text("w").parse().unwrap_or(0),
        height: text("h").parse().unwrap_or(0),
        have: text("have").parse().unwrap_or(0),
        limit,
    };
    let plan = crate::media::fit::plan(&ask);
    let data = json!({
        "tmp": null,
        "session": member_session(&req),
        "page_meta": page_meta(&cfg, "encoding", "Video encoding help: repair and convert videos with ffmpeg", "encoding"),
        "fit": { "size": ask.size, "len": ask.len, "pic": ask.pic, "mute": ask.mute, "plan": plan },
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "encoding", data)))
}

async fn privacy(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let period = |n: i64| if n > 0 { format!("{n} day{}", if n == 1 { "" } else { "s" }) } else { "indefinitely".into() };
    let r = [
        ("ip", retention_days(&cfg, "ip", 30)),
        ("activity", retention_days(&cfg, "activity_log", 90)),
        ("login", retention_days(&cfg, "login_attempts", 30)),
        ("sessions", retention_days(&cfg, "sessions", 365)),
        ("fp", retention_days(&cfg, "fingerprint", 365)),
        ("scraper", retention_days(&cfg, "scraper", 30)),
    ];
    let log_ips = s::log_user_ips(&cfg);
    let hash_ips = s::hash_user_ips(&cfg);
    let anon = s::enable_anonymous_access(&cfg);
    let mut ret = serde_json::Map::new();
    let mut ret_on = serde_json::Map::new();
    for (k, n) in r {
        ret.insert(k.into(), json!(period(n)));
        ret_on.insert(k.into(), json!(n > 0));
    }
    let pv = json!({
        "log_ips": log_ips,
        "hash_ips": hash_ips,
        "ip_mode": if !log_ips { "off" } else if hash_ips { "hashed" } else { "raw" },
        "anon": anon,
        "guest": crate::guest::can_json(&cfg, None),
        "guest_tor": cfg.truthy(crate::tor_exits::MARK_GUESTS),
        "guest_names": cfg.truthy("guest_posting.names"),
        "hw": anon && s::hw_fingerprint_enabled(&cfg),
        "https": cfg.str_or("main.url.full", "").starts_with("https"),
        "ip_secret_env": crate::security::ip_hash_secrets(&cfg).source.starts_with("env"),
        "login_mails": crate::devices::mails(&cfg),
        "domain": cfg.str_or("main.url.domain", ""),
        "frontend_switch": crate::tpl::frontend_switch_enabled(&cfg),
        "scraper": crate::scraper_guard::settings(&st).mode != crate::scraper_guard::Mode::Off,
        "ret": ret,
        "ret_on": ret_on,
    });
    let data = json!({
        "tmp": null,
        "mail": cfg.get("main.mail"),
        "pv": pv,
        "session": member_session(&req),
        "page_meta": page_meta(&cfg, "privacy", "Privacy: what is stored when you use the site", "privacy"),
    });
    Ok(html(crate::tpl::render(&st, Some(&req), "privacy", data)))
}

// ── /mode/:n and /strict/:n ─────────────────────────────────────────────────

/// The old code changed the (cached) session object in place; drop the cached row instead so the
/// next request reads the new option.
fn invalidate_own_session(st: &AppState, req: &Req) {
    if let Some(c) = req.cookie("session") {
        st.invalidate_session_cache(&crate::util::sha256(c));
    }
}

async fn mode(st: AppState, req: Req) -> Res {
    // a hovered mode link loaded ahead (f0ckv2 / w0bm navigation, the browser) must not switch the
    // mode: sliding over NSFW on the way to "all" saved NSFW
    if req.is_prefetch() {
        return Ok(crate::routes::theme::prefetch_ignored());
    }
    let cfg = st.cfg();
    let mode: i64 = req.path.strip_prefix("/mode/").and_then(|r| r.chars().next()).and_then(|c| c.to_digit(10)).map(i64::from).unwrap_or(0);
    let session = req.session();
    // plain links (w0bm, no JavaScript) come back to the page they were clicked on
    let back = req.query("back").and_then(crate::nojs::safe_back).unwrap_or_else(|| "/".to_string());
    let forbidden = |msg: &str| -> Response {
        if req.is_xhr() { reply(403, "application/json", json!({ "success": false, "msg": msg }).to_string()) } else { redirect(&back) }
    };
    if session.map(|s| s.user.is_empty()).unwrap_or(true) {
        if mode != 0 {
            return Ok(forbidden("Only SFW mode is allowed for guests"));
        }
    } else if s::is_anon_session(session) && (!s::can_anon_do(&cfg, "filter") || !s::can_anon_mode(&cfg, mode)) {
        return Ok(forbidden("Mode not permitted for anonymous users"));
    }

    let allowed = cfg.get("allowedModes").as_array().and_then(|a| a.get(mode as usize)).map(crate::config::truthy).unwrap_or(false);
    if allowed {
        if let Some(s) = session {
            let theme = if req.theme.is_empty() { cfg.str_or("websrv.theme", "f0ck").to_string() } else { req.theme.clone() };
            sql!(
                r#"insert into "user_options" (user_id, mode, theme) values ("#,
                s.id as i32,
                ", ",
                mode as i32,
                ", ",
                theme,
                r#") on conflict ("user_id") do update set mode = excluded.mode, theme = excluded.theme, user_id = excluded.user_id"#
            )
            .execute(&st.db)
            .await?;
            invalidate_own_session(&st, &req);
        }
    }
    let cookie = format!("mode={mode}; {}", cookie_options(&cfg, CookieExpiry::MaxAge(31536000), false));
    let mut r = if req.is_xhr() {
        reply(200, "application/json", json!({ "success": true, "mode": mode }).to_string())
    } else {
        let mut r = raw(302, "");
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store, no-cache, must-revalidate, proxy-revalidate"));
        if let Ok(v) = HeaderValue::from_str(&back) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        // The listings filter by the `ratings` cookie before the mode (f0ckm.js keeps it in step
        // with its rating buttons; guests get `sfw`). A plain mode link has no such buttons, so a
        // left-over `ratings=sfw` would keep showing SFW whatever mode was picked: drop it.
        let clear = format!("ratings=; {}; Max-Age=0", cookie_options(&cfg, CookieExpiry::None, false));
        if let Ok(v) = HeaderValue::from_str(&clear) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
        r
    };
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    Ok(r)
}

async fn strict(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let on = req.path.split('/').nth(2) == Some("1");
    if let Some(s) = req.session() {
        let theme = s.theme.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| cfg.str_or("websrv.theme", "f0ck").to_string());
        let fullscreen = crate::config::as_int(&s.fullscreen).unwrap_or(0) as i16;
        sql!(
            r#"insert into "user_options" (user_id, strict_mode, mode, theme, fullscreen) values ("#,
            s.id as i32,
            ", ",
            on,
            ", ",
            s.mode.unwrap_or(0) as i32,
            ", ",
            theme,
            ", ",
            fullscreen,
            r#") on conflict ("user_id") do update set strict_mode = excluded.strict_mode"#
        )
        .execute(&st.db)
        .await?;
        invalidate_own_session(&st, &req);
    }
    Ok(reply(200, "application/json", json!({ "success": true, "strict": on }).to_string()))
}

/// `GET /mime?video=1&audio=1&image=1&flash=1&back=/path`: the media filter as a plain form (the
/// mime picker without JavaScript; f0ckm.js and w0bm.js set the same `mime` cookie themselves).
/// The ticked types are the ones shown; none or every offered type (`all=<count offered>`) clears
/// the filter. Redirects back to `back` (a local path) or the front page.
async fn mime_pick(st: AppState, req: Req) -> Res {
    let cfg = st.cfg();
    let picked: Vec<&str> = ["video", "audio", "image", "flash"].into_iter().filter(|m| req.query(m) == Some("1")).collect();
    let back = req.query("back").and_then(crate::nojs::safe_back).unwrap_or_else(|| "/".to_string());
    let offered: usize = req.query("all").and_then(|n| n.parse().ok()).unwrap_or(4);
    let mut r = redirect(&back);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let cookie = if picked.is_empty() || picked.len() >= offered {
        format!("mime=; {}", cookie_options(&cfg, CookieExpiry::MaxAge(0), false))
    } else {
        format!("mime={}; {}", picked.join(","), cookie_options(&cfg, CookieExpiry::MaxAge(31536000), false))
    };
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    #[test]
    fn f0ck_rs_links() {
        for (old, new) in [
            ("/users/al%20b", "/user/al%20b"),
            ("/users/al/f0cks/12", "/user/al/f0cks/12"),
            ("/users/al/favorites", "/user/al/favs"),
            ("/users/al/favorites/12", "/user/al/favs/12"),
            ("/tags/cat/", "/tag/cat"),
            ("/tags/cat/12", "/tag/cat/12"),
            ("/f0cks", "/"),
            ("/f0cks/video/12", "/video/12"),
            ("/f0cks//evil.example", "/evil.example"),
        ] {
            assert_eq!(super::f0ck_rs_url(old), new, "{old}");
        }
    }
}
