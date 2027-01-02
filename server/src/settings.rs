//! Live site settings (port of src/inc/settings.mjs).
//!
//! Values stored in `site_settings` are held in memory (loaded at boot, changed from the admin
//! panel); the rest are read from config.yaml on every call so a config reload applies.

use crate::config::{Config, as_int, truthy};
use crate::session::Session;
use parking_lot::RwLock;
use serde_json::{Map, Value, json};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct SiteSettings {
    pub manual_approval: bool,
    pub min_tags: i64,
    pub registration_open: bool,
    /// Registration is closed: guests may apply with a message instead of an invite token (admin
    /// panel, else `websrv.registration_applications`), see routes/register.rs
    pub registration_applications: bool,
    /// Applications need an email address (admin panel, else `websrv.registration_applications_require_email`)
    pub applications_require_email: bool,
    pub trusted_uploads: i64,
    /// Upload size limit in bytes (admin panel → Uploads), 0: `main.maxfilesize`
    pub max_file_size: i64,
    /// Factor on the upload limit for big uploads (the `upload_large` permission; admin panel →
    /// Uploads), 0: `main.adminmultiplier`
    pub upload_multiplier: f64,
    /// Permission defaults per role and the groups' permissions (admin panel → Permissions)
    pub permissions: crate::perms::PermConfig,
    pub bypass_duplicate_check: bool,
    pub protect_files: bool,
    pub private_messages: bool,
    pub dm_attachments: bool,
    pub dm_unencrypted: bool,
    pub default_layout: String,
    pub enable_pdf: bool,
    pub enable_cleanup: bool,
    pub cleanup_start_date: String,
    pub cleanup_end_date: String,
    pub cleanup_include_engaged: bool,
    pub nsfp_ids: Vec<i64>,
    pub brand_image_url: String,
    /// Navbar text next to the brand image (or alone); admin panel, else `websrv.custom_navbar_brand_text`
    pub brand_text: String,
    /// Favicon URL; admin panel upload, else `websrv.custom_favicon` (empty: the built-in one)
    pub favicon_url: String,
    /// w0bm frontend: glitch effect (`data-glitch`) on the navbar brand text / image
    pub brand_glitch_text: bool,
    pub brand_glitch_image: bool,
    /// Navbar brand text case: "" (the frontend's own), "upper" or "lower"
    pub brand_case: String,
    /// Navbar brand text font: a font file of crate::fonts (its family), "" for the frontend's own
    pub brand_font: String,
    /// Navbar brand text weight (one of the brand font family's weights, see crate::fonts), 0 = the
    /// frontend's own
    pub brand_weight: i64,
    /// Navbar brand text size in percent of the frontend's own (see [`BRAND_SIZES`]), 0 = 100
    pub brand_size: i64,
    /// The f0ckyou frontend's own brand (admin panel → f0ckYou brand), apart from the site's:
    /// its text (a part in *asterisks* is bold; empty: "f0ck*You*"), its picture, its finger mark,
    /// font, weight and size like the site brand's; `fy_brand_site`: the site's brand instead
    pub fy_brand_text: String,
    pub fy_brand_image_url: String,
    pub fy_brand_mark: bool,
    pub fy_brand_site: bool,
    pub fy_brand_font: String,
    pub fy_brand_weight: i64,
    pub fy_brand_size: i64,
    pub motd: String,
    /// Maintenance mode and its page (admin panel → Maintenance), see crate::maintenance
    pub maintenance: crate::maintenance::Maintenance,
    /// Scraper guard (admin panel → Scrapers); `None`: config.yaml's, see crate::scraper_guard
    pub scraper_guard: Option<crate::scraper_guard::GuardConfig>,
    pub about_text: String,
    pub rules_text: String,
    pub terms_text: String,
    /// When each of them was last changed (page name -> RFC 3339, crate::page_vars)
    pub text_edited: std::collections::BTreeMap<String, String>,
    /// Audit log entries older than this many days are deleted (admin panel → audit log), 0 = kept forever
    pub audit_retention_days: i64,
}

pub struct Settings {
    inner: RwLock<SiteSettings>,
}

