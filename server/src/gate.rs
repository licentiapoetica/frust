//! "Private society" gate pages: an nginx-style 502, or a Cloudflare-style error page (port of the
//! `cloudflare-error-page` package as configured in index.mjs) with a hidden login/register modal.
//! Templates: `views/gate/cloudflare.html`, `views/gate/login_injection.html`.

use crate::config::Config;
use crate::http::{Req, json_raw, raw};
use crate::state::AppState;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde_json::{Value, json};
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

/// A ready-made page for the editor (`/admin/settings#gate`): the settings under
/// `websrv.cloudflare_gate.` that differ from the defaults, as JSON (and the city, under its own key).
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    fields: &'static str,
}

/// The first one is the defaults. The others are the presets of the editor at
/// https://github.com/donlon/cloudflare-error-page (MIT, © 2025 Anthony Donlon).
pub const PRESETS: &[Preset] = &[
    Preset { id: "default", label: "Bad Gateway (default)", fields: "{}" },
    Preset {
        id: "internal",
        label: "Internal server error",
        fields: r#"{"title": "Internal server error", "error_code": "500", "error_source": "cloudflare",
            "cloudflare_status": "error", "host_status": "ok", "what_can_i_do": "Please try again in a few minutes."}"#,
    },
    Preset {
        id: "catastrophic",
        label: "Catastrophic failure",
        fields: r#"{"title": "Catastrophic infrastructure failure", "error_code": "500", "visit_for": "no help at all", "error_source": "cloudflare",
            "browser_status": "error", "browser_text": "Out of Memory",
            "cloudflare_status": "error", "real_location": false, "location": "Everywhere",
            "host_text": "On Fire",
            "what_happened": "There is a catastrophic failure.", "what_can_i_do": "Please try again in a few years."}"#,
    },
    Preset {
        id: "working",
        label: "Server working",
        fields: r#"{"title": "Web server is working", "error_code": "200", "visit": false,
            "browser_text": "Seems Working", "cloudflare_text": "Often Working", "host_status": "ok", "host_text": "Almost Working",
            "what_happened": "This site is still working. And it looks great.", "what_can_i_do": "Visit the site before it crashes someday."}"#,
    },
    Preset {
        id: "teapot",
        label: "Teapot",
        fields: r#"{"title": "I'm a Teapot", "error_code": "418", "visit_text": "rfc2324", "visit_link": "https://www.rfc-editor.org/rfc/rfc2324",
            "host_status": "ok", "host_location": "Teapot",
            "what_happened": "The server can not brew coffee for it is a teapot.", "what_can_i_do": "Please try a different coffee machine."}"#,
    },
    Preset {
        id: "consensus",
        label: "Myth of consensus",
        fields: r#"{"title": "The Myth Of \"Consensual\" Internet", "error_code": "lmao", "error_source": "cloudflare",
            "visit_text": "r/ProgrammerHumor", "visit_link": "https://redd.it/1p2yola",
            "browser_text": "I Consent", "cloudflare_status": "error", "real_location": false, "location": "F***ing Everywhere", "cloudflare_text": "I Don't!",
            "host_status": "ok", "host_location": "Remote", "host_text": "I Consent",
            "what_happened": "Isn't There Someone You Forgot To Ask?", "what_can_i_do": "Ask them first."}"#,
    },
];

/// A preset as values for all the gate's settings (what it doesn't name goes back to the default).
pub fn preset_values(id: &str) -> Option<Vec<(&'static str, Value)>> {
    let fields: Value = serde_json::from_str(PRESETS.iter().find(|p| p.id == id)?.fields).expect("a preset is JSON");
    let field = |key: &str| if key == LOCATION { "location" } else { key.trim_start_matches(KEYS) }.to_string();
    Some(
        crate::site_config::SETTINGS
            .iter()
            .filter(|s| s.section == "gate")
            .map(|s| (s.key, fields.get(field(s.key)).cloned().unwrap_or_else(|| crate::site_config::default_value(s))))
            .collect(),
    )
}

/// The preset these settings are, if they are one (`None`: something was changed by hand).
pub fn current_preset(value: impl Fn(&str) -> Value) -> Option<&'static str> {
    PRESETS.iter().map(|p| p.id).find(|id| preset_values(id).is_some_and(|v| v.iter().all(|(k, v)| value(k) == *v)))
}

const KEYS: &str = "websrv.cloudflare_gate.";
const LOCATION: &str = "websrv.private_society_gate_location";

