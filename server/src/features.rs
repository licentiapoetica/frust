//! Feature switches set in the admin panel (wiki: Decisions, "Configuration").
//!
//! The site's on/off switches (lists, polls, chat, albums, ...) used to be config.yaml keys. They
//! are site behaviour, so they are now set in the admin panel (dashboard → Settings → Features) and
//! kept in `site_settings` as `feature:<config path>` = `true` / `false`.
//!
//! - **Import, once:** a switch with no row yet gets one on startup, from config.yaml's value when
//!   it has the key, otherwise from the default the code has always used. Nobody's site changes
//!   behaviour on the update.
//! - **Then the panel wins:** the values are laid over the loaded config (also after every
//!   config.yaml reload), so the code keeps asking `cfg.enabled("websrv.halls_enabled")` and gets the
//!   panel's value. A key still in config.yaml is ignored: the log says so on startup, and the
//!   Features block lists it. `f0ckm config-update` leaves it alone (it runs before the server's
//!   first start, without the database, so it can't know whether the value was imported yet).
//! - **Several processes:** a change sends `pg_notify('features')`; each process reloads.
//!
//! `websrv.allow_comment_deletion` is gone: the `comment_delete` permission alone decides now
//! ([`retire_comment_deletion`] carries the old switch over once).
//!
//! Server-level switches stay in config.yaml: `enable_tor_hs`, `private_society` and its gate,
//! `public_nsfw` / `public_untagged`. `enable_cleanup` and the registration applications already
//! have their own panel settings.

use crate::config::Config;
use crate::state::AppState;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

pub struct Feature {
    /// the config path the code reads
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// what a fresh install starts with (config_example.yaml's value before the switch moved)
    pub default: bool,
}

const fn f(key: &'static str, group: &'static str, label: &'static str, description: &'static str, default: bool) -> Feature {
    Feature { key, group, label, description, default }
}

/// The groups, in the order the panel shows them.
pub const GROUPS: [&str; 5] = ["Content", "Uploads", "Comments & social", "Accounts", "Display"];

pub const FEATURES: &[Feature] = &[
    f("websrv.halls_enabled", "Content", "Lists", "The site's curated lists (/lists, /list/<slug>).", false),
    f("websrv.userhalls_enabled", "Content", "User lists", "Members make their own lists of items.", false),
    f("websrv.enable_userhall_image_upload", "Content", "List cover images", "Members upload a cover image for their lists.", false),
    f("websrv.albums_enabled", "Content", "Albums", "Several files uploaded as one post (the Album tab of the upload form).", false),
    f("websrv.enable_item_title", "Content", "Item titles", "A title field on the upload form, shown on the item.", true),
    f("websrv.enable_oc", "Content", "OC marker", "Item managers mark items as original content.", false),
    f("websrv.abyss_enabled", "Content", "Abyss", "/abyss, the endless vertical scroller.", true),
    f(
        "websrv.enable_swf",
        "Content",
        "Flash",
        "Flash (SWF) items play through Ruffle and appear in the scroller (uploads also need the Flash types in allowedMimes).",
        false,
    ),
    f("websrv.enable_archive", "Uploads", "Archive uploads", "Uploads of archives (application/* types in mimes other than swf and pdf).", false),
    f("websrv.enable_youtube_upload", "Uploads", "YouTube items", "A YouTube link becomes an embedded YouTube item instead of a download.", true),
    f(
        "websrv.enable_dynamic_thumbs",
        "Uploads",
        "Bigger thumbnails for popular items",
        "Items with 5 or more favs and comments get a larger thumbnail in the main feed.",
        false,
    ),
    f("main.hide_comments_from_public", "Comments & social", "Hide comments from guests", "Only logged-in visitors see comments.", false),
    f("websrv.allow_fileupload_comments", "Comments & social", "Files in comments", "Comments can have file attachments.", false),
    f("websrv.enable_comment_polls", "Comments & social", "Polls", "Polls in comments.", false),
    f("websrv.enable_danmaku", "Comments & social", "Danmaku", "Comments scrolling over videos.", true),
    f("websrv.enable_global_chat", "Comments & social", "Chat", "The site-wide chat.", false),
    f("websrv.private_messages", "Comments & social", "Direct messages", "Members message each other, end-to-end encrypted.", false),
    f("websrv.enable_user_invites", "Accounts", "Invites", "Eligible members create invite tokens.", true),
    f("websrv.enable_user_api_keys", "Accounts", "API keys", "Members create personal API keys (uploads with X-API-Key, ShareX).", false),
    f("websrv.enable_data_export", "Accounts", "Data export", "Members download their data from the settings.", true),
    f("websrv.enable_profile_description", "Accounts", "Profile descriptions", "Members write a description on their profile.", true),
    f("websrv.user_banner_enabled", "Accounts", "Profile banners", "Members upload a banner for their profile.", true),
    f("websrv.comment_banner_enabled", "Accounts", "Banners on comments", "Members' banners show behind their comments (needs profile banners).", true),
    f("websrv.allow_language_change", "Accounts", "Language choice", "Members and guests pick their own language.", false),
    f("websrv.enable_autoplay", "Display", "Autoplay", "Videos start by themselves, for guests and new accounts (members change it in their settings).", true),
    f("websrv.enable_swiping", "Display", "Swiping", "Swipe between items on touch screens, for guests and new accounts.", true),
    f("websrv.hide_sidebar_default", "Display", "Sidebar closed", "The right sidebar starts closed until a visitor opens it.", true),
];