impl Settings {
    pub fn new(cfg: &Config) -> Settings {
        let brand = config_brand_image(cfg);
        Settings {
            inner: RwLock::new(SiteSettings {
                manual_approval: false,
                min_tags: 0,
                registration_open: false,
                registration_applications: cfg.truthy("websrv.registration_applications"),
                applications_require_email: cfg.truthy("websrv.registration_applications_require_email"),
                trusted_uploads: 0,
                max_file_size: 0,
                upload_multiplier: 0.0,
                permissions: Default::default(),
                bypass_duplicate_check: false,
                protect_files: false,
                private_messages: true,
                dm_attachments: false,
                dm_unencrypted: false,
                default_layout: "modern".into(),
                enable_pdf: false,
                enable_cleanup: false,
                cleanup_start_date: String::new(),
                cleanup_end_date: String::new(),
                cleanup_include_engaged: false,
                nsfp_ids: cfg.nsfp(),
                brand_image_url: brand,
                brand_text: cfg.str_or("websrv.custom_navbar_brand_text", "").to_string(),
                favicon_url: cfg.str_or("websrv.custom_favicon", "").to_string(),
                brand_glitch_text: true,
                brand_glitch_image: true,
                brand_case: String::new(),
                brand_size: 0,
                brand_font: String::new(),
                brand_weight: 0,
                fy_brand_text: String::new(),
                fy_brand_image_url: String::new(),
                fy_brand_mark: true,
                fy_brand_site: false,
                fy_brand_font: String::new(),
                fy_brand_weight: 0,
                fy_brand_size: 0,
                motd: String::new(),
                maintenance: Default::default(),
                scraper_guard: None,
                about_text: String::new(),
                rules_text: String::new(),
                terms_text: String::new(),
                text_edited: Default::default(),
                audit_retention_days: 0,
            }),
        }
    }

    pub fn get(&self) -> SiteSettings {
        self.inner.read().clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut SiteSettings)) {
        f(&mut self.inner.write());
    }

    pub fn manual_approval(&self) -> bool {
        self.inner.read().manual_approval
    }
    pub fn min_tags(&self) -> i64 {
        self.inner.read().min_tags
    }
    pub fn trusted_uploads(&self) -> i64 {
        self.inner.read().trusted_uploads
    }
    /// Upload size limit in bytes before the multiplier: admin panel, else `main.maxfilesize`,
    /// else 150 MiB.
    pub fn max_file_size(&self, cfg: &Config) -> f64 {
        let set = self.inner.read().max_file_size;
        if set > 0 {
            return set as f64;
        }
        config_max_file_size(cfg)
    }
    /// Factor for big uploads: admin panel, else `main.adminmultiplier`, else 1 (never below 1).
    pub fn upload_multiplier(&self, cfg: &Config) -> f64 {
        let set = self.inner.read().upload_multiplier;
        if set > 0.0 {
            return set.max(1.0);
        }
        config_upload_multiplier(cfg)
    }
    /// Upload size limit in bytes; `large`: with the multiplier (the `upload_large` permission).
    pub fn upload_limit(&self, cfg: &Config, large: bool) -> f64 {
        let max = self.max_file_size(cfg);
        if large { (max * self.upload_multiplier(cfg)).floor() } else { max.floor() }
    }
    pub fn permissions(&self) -> crate::perms::PermConfig {
        self.inner.read().permissions.clone()
    }
    pub fn bypass_duplicate_check(&self) -> bool {
        self.inner.read().bypass_duplicate_check
    }
    pub fn protect_files(&self) -> bool {
        self.inner.read().protect_files
    }
    /// Which rules and terms these are: in the `tos_read` cookie of who has read them, so a changed text
    /// is read again (snippets/tos-consent.html).
    pub fn tos_version(&self) -> String {
        let s = self.inner.read();
        crate::util::sha256(&format!("{}\0{}", s.rules_text.trim(), s.terms_text.trim()))[..16].to_string()
    }

    pub fn private_messages(&self) -> bool {
        self.inner.read().private_messages
    }
    pub fn dm_attachments(&self) -> bool {
        self.inner.read().dm_attachments
    }
    pub fn dm_unencrypted(&self) -> bool {
        self.inner.read().dm_unencrypted
    }
    pub fn default_layout(&self) -> String {
        self.inner.read().default_layout.clone()
    }
    pub fn enable_pdf(&self) -> bool {
        self.inner.read().enable_pdf
    }
    pub fn nsfp_ids(&self) -> Vec<i64> {
        self.inner.read().nsfp_ids.clone()
    }
    pub fn brand_image_url(&self) -> String {
        self.inner.read().brand_image_url.clone()
    }
    pub fn brand_text(&self) -> String {
        self.inner.read().brand_text.clone()
    }
    pub fn favicon_url(&self) -> String {
        self.inner.read().favicon_url.clone()
    }
    pub fn motd(&self) -> String {
        self.inner.read().motd.clone()
    }
    pub fn audit_retention_days(&self) -> i64 {
        self.inner.read().audit_retention_days
    }
    pub fn scraper_guard(&self) -> Option<crate::scraper_guard::GuardConfig> {
        self.inner.read().scraper_guard.clone()
    }
    pub fn maintenance_on(&self) -> bool {
        self.inner.read().maintenance.enabled
    }
    /// The maintenance setup while maintenance mode is on.
    pub fn maintenance_if_on(&self) -> Option<crate::maintenance::Maintenance> {
        let s = self.inner.read();
        s.maintenance.enabled.then(|| s.maintenance.clone())
    }

    pub fn set_min_tags(&self, v: &Value) {
        self.inner.write().min_tags = as_int(v).unwrap_or(0).max(0);
    }
    pub fn set_trusted_uploads(&self, v: &Value) {
        self.inner.write().trusted_uploads = as_int(v).unwrap_or(0).max(0);
    }
    pub fn set_default_layout(&self, v: &str) {
        self.inner.write().default_layout = if v == "legacy" { "legacy".into() } else { "modern".into() };
    }
    pub fn set_nsfp_ids(&self, ids: &[i64]) {
        self.inner.write().nsfp_ids = ids.iter().copied().filter(|n| *n > 0).collect();
    }

    pub fn enable_cleanup(&self, cfg: &Config) -> bool {
        if cfg.is_false("websrv.enable_cleanup") {
            return false;
        }
        self.inner.read().enable_cleanup
    }

    /// The dashboard's Registration switch (`registration_open`). config.yaml's
    /// `websrv.open_registration` / `open_registration_web_toggle` are gone (site_config::
    /// retire_registration_toggle carried them over once).
    pub fn registration_open(&self, _cfg: &Config) -> bool {
        self.inner.read().registration_open
    }

    /// Guests can apply for an account: only while registration is closed.
    pub fn registration_applications(&self, cfg: &Config) -> bool {
        !self.registration_open(cfg) && self.inner.read().registration_applications
    }

    pub fn applications_require_email(&self) -> bool {
        self.inner.read().applications_require_email
    }
}