/// The title in three parts: before, the letter that opens the sign-in, after. The last "a" (as in
/// "Bad Gatew[a]y"), else the last letter or digit.
fn title_parts(title: &str) -> (&str, &str, &str) {
    let pick = |f: fn(&char) -> bool| title.char_indices().rfind(|(_, c)| f(c));
    match pick(|c| matches!(c, 'a' | 'A')).or_else(|| pick(|c| c.is_alphanumeric())).or_else(|| title.char_indices().next_back()) {
        Some((i, c)) => (&title[..i], &title[i..i + c.len_utf8()], &title[i + c.len_utf8()..]),
        None => ("", "", ""),
    }
}

/// The Cloudflare-style gate page (fresh timestamp per request; Ray ID and data centre are the real
/// ones behind Cloudflare, else random and the one from the settings). What it says is set in the
/// admin panel (`websrv.cloudflare_gate.*`). Everything on it is HTML-escaped, the host and the
/// visitor IP from the request headers too.
pub fn build_gate_page(st: &AppState, req: &Req) -> String {
    gate_page(st, &st.cfg(), req, false)
}

/// The page with `cfg`'s values. `preview`: for the editor, without the sign-in.
pub fn gate_page(st: &AppState, cfg: &Config, req: &Req, preview: bool) -> String {
    let host = display_host(st, req);
    let (real_ray, city) = cloudflare_ray(req.header("cf-ray"));
    // a setting's text; left empty (or not loaded), its default
    let text = |key: &str| {
        let key = if key == "location" { LOCATION.to_string() } else { format!("{KEYS}{key}") };
        cfg.str(&key).filter(|t| !t.is_empty()).map(str::to_string).unwrap_or_else(|| {
            let default = crate::site_config::find(&key).map(crate::site_config::default_value);
            default.as_ref().and_then(Value::as_str).unwrap_or("").to_string()
        })
    };
    let on = |key: &str| !cfg.is_false(&format!("{KEYS}{key}"));
    let source = text("error_source");
    let status = |id: &str, icon: &str, location: String| {
        let status = text(&format!("{id}_status"));
        let says = Some(text(&format!("{id}_text"))).filter(|t| !t.is_empty());
        json!({
            "id": id, "icon": icon, "location": location, "name": text(&format!("{id}_name")), "source": source == id,
            "text": says.unwrap_or_else(|| if status == "ok" { "Working" } else { "Error" }.to_string()), "status": status,
        })
    };
    let title = text("title");
    let code = text("error_code");
    // the tab, as Cloudflare words it: "example.org | 502: Bad gateway"; without a number just the title
    let tab = if title == "Bad Gateway" { "Bad gateway" } else { &title };
    let tab = if code.chars().all(|c| c.is_ascii_digit()) { format!("{host} | {code}: {tab}") } else { format!("{host} | {tab}") };
    let host_location = Some(text("host_location")).filter(|t| !t.is_empty()).unwrap_or_else(|| host.clone());
    let city = city.filter(|_| on("real_location")).map(str::to_string).unwrap_or_else(|| text("location"));
    let ctx = json!({
        "preview": preview,
        "tab_title": tab,
        "title": title_parts(&title),
        "error_code": code,
        "visit": on("visit").then(|| json!({ "text": text("visit_text"), "link": text("visit_link"), "for": text("visit_for") })),
        "time": chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        "ray_id": real_ray.unwrap_or_else(ray_id),
        "client_ip": req.real_ip(),
        "statuses": [
            status("browser", "browser", text("browser_location")),
            status("cloudflare", "cloud", city),
            status("host", "server", host_location),
        ],
        "what_happened": text("what_happened"),
        "what_can_i_do": text("what_can_i_do"),
        "footer": { "text": text("footer_text"), "link": text("footer_link") },
        "captcha_login": crate::cap::kind(cfg, crate::cap::Place::Login, None).name(),
        "captcha_register": crate::cap::kind(cfg, crate::cap::Place::Register, None).name(),
        // The register form also takes an application (routes/register.rs)
        "registration_apply": st.settings.registration_applications(cfg),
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

/// What a private-society guest gets for a page other than `/`: the configured gate (custom
/// template, Cloudflare page or nginx 502 body, all with status 200), a 502 for XHR.
pub fn response(st: &AppState, req: &Req) -> Response {
    if req.is_xhr() {
        return json_raw(&json!({ "success": false, "msg": "Bad Gateway" }), 502);
    }
    let body = match custom_template(st) {
        Some(tpl) => crate::tpl::render(st, Some(req), &tpl, json!({})),
        None => gate_or_nginx(st, req),
    };
    let mut r = raw(200, body);
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    r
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
        // the page as it always was, by default
        for part in [
            "<title>example.org | 502: Bad gateway</title>",
            "Bad Gatew<span id=\"secret-letter\" data-on=\"click:openLoginGate\" data-arg=\"login\">a</span>y</span>",
            ">Error code 502<",
            "Visit <a href=\"https://www.cloudflare.com/\" target=\"_blank\" rel=\"noopener noreferrer\">cloudflare.com</a> for more information.",
            "There is an internal server error on Cloudflare&#39;s network.",
            "You know what to do.",
            "id=\"gate-modal\"",
        ] {
            assert!(html.contains(part), "{part}");
        }
        assert!(html.split("id=\"cf-host-status\"").nth(1).unwrap().starts_with(" class=\"cf-error-source "));
        // not behind Cloudflare: the setting
        assert_eq!(city(&page(None)), "Frankfurt");
        if let Ok(f) = std::env::var("F0CKM_DUMP_GATE") {
            std::fs::write(f, html).unwrap();
        }
    }

    /// Every preset passes the settings' checks and names only settings there are.
    #[test]
    fn presets_fit_the_settings() {
        assert_eq!(PRESETS[0].id, "default");
        for p in PRESETS {
            let values = preset_values(p.id).unwrap();
            assert!(values.len() > 20);
            for (key, v) in &values {
                let s = crate::site_config::find(key).unwrap();
                assert_eq!(crate::site_config::normalize(s.kind, v).as_ref(), Ok(v), "{}: {key}", p.id);
            }
            let fields: serde_json::Map<String, Value> = serde_json::from_str(p.fields).unwrap();
            let changed = values.iter().filter(|(k, v)| *v != crate::site_config::default_value(crate::site_config::find(k).unwrap())).count();
            assert_eq!(changed, fields.len(), "{}: a field that isn't a setting, or is the default", p.id);
            let mut now: HashMap<&str, Value> = values.into_iter().collect();
            assert_eq!(current_preset(|k| now[k].clone()), Some(p.id));
            now.insert("websrv.cloudflare_gate.title", json!("My own"));
            assert_eq!(current_preset(|k| now[k].clone()), None);
        }
        assert!(preset_values("nope").is_none());
    }

    /// What is set shows, escaped; left empty, the default does. The editor's preview has no sign-in.
    #[tokio::test]
    async fn gate_page_says_what_is_set() {
        let db = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
        let st = crate::testdb::state_for(&db);
        let req = |ray: bool| {
            let mut h = axum::http::HeaderMap::new();
            h.insert("host", "example.org".parse().unwrap());
            if ray {
                h.insert("cf-ray", "230b030023ae2822-NRT".parse().unwrap());
            }
            Req::new(axum::http::Method::GET, &"/".parse().unwrap(), h, axum::body::Body::empty(), None)
        };
        let page = |vals: Vec<(&'static str, Value)>, preview: bool| {
            let cfg = crate::site_config::overlay((*st.cfg()).clone(), &vals.into_iter().collect());
            gate_page(&st, &cfg, &req(true), preview)
        };
        let html = page(preset_values("catastrophic").unwrap(), true);
        for part in [">Out of Memory<", ">On Fire<", ">Everywhere<", "for no help at all.", "example.org | 500: Catastrophic infrastructure failure"] {
            assert!(html.contains(part), "{part}");
        }
        assert!(!html.contains("gate-modal") && !html.contains("secret-letter") && !html.contains("Tokyo"), "the fixed city was asked for");
        let html = page(preset_values("consensus").unwrap(), false);
        assert!(html.contains("<title>example.org | The Myth Of &quot;Consensual&quot; Internet</title>") && html.contains("Error code lmao"));
        assert!(html.contains("Consensu<span id=\"secret-letter\""), "the last a opens the sign-in");
        assert!(!page(preset_values("working").unwrap(), false).contains("Visit <a"));
        let html = page(
            vec![
                ("websrv.cloudflare_gate.title", json!("")),
                ("websrv.cloudflare_gate.what_happened", json!("<script>alert(1)</script>\nsecond")),
                ("websrv.cloudflare_gate.error_source", json!("browser")),
            ],
            false,
        );
        assert!(html.contains("Bad Gatew<span") && html.contains("&lt;script&gt;alert(1)&lt;/script&gt;\nsecond") && !html.contains("<script>alert"));
        assert!(html.split("id=\"cf-browser-status\"").nth(1).unwrap().starts_with(" class=\"cf-error-source "));
    }

    #[test]
    fn a_letter_of_the_title_opens_the_sign_in() {
        assert_eq!(title_parts("Bad Gateway"), ("Bad Gatew", "a", "y"));
        assert_eq!(title_parts("I'm a Teapot"), ("I'm a Te", "a", "pot"));
        assert_eq!(title_parts("Größe?!"), ("Größ", "e", "?!"));
        assert_eq!(title_parts("?!"), ("?", "!", ""));
        assert_eq!(title_parts(""), ("", "", ""));
    }
}