/// The `site_settings` key of a switch.
pub fn db_key(key: &str) -> String {
    format!("feature:{key}")
}

/// A server's switches (in its AppState).
#[derive(Default)]
pub struct State {
    /// the current values (loaded at startup, changed by the panel or another process)
    values: RwLock<BTreeMap<&'static str, bool>>,
    /// switches config.yaml itself still sets (remembered when it is read: the running config has
    /// the panel's values over it, so it can't tell any more)
    ignored: RwLock<Vec<&'static str>>,
}

impl State {
    fn values(&self) -> BTreeMap<&'static str, bool> {
        self.values.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The value to import for a switch: config.yaml's, or the default when it has none. (An existing
/// config.yaml has every key: `f0ckm config-update` added the example's on each update. A fresh
/// install's has none any more and starts as the example did.)
pub fn import_value(cfg: &Config, ft: &Feature) -> bool {
    match cfg.get(ft.key) {
        Value::Null => ft.default,
        Value::Bool(b) => *b,
        v => crate::config::truthy(v),
    }
}

/// `cfg` with the switches' values laid over it: what the code sees.
pub fn overlay(mut cfg: Config, vals: &BTreeMap<&'static str, bool>) -> Config {
    for (key, on) in vals {
        set_path(&mut cfg.raw, key, Value::Bool(*on));
    }
    cfg
}

fn set_path(root: &mut Value, path: &str, v: Value) {
    let mut cur = root;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        if !cur.is_object() {
            *cur = json!({});
        }
        let map = cur.as_object_mut().expect("an object");
        if parts.peek().is_none() {
            map.insert(p.to_string(), v);
            return;
        }
        cur = map.entry(p.to_string()).or_insert_with(|| json!({}));
    }
}

/// Startup: import the switches without a row, load all of them and lay them over the config.
pub async fn init(st: &AppState) {
    let cfg = st.cfg();
    if let Err(e) = retire_comment_deletion(st, &cfg).await {
        tracing::error!("[FEATURES] carrying over websrv.allow_comment_deletion failed: {e:#}");
    }
    for ft in FEATURES {
        let v = import_value(&cfg, ft);
        // DO NOTHING: another process (or an earlier start) imported it already
        let r = sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING")
            .bind(db_key(ft.key))
            .bind(if v { "true" } else { "false" })
            .execute(&st.db)
            .await;
        match r {
            Ok(done) if done.rows_affected() > 0 => tracing::info!("[FEATURES] {} imported: {}", ft.key, if v { "on" } else { "off" }),
            Ok(_) => {}
            Err(e) => tracing::warn!("[FEATURES] importing {} failed: {e}", ft.key),
        }
    }
    let ignored = ignored_keys(&cfg);
    *st.features.ignored.write().unwrap_or_else(|e| e.into_inner()) = ignored.clone();
    if !ignored.is_empty() {
        tracing::warn!(
            "[FEATURES] config.yaml still sets {} (ignored: they are set in the admin panel under Settings → Features now; delete them from config.yaml)",
            ignored.join(", ")
        );
    }
    reload(st).await;
}