/// Longest audit log retention the admin can set, in days (100 years)
pub const AUDIT_RETENTION_MAX: i64 = 36_500;

// ── Config-based settings ─────────────────────────────────────────────────────

/// `main.maxfilesize`, or 150 MiB when it is missing or not positive.
pub fn config_max_file_size(cfg: &Config) -> f64 {
    cfg.f64("main.maxfilesize").filter(|m| *m > 0.0).unwrap_or(150.0 * 1024.0 * 1024.0)
}

/// `main.adminmultiplier`, or 1 when it is missing or below 1.
pub fn config_upload_multiplier(cfg: &Config) -> f64 {
    cfg.f64("main.adminmultiplier").filter(|m| *m >= 1.0).unwrap_or(1.0)
}

pub fn shitpost_mode(cfg: &Config) -> bool {
    cfg.truthy("websrv.shitpost_mode")
}

pub fn enable_expiring_uploads(cfg: &Config) -> bool {
    !(cfg.is_false("enable_expiring_uploads") || cfg.is_false("websrv.enable_expiring_uploads"))
}

/// Site settings → Uploads → Unlisted and private uploads.
pub fn private_uploads(cfg: &Config) -> bool {
    !cfg.is_false("enable_private_uploads")
}

/// Site settings → Uploads → Members choose visibility: members pick each upload's visibility and
/// keep their own default. Only while there are unlisted and private uploads at all; otherwise the
/// choice would be offered and saved, and every upload would ignore it.
/// (`websrv.allow_user_upload_visibility` was taken over once, crate::site_config::ALIASES.)
pub fn user_upload_visibility(cfg: &Config) -> bool {
    private_uploads(cfg) && !cfg.is_false("allow_user_upload_visibility")
}

/// May `session` pick its uploads' visibility (on the upload page, through the API) and keep its own
/// default: admins always (like changing an item's visibility afterwards), members while
/// [`user_upload_visibility`].
pub fn may_choose_upload_visibility(cfg: &Config, session: Option<&crate::session::Session>) -> bool {
    session.is_some_and(|s| s.admin) || user_upload_visibility(cfg)
}

