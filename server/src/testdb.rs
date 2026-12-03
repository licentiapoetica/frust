//! Tests against a real Postgres (wiki: Decisions, "Tests with a database").
//!
//! `F0CKM_TEST_DATABASE_URL` names a Postgres server and a user that may create databases, e.g.
//! `postgres://f0ckm:f0ckm@localhost:5454/postgres` (the development Postgres) or the CI container.
//! Every test gets its own throwaway database `f0ckm_test_<time>_<random>`: built from
//! `migrations/f0ckm_schema.sql`, seeded like a fresh install, filled with the edge-case data set
//! (`server/tests/data/edge/*.sql`, in name order) and dropped by [`TestDb::finish`]. Databases a
//! failed test left behind are dropped by the next run once they are an hour old. No other
//! database on that server is touched.
//!
//! Without the variable these tests pass without doing anything (a note on stderr), so
//! `cargo test` works offline.
//!
//! ```ignore
//! let Some(t) = crate::testdb::open(|_| {}).await else { return };
//! let page = t.get("/2", None).await;
//! t.finish().await;
//! ```

use crate::state::AppState;
use axum::extract::{ConnectInfo, State};
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

pub const ENV: &str = "F0CKM_TEST_DATABASE_URL";
const PREFIX: &str = "f0ckm_test_";

pub struct TestDb {
    pub st: AppState,
    admin: PgPool,
    name: String,
}

/// A response as text.
pub struct Page {
    pub status: u16,
    pub location: Option<String>,
    pub body: String,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// A fresh database with the edge-case data set, and the app on top of it. `config` edits the
/// config (`config_example.yaml`) before the app starts, e.g. to switch slugs off.
pub async fn open(config: impl FnOnce(&mut Value)) -> Option<TestDb> {
    let Ok(url) = std::env::var(ENV) else {
        eprintln!("[testdb] {ENV} not set: database test skipped");
        return None;
    };
    let base = PgConnectOptions::from_str(&url).unwrap_or_else(|e| panic!("{ENV}: {e}")).disable_statement_logging();
    let admin = PgPoolOptions::new().max_connections(2).connect_with(base.clone()).await.unwrap_or_else(|e| panic!("{ENV}: cannot connect: {e}"));
    drop_stale(&admin).await;

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let name = format!("{PREFIX}{now}_{}", crate::util::random_hex(6));
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&admin).await.unwrap_or_else(|e| panic!("create {name}: {e}"));
    let db = PgPoolOptions::new().max_connections(8).connect_with(base.database(&name)).await.unwrap_or_else(|e| panic!("connect {name}: {e}"));

    let root = root();
    let schema = std::fs::read_to_string(root.join("migrations/f0ckm_schema.sql")).unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema)).execute(&db).await.unwrap_or_else(|e| panic!("f0ckm_schema.sql: {e}"));

    let mut cfg = example_config(&root);
    config(&mut cfg.raw);
    let i18n = Arc::new(crate::i18n::I18n::new(root.join("locales")));
    let tpl = crate::tpl::Templates::new(root.join("views"), i18n.clone());
    let st = crate::new_state(cfg, db.clone(), i18n, tpl).unwrap();
    crate::cli::seed(&st).await.unwrap_or_else(|e| panic!("seed: {e}"));
    for file in edge_files() {
        let text = std::fs::read_to_string(&file).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(text)).execute(&db).await.unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    }
    crate::settings::load_from_db(&st).await;
    let _ = st.router.set(Arc::new(crate::routes::build()));
    Some(TestDb { st, admin, name })
}

/// The edge-case files in load order.
pub fn edge_files() -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/edge");
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "sql")).collect();
    files.sort();
    files
}

/// `config_example.yaml`, as a fresh install starts with it.
fn example_config(root: &std::path::Path) -> crate::config::Config {
    let text = std::fs::read_to_string(root.join("config_example.yaml")).unwrap();
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
    crate::config::Config { raw: serde_json::to_value(yaml).unwrap(), paths: crate::config::resolve_paths(root), base: root.to_path_buf() }
}

/// Throwaway databases of earlier runs that are older than an hour (a test that panicked).
async fn drop_stale(admin: &PgPool) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let names: Vec<(String,)> =
        sqlx::query_as("SELECT datname::text FROM pg_database WHERE datname LIKE 'f0ckm\\_test\\_%'").fetch_all(admin).await.unwrap_or_default();
    for (name,) in names {
        let born = name.strip_prefix(PREFIX).and_then(|r| r.split('_').next()).and_then(|t| t.parse::<u64>().ok());
        if born.is_some_and(|b| b + 3600 < now) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(admin).await;
        }
    }
}