/// Deleting one's own comment needed a switch (`websrv.allow_comment_deletion`, off by default)
/// and the `comment_delete` permission (granted by default). The permission alone decides now.
/// Once: when the switch was off, nobody keeps the permission (roles: no; grants of groups and
/// accounts, which never had an effect, removed), so the site behaves as before; admins grant it
/// per group from then on. Returns whether it ran.
pub async fn retire_comment_deletion(st: &AppState, cfg: &Config) -> anyhow::Result<bool> {
    const OLD: &str = "websrv.allow_comment_deletion";
    let mut tx = st.db.begin().await?;
    // the marker: one process, one time
    let first = sqlx::query("INSERT INTO site_settings (key, value) VALUES ('retired:allow_comment_deletion', 'true') ON CONFLICT (key) DO NOTHING")
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    if !first {
        return Ok(false);
    }
    // the panel's value when this server version had it already, else config.yaml's (default off)
    let saved: Option<String> =
        sqlx::query_scalar("DELETE FROM site_settings WHERE key = $1 RETURNING value").bind(db_key(OLD)).fetch_optional(&mut *tx).await?;
    let was_on = match saved {
        Some(v) => v == "true",
        None => match cfg.get(OLD) {
            Value::Bool(b) => *b,
            Value::Null => false,
            v => crate::config::truthy(v),
        },
    };
    if !was_on {
        let text: Option<String> = sqlx::query_scalar("SELECT value FROM site_settings WHERE key = 'permissions'").fetch_optional(&mut *tx).await?;
        let mut pc = text.map(|t| crate::perms::PermConfig::parse(&t)).unwrap_or_default();
        for role in crate::perms::Role::ALL {
            pc.roles.entry(role.key().to_string()).or_default().insert("comment_delete".into(), false);
        }
        for perms in pc.groups.values_mut() {
            perms.retain(|k, v| !(k == "comment_delete" && *v));
        }
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ('permissions', $1) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(pc.to_json())
            .execute(&mut *tx)
            .await?;
        sqlx::query(r#"UPDATE "user" SET permissions = permissions - 'comment_delete' WHERE permissions->>'comment_delete' = 'true'"#)
            .execute(&mut *tx)
            .await?;
        st.settings.update(|s| s.permissions = pc);
    }
    tx.commit().await?;
    tracing::info!(
        "[FEATURES] websrv.allow_comment_deletion was {}: the comment_delete permission alone decides now{}",
        if was_on { "on" } else { "off" },
        if was_on { "" } else { " (taken from every role, group and account, as before)" }
    );
    Ok(true)
}

/// Reads the values again (a change in the panel, here or in another process) and applies them.
pub async fn reload(st: &AppState) {
    let rows: Vec<(String, String)> = match sqlx::query_as("SELECT key, value FROM site_settings WHERE key LIKE 'feature:%'").fetch_all(&st.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[FEATURES] loading failed, keeping the current values: {e}");
            return;
        }
    };
    {
        let mut v = st.features.values.write().unwrap_or_else(|e| e.into_inner());
        for ft in FEATURES {
            if let Some((_, val)) = rows.iter().find(|(k, _)| *k == db_key(ft.key)) {
                v.insert(ft.key, val == "true");
            }
        }
    }
    apply(st).await;
}

/// Lays the current values over the running config, and derives what depends on it.
pub async fn apply(st: &AppState) {
    let cfg = overlay((*st.cfg()).clone(), &st.features.values());
    st.cfg.store(Arc::new(cfg));
    crate::settings::load_from_db(st).await;
}

/// A config.yaml that was just (re)loaded, with the panel's values over it.
pub fn over(st: &AppState, cfg: Config) -> Config {
    *st.features.ignored.write().unwrap_or_else(|e| e.into_inner()) = ignored_keys(&cfg);
    overlay(cfg, &st.features.values())
}

/// Switches config.yaml still sets (from before they moved to the panel).
pub fn ignored_keys(file: &Config) -> Vec<&'static str> {
    FEATURES.iter().filter(|f| !file.get(f.key).is_null()).map(|f| f.key).collect()
}