/// Site settings → Uploads → Default visibility (0 public, 1 unlisted, 2 private).
pub fn default_upload_visibility(cfg: &Config) -> i64 {
    cfg.int("default_upload_visibility").filter(|v| (0..=2).contains(v)).unwrap_or(0)
}

/// Site settings → Media types (`websrv.enable_item_slugs` was taken over once).
pub fn enable_item_slugs(cfg: &Config) -> bool {
    !cfg.is_false("enable_item_slugs")
}

/// Admin panel → Site settings → Guests (config.yaml's other spellings were taken over once,
/// site_config::ALIASES).
pub fn enable_anonymous_access(cfg: &Config) -> bool {
    !cfg.is_false("enable_anonymous_access")
}

pub fn registration_require_mail_andor_token(cfg: &Config) -> bool {
    cfg.truthy("websrv.open_registration_require_mail_andor_token")
}

pub fn log_user_ips(cfg: &Config) -> bool {
    cfg.truthy("websrv.log_user_ips")
}

/// Stored addresses are hashed unless config.yaml says `hash_user_ips: false`.
pub fn hash_user_ips(cfg: &Config) -> bool {
    !cfg.is_false("websrv.hash_user_ips")
}

pub fn hw_fingerprint_enabled(cfg: &Config) -> bool {
    cfg.get("websrv.anon_hw_fingerprint") == &Value::Bool(true)
}

pub fn dm_attachment_expiry_days(cfg: &Config) -> i64 {
    match cfg.int("websrv.dm_attachment_expiry_days") {
        Some(v) if v > 0 => v,
        _ => 90,
    }
}

/// The built-in default of one `anonymous_permissions` key (a yes/no one).
pub fn default_anon_permission(key: &str) -> Option<bool> {
    default_anon_permissions().get(key).and_then(Value::as_bool)
}

