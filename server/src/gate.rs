//! "Private society" gate pages: an nginx-style 502, or a Cloudflare-style error page (port of the
//! `cloudflare-error-page` package as configured in index.mjs) with a hidden login/register modal.
//! Templates: `views/gate/cloudflare.html`, `views/gate/login_injection.html`.

use crate::http::Req;
use crate::state::AppState;
use serde_json::json;
use std::collections::HashMap;
use std::sync::LazyLock;

pub const NGINX_502: &str = "<html>\n<head><title>502 Bad Gateway</title></head>\n<body bgcolor=\"white\">\n<center><h1>502 Bad Gateway</h1></center>\n<hr><center>nginx</center>\n</body>\n</html>";

/// Gate in Cloudflare mode (`websrv.private_society_gate: cloudflare`).
pub fn is_cloudflare_mode(st: &AppState) -> bool {
    let cfg = st.cfg();
    cfg.truthy("websrv.private_society") && cfg.str("websrv.private_society_gate") == Some("cloudflare")
}

/// Custom gate template name (`private_society_gate: custom`).
pub fn custom_template(st: &AppState) -> Option<String> {
    let cfg = st.cfg();
    if cfg.truthy("websrv.private_society") && cfg.str("websrv.private_society_gate") == Some("custom") {
        // a plain file name in views/: nothing that leaves the folder (it's set in the admin panel)
        cfg.str("websrv.private_society_gate_template")
            .map(|t| t.trim().trim_end_matches(".html"))
            .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map(str::to_string)
    } else {
        None
    }
}

/// Host shown on the page: the request host unless it is a local name, else the configured domain.
fn display_host(st: &AppState, req: &Req) -> String {
    let raw = req.header("x-forwarded-host").or_else(|| req.header("host")).unwrap_or("");
    let first = raw.split(',').next().unwrap_or("").trim();
    let host = if let Some(rest) = first.strip_prefix('[') {
        match rest.find(']') {
            Some(i) => rest[..i].to_string(),
            None => first.to_string(),
        }
    } else {
        first.split(':').next().unwrap_or("").trim().to_string()
    };
    const LOCAL: [&str; 6] = ["localhost", "127.0.0.1", "::1", "f0ckm", "0.0.0.0", "localhost.localdomain"];
    if host.is_empty() || LOCAL.contains(&host.to_lowercase().as_str()) { st.cfg().domain().to_string() } else { host }
}

/// Cloudflare's data centres: the code at the end of a `CF-Ray` header → city. From
/// https://github.com/Netrvin/cloudflare-colo-list (DC-Colos.json, MIT, © 2022 131), the city of
/// each `name`.
static DATA_CENTERS: LazyLock<HashMap<String, String>> = LazyLock::new(|| serde_json::from_str(include_str!("cf-colos.json")).expect("cf-colos.json"));

/// What a real Cloudflare in front of the site says about this request, from its `CF-Ray` header
/// (`230b030023ae2822-FRA`): the Ray ID, and the city of the data centre that took it, the one
/// closest to the visitor (as https://github.com/donlon/cloudflare-error-page does). `None`
/// without Cloudflare. Only shown to the visitor who sent it, so it needs no trusted proxy; a
/// made-up header gets nothing but hex digits and a city of the list onto the page.
fn cloudflare_ray(header: Option<&str>) -> (Option<String>, Option<&'static str>) {
    let Some((id, code)) = header.and_then(|h| h.trim().split_once('-')) else { return (None, None) };
    let id = (id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_string());
    (id, DATA_CENTERS.get(&code.to_ascii_uppercase()).map(String::as_str))
}

/// 16 random uppercase hex digits, like a Cloudflare Ray ID.
fn ray_id() -> String {
    crate::util::random_hex(8).to_uppercase()
}