impl TestDb {
    pub fn db(&self) -> &PgPool {
        &self.st.db
    }

    /// A session cookie for a user of the data set (a `user_sessions` row, like a login).
    pub async fn login(&self, user_id: i32) -> String {
        let token = crate::util::random_hex(24);
        sqlx::query(
            "INSERT INTO user_sessions (user_id, session, browser, created_at, last_used, last_action, kmsi, csrf_token) \
             VALUES ($1, $2, 'testdb', extract(epoch from now())::int, extract(epoch from now())::int, '/', 0, 'testcsrf')",
        )
        .bind(user_id)
        .bind(crate::util::sha256(&token))
        .execute(self.db())
        .await
        .unwrap();
        token
    }

    /// GET `path` through the whole request pipeline (sessions, mode, cookies, routes), as a
    /// browser would: `cookies` is a Cookie header, e.g. "frontend=w0bm; session=…".
    pub async fn get(&self, path: &str, cookies: Option<&str>) -> Page {
        let mut b = axum::http::Request::builder().uri(path).header("accept", "text/html");
        if let Some(c) = cookies {
            b = b.header("cookie", c);
        }
        let req = b.body(axum::body::Body::empty()).unwrap();
        let resp = crate::app::handle(State(self.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await;
        let status = resp.status().as_u16();
        let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        Page { status, location, body: String::from_utf8_lossy(&body).into_owned() }
    }

    /// Drops the database. (Not in `Drop`: that can't wait for it.)
    pub async fn finish(self) {
        let TestDb { st, admin, name } = self;
        st.db.close().await;
        drop(st);
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(&admin).await.unwrap();
    }
}

impl Page {
    /// The `href` of the first `<a …>` whose opening tag contains `marker` (e.g. `class="first"`).
    pub fn href(&self, marker: &str) -> Option<&str> {
        let at = self.body.find(marker)?;
        let tag_start = self.body[..at].rfind('<')?;
        let tag = &self.body[tag_start..tag_start + self.body[tag_start..].find('>')?];
        let h = tag.find("href=\"")? + 6;
        Some(&tag[h..h + tag[h..].find('"')?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every edge-case file loads, after the schema and the seed.
    #[tokio::test]
    async fn the_data_set_loads() {
        let Some(t) = open(|_| {}).await else { return };
        let n: (i64,) = sqlx::query_as("SELECT count(*) FROM items").fetch_one(t.db()).await.unwrap();
        assert_eq!(n.0, 14);
        t.finish().await;
    }

    const NAV: [&str; 4] = ["class=\"first", "id=\"prev\"", "id=\"next\"", "class=\"last"];

    /// w0bm's ← first, ← prev, next →, last → of a page ("#": switched off).
    async fn nav(t: &TestDb, path: &str, session: Option<&str>) -> [String; 4] {
        let ck = format!("frontend=w0bm{}", session.map(|s| format!("; session={s}")).unwrap_or_default());
        let p = t.get(path, Some(&ck)).await;
        assert_eq!(p.status, 200, "{path}");
        NAV.map(|m| p.href(m).unwrap_or_else(|| panic!("{path}: no {m}")).to_string())
    }

    /// Item 0: prev / next reach it, "← first" is item 1 (switched off there), with and without slugs.
    #[tokio::test]
    async fn item_zero_is_reached_but_first_is_item_one() {
        for slugs in [true, false] {
            let Some(t) = open(|c| c["enable_item_slugs"] = slugs.into()).await else { return };
            let r = |id: u32| if slugs { format!("/edgeItem{id:03}") } else { format!("/{id}") };
            // alice is in "all" mode: item 0 (unrated) is in her list
            let alice = t.login(10).await;
            assert_eq!(nav(&t, "/2", Some(&alice)).await, [r(1), r(3), r(1), r(13)], "slugs {slugs}");
            assert_eq!(nav(&t, "/1", Some(&alice)).await, ["#".into(), r(2), r(0), r(13)], "slugs {slugs}");
            assert_eq!(nav(&t, "/0", Some(&alice)).await, ["#".into(), r(1), "#".into(), r(13)], "slugs {slugs}");
            t.finish().await;
        }
    }

    /// Guests: only active, public, unexpired SFW items, in their pages and in every link.
    #[tokio::test]
    async fn guests_see_only_public_sfw_items() {
        let Some(t) = open(|_| {}).await else { return };
        let r = |id: u32| format!("/edgeItem{id:03}");
        // 2 → 3 → (4-9 skipped: unrated, unlisted, private, admin-only, inactive, expired) → 10
        assert_eq!(nav(&t, "/2", None).await, [r(1), r(3), r(1), r(12)]);
        assert_eq!(nav(&t, "/3", None).await, [r(1), r(10), r(2), r(12)]);
        assert_eq!(nav(&t, "/12", None).await, [r(1), "#".into(), r(11), "#".into()]);
        for (path, status) in [("/0", 200), ("/4", 200), ("/13", 200), ("/5", 404), ("/7", 404), ("/8", 404)] {
            let p = t.get(path, Some("frontend=w0bm")).await;
            assert_eq!(p.status, status, "{path}");
            assert!(p.body.contains("currently not visible"), "{path}");
        }
        // a private item pretends the site is down (private_items::render_502)
        let p = t.get("/6", Some("frontend=w0bm")).await;
        assert_eq!(p.status, 502);
        assert!(p.body.contains("502 Bad Gateway"));
        t.finish().await;
    }

    /// A private item for its owner only, an admin-only one for admins only.
    #[tokio::test]
    async fn private_and_admin_only_items() {
        let Some(t) = open(|_| {}).await else { return };
        let (alice, bob, root) = (t.login(10).await, t.login(11).await, t.login(12).await);
        for (path, who, status) in [("/6", &alice, 200), ("/6", &bob, 404), ("/7", &alice, 404), ("/7", &root, 200), ("/8", &root, 404)] {
            let p = t.get(path, Some(&format!("frontend=w0bm; session={who}"))).await;
            assert_eq!(p.status, status, "{path}");
        }
        // and the owner's list goes through her private item, others' lists don't
        assert_eq!(nav(&t, "/5", Some(&alice)).await[1], "/edgeItem006");
        assert_eq!(nav(&t, "/4", Some(&bob)).await[1], "/edgeItem010");
        t.finish().await;
    }

    /// A tag's own list, and a tag without items.
    #[tokio::test]
    async fn tag_contexts() {
        let Some(t) = open(|_| {}).await else { return };
        assert_eq!(nav(&t, "/tag/cats/2", None).await, ["#", "/tag/cats/edgeItem003", "#", "/tag/cats/edgeItem003"].map(String::from));
        let p = t.get("/tag/lonely", Some("frontend=w0bm")).await;
        assert_eq!(p.status, 200);
        t.finish().await;
    }

    /// An album shows all its pictures; an item of a deleted account still opens.
    #[tokio::test]
    async fn album_and_deleted_uploader() {
        let Some(t) = open(|_| {}).await else { return };
        let p = t.get("/11", Some("frontend=w0bm")).await;
        assert_eq!(p.status, 200);
        for pic in ["edge11a.jpg", "edge11b.jpg", "edge11c.jpg"] {
            assert!(p.body.contains(pic), "album: {pic}");
        }
        let p = t.get("/12", Some("frontend=w0bm")).await;
        assert_eq!(p.status, 200);
        assert!(p.body.contains("ghost"));
        t.finish().await;
    }

    /// Favs (f0ckv2, like f0ckm): your own fav shows you; someone else's hidden badge is a "?", and
    /// so is an anonymous fav (it always comes with a hidden badge).
    #[tokio::test]
    async fn favs_with_hidden_badges_and_anonymous() {
        let Some(t) = open(|_| {}).await else { return };
        let (alice, bob) = (t.login(10).await, t.login(11).await);
        let favs = |p: &Page| p.body.split("id=\"favs\"").nth(1).and_then(|f| f.split("</span>").next()).unwrap_or("").to_string();
        let as_alice = favs(&t.get("/2", Some(&format!("frontend=f0ckv2; session={alice}"))).await);
        assert!(as_alice.contains("/user/alice/favs"), "{as_alice}");
        assert!(!as_alice.contains("/user/bob/favs"), "bob's badge is hidden: {as_alice}");
        assert_eq!(as_alice.matches("tooltip=\"?\"").count(), 2, "bob and the anonymous fav: {as_alice}");
        let as_bob = favs(&t.get("/2", Some(&format!("frontend=f0ckv2; session={bob}"))).await);
        assert!(as_bob.contains("/user/bob/favs"), "bob sees his own fav: {as_bob}");
        assert_eq!(as_bob.matches("tooltip=\"?\"").count(), 1, "only the anonymous fav: {as_bob}");
        t.finish().await;
    }
}