/// Sets switches (only known keys), tells the other processes, and applies them here.
pub async fn save(st: &AppState, changes: &[(&'static str, bool)]) -> anyhow::Result<()> {
    let mut tx = st.db.begin().await?;
    for (key, on) in changes {
        sqlx::query("INSERT INTO site_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(db_key(key))
            .bind(if *on { "true" } else { "false" })
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("SELECT pg_notify('features', '')").execute(&mut *tx).await?;
    tx.commit().await?;
    {
        let mut v = st.features.values.write().unwrap_or_else(|e| e.into_inner());
        for (key, on) in changes {
            v.insert(key, *on);
        }
    }
    apply(st).await;
    Ok(())
}

/// Whether a switch is on now.
pub fn is_on(st: &AppState, key: &str) -> bool {
    let v = st.features.values.read().unwrap_or_else(|e| e.into_inner());
    v.get(key).copied().or_else(|| find(key).map(|f| f.default)).unwrap_or(false)
}

/// The switch with this config path.
pub fn find(key: &str) -> Option<&'static Feature> {
    FEATURES.iter().find(|f| f.key == key)
}

/// The Features block's data: groups of switches with their state.
pub fn panel(st: &AppState) -> Value {
    let vals = st.features.values();
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|g| {
            let items: Vec<Value> = FEATURES
                .iter()
                .filter(|f| f.group == *g)
                .map(|f| {
                    let on = vals.get(f.key).copied().unwrap_or(f.default);
                    json!({ "key": f.key, "label": f.label, "description": f.description, "on": on, "default": f.default, "changed": on != f.default })
                })
                .collect();
            json!({ "name": g, "features": items })
        })
        .collect();
    let ignored = st.features.ignored.read().unwrap_or_else(|e| e.into_inner()).clone();
    let changed = FEATURES.iter().filter(|f| vals.get(f.key).copied().unwrap_or(f.default) != f.default).count();
    json!({ "groups": groups, "ignored": ignored, "changed": changed })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(yaml: &str) -> Config {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let raw: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        Config { raw: serde_json::to_value(raw).unwrap(), paths: crate::config::resolve_paths(&root), base: root }
    }

    #[test]
    fn every_switch_is_in_a_group_once() {
        let mut seen = std::collections::HashSet::new();
        for f in FEATURES {
            assert!(GROUPS.contains(&f.group), "{}", f.key);
            assert!(seen.insert(f.key), "{} twice", f.key);
            assert!(!f.description.is_empty());
        }
        assert_eq!(FEATURES.len(), 27);
    }

    /// The import takes config.yaml's value (true/false, or truthy for anything else); no key:
    /// the default, which is what config_example.yaml had.
    #[test]
    fn import_keeps_what_the_site_had() {
        let c = cfg("websrv:\n  halls_enabled: false\n  enable_comment_polls: true\n  enable_swf: 1\n  albums_enabled: \"yes\"\n");
        let v = |k: &str| import_value(&c, find(k).unwrap());
        assert!(!v("websrv.halls_enabled"));
        assert!(v("websrv.enable_comment_polls"));
        assert!(v("websrv.enable_swf"));
        assert!(v("websrv.albums_enabled"));
        assert!(!v("websrv.userhalls_enabled"), "no key: off, as the example had it");
        assert!(v("websrv.enable_danmaku"), "no key: on, as the example had it");
        assert_eq!(ignored_keys(&c), ["websrv.halls_enabled", "websrv.albums_enabled", "websrv.enable_swf", "websrv.enable_comment_polls"]);
    }

    /// The panel's values win over config.yaml, also for keys config.yaml doesn't have.
    #[test]
    fn overlay_wins() {
        let c = cfg("websrv:\n  halls_enabled: true\n  port: 1\n");
        let vals: BTreeMap<&'static str, bool> = [("websrv.halls_enabled", false), ("main.hide_comments_from_public", true)].into_iter().collect();
        let o = overlay(c, &vals);
        assert!(!o.enabled("websrv.halls_enabled") && o.is_false("websrv.halls_enabled"));
        assert!(o.truthy("main.hide_comments_from_public"));
        assert_eq!(o.get("websrv.port"), &json!(1), "the rest stays");
    }
}