/// Dynamic Cloudflare-style gate page (fresh timestamp per request; Ray ID and data centre are the
/// real ones behind Cloudflare, else random and the one from the settings). The host and the
/// visitor IP come from request headers and are HTML-escaped (the old code inserted them raw).
pub fn build_gate_page(st: &AppState, req: &Req) -> String {
    let cfg = st.cfg();
    let host = display_host(st, req);
    let captcha = crate::cap::required(&cfg, req);
    let (real_ray, city) = cloudflare_ray(req.header("cf-ray"));
    let location = city.or_else(|| cfg.str("websrv.private_society_gate_location").filter(|l| !l.is_empty())).unwrap_or("Frankfurt");
    let ctx = json!({
        "host": host,
        "time": chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        "ray_id": real_ray.unwrap_or_else(ray_id),
        "client_ip": req.real_ip(),
        "statuses": [
            { "id": "browser", "icon": "browser", "status": "ok", "location": "You", "name": "Browser" },
            { "id": "cloudflare", "icon": "cloud", "status": "ok", "location": location, "name": "Cloudflare" },
            { "id": "host", "icon": "server", "status": "error", "location": host, "name": "Host" },
        ],
        "captcha": captcha,
        // The register form also takes an application (routes/register.rs)
        "registration_apply": st.settings.registration_applications(&cfg),
        "registration_apply_email": st.settings.applications_require_email(),
        "application_mail": cfg.str("smtp.host").is_some_and(|h| !h.is_empty()),
        "csp_nonce": req.csp_nonce,
    });
    st.tpl.render("gate/cloudflare", &ctx)
}

/// `nginx502 ?? buildGatePage(req)`
pub fn gate_or_nginx(st: &AppState, req: &Req) -> String {
    if is_cloudflare_mode(st) { build_gate_page(st, req) } else { NGINX_502.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ray_id_and_city_come_from_cloudflare() {
        let ray = |h: &str| cloudflare_ray(Some(h));
        assert_eq!(ray("230b030023ae2822-FRA"), (Some("230b030023ae2822".into()), Some("Frankfurt")));
        assert_eq!(ray("230b030023ae2822-sjc").1, Some("San Jose"));
        assert_eq!(ray("230b030023ae2822-GRU").1, Some("São Paulo"));
        // no Cloudflare, a data centre that isn't on the list yet, made-up headers
        assert_eq!(cloudflare_ray(None), (None, None));
        assert_eq!(ray("230b030023ae2822"), (None, None));
        assert_eq!(ray("230b030023ae2822-ZZZ"), (Some("230b030023ae2822".into()), None));
        assert_eq!(ray("<b>hi</b>-<script>"), (None, None));
        assert!(DATA_CENTERS.len() > 300 && DATA_CENTERS.iter().all(|(k, v)| k.len() == 3 && !v.is_empty()));
    }

    /// The whole page (no database needed: nothing here reads it).
    #[tokio::test]
    async fn gate_page_names_the_visitors_data_center() {
        let db = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
        let st = crate::testdb::state_for(&db);
        let page = |ray: Option<&str>| {
            let mut h = axum::http::HeaderMap::new();
            h.insert("host", "example.org".parse().unwrap());
            if let Some(r) = ray {
                h.insert("cf-ray", r.parse().unwrap());
            }
            build_gate_page(&st, &Req::new(axum::http::Method::GET, &"/".parse().unwrap(), h, axum::body::Body::empty(), None))
        };
        let city =
            |html: &str| html.split("id=\"cf-cloudflare-status\"").nth(1).unwrap().split("truncate\">").nth(1).unwrap().split('<').next().unwrap().to_string();
        let html = page(Some("230b030023ae2822-NRT"));
        assert_eq!(city(&html), "Tokyo");
        assert!(html.contains("<strong class=\"font-semibold\">230b030023ae2822</strong>"));
        // not behind Cloudflare: the setting
        assert_eq!(city(&page(None)), "Frankfurt");
        if let Ok(f) = std::env::var("F0CKM_DUMP_GATE") {
            std::fs::write(f, html).unwrap();
        }
    }
}