fn default_anon_permissions() -> Map<String, Value> {
    match json!({
        "upload": false,
        "comment": true,
        "comment_attachments": false,
        "comment_vote": true,
        "poll_vote": true,
        "tag": true,
        "tag_vote": true,
        "favorite": true,
        "rate_item": false,
        "filter": true,
        "exclude_tags": true,
        "chan": false,
        "anonymize_users": true,
        "allowed_modes": ["sfw", "nsfw", "untagged", "all", "nsfl"],
        "allowed_mimes": ["image", "video", "audio", "flash", "pdf"]
    }) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

pub fn anon_permissions(cfg: &Config) -> Map<String, Value> {
    let mut perms = default_anon_permissions();
    let from_cfg = match cfg.get("anonymous_permissions") {
        Value::Object(m) => Some(m),
        _ => cfg.get("websrv.anonymous_permissions").as_object(),
    };
    if let Some(m) = from_cfg {
        for (k, v) in m {
            perms.insert(k.clone(), v.clone());
        }
    }
    perms
}

/// The themes f0ckm.css defines (`html[theme="name"]`), in the order they first appear. Read again
/// when the file changes.
pub fn css_themes(cfg: &Config) -> Arc<Vec<String>> {
    type Read = (std::path::PathBuf, Option<std::time::SystemTime>, Arc<Vec<String>>);
    static LAST: parking_lot::Mutex<Option<Read>> = parking_lot::Mutex::new(None);
    let path = cfg.base.join("public/s/css/f0ckm.css");
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut last = LAST.lock();
    if let Some((_, _, themes)) = last.as_ref().filter(|(p, m, _)| *p == path && *m == mtime) {
        return themes.clone();
    }
    let css = std::fs::read_to_string(&path).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for part in css.split("html[theme=").skip(1) {
        let name: String = part.trim_start_matches(['"', '\'']).chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    let themes = Arc::new(out);
    *last = Some((path, mtime, themes.clone()));
    themes
}

/// The themes visitors may pick (Site settings → Appearance): `websrv.themes`, or only the default
/// theme when that lists none; the default theme is always among them. One that was picked and has
/// been removed since isn't.
pub fn site_themes(cfg: &Config) -> Vec<String> {
    let default = cfg.str_or("websrv.theme", "amoled").to_string();
    let mut list = cfg.str_list("websrv.themes").unwrap_or_default();
    let there = css_themes(cfg);
    if !there.is_empty() {
        list.retain(|t| there.contains(t));
    }
    if !list.contains(&default) {
        list.insert(0, default);
    }
    list
}

/// Hide names from anonymous accounts (Site settings → Guests).
pub fn anon_anonymize(cfg: &Config) -> bool {
    anon_permissions(cfg).get("anonymize_users").map(truthy).unwrap_or(false)
}

pub fn is_anonymize_session(cfg: &Config, session: Option<&Session>) -> bool {
    match session {
        Some(s) if !s.user.is_empty() => {
            if s.is_anonymous_user() {
                anon_anonymize(cfg)
            } else {
                false
            }
        }
        _ => cfg.truthy("main.guest_anonymize"),
    }
}

pub fn can_anon_do(cfg: &Config, action: &str) -> bool {
    if !enable_anonymous_access(cfg) {
        return false;
    }
    let perms = anon_permissions(cfg);
    if matches!(action, "exclude_tags" | "exclude_tag" | "tag_exclude") {
        return perms.get("exclude_tags").map(truthy).unwrap_or(true);
    }
    match perms.get(action) {
        Some(v) => truthy(v),
        None => default_anon_permissions().get(action).map(truthy).unwrap_or(false),
    }
}

fn lower_list(v: Option<&Value>) -> Option<Vec<String>> {
    v.and_then(Value::as_array).map(|a| {
        a.iter()
            .map(|x| match x {
                Value::String(s) => s.to_lowercase(),
                other => other.to_string().to_lowercase(),
            })
            .collect()
    })
}

pub fn anon_allowed_modes(cfg: &Config) -> Vec<String> {
    lower_list(anon_permissions(cfg).get("allowed_modes")).unwrap_or_else(|| ["sfw", "nsfw", "untagged", "all", "nsfl"].map(String::from).to_vec())
}

pub fn anon_allowed_mimes(cfg: &Config) -> Vec<String> {
    lower_list(anon_permissions(cfg).get("allowed_mimes")).unwrap_or_else(|| ["image", "video", "audio", "flash", "pdf"].map(String::from).to_vec())
}

pub const MODE_NAMES: [&str; 5] = ["sfw", "nsfw", "untagged", "all", "nsfl"];

pub fn can_anon_mode(cfg: &Config, mode: i64) -> bool {
    if !can_anon_do(cfg, "filter") {
        return false;
    }
    let name = MODE_NAMES.get(mode as usize).copied().unwrap_or("");
    anon_allowed_modes(cfg).iter().any(|m| m == name)
}

pub fn can_anon_mime(cfg: &Config, mime: &str) -> bool {
    if !can_anon_do(cfg, "filter") {
        return false;
    }
    let mime = mime.to_lowercase();
    anon_allowed_mimes(cfg).contains(&mime)
}

/// No account at all: no session, or one without a user.
pub fn is_guest_session(session: Option<&Session>) -> bool {
    session.map(|s| s.user.is_empty()).unwrap_or(true)
}

/// May guests (no account) filter the lists by media type? Yes unless
/// `anonymous_permissions.filter` is off. `enable_anonymous_access` doesn't take it away: that is
/// about anonymous accounts, and guests browse the site either way.
pub fn can_guest_filter(cfg: &Config) -> bool {
    anon_permissions(cfg).get("filter").map(truthy).unwrap_or(true)
}

/// May this visitor filter the lists by media type (the `mime` cookie)? Guests by
/// [`can_guest_filter`], anonymous accounts by their `filter` permission, everyone else always.
pub fn can_filter_mime(cfg: &Config, session: Option<&Session>) -> bool {
    if is_guest_session(session) {
        can_guest_filter(cfg)
    } else if is_anon_session(session) {
        can_anon_do(cfg, "filter")
    } else {
        true
    }
}

/// The media types this visitor may filter by: all of them with an account, guests and anonymous
/// accounts `anonymous_permissions.allowed_mimes`, nothing when they may not filter. For the type
/// filters of the frontends (`filter_mimes` in the templates), so they match `resolve_mime_sql`.
pub fn filter_mimes(cfg: &Config, session: Option<&Session>) -> Vec<String> {
    if !can_filter_mime(cfg, session) {
        return vec![];
    }
    if is_anon_session(session) { anon_allowed_mimes(cfg) } else { ["image", "video", "audio", "flash", "pdf"].map(String::from).to_vec() }
}

/// No session, or an anonymous one.
pub fn is_anon_session(session: Option<&Session>) -> bool {
    match session {
        None => true,
        Some(s) if s.user.is_empty() => true,
        Some(s) => s.is_anonymous_user(),
    }
}

/// Onara viewer preference: cookie, then session, then config default.
pub fn is_onara_enabled_for(cfg: &Config, cookies: &std::collections::HashMap<String, String>, session: Option<&Session>, force_on: bool) -> bool {
    if force_on {
        return true;
    }
    if let Some(raw) = cookies.get("f0ck_onara").or_else(|| cookies.get("onara")) {
        return raw == "1" || raw == "true";
    }
    if let Some(v) = session.and_then(|s| s.onara) {
        return v;
    }
    let c = if cfg.get("onara").is_null() { cfg.get("websrv.onara") } else { cfg.get("onara") };
    c == &Value::Bool(true)
}

/// The name `items.username` holds for this session's uploads.
pub fn session_owner_name(session: Option<&Session>) -> Option<String> {
    let s = session?;
    if s.is_anon {
        return s.anon_login.clone().or_else(|| Some(s.login.clone()).filter(|l| !l.is_empty()));
    }
    Some(s.user.clone()).filter(|u| !u.is_empty())
}

/// 4chan viewer & rehost access (the `chan` permission, crate::perms).
pub fn can_use_chan(st: &crate::state::AppState, session: Option<&Session>) -> bool {
    crate::perms::can(st, session, crate::perms::P::Chan)
}

pub fn check_anon_permission(cfg: &Config, session: Option<&Session>, action: &str) -> bool {
    if !is_anon_session(session) {
        return true;
    }
    can_anon_do(cfg, action)
}

/// Load the DB-backed settings at boot.
pub async fn load_from_db(st: &crate::state::AppState) {
    if let Err(e) = crate::page_vars::times_from_audit_log(&st.db).await {
        tracing::warn!("[BOOT] last edits of the text pages: {e}");
    }
    let rows = match crate::sql!("SELECT key, value FROM site_settings").fetch_all(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[BOOT] site_settings fetch failed: {e}");
            return;
        }
    };
    use crate::db::RowExt;
    let cfg = st.cfg();
    st.settings.update(|s| {
        // Static (config.yaml) settings
        s.enable_pdf = cfg.truthy("enable_pdf");
        s.enable_cleanup = cfg.truthy("websrv.enable_cleanup");
        s.bypass_duplicate_check = cfg.get("websrv.bypass_duplicate_check") == &Value::Bool(true);
        // A private society's files are as closed as its pages: thumbnails can be counted by number
        s.protect_files = cfg.get("websrv.protect_files") == &Value::Bool(true) || cfg.truthy("websrv.private_society");
        s.nsfp_ids = cfg.nsfp();
        s.brand_image_url = config_brand_image(&cfg);
        s.brand_text = cfg.str_or("websrv.custom_navbar_brand_text", "").to_string();
        s.favicon_url = cfg.str_or("websrv.custom_favicon", "").to_string();
        s.brand_case = String::new();
        s.brand_font = String::new();
        s.brand_weight = 0;
        s.brand_size = 0;
        s.registration_applications = cfg.truthy("websrv.registration_applications");
        s.applications_require_email = cfg.truthy("websrv.registration_applications_require_email");
        s.private_messages = cfg.enabled("websrv.private_messages");
        s.dm_attachments = cfg.enabled("websrv.dm_attachments");
        s.dm_unencrypted = cfg.truthy("websrv.dm_unencrypted");
        if let Some(l) = cfg.str("websrv.default_layout").filter(|l| !l.is_empty()) {
            s.default_layout = if l == "legacy" { "legacy".into() } else { "modern".into() };
        }

        // DB-backed settings
        for r in &rows {
            let key = r.string("key");
            let val = r.string("value");
            let b = val == "true";
            match key.as_str() {
                "motd" => s.motd = val,
                "maintenance" => s.maintenance = crate::maintenance::parse(&val),
                "scraper_guard" => s.scraper_guard = crate::scraper_guard::parse(&val),
                "manual_approval" => s.manual_approval = b,
                "min_tags" => s.min_tags = as_int(&Value::String(val)).unwrap_or(0).max(0),
                "registration_open" => s.registration_open = b,
                "registration_applications" => s.registration_applications = b,
                "applications_require_email" => s.applications_require_email = b,
                "trusted_uploads" => s.trusted_uploads = as_int(&Value::String(val)).unwrap_or(0).max(0),
                "audit_retention_days" => s.audit_retention_days = val.trim().parse::<i64>().unwrap_or(0).clamp(0, AUDIT_RETENTION_MAX),
                "max_file_size" => s.max_file_size = val.trim().parse::<i64>().unwrap_or(0).max(0),
                "upload_multiplier" => s.upload_multiplier = val.trim().parse::<f64>().ok().filter(|m| m.is_finite() && *m >= 1.0).unwrap_or(0.0),
                "permissions" => s.permissions = crate::perms::PermConfig::parse(&val),
                "enable_cleanup" => s.enable_cleanup = b,
                "cleanup_start_date" => s.cleanup_start_date = val,
                "cleanup_end_date" => s.cleanup_end_date = val,
                "cleanup_include_engaged" => s.cleanup_include_engaged = b,
                "brand_image_url" => s.brand_image_url = val,
                "brand_text" => s.brand_text = val,
                "brand_glitch_text" => s.brand_glitch_text = b,
                "brand_glitch_image" => s.brand_glitch_image = b,
                "brand_case" => s.brand_case = brand_case(&val).to_string(),
                "brand_font" => s.brand_font = val,
                "brand_weight" => s.brand_weight = brand_weight(&val),
                "brand_size" => s.brand_size = brand_size(&val),
                "fy_brand_text" => s.fy_brand_text = val,
                "fy_brand_image_url" => s.fy_brand_image_url = val,
                "fy_brand_mark" => s.fy_brand_mark = b,
                "fy_brand_site" => s.fy_brand_site = b,
                "fy_brand_font" => s.fy_brand_font = val,
                "fy_brand_weight" => s.fy_brand_weight = brand_weight(&val),
                "fy_brand_size" => s.fy_brand_size = brand_size(&val),
                // No row (or an empty one) keeps the config favicon
                "favicon_url" if !val.is_empty() => s.favicon_url = val,
                "about_text" => s.about_text = val,
                "rules_text" => s.rules_text = val,
                "terms_text" => s.terms_text = val,
                "about_text_edited" | "rules_text_edited" | "terms_text_edited" => {
                    s.text_edited.insert(key.trim_end_matches("_text_edited").to_string(), val);
                }
                "nsfp" => {
                    if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&val) {
                        s.nsfp_ids = a.iter().filter_map(as_int).filter(|n| *n > 0).collect();
                    }
                }
                _ => {}
            }
        }
    });
}

/// Navbar brand text sizes (percent of the frontend's own size) besides 100.
pub const BRAND_SIZES: [i64; 12] = [50, 60, 70, 80, 90, 110, 120, 130, 140, 150, 175, 200];

/// A stored or posted navbar brand size, anything else as 0 (100 %, the frontend's own).
pub fn brand_size(v: &str) -> i64 {
    v.trim().parse().ok().filter(|n| BRAND_SIZES.contains(n)).unwrap_or(0)
}

/// A stored or posted navbar brand weight (a CSS weight, 100–900 in hundreds), anything else as 0
/// (the frontend's own). Whether the brand font has it is checked where it is used.
pub fn brand_weight(v: &str) -> i64 {
    v.trim().parse::<u16>().ok().filter(|w| crate::fonts::WEIGHTS.contains(w)).map(i64::from).unwrap_or(0)
}

/// A stored navbar brand case, unknown values as "" (the frontend's own).
pub fn brand_case(v: &str) -> &'static str {
    match v {
        "upper" => "upper",
        "lower" => "lower",
        _ => "",
    }
}

/// `websrv.custom_brand_image`: a string or a list (first entry wins).
fn config_brand_image(cfg: &Config) -> String {
    match cfg.get("websrv.custom_brand_image") {
        Value::Array(a) => a.first().and_then(Value::as_str).unwrap_or("").to_string(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// Drop one site setting (the config value applies again after the next load).
pub async fn remove(st: &crate::state::AppState, key: &str) -> anyhow::Result<()> {
    crate::sql!("DELETE FROM site_settings WHERE key = ", key).execute(&st.db).await?;
    Ok(())
}

/// Persist one site setting.
pub async fn save(st: &crate::state::AppState, key: &str, value: &str) -> anyhow::Result<()> {
    crate::sql!("INSERT INTO site_settings (key, value) VALUES (", key, ", ", value, ") ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .execute(&st.db)
        .await?;
    Ok(())
}
