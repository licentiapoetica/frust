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
    /// the Set-Cookie headers
    pub cookies: Vec<String>,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// A fresh database with the edge-case data set, and the app on top of it. `config` edits the
/// config (`config_example.yaml`) before the app starts, e.g. to switch slugs off.
pub async fn open(config: impl FnOnce(&mut Value)) -> Option<TestDb> {
    let Blank { admin, db, name } = blank().await?;
    let root = root();
    let schema = std::fs::read_to_string(root.join("migrations/f0ckm_schema.sql")).unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema)).execute(&db).await.unwrap_or_else(|e| panic!("f0ckm_schema.sql: {e}"));
    crate::migrations::mark_all_applied(&db, &root).await.unwrap();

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
    // as at a real start: the admin panel's settings imported and laid over the config
    crate::site_config::init(&st).await;
    let _ = st.router.set(Arc::new(crate::routes::build()));
    crate::boards::load(&st).await;
    Some(TestDb { st, admin, name })
}

/// An empty throwaway database, for tests that build the schema themselves.
pub struct Blank {
    admin: PgPool,
    pub db: PgPool,
    name: String,
}

/// A new empty database (None without `F0CKM_TEST_DATABASE_URL`).
pub async fn blank() -> Option<Blank> {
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
    Some(Blank { admin, db, name })
}

impl Blank {
    pub async fn finish(self) {
        self.db.close().await;
        drop_db(&self.admin, &self.name).await;
    }
}

async fn drop_db(admin: &PgPool, name: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(admin).await.unwrap();
}

/// The edge-case files in load order.
pub fn edge_files() -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/edge");
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "sql")).collect();
    files.sort();
    files
}

/// The app on top of a database (`config_example.yaml`), without loading anything into it.
pub fn state_for(db: &PgPool) -> AppState {
    let root = root();
    let i18n = Arc::new(crate::i18n::I18n::new(root.join("locales")));
    let tpl = crate::tpl::Templates::new(root.join("views"), i18n.clone());
    crate::new_state(example_config(&root), db.clone(), i18n, tpl).unwrap()
}

/// What makes up a database's schema, one line per thing, comparable between two databases:
/// tables, columns (type, NOT NULL, default), constraints and indexes, by definition (names
/// differ with how a database came about, e.g. pgloader's `idx_16572_primary`).
pub async fn schema_snapshot(db: &PgPool) -> std::collections::BTreeSet<String> {
    let q = r#"
        SELECT 'column ' || c.relname || '.' || a.attname || ' ' || format_type(a.atttypid, a.atttypmod)
               || CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END
               || coalesce(' DEFAULT ' || pg_get_expr(d.adbin, d.adrelid), '')
        FROM pg_attribute a
        JOIN pg_class c ON c.oid = a.attrelid AND c.relkind = 'r'
        JOIN pg_namespace n ON n.oid = c.relnamespace AND n.nspname = 'public'
        LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
        WHERE a.attnum > 0 AND NOT a.attisdropped
      UNION ALL
        SELECT 'constraint ' || c.relname || ' ' || pg_get_constraintdef(k.oid)
        FROM pg_constraint k
        JOIN pg_class c ON c.oid = k.conrelid
        JOIN pg_namespace n ON n.oid = c.relnamespace AND n.nspname = 'public'
      UNION ALL
        SELECT 'index ' || tablename || ' ' || regexp_replace(indexdef, '^CREATE (UNIQUE )?INDEX \S+ ON ', 'CREATE INDEX ON ')
        FROM pg_indexes WHERE schemaname = 'public'
    "#;
    sqlx::query_scalar::<_, String>(q).fetch_all(db).await.unwrap().into_iter().collect()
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

/// The User-Agent of [`TestDb::get`] / [`TestDb::post`]: a browser's (none at all counts as a bot).
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";

impl TestDb {
    pub fn db(&self) -> &PgPool {
        &self.st.db
    }

    /// A session cookie for a user of the data set (a `user_sessions` row, like a login).
    ///
    /// Its id is used by no other test: they run side by side in one process, each database counts its
    /// sessions from 1, and what is kept in memory by session id (passkey confirmations) is shared.
    pub async fn login(&self, user_id: i32) -> String {
        static NEXT_ID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1_000_000);
        let token = crate::util::random_hex(24);
        sqlx::query(
            "INSERT INTO user_sessions (id, user_id, session, browser, created_at, last_used, last_action, kmsi, csrf_token) \
             VALUES ($1, $2, $3, 'testdb', extract(epoch from now())::int, extract(epoch from now())::int, '/', 0, 'testcsrf')",
        )
        .bind(NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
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
        self.get_at(None, path, cookies).await
    }

    /// [`TestDb::get`] with the site opened by this name (the Host header), e.g. its .onion address.
    pub async fn get_at(&self, host: Option<&str>, path: &str, cookies: Option<&str>) -> Page {
        let mut b = axum::http::Request::builder().uri(path).header("accept", "text/html").header("user-agent", BROWSER_UA);
        if let Some(h) = host {
            b = b.header("host", h);
        }
        if let Some(c) = cookies {
            b = b.header("cookie", c);
        }
        let req = b.body(axum::body::Body::empty()).unwrap();
        // (boxed: the whole request would lie on the stack of every test that sends one)
        let resp = Box::pin(crate::app::handle(State(self.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req)).await;
        let status = resp.status().as_u16();
        let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        let cookies = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect();
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        Page { status, location, body: String::from_utf8_lossy(&body).into_owned(), cookies }
    }

    /// POST a form (`application/x-www-form-urlencoded`) through the whole pipeline. `json`: as the
    /// page scripts send it (JSON answer); otherwise as a browser without JavaScript (crate::nojs
    /// answers with a redirect back).
    pub async fn post(&self, path: &str, fields: &[(&str, &str)], cookies: &str, json: bool) -> Page {
        self.form("POST", path, fields, cookies, json).await
    }

    /// [`TestDb::post`] with another method (PUT, DELETE).
    pub async fn form(&self, method: &str, path: &str, fields: &[(&str, &str)], cookies: &str, json: bool) -> Page {
        let body: String = fields
            .iter()
            .map(|(k, v)| format!("{}={}", crate::util::encode_uri_component(k), crate::util::encode_uri_component(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut b = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", cookies)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("host", "localhost")
            .header("origin", "http://localhost")
            .header("user-agent", BROWSER_UA);
        if json {
            b = b.header("accept", "application/json").header("x-requested-with", "XMLHttpRequest");
        } else {
            b = b.header("accept", "text/html");
        }
        let req = b.body(axum::body::Body::from(body)).unwrap();
        let resp = Box::pin(crate::app::handle(State(self.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req)).await;
        let status = resp.status().as_u16();
        let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        let cookies = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect();
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        Page { status, location, body: String::from_utf8_lossy(&body).into_owned(), cookies }
    }

    /// POST a form with a file (`multipart/form-data`) through the whole pipeline: `file` is its field,
    /// name and contents. `json` as for [`TestDb::post`].
    pub async fn multipart(&self, path: &str, fields: &[(&str, &str)], file: Option<(&str, &str, &[u8])>, cookies: &str, json: bool) -> Page {
        self.multipart_with(path, fields, file.as_slice(), cookies, json, None).await
    }

    /// [`TestDb::multipart`] as a page script sends it, with the CSRF token in the header.
    pub async fn multipart_as(&self, path: &str, file: Option<(&str, &str, &[u8])>, cookies: &str) -> Page {
        self.multipart_with(path, &[], file.as_slice(), cookies, true, Some("testcsrf")).await
    }

    /// Several files at once, as the upload page sends an album.
    pub async fn multipart_files(&self, path: &str, fields: &[(&str, &str)], files: &[(&str, &str, &[u8])], cookies: &str) -> Page {
        self.multipart_with(path, fields, files, cookies, true, Some("testcsrf")).await
    }

    async fn multipart_with(&self, path: &str, fields: &[(&str, &str)], files: &[(&str, &str, &[u8])], cookies: &str, json: bool, token: Option<&str>) -> Page {
        const B: &str = "----testdb";
        let mut body: Vec<u8> = Vec::new();
        for (k, v) in fields {
            body.extend(format!("--{B}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").bytes());
        }
        for (field, name, data) in files {
            let mime = match name.rsplit('.').next() {
                Some("gif") => "image/gif",
                Some("png") if files.len() > 1 => "image/png",
                Some("mp4") if files.len() > 1 => "video/mp4",
                _ => "application/octet-stream",
            };
            let head = format!("--{B}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n");
            body.extend(head.bytes());
            body.extend(*data);
            body.extend(b"\r\n");
        }
        body.extend(format!("--{B}--\r\n").bytes());
        let mut b = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header("cookie", cookies)
            .header("content-type", format!("multipart/form-data; boundary={B}"))
            .header("content-length", body.len())
            .header("host", "localhost")
            .header("origin", "http://localhost")
            .header("user-agent", BROWSER_UA)
            .header("accept", if json { "application/json" } else { "text/html" });
        if json {
            b = b.header("x-requested-with", "XMLHttpRequest");
            if let Some((_, token)) = fields.iter().find(|(k, _)| *k == "csrf_token") {
                b = b.header("x-csrf-token", *token);
            }
        }
        if let Some(t) = token {
            b = b.header("x-csrf-token", t);
        }
        let resp =
            Box::pin(crate::app::handle(State(self.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), b.body(axum::body::Body::from(body)).unwrap()))
                .await;
        let status = resp.status().as_u16();
        let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        let cookies = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect();
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        Page { status, location, body: String::from_utf8_lossy(&body).into_owned(), cookies }
    }

    /// Point the app's media folders at an empty scratch directory (returned; remove it afterwards).
    pub fn scratch_storage(&self) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("f0ckm-store-{}", crate::util::random_hex(6)));
        let mut cfg = (*self.st.cfg()).clone();
        cfg.paths = crate::config::resolve_paths(&dir);
        let p = &cfg.paths;
        for d in [&p.b, &p.t, &p.ca, &p.tmp] {
            std::fs::create_dir_all(d).unwrap();
        }
        for base in [&p.pending, &p.deleted] {
            for sub in ["b", "c", "t", "ca"] {
                std::fs::create_dir_all(base.join(sub)).unwrap();
            }
        }
        self.st.cfg.store(Arc::new(cfg));
        dir
    }

    /// Drops the database. (Not in `Drop`: that can't wait for it.)
    pub async fn finish(self) {
        let TestDb { st, admin, name } = self;
        st.db.close().await;
        drop(st);
        drop_db(&admin, &name).await;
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
        assert_eq!(n.0, 16);
        t.finish().await;
    }

    /// A fresh install (f0ckm_schema.sql) and the oldest schema in the repository (2026-10-31)
    /// upgraded by the startup migrations come out the same. A database change that is only in
    /// one of them (the schema file or a numbered migration) fails here.
    #[tokio::test]
    async fn fresh_and_upgraded_databases_are_the_same() {
        let Some(fresh) = blank().await else { return };
        let Some(old) = blank().await else { return };
        let schema = std::fs::read_to_string(root().join("migrations/f0ckm_schema.sql")).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(schema)).execute(&fresh.db).await.unwrap();
        crate::migrations::mark_all_applied(&fresh.db, &root()).await.unwrap();

        let schema = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/schema_2026-10-31.sql")).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(schema)).execute(&old.db).await.unwrap();
        // an install that never ran the loose migration files of before the Rust server: 0001 adds them
        sqlx::raw_sql(
            "ALTER TABLE user_options DROP COLUMN favorites_private, DROP COLUMN hide_fav_badge;
             DROP TABLE user_emoji_favorites;
             ALTER TABLE custom_emojis DROP COLUMN pack_id;
             DROP TABLE sticker_packs;",
        )
        .execute(&old.db)
        .await
        .unwrap();
        crate::prepare_db(&state_for(&old.db)).await.unwrap();

        let (a, b) = (schema_snapshot(&fresh.db).await, schema_snapshot(&old.db).await);
        let only_fresh: Vec<&String> = a.difference(&b).collect();
        let only_old: Vec<&String> = b.difference(&a).collect();
        fresh.finish().await;
        old.finish().await;
        assert!(
            only_fresh.is_empty() && only_old.is_empty(),
            "only in a fresh install ({}):\n  {}\nonly in an upgraded one ({}):\n  {}",
            only_fresh.len(),
            only_fresh.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n  "),
            only_old.len(),
            only_old.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n  ")
        );
    }

    /// Someone who uploads from a chat without an account (`tg:foobar`): every frontend shows the
    /// name without the network, and the link on it leads to the uploads.
    #[tokio::test]
    async fn uploaders_from_a_chat_have_a_name_and_a_listing() {
        let Some(t) = open(|c| c["enable_item_slugs"] = false.into()).await else { return };
        let session = t.login(10).await;
        for fe in ["f0ckm", "f0ckv2", "w0bm", "f0ckgle", "f0ckyou", "chan"] {
            let ck = format!("frontend={fe}; session={session}");
            let item = t.get("/15", Some(&ck)).await;
            assert_eq!(item.status, 200, "{fe}");
            assert!(item.body.contains(">Foo Bar<") && !item.body.contains(">tg:foobar<"), "{fe}: the item");
            for path in ["/user/tg%3Afoobar/uploads", "/user/tg:foobar/uploads", "/user/tg%3Afoobar"] {
                let p = t.get(path, Some(&ck)).await;
                assert_eq!(p.status, 200, "{fe} {path}");
                // chan's profile only links to the uploads
                assert!(p.body.contains("/15\"") || (fe == "chan" && !path.ends_with("uploads")), "{fe} {path}: the upload is listed");
                assert!(!p.body.contains(">tg:foobar<") && !p.body.contains("@tg:foobar"), "{fe} {path}: the name");
            }
        }
        // an account is shown as before
        let p = t.get("/2", Some(&format!("frontend=f0ckv2; session={session}"))).await;
        assert!(!p.body.contains("Foo Bar"));
        // given to an account: its name counts, not the one from the chat
        sqlx::query("UPDATE items SET username = 'bob' WHERE id = 15").execute(t.db()).await.unwrap();
        let p = t.get("/15", Some(&format!("frontend=f0ckv2; session={session}"))).await;
        assert!(p.body.contains("/user/bob/uploads") && !p.body.contains("Foo Bar"));
        t.finish().await;
    }

    /// Uploads from before `items.chat_name` get the name without the network.
    #[tokio::test]
    async fn chat_names_are_filled_in_for_old_uploads() {
        let Some(t) = open(|_| ()).await else { return };
        sqlx::query("UPDATE items SET chat_name = NULL WHERE id = 15").execute(t.db()).await.unwrap();
        let sql = std::fs::read_to_string(root().join("migrations/0026_items_chat_name.sql")).unwrap();
        for _ in 0..2 {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone())).execute(t.db()).await.unwrap();
        }
        let names: Vec<(i32, String)> = sqlx::query_as("SELECT id, chat_name FROM items WHERE chat_name IS NOT NULL").fetch_all(t.db()).await.unwrap();
        assert_eq!(names, [(15, "foobar".to_string())]);
        t.finish().await;
    }

    /// A numbered migration runs once, in a transaction: a failing one changes nothing, isn't
    /// recorded and is an error (the server doesn't start); the next start tries it again.
    #[tokio::test]
    async fn numbered_migrations_run_once_and_roll_back_on_failure() {
        let Some(b) = blank().await else { return };
        let dir = std::env::temp_dir().join(format!("f0ckm-mig-{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        let write = |f: &str, sql: &str| std::fs::write(dir.join("migrations").join(f), sql).unwrap();
        write("0001_first.sql", "CREATE TABLE t1 (x int); INSERT INTO t1 VALUES (1);");
        write("0002_broken.sql", "CREATE TABLE t2 (x int); SELECT no_such_function();");
        let err = crate::migrations::run_numbered(&b.db, &dir).await.unwrap_err();
        assert!(format!("{err:#}").contains("0002_broken"), "{err:#}");
        let done: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_migrations ORDER BY 1").fetch_all(&b.db).await.unwrap();
        assert_eq!(done, [1]);
        let t2: Option<String> = sqlx::query_scalar("SELECT to_regclass('t2')::text").fetch_one(&b.db).await.unwrap();
        assert_eq!(t2, None, "0002 rolled back");
        // fixed: the next start runs 0002 only (0001 doesn't run twice: t1 keeps one row)
        write("0002_broken.sql", "CREATE TABLE t2 (x int);");
        assert_eq!(crate::migrations::run_numbered(&b.db, &dir).await.unwrap(), 1);
        assert_eq!(crate::migrations::run_numbered(&b.db, &dir).await.unwrap(), 0);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM t1").fetch_one(&b.db).await.unwrap();
        assert_eq!(rows, 1);
        std::fs::remove_dir_all(&dir).unwrap();
        b.finish().await;
    }

    /// Server errors (errlog.rs): one row per kind, counted; the admins (root) get one
    /// notification per new kind and again when a kind comes back after a quiet day; the page is
    /// for admins only; /healthz answers without a session.
    #[tokio::test]
    async fn server_errors_are_grouped_and_notify_admins() {
        let Some(t) = open(|_| {}).await else { return };
        let c = |m: &str, loc: &str| crate::errlog::Caught {
            level: "error",
            target: "f0ckm::media".into(),
            location: Some(loc.into()),
            message: m.into(),
            request: Some(crate::errlog::RequestCtx { request: "GET /random".into(), user_id: Some(10), who: "alice".into() }),
        };
        let notes = || async {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM notifications WHERE type = 'server_error' AND user_id = 12").fetch_one(t.db()).await.unwrap();
            let others: i64 =
                sqlx::query_scalar("SELECT count(*) FROM notifications WHERE type = 'server_error' AND user_id <> 12").fetch_one(t.db()).await.unwrap();
            assert_eq!(others, 0, "only admins are told");
            n
        };
        crate::errlog::record(&t.st, &c("item 1 failed", "q.rs:1")).await.unwrap();
        crate::errlog::record(&t.st, &c("item 2 failed", "q.rs:1")).await.unwrap();
        let (kinds, count, message): (i64, i64, String) =
            sqlx::query_as("SELECT count(*) OVER (), count, message FROM error_log").fetch_one(t.db()).await.unwrap();
        assert_eq!((kinds, count, message.as_str()), (1, 2, "item 2 failed"));
        let (request, user_id, who): (String, i32, String) =
            sqlx::query_as("SELECT last_request, last_user_id, last_who FROM error_log").fetch_one(t.db()).await.unwrap();
        assert_eq!((request.as_str(), user_id, who.as_str()), ("GET /random", 10, "alice"));
        assert_eq!(notes().await, 1, "one notification for the new kind");

        crate::errlog::record(&t.st, &c("disk full", "d.rs:9")).await.unwrap();
        assert_eq!(notes().await, 2, "another kind, another notification");

        // the first kind was quiet for two days: when it comes back, the admins hear of it again
        sqlx::query("UPDATE error_log SET last_seen = now() - interval '2 days', notified_at = now() - interval '2 days' WHERE location = 'q.rs:1'")
            .execute(t.db())
            .await
            .unwrap();
        crate::errlog::record(&t.st, &c("item 3 failed", "q.rs:1")).await.unwrap();
        assert_eq!(notes().await, 3);
        // ... but only once a day
        crate::errlog::record(&t.st, &c("item 4 failed", "q.rs:1")).await.unwrap();
        assert_eq!(notes().await, 3);

        // a warning: listed on its own tab, never notifies
        crate::errlog::record(&t.st, &crate::errlog::Caught { level: "warn", ..c("item 9 failed", "q.rs:1") }).await.unwrap();
        assert_eq!(notes().await, 3, "warnings don't notify");
        let levels: Vec<(String, i64)> = sqlx::query_as("SELECT level, count(*) FROM error_log GROUP BY 1 ORDER BY 1").fetch_all(t.db()).await.unwrap();
        assert_eq!(levels, [("error".to_string(), 2), ("warn".to_string(), 1)], "a warning is its own kind, apart from the same error");

        let p = t.get("/healthz", None).await;
        assert_eq!((p.status, p.body.as_str()), (200, "ok"));
        let root = t.login(12).await;
        let p = t.get("/admin/errors", Some(&format!("session={root}"))).await;
        assert_eq!(p.status, 200);
        let unread: i64 = sqlx::query_scalar("SELECT count(*) FROM notifications WHERE type = 'server_error' AND user_id = 12 AND NOT is_read")
            .fetch_one(t.db())
            .await
            .unwrap();
        assert_eq!(unread, 0, "opening the list marks the notifications read");
        assert!(p.body.contains("item # failed") && p.body.contains("disk full"));
        // the filters: by text, by file, by who (the chips and selects offer what there is)
        let ck = format!("session={root}");
        let by_text = t.get("/admin/errors?q=disk", Some(&ck)).await.body;
        assert!(by_text.contains("disk full") && !by_text.contains("item # failed") && by_text.contains("value=\"disk\""));
        let by_file = t.get("/admin/errors?file=q.rs", Some(&ck)).await.body;
        assert!(by_file.contains("item # failed") && !by_file.contains("disk full") && by_file.contains("<option value=\"q.rs\" selected>q.rs (1)</option>"));
        let by_who = t.get("/admin/errors?who=alice", Some(&ck)).await.body;
        assert!(by_who.contains("item # failed") && by_who.contains("disk full") && by_who.contains("<strong>2</strong> kinds"));
        assert!(t.get("/admin/errors?who=bob", Some(&ck)).await.body.contains("Nothing matches these filters."));
        let w = t.get("/admin/errors?tab=warnings", Some(&format!("session={root}"))).await;
        assert!(w.body.contains("item # failed") && !w.body.contains("disk full") && w.body.contains("name=\"level\" value=\"warn\""), "the warnings tab");
        let alice = t.login(10).await;
        assert_ne!(t.get("/admin/errors", Some(&format!("session={alice}"))).await.status, 200);
        t.finish().await;
    }

    /// Only comment notifications carry a comment: a server error or a report whose reference_id
    /// happens to be a comment's id shows no comment (w0bm opened it as one, with that comment's text).
    #[tokio::test]
    async fn notifications_show_comments_only_for_comment_types() {
        let Some(t) = open(|_| {}).await else { return };
        let cid: i32 =
            sqlx::query_scalar("INSERT INTO comments (item_id, user_id, content) VALUES (2, 11, 'foobar-edge') RETURNING id").fetch_one(t.db()).await.unwrap();
        for (user, ty) in [(12, "server_error"), (12, "report"), (10, "upload_comment")] {
            sqlx::query(
                "INSERT INTO notifications (user_id, type, reference_id, item_id) VALUES ($1, $2, $3, CASE WHEN $2 = 'server_error' THEN NULL ELSE 2 END)",
            )
            .bind(user)
            .bind(ty)
            .bind(cid)
            .execute(t.db())
            .await
            .unwrap();
        }
        let path = "/notifications?tab=all";
        let root = t.get(path, Some(&format!("frontend=w0bm; session={}", t.login(12).await))).await;
        assert_eq!(root.status, 200);
        assert!(!root.body.contains("foobar-edge"), "an admin's server error / report shows no comment");
        let alice = t.get(path, Some(&format!("frontend=w0bm; session={}", t.login(10).await))).await;
        assert!(alice.body.contains("foobar-edge"), "a comment notification still shows its comment");
        t.finish().await;
    }

    /// Braille art pasted as one line (edge case 120) comes out as its rows, in a block of its own,
    /// in a comment and as a profile description.
    #[tokio::test]
    async fn braille_art_comments_keep_their_rows() {
        let Some(t) = open(|_| {}).await else { return };
        let p = t.get("/api/comments/2/html", Some("frontend=f0ckv2")).await;
        assert_eq!(p.status, 200);
        let art = p.body.split("<span class=\"braille-art\">").nth(1).and_then(|s| s.split("</span>").next()).expect("an art block");
        let rows: Vec<&str> = art.split('\n').collect();
        assert_eq!(rows.len(), 7, "{art}");
        assert!(rows.iter().all(|r| r.chars().count() == 32), "{art}");
        // the same art as a profile description
        let content: String = sqlx::query_scalar("SELECT content FROM comments WHERE id = 1").fetch_one(t.db()).await.unwrap();
        sqlx::query("UPDATE user_options SET description = $1 || E'\\nSENMARLO' WHERE user_id = 10").bind(&content).execute(t.db()).await.unwrap();
        for fe in ["f0ckm", "f0ckv2"] {
            let p = t.get("/user/alice", Some(&format!("frontend={fe}"))).await;
            let art = p.body.split("<span class=\"braille-art\">").nth(1).and_then(|s| s.split("</span>").next()).unwrap_or_default();
            assert_eq!(art.split('\n').count(), 7, "{fe} profile: {art}");
            assert!(p.body.contains("</span><br>SENMARLO"), "{fe}: the text after the art starts a new line");
        }
        t.finish().await;
    }

    /// With profile descriptions switched off the settings page offers no description: no editor (its
    /// Save button did nothing there), and the hint doesn't mention it; with them on it does.
    #[tokio::test]
    async fn settings_show_the_description_editor_only_when_descriptions_are_on() {
        for on in [false, true] {
            let Some(t) = open(|c| c["websrv"]["enable_profile_description"] = on.into()).await else { return };
            let page = t.get("/settings", Some(&format!("session={}", t.login(10).await))).await;
            assert_eq!(page.status, 200);
            for id in ["live-preview-description", "btn-save-description", "profile_description"] {
                assert_eq!(page.body.contains(&format!("id=\"{id}\"")), on, "{id} with descriptions {on}");
            }
            assert_eq!(page.body.contains("or bio"), on, "the hint offers the bio only with descriptions");
            t.finish().await;
        }
    }

    /// Members' own upload visibility (default in the settings, choice on the upload page) is offered
    /// and saved only while they may choose and there are unlisted/private uploads at all: before,
    /// the settings offered and saved it without private uploads, and every upload ignored it.
    /// config.yaml's old `websrv.allow_user_upload_visibility: false` no longer overrides the panel.
    /// Admins always choose, with either switch off.
    #[tokio::test]
    async fn own_upload_visibility_follows_the_site_settings() {
        for (private, allow, legacy, members) in [(true, true, false, true), (false, true, false, false), (true, false, false, false), (true, true, true, true)]
        {
            let Some(t) = open(|c| {
                c["enable_private_uploads"] = private.into();
                c["allow_user_upload_visibility"] = allow.into();
                if legacy {
                    c["websrv"]["allow_user_upload_visibility"] = false.into();
                }
            })
            .await
            else {
                return;
            };
            // alice (a member) and root (an admin)
            for (user, offered) in [(10, members), (12, true)] {
                let case = format!("user {user}: private uploads {private}, members choose {allow}, old websrv key {legacy}");
                let ck = format!("session={}", t.login(user).await);
                let own = || async {
                    sqlx::query_scalar::<_, Option<i16>>("SELECT default_upload_visibility FROM user_options WHERE user_id = $1")
                        .bind(user)
                        .fetch_one(t.db())
                        .await
                        .unwrap()
                };
                let before = own().await;
                assert_eq!(t.get("/settings", Some(&ck)).await.body.contains("id=\"default_upload_visibility_select\""), offered, "settings: {case}");
                assert_eq!(t.get("/upload", Some(&ck)).await.body.contains("name=\"visibility\""), offered, "upload page: {case}");
                // with JavaScript (settings.js): PUT
                let req = axum::http::Request::builder()
                    .method("PUT")
                    .uri("/api/v2/settings/default_upload_visibility")
                    .header("cookie", ck.clone())
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("x-csrf-token", "testcsrf")
                    .header("x-requested-with", "XMLHttpRequest")
                    .header("accept", "application/json")
                    .header("user-agent", BROWSER_UA)
                    .body(axum::body::Body::from("default_upload_visibility=2"))
                    .unwrap();
                let status = crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await.status().as_u16();
                assert_eq!(status, if offered { 200 } else { 403 }, "PUT: {case}");
                assert_eq!(own().await, if offered { Some(2) } else { before }, "PUT saved: {case}");
                // without JavaScript: the settings form
                let p = t.post("/settings", &[("csrf_token", "testcsrf"), ("default_upload_visibility", "1")], &ck, false).await;
                assert_eq!(p.status, 303, "{case}");
                assert_eq!(own().await, if offered { Some(1) } else { before }, "form saved: {case}");
            }
            t.finish().await;
        }
    }

    async fn cleanup(t: &TestDb, cookies: &str) -> Page {
        t.post("/api/v2/admin/settings/config-cleanup", &[("csrf_token", "testcsrf")], cookies, true).await
    }

    /// Admin → Site settings offers to remove config.yaml's lines that no longer do anything: the
    /// button takes them out of the file (its comments and the rest stay), the note goes, members
    /// can't do it, and a file that can't be written gets the line numbers to delete by hand.
    #[tokio::test]
    async fn ignored_config_lines_can_be_removed() {
        let Some(t) = open(|_| {}).await else { return };
        // never the real config.yaml: a copy of the example with leftovers, in a directory of its own
        let dir = std::env::temp_dir().join(format!("f0ckm_config_cleanup_{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.yaml");
        let example = std::fs::read_to_string(root().join("config_example.yaml")).unwrap();
        let leftovers = "# still here after the cleanup\nenable_pdf: true\nonara: false\n";
        std::fs::write(&file, format!("{example}{leftovers}")).unwrap();
        let cfg = crate::config::Config { base: dir.clone(), ..(*t.st.cfg()).clone() };
        t.st.cfg.store(Arc::new(cfg));
        crate::site_config::reload_file(&t.st).await.unwrap();
        let admin = format!("session={}", t.login(12).await);
        let page = t.get("/admin/settings", Some(&admin)).await.body;
        assert!(page.contains("<code>enable_pdf</code>") && page.contains("<code>onara</code>"), "the note names them");
        assert!(page.contains("action=\"/api/v2/admin/settings/config-cleanup\""), "and offers the button");

        // members can't
        let alice = format!("session={}", t.login(10).await);
        assert!(!cleanup(&t, &alice).await.body.contains("\"success\":true"));
        assert!(std::fs::read_to_string(&file).unwrap().ends_with(leftovers));

        // a file that can't be written: the lines to delete by hand, the file as it was
        let lines = example.lines().count();
        let ro = |on: bool| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(if on { 0o444 } else { 0o644 })).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(if on { 0o555 } else { 0o755 })).unwrap();
        };
        ro(true);
        // (root writes anyway: then there is nothing to see here)
        if std::fs::OpenOptions::new().append(true).open(&file).is_err() {
            let p = cleanup(&t, &admin).await;
            assert!(p.body.contains("\"success\":false"), "{}", p.body);
            assert!(p.body.contains(&format!("Delete line(s) {}–{} from it by hand", lines + 2, lines + 3)), "{}", p.body);
            assert!(std::fs::read_to_string(&file).unwrap().ends_with(leftovers));
        }
        ro(false);

        // without JavaScript: the form, back to the page, which no longer has the note
        let p = t.post("/api/v2/admin/settings/config-cleanup", &[("csrf_token", "testcsrf"), ("back", "/admin/settings")], &admin, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/admin/settings")));
        let now = std::fs::read_to_string(&file).unwrap();
        assert_eq!(now, format!("{example}# still here after the cleanup\n"), "only those lines are gone");
        assert!(!t.get("/admin/settings", Some(&admin)).await.body.contains("adm-config-ignored"));
        let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'config_cleanup'").fetch_one(t.db()).await.unwrap();
        assert_eq!(audit, 1);
        // again: nothing left to do
        assert!(cleanup(&t, &admin).await.body.contains("no such lines any more"));
        std::fs::remove_dir_all(&dir).unwrap();
        t.finish().await;
    }

    /// Feature switches (crate::features): config.yaml's value is imported once; then the panel
    /// wins, also over a reloaded config.yaml and a second start; the dashboard shows them in a
    /// closed block and names the config.yaml keys that are ignored now.
    #[tokio::test]
    async fn feature_switches_import_once_then_the_panel_wins() {
        let Some(t) = open(|c| c["websrv"]["halls_enabled"] = true.into()).await else { return };
        let st = &t.st;
        let row = |key: &'static str| async move {
            sqlx::query_scalar::<_, String>("SELECT value FROM site_settings WHERE key = $1")
                .bind(crate::site_config::db_key(key))
                .fetch_one(&st.db)
                .await
                .unwrap()
        };
        assert!(st.cfg().enabled("websrv.halls_enabled"), "imported from config.yaml");
        assert_eq!(row("websrv.halls_enabled").await, "true");
        assert!(!st.cfg().truthy("websrv.enable_global_chat") && row("websrv.enable_global_chat").await == "false", "no key: the default");

        crate::site_config::save(st, &[("websrv.halls_enabled", serde_json::json!(false))]).await.unwrap();
        assert!(st.cfg().is_false("websrv.halls_enabled"));
        assert_eq!(row("websrv.halls_enabled").await, "false");
        // config.yaml (re)loaded, still saying true: the panel wins
        let mut file = example_config(&root());
        file.raw["websrv"]["halls_enabled"] = true.into();
        st.cfg.store(Arc::new(crate::site_config::over(st, file.clone())));
        assert!(st.cfg().is_false("websrv.halls_enabled"));
        // a second start (from the file again) doesn't import again
        st.cfg.store(Arc::new(file));
        crate::site_config::init(st).await;
        assert!(st.cfg().is_false("websrv.halls_enabled"));

        let root = t.login(12).await;
        let p = t.get("/admin/settings", Some(&format!("session={root}"))).await;
        assert_eq!(p.status, 200);
        assert!(p.body.contains("<section class=\"adm-section adm-site-section\" id=\"features\">"));
        assert!(p.body.contains("name=\"set:websrv.halls_enabled\" value=\"on\">"), "a switch in its section's form");
        assert!(p.body.contains("1 line in config.yaml no longer does anything") && p.body.contains("<code>websrv.halls_enabled</code>"));
        // the dashboard only links the page now
        let dash = t.get("/admin", Some(&format!("session={root}"))).await;
        assert!(dash.body.contains("href=\"/admin/settings\"") && !dash.body.contains("set:websrv.halls_enabled"));
        t.finish().await;
    }

    /// The old comment-deletion switch is gone; once, its "off" (the default) becomes the
    /// comment_delete permission taken from everyone, so members still can't delete their comments.
    /// When it was on, the permission (granted by default) is left as it was.
    #[tokio::test]
    async fn comment_deletion_is_only_the_permission() {
        let member = |t: &TestDb| {
            let s = crate::session::Session { id: 10, user: "alice".into(), ..Default::default() };
            crate::perms::can(&t.st, Some(&s), crate::perms::P::CommentDelete)
        };
        let Some(t) = open(|_| {}).await else { return };
        assert!(!member(&t), "the switch was off: nobody may");
        let pc = t.st.settings.permissions();
        assert!(crate::perms::Role::ALL.iter().all(|r| !pc.roles[r.key()]["comment_delete"]));
        // once only
        assert!(!crate::site_config::retire_comment_deletion(&t.st, &t.st.cfg()).await.unwrap());
        t.finish().await;

        let Some(t) = open(|c| c["websrv"]["allow_comment_deletion"] = true.into()).await else { return };
        assert!(member(&t), "the switch was on: the permission decides, granted by default");
        t.finish().await;
    }

    /// config.yaml's open_registration decided while the web toggle was off: carried over once into
    /// the dashboard's switch, which alone decides now; with the toggle on, the switch stays as it was.
    #[tokio::test]
    async fn registration_toggle_is_carried_over_once() {
        let open_reg = |c: &mut Value| {
            c["websrv"]["open_registration"] = true.into();
            c["websrv"]["open_registration_web_toggle"] = false.into();
        };
        let Some(t) = open(open_reg).await else { return };
        let cfg = t.st.cfg();
        assert!(t.st.settings.registration_open(&cfg), "config.yaml had it open: open");
        let row: String = sqlx::query_scalar("SELECT value FROM site_settings WHERE key = 'registration_open'").fetch_one(t.db()).await.unwrap();
        assert_eq!(row, "true");
        assert!(!crate::site_config::retire_registration_toggle(&t.st, &cfg).await.unwrap(), "once only");
        // listed as ignored on the settings page
        let page = t.get("/admin/settings", Some(&format!("session={}", t.login(12).await))).await.body;
        assert!(page.contains("<code>websrv.open_registration</code>") && page.contains("<code>websrv.open_registration_web_toggle</code>"));
        t.finish().await;

        // the toggle on (the example): the dashboard's switch decides, as before (closed)
        let Some(t) = open(|c| c["websrv"]["open_registration"] = true.into()).await else { return };
        assert!(!t.st.settings.registration_open(&t.st.cfg()));
        t.finish().await;
    }

    /// config.yaml's anonymous_permissions: the actions go to the Anon role once (where the
    /// Permissions page has none yet); the rest are Site settings, older spellings taken over.
    #[tokio::test]
    async fn anonymous_rules_are_carried_over() {
        let old = |c: &mut Value| {
            c["anonymous_permissions"] = serde_json::json!({ "comment": false, "favorite": false, "upload": true, "comment_vote": false });
            c["websrv"]["anonymous_access"] = true.into();
            c["main"]["anon_anonymize"] = true.into();
            c["guest_anonymize"] = true.into();
        };
        let Some(t) = open(old).await else { return };
        let pc = t.st.settings.permissions();
        assert_eq!(pc.roles["anon"].get("comment"), Some(&false));
        assert_eq!(pc.roles["anon"].get("fav"), Some(&false));
        assert_eq!(pc.roles["anon"].get("upload"), Some(&true));
        assert_eq!(pc.roles["anon"].get("upload_url"), Some(&true), "upload covered link uploads too");
        assert!(!crate::site_config::retire_anon_actions(&t.st, &t.st.cfg()).await.unwrap(), "once only");
        let cfg = t.st.cfg();
        assert!(crate::settings::is_anonymize_session(&cfg, None), "guest_anonymize at the top level taken over");
        let page = t.get("/admin/settings", Some(&format!("session={}", t.login(12).await))).await.body;
        for k in ["anonymous_permissions.comment", "anonymous_permissions.comment_vote", "main.anon_anonymize", "guest_anonymize", "websrv.anonymous_access"] {
            assert!(page.contains(&format!("<code>{k}</code>")), "{k} listed as ignored");
        }
        t.finish().await;
    }

    /// Checkboxes: every ticked one is kept (in the options' order), none ticked is an empty list,
    /// an unknown one is named.
    #[tokio::test]
    async fn site_settings_checkbox_sets() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let send = |modes: &'static [&'static str]| {
            let mut f =
                vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#guests"), ("section", "guests"), ("set:anonymous_permissions.allowed_modes", "")];
            f.extend(modes.iter().map(|m| ("set:anonymous_permissions.allowed_modes", *m)));
            f
        };
        let p = t.post("/api/v2/admin/settings", &send(&["nsfw", "sfw"]), &ck, true).await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        assert_eq!(crate::settings::anon_allowed_modes(&t.st.cfg()), vec!["sfw", "nsfw"]);
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("value=\"nsfw\" checked>") && !page.contains("value=\"nsfl\" checked>"));
        t.post("/api/v2/admin/settings", &send(&[]), &ck, true).await;
        assert!(crate::settings::anon_allowed_modes(&t.st.cfg()).is_empty(), "none ticked");
        let p = t.post("/api/v2/admin/settings", &send(&["everything"]), &ck, true).await;
        assert!(p.body.contains("Content modes: has to be some of sfw, nsfw, untagged, all, nsfl, not \\\"everything\\\""), "{}", p.body);
        t.finish().await;
    }

    /// /encoding: opened plainly, asked by the form without JavaScript, and with text for a command.
    #[tokio::test]
    async fn encoding_help_fits_a_size() {
        let Some(t) = open(|_| {}).await else { return };
        let limit = crate::util::format_size_f(t.st.settings.max_file_size(&t.st.cfg()));
        let page = t.get("/encoding", None).await.body;
        assert!(page.contains("-crf 23") && page.contains("name=\"size\" value=\"\"") && !page.contains("-pass 1"));
        let page = t.get("/encoding?len=0:28&have=11834788&w=1920&h=1080", None).await.body;
        assert!(page.contains("-maxrate") && page.contains(&format!("never bigger than {limit}")), "the upload limit is the ceiling");
        let page = t.get("/encoding?size=10&len=1:00&pic=&w=1080&h=1920", None).await.body;
        assert!(page.contains("scale=720:-2") && page.contains("-pass 1 -an -f null -") && page.contains("value=\"1:00\""));
        let page = t.get("/encoding?size=%22%3E%3Cb%3E&len=1", None).await.body;
        assert!(!page.contains("\"><b>") && page.contains("Type the size in MB"));
        t.finish().await;
    }

    /// Retention days from the panel reach the cleanup job; 0 keeps forever, the DM expiry needs 1.
    #[tokio::test]
    async fn site_settings_retention() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#privacy"), ("section", "privacy")];
            f.extend_from_slice(fields);
            f
        };
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.retention_ip_days", "7"), ("set:websrv.retention_sessions_days", "0")]), &ck, true).await;
        assert!(p.body.contains("2 settings saved."), "{}", p.body);
        let r = crate::retention::get_retention(&t.st.cfg());
        assert_eq!((r.ip, r.sessions), (7, 0));
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.dm_attachment_expiry_days", "0")]), &ck, true).await;
        assert!(p.body.contains("Files in direct messages: has to be"), "{}", p.body);
        t.finish().await;
    }

    /// Appearance: a pick takes only what its list offers (the themes in f0ckm.css, the installed
    /// frontends); themes to pick from always keep the default one.
    #[tokio::test]
    async fn site_settings_appearance_picks() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#appearance"), ("section", "appearance")];
            f.extend_from_slice(fields);
            f
        };
        let p = t
            .post("/api/v2/admin/settings", &form(&[("set:websrv.theme", "paper"), ("set:websrv.themes", ""), ("set:websrv.themes", "term")]), &ck, true)
            .await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        let cfg = t.st.cfg();
        assert_eq!(crate::settings::site_themes(&cfg), vec!["paper", "term"], "the default theme is always offered");
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.theme", "nonexistent")]), &ck, true).await;
        assert!(p.body.contains("Theme: has to be one of the listed ones, not \\\"nonexistent\\\""), "{}", p.body);
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.frontend", "w0bm")]), &ck, true).await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("<option value=\"w0bm\" selected>w0bm</option>"), "installed frontends listed");
        assert!(page.contains("value=\"term\" checked>"));
        t.finish().await;
    }

    /// Themes that were picked and are gone since: not on the page any more, no obstacle to saving, and
    /// out of the list with the next save. The same for the one theme or font that is set.
    #[tokio::test]
    async fn site_settings_forget_removed_themes() {
        let Some(t) = open(|c| {
            c["websrv"]["themes"] = serde_json::json!(["paper", "winamp", "term"]);
            c["websrv"]["default_font"] = serde_json::json!("Gone.woff2");
        })
        .await
        else {
            return;
        };
        let ck = format!("session={}", t.login(12).await);
        let save = async |fields: &[(&str, &str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("section", "appearance")];
            f.extend_from_slice(fields);
            t.post("/api/v2/admin/settings", &f, &ck, true).await.body
        };
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(!page.contains("winamp") && page.contains("Gone.woff2 (not available)"));
        // a page opened before still sends the name
        let themes =
            [("set:websrv.themes", "paper"), ("set:websrv.themes", "winamp"), ("set:websrv.themes", "term"), ("set:websrv.default_font", "Gone.woff2")];
        let b = save(&themes).await;
        assert!(b.contains("\"success\":true"), "{b}");
        assert_eq!(t.st.cfg().str_list("websrv.themes").unwrap(), ["paper", "term"]);
        assert_eq!(t.st.cfg().str("websrv.default_font"), Some("Gone.woff2"));
        // it can't come back
        let b = save(&themes).await;
        assert!(b.contains("not \\\"winamp\\\""), "{b}");
        t.finish().await;
    }

    /// The media type map: "type extension" lines (or "type: ext") become the map the upload checks
    /// read; a wrong line is named.
    #[tokio::test]
    async fn site_settings_media_types() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#media"), ("section", "media")];
            f.extend_from_slice(fields);
            f
        };
        let p = t
            .post(
                "/api/v2/admin/settings",
                &form(&[("set:mimes", "image/png png\nVideo/MP4: mp4\n\naudio/ogg = .ogg"), ("set:allowedMimes", "image\nvideo/mp4")]),
                &ck,
                true,
            )
            .await;
        assert!(p.body.contains("2 settings saved."), "{}", p.body);
        let cfg = t.st.cfg();
        assert_eq!(cfg.get("mimes"), &serde_json::json!({ "image/png": "png", "video/mp4": "mp4", "audio/ogg": "ogg" }));
        let allowed = crate::media::mime::allowed_mimes(&cfg);
        assert!(
            allowed.contains(&"image/png".to_string()) && allowed.contains(&"video/mp4".to_string()) && !allowed.contains(&"audio/ogg".to_string()),
            "{allowed:?}"
        );
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("audio/ogg ogg"), "shown one pair per line");
        let p = t.post("/api/v2/admin/settings", &form(&[("set:mimes", "image/png png\nnonsense")]), &ck, true).await;
        assert!(p.body.contains("Known media types: has to be one \\\"media/type extension\\\" per line"), "{}", p.body);
        t.finish().await;
    }

    /// Captcha: the old recaptcha.enabled is taken over; the scopes take only off / anon / all.
    #[tokio::test]
    async fn site_settings_captcha() {
        let Some(t) = open(|c| {
            c.as_object_mut().unwrap().remove("cap");
            c["recaptcha"] = serde_json::json!({ "enabled": false });
        })
        .await
        else {
            return;
        };
        assert!(!crate::cap::enabled(&t.st.cfg()), "recaptcha.enabled: false taken over");
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#captcha"), ("section", "captcha")];
            f.extend_from_slice(fields);
            f
        };
        let p = t.post("/api/v2/admin/settings", &form(&[("set:cap.enabled", "on"), ("set:cap.comments", "all")]), &ck, true).await;
        assert!(p.body.contains("2 settings saved."), "{}", p.body);
        assert!(crate::cap::enabled(&t.st.cfg()));
        let p = t.post("/api/v2/admin/settings", &form(&[("set:cap.uploads", "sometimes")]), &ck, true).await;
        assert!(p.body.contains("Uploads: has to be one of the listed ones"), "{}", p.body);
        t.finish().await;
    }

    /// Another captcha for single places: what the page shows and what the server takes.
    #[tokio::test]
    async fn captcha_per_place() {
        let Some(t) = open(|c| c["cap"]["enabled"] = true.into()).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let save = async |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#captcha"), ("section", "captcha")];
            f.extend_from_slice(fields);
            // (the switch is a checkbox: left out, it would go off)
            f.push(("set:cap.enabled", "on"));
            t.post("/api/v2/admin/settings", &f, &ck, true).await.body
        };
        let report = async |token: String| {
            let form = [("item_id", "2"), ("reason", "x"), ("cap-token", token.as_str())];
            t.post("/api/v2/report", &form, "", true).await.body.contains("\"success\":true")
        };
        let letters = || crate::cap::issue(false, true).unwrap();

        // the site's: puzzles, everywhere
        let page = t.get("/2", None).await.body;
        assert!(page.contains("<cap-widget") && !page.contains("<cap-letters") && !page.contains("/s/cap/human.js"));
        assert!(report(crate::cap::test_token(false)).await);

        // moving letters for reports only
        let saved = save(&[("set:cap.kind_report", "letters")]).await;
        assert!(saved.contains("\"success\":true"), "{saved}");
        let page = t.get("/2", None).await.body;
        assert!(page.contains("<cap-widget") && page.contains("<cap-letters") && page.contains("?letters=1"));
        assert!(!report(crate::cap::test_token(false)).await, "a puzzle where letters are asked for");
        assert!(report(letters()).await);
        let puzzles = t.post("/api/cap/challenge", &[("x", "1")], "", true).await.body;
        assert!(puzzles.contains("\"challenge\""), "registration still has them: {puzzles}");

        // guests have a default of their own, where the place has none
        let member = format!("session={}", t.login(11).await);
        save(&[("set:cap.kind_report", "default"), ("set:cap.kind_guest", "letters")]).await;
        assert!(!report(crate::cap::test_token(false)).await, "guests: a puzzle where letters are asked for");
        assert!(report(letters()).await);
        let as_member = async |token: String| {
            let form = [("csrf_token", "testcsrf"), ("item_id", "2"), ("reason", "x"), ("cap-token", token.as_str())];
            t.post("/api/v2/report", &form, &member, true).await.body.contains("\"success\":true")
        };
        assert!(as_member(crate::cap::test_token(false)).await, "members keep the site's");
        // (the page also holds the registration form, which is for guests)
        let report_letters =
            |page: &str| page.split("<cap-letters").skip(1).any(|w| w.split('>').next().is_some_and(|tag| tag.contains("footer-report-captcha")));
        assert!(report_letters(&t.get("/2", None).await.body));
        assert!(!report_letters(&t.get("/2", Some(&member)).await.body));
        save(&[("set:cap.kind_report", "letters"), ("set:cap.kind_guest", "default")]).await;

        // staff is spared, or only admins, or nobody
        sqlx::query(r#"UPDATE "user" SET is_moderator = true WHERE id = 10"#).execute(t.db()).await.unwrap();
        let (admin, moderator, member) = (ck.clone(), format!("session={}", t.login(10).await), format!("session={}", t.login(11).await));
        for (who, spared) in [("staff", [true, true, false]), ("admins", [true, false, false]), ("none", [false; 3])] {
            save(&[("set:cap.exempt", who), ("set:cap.uploads", "all")]).await;
            for (ck, spared) in [&admin, &moderator, &member].into_iter().zip(spared) {
                let form = [("csrf_token", "testcsrf"), ("item_id", "2"), ("reason", "x")];
                let p = t.post("/api/v2/report", &form, ck, true).await.body;
                assert_eq!(p.contains("\"success\":true"), spared, "{who}: {p}");
                let page = t.get("/2", Some(ck)).await.body;
                assert_eq!(!page.contains("footer-report-captcha"), spared, "{who}");
                let upload = t.get("/api/cap/pass?scope=upload", Some(ck)).await.body;
                assert_eq!(upload.contains("\"required\":false"), spared, "{who}: {upload}");
            }
        }

        // none for reports; uploads and comments have no such choice (they have "Nobody")
        save(&[("set:cap.kind_report", "off")]).await;
        assert!(report(String::new()).await);
        let refused = save(&[("set:cap.kind_upload", "off")]).await;
        assert!(refused.contains("Uploads: has to be one of the listed ones"), "{refused}");
        t.finish().await;
    }

    /// A captcha before adding tags (`cap.tags`): for one item and for many, by popup or by the plain form's picture.
    #[tokio::test]
    async fn captcha_before_tags() {
        let Some(t) =
            open(|c| c["cap"] = serde_json::json!({ "enabled": true, "tags": "all", "kind_tag": "letters", "exempt": "none", "pass_minutes": 0 })).await
        else {
            return;
        };
        let (member, admin) = (format!("session={}", t.login(11).await), format!("session={}", t.login(12).await));
        let add = async |ck: &str, tag: &str, more: &[(&'static str, &str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("tagname", tag)];
            f.extend_from_slice(more);
            t.post("/api/v2/tags/2", &f, ck, true).await.body
        };
        let page = t.get("/2", Some(&member)).await.body;
        assert!(page.contains(r#"data-scopes="tag""#) && page.contains(r#"<template data-scope="tag"><cap-letters"#));
        assert!(add(&member, "one", &[]).await.contains(r#""captcha_required":"tag""#));

        // the popup's token: a pass, here for one tag
        let token = crate::cap::issue(false, true).unwrap();
        let pass = t.post("/api/cap/pass", &[("csrf_token", "testcsrf"), ("scope", "tag"), ("cap-token", &token)], &member, true).await.body;
        assert!(pass.contains("\"success\":true"), "{pass}");
        assert!(add(&member, "   ", &[]).await.contains("missing"), "a tag that can't be added doesn't use it up");
        assert!(add(&member, "one", &[]).await.contains("\"success\":true"));
        assert!(add(&member, "two", &[]).await.contains("captcha_required"));

        // the plain form's picture
        let id = "0123456789abcdef0123456789abcdef1e";
        t.get(&format!("/api/cap/image/{id}?letters=1"), None).await;
        let answer = crate::cap_image::answer_of(id);
        let two = add(&member, "two", &[("cap-image-id", id), ("cap-image-answer", &answer)]).await;
        assert!(two.contains("\"success\":true"), "{two}");

        // many items at once
        let bulk = axum::http::Request::builder()
            .method("POST")
            .uri("/api/v2/tags/bulk")
            .header("cookie", admin.as_str())
            .header("content-type", "application/json")
            .header("x-csrf-token", "testcsrf")
            .header("accept", "application/json")
            .header("user-agent", BROWSER_UA)
            .body(axum::body::Body::from(r#"{"action":"add","item_ids":[2],"tags":["three"]}"#))
            .unwrap();
        let bulk = crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), bulk).await;
        let bulk = http_body_util::BodyExt::collect(bulk.into_body()).await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&bulk).contains("captcha_required"), "{bulk:?}");
        t.finish().await;
    }

    /// Moving letters (still switched on by the old `cap.human`): the picture is a GIF, the right characters give a token that a form takes once,
    /// wrong ones use the picture up, and Cap's puzzles (which programs solve) are refused.
    #[tokio::test]
    async fn captcha_with_moving_letters() {
        let Some(t) = open(|c| {
            c["cap"]["enabled"] = true.into();
            c["cap"]["human"] = true.into();
        })
        .await
        else {
            return;
        };
        let json = |p: &Page| serde_json::from_str::<serde_json::Value>(&p.body).unwrap();
        let page = t.get("/", None).await.body;
        assert!(page.contains("/s/cap/human.js") && !page.contains("cap.min.js"));
        let new = json(&t.get("/api/cap/human", None).await);
        let id: &'static str = new["id"].as_str().unwrap().to_string().leak();
        assert_eq!(new["length"], 4);
        assert!(!new.to_string().contains(&crate::cap_image::answer_of(id)), "the answer isn't given away");
        assert!(t.get(&format!("/api/cap/image/{id}"), None).await.body.starts_with("GIF89a"));
        let wrong = json(&t.post("/api/cap/human", &[("id", id), ("answer", "????")], "", true).await);
        assert_eq!((&wrong["success"], &wrong["error"]), (&false.into(), &"wrong".into()));
        let id: &'static str = json(&t.get("/api/cap/human", None).await)["id"].as_str().unwrap().to_string().leak();
        let answer: &'static str = crate::cap_image::answer_of(id).to_lowercase().leak();
        let right = json(&t.post("/api/cap/human", &[("id", id), ("answer", answer)], "", true).await);
        let token = right["token"].as_str().expect("a token");
        let ok = || matches!(crate::cap::verify_token(crate::cap::Kind::Letters, Some(token), false), crate::cap::Captcha::Ok);
        assert!(ok());
        assert!(!ok(), "once");
        let again = json(&t.post("/api/cap/human", &[("id", id), ("answer", answer)], "", true).await);
        assert_eq!(again["success"], false, "one try per picture");
        let puzzles = json(&t.post("/api/cap/challenge", &[("x", "1")], "", true).await);
        assert!(puzzles["error"].is_string());

        // another number of letters (Site settings)
        let ck = format!("session={}", t.login(12).await);
        let form = [
            ("csrf_token", "testcsrf"),
            ("back", "/admin/settings#captcha"),
            ("section", "captcha"),
            ("set:cap.enabled", "on"),
            ("set:cap.letters_min", "5"),
            ("set:cap.letters_max", "7"),
        ];
        let saved = t.post("/api/v2/admin/settings", &form, &ck, true).await.body;
        assert!(saved.contains("2 settings saved."), "{saved}");
        for _ in 0..5 {
            let new = json(&t.get("/api/cap/human", None).await);
            let length = new["length"].as_u64().unwrap();
            assert!((5..=7).contains(&length), "{new}");
            assert_eq!(new["rows"], if length > 5 { 2 } else { 1 });
        }
        t.finish().await;
    }

    /// Wrong captchas in a row (`cap.wait_after`): no new picture for a while, with a longer wait the next
    /// time. In the widget, and in the frame without JavaScript, which comes back by itself.
    #[tokio::test]
    async fn wrong_captchas_make_you_wait() {
        let Some(t) = open(|c| c["cap"] = serde_json::json!({ "enabled": true, "kind": "letters" })).await else { return };
        let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap();
        // (an address of its own: the other tests' pictures count towards 127.0.0.1's per minute)
        let send = async |ip: &str, method: &str, path: &str, fields: &[(&str, &str)]| {
            let form = fields.iter().map(|(k, v)| format!("{k}={}", crate::util::encode_uri_component(v))).collect::<Vec<_>>().join("&");
            let req = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("x-real-ip", ip)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("accept", "application/json")
                .header("user-agent", BROWSER_UA)
                .body(axum::body::Body::from(form))
                .unwrap();
            let res = Box::pin(crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req)).await;
            let status = res.status().as_u16();
            let body = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
            (status, String::from_utf8_lossy(&body).into_owned())
        };
        const IP: &str = "198.51.100.77";
        let get = async |path: &str| send(IP, "GET", path, &[]).await;
        let picture = async || json(&get("/api/cap/human").await.1)["id"].as_str().map(|id| &*id.to_string().leak());
        let answer = async |id: &'static str, a: &str| json(&send(IP, "POST", "/api/cap/human", &[("id", id), ("answer", a)]).await.1);
        let later = async |seconds: i32| {
            sqlx::query("UPDATE login_attempts SET attempted_at = attempted_at - $1 * interval '1 second'").bind(seconds).execute(t.db()).await.unwrap();
        };
        let wait = async || json(&get("/api/cap/human").await.1)["wait"].as_i64().unwrap_or(0);

        // four wrong ones and a right one: nothing to wait for
        for _ in 0..4 {
            answer(picture().await.unwrap(), "????").await;
        }
        let id = picture().await.unwrap();
        assert_eq!(answer(id, &crate::cap_image::answer_of(id)).await["success"], true);

        // five in a row, by the widget and by a plain form
        let early = picture().await.unwrap();
        for _ in 0..4 {
            answer(picture().await.unwrap(), "????").await;
        }
        assert_eq!(wait().await, 0);
        let frame = async |id: &str, more: &str| get(&format!("/api/cap/image/{id}/frame?letters=1{more}")).await.1;
        let (plain, other) = ("0123456789abcdef0123456789abcd011e", "0123456789abcdef0123456789abcd021e");
        assert!(frame(plain, "").await.contains("<img") && !frame(plain, "").await.contains("http-equiv"));
        get(&format!("/api/cap/image/{plain}?letters=1")).await;
        let form = [("item_id", "2"), ("reason", "x"), ("cap-image-id", plain), ("cap-image-answer", "????")];
        assert!(!send(IP, "POST", "/api/v2/report", &form).await.1.contains("\"success\":true"));
        assert!((55..=60).contains(&wait().await), "{}", wait().await);
        for more in ["", "&new=1"] {
            let page = frame(other, more).await;
            assert!(page.contains(r#"<meta http-equiv="refresh" content="5;"#) && !page.contains("<img"), "{page}");
            assert!(page.contains("1:00") || page.contains("0:5"), "{page}");
        }
        assert_eq!(get(&format!("/api/cap/image/{other}?letters=1")).await.0, 429);
        // a picture from before doesn't help, and isn't used up
        let right = crate::cap_image::answer_of(early);
        assert_eq!(answer(early, &right).await["success"], false);
        // another address isn't held up
        let next_door = send("203.0.113.9", "GET", "/api/cap/human", &[]).await.1;
        assert!(next_door.contains("\"success\":true"), "{next_door}");

        // over; the next five cost five minutes
        later(61).await;
        assert!(frame(other, "").await.contains("<img"));
        for _ in 0..5 {
            answer(picture().await.unwrap(), "????").await;
        }
        assert!((295..=300).contains(&wait().await), "{}", wait().await);
        later(301).await;
        assert_eq!(answer(early, &right).await["success"], true);
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM login_attempts WHERE type = 'captcha_wrong'").fetch_one(t.db()).await.unwrap();
        assert_eq!(left, 0, "a right answer starts over");
        t.finish().await;
    }

    /// Loading the same captcha picture over and over: it is drawn anew every time, so that has a limit too,
    /// for each address.
    #[tokio::test]
    async fn captcha_pictures_have_a_limit() {
        let Some(t) = open(|c| c["cap"] = serde_json::json!({ "enabled": true, "kind": "letters" })).await else { return };
        let load = async |ip: &str| {
            let req = axum::http::Request::builder().uri("/api/cap/image/0123456789abcdef0123456789abcd0f1e?letters=1").header("x-real-ip", ip);
            let req = req.header("user-agent", BROWSER_UA).body(axum::body::Body::empty()).unwrap();
            let res = Box::pin(crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req)).await;
            let status = res.status().as_u16();
            (status, http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes())
        };
        let first = load("198.51.100.78").await;
        assert!(first.0 == 200 && first.1.starts_with(b"GIF89a"));
        assert!(load("198.51.100.78").await.1 == first.1, "the same picture");
        for _ in 2..60 {
            assert_eq!(load("198.51.100.78").await.0, 200);
        }
        assert_eq!(load("198.51.100.78").await.0, 429);
        assert_eq!(load("203.0.113.10").await.0, 200, "somebody else's");
        t.finish().await;
    }

    /// Remote: config.yaml's redact_src (true / admins / false) is taken over as the matching choice,
    /// and the choice reaches the source policy.
    #[tokio::test]
    async fn site_settings_remote() {
        use crate::remote::{SrcPolicy, src_policy};
        let Some(t) = open(|c| c["remote"]["redact_src"] = true.into()).await else { return };
        assert_eq!(src_policy(&t.st.cfg()), SrcPolicy::Drop, "true taken over");
        let ck = format!("session={}", t.login(12).await);
        let form = |v: &'static str| vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#remote"), ("section", "remote"), ("set:remote.redact_src", v)];
        for (v, want) in [("admins", SrcPolicy::Admins), ("false", SrcPolicy::Keep), ("true", SrcPolicy::Drop)] {
            let p = t.post("/api/v2/admin/settings", &form(v), &ck, true).await;
            assert!(p.body.contains("\"success\":true"), "{v}: {}", p.body);
            assert_eq!(src_policy(&t.st.cfg()), want, "{v}");
        }
        t.finish().await;
    }

    /// The private society's own gate template is a plain file name in views/, nothing that leaves it.
    #[tokio::test]
    async fn gate_template_stays_in_views() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let send = |tpl: &'static str| {
            vec![
                ("csrf_token", "testcsrf"),
                ("back", "/admin/settings#private"),
                ("section", "private"),
                ("set:websrv.private_society", "on"),
                ("set:websrv.private_society_gate", "custom"),
                ("set:websrv.private_society_gate_template", tpl),
            ]
        };
        t.post("/api/v2/admin/settings", &send("my_gate"), &ck, true).await;
        assert_eq!(crate::gate::custom_template(&t.st).as_deref(), Some("my_gate"));
        t.post("/api/v2/admin/settings", &send("../../etc/passwd"), &ck, true).await;
        assert_eq!(crate::gate::custom_template(&t.st), None, "a path is not a template name");
        t.finish().await;
    }

    /// The Cloudflare gate page's editor: presets, the preview of unsaved fields, and the page guests get.
    #[tokio::test]
    async fn cloudflare_gate_editor() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#gate"), ("section", "gate")];
            f.extend_from_slice(fields);
            f
        };
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("id=\"adm-gate-preview\"") && page.contains("<option value=\"teapot\">Teapot</option>"));
        assert!(page.contains("<option value=\"default\" selected>"));
        // typed, not saved
        let p = t.post("/api/v2/admin/settings/gate-preview", &form(&[("set:websrv.cloudflare_gate.title", "Gone fishing")]), &ck, true).await;
        assert!(p.body.contains("Gone fishing"), "{}", p.body);
        assert!(t.get("/admin/settings/gate-preview", Some(&ck)).await.body.contains("Bad Gateway"));
        let p = t.post("/api/v2/admin/settings/gate-preview", &form(&[("set:websrv.cloudflare_gate.visit_link", "javascript:alert(1)")]), &ck, true).await;
        assert!(p.body.contains("\"field\":\"websrv.cloudflare_gate.visit_link\""), "{}", p.body);
        // a preset, also as a plain form
        let p = t.post("/api/v2/admin/settings/gate-preset", &form(&[("preset", "teapot")]), &ck, false).await;
        assert!(p.location.as_deref().is_some_and(|l| l.starts_with("/admin/settings")), "{:?}", p.location);
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("<option value=\"teapot\" selected>") && !page.contains(">Your own</option>"));
        assert!(t.get("/admin/settings/gate-preview", Some(&ck)).await.body.contains("Error code 418"), "what was loaded is what shows");
        assert!(t.post("/api/v2/admin/settings/gate-preset", &form(&[("preset", "nope")]), &ck, true).await.body.contains("Unknown preset"));
        // what a guest gets
        let on = vec![("csrf_token", "testcsrf"), ("section", "private"), ("set:websrv.private_society", "on")];
        assert!(t.post("/api/v2/admin/settings", &on, &ck, true).await.body.contains("\"success\":true"));
        let guest = t.get("/", None).await.body;
        assert!(guest.contains("I'm a Te") || guest.contains("I&#39;m a Te"), "{guest}");
        assert!(guest.contains("Error code 418") && guest.contains("id=\"gate-modal\""));
        assert_ne!(t.get("/admin/settings/gate-preview", None).await.body, t.get("/admin/settings/gate-preview", Some(&ck)).await.body);
        let alice = format!("session={}", t.login(10).await);
        assert_ne!(t.get("/admin/settings/gate-preview", Some(&alice)).await.status, 200, "admins only");
        t.finish().await;
    }

    /// The shared comment part (views/snippets/comments/section.html): the fragment the shared script
    /// swaps in shows the rendered text, threads and only the actions the viewer may take; pin and
    /// lock take the explicit state the no-JavaScript forms send.
    #[tokio::test]
    async fn comment_section_fragment() {
        let Some(t) = open(|_| {}).await else { return };
        let add = |user: i32, parent: Option<i32>, text: &'static str| {
            let db = t.db().clone();
            async move {
                sqlx::query_scalar::<_, i32>("INSERT INTO comments (item_id, user_id, parent_id, content) VALUES (2, $1, $2, $3) RETURNING id")
                    .bind(user)
                    .bind(parent)
                    .bind(text)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let first = add(10, None, "hello <b> at 1:23 https://example.com/x").await;
        let reply = add(11, Some(first), "yes [spoiler]really[/spoiler]").await;
        // tree layout (a member's own choice wins; new accounts start linear)
        sqlx::query("UPDATE user_options SET comment_display_mode = 0 WHERE user_id IN (10, 12)").execute(t.db()).await.unwrap();
        let alice = format!("session={}", t.login(10).await);
        let root = format!("session={}", t.login(12).await);

        let p = t.get("/api/comments/2/html?back=/2", Some(&alice)).await;
        assert_eq!(p.status, 200, "{}", p.body);
        let b = &p.body;
        assert!(b.contains("data-cm ") && b.contains("data-cm-region=\"list\""), "{b}");
        assert!(b.contains(&format!("id=\"c{first}\"")) && b.contains("class=\"cm-replies\""), "the reply sits under its thread");
        assert!(b.contains("hello &lt;b&gt; at <a href=\"#\" class=\"comment-timestamp\" data-time=\"83\">1:23</a>"), "rendered on the server");
        assert!(b.contains("<span class=\"spoiler\">really</span>"));
        assert!(b.contains(&format!("href=\"/2?reply={first}#comment-form\"")), "reply without JavaScript");
        assert!(b.contains(&format!("name=\"comment_id\" value=\"{reply}\"")), "alice may report bob's comment");
        assert!(!b.contains(&format!("name=\"comment_id\" value=\"{first}\"")), "not her own");
        assert!(!b.contains("id=\"edit-c") && !b.contains("/lock\""), "no moderator tools");
        assert!(b.contains("id=\"comment-form\""), "she may post");

        let p = t.get("/api/comments/2/html?back=/2", Some(&root)).await;
        assert!(p.body.contains(&format!("id=\"edit-c{first}\"")) && p.body.contains("action=\"/api/comments/2/lock\""), "moderator tools");
        let guest = t.get("/api/comments/2/html", None).await;
        assert!(guest.body.contains("class=\"cm-login\"") && !guest.body.contains("id=\"comment-form\""));

        // explicit states: pinning twice keeps it pinned
        for _ in 0..2 {
            let p = t.post(&format!("/api/comments/{first}/pin"), &[("csrf_token", "testcsrf"), ("pinned", "1")], &root, true).await;
            assert!(p.body.contains("\"is_pinned\":true"), "{}", p.body);
        }
        let p = t.post("/api/comments/2/lock", &[("csrf_token", "testcsrf"), ("locked", "1")], &root, true).await;
        assert!(p.body.contains("\"is_locked\":true"), "{}", p.body);
        let p = t.get("/api/comments/2/html", Some(&alice)).await;
        assert!(p.body.contains("cm-pinned") && p.body.contains("class=\"cm-locked-badge\""));
        assert!(!p.body.contains("id=\"comment-form\""), "locked: members can't post");
        let p = t.get("/api/comments/2/html", Some(&root)).await;
        assert!(p.body.contains("id=\"comment-form\""), "moderators still can");
        t.finish().await;
    }

    /// Files in comments: the site's switch is for everyone, `comment_files_always` (admins
    /// need it set as well) works while it is off; the upload, the comment form and the page data agree.
    #[tokio::test]
    async fn comment_files_always_beats_the_switch() {
        for on in [false, true] {
            let Some(t) = open(|c| c["websrv"]["allow_fileupload_comments"] = on.into()).await else { return };
            sqlx::raw_sql(r#"UPDATE "user" SET permissions = '{"comment_files_always": true}'::jsonb WHERE id = 11"#).execute(t.db()).await.unwrap();
            for (id, may) in [(10, on), (11, true), (12, on)] {
                let ck = format!("session={}", t.login(id).await);
                // let through, the file is turned down for its type (400), else 403 before that
                let p = t.multipart("/api/v2/comments/upload", &[("csrf_token", "testcsrf")], Some(("file", "x.bin", b"x")), &ck, true).await;
                assert_eq!(p.status, if may { 400 } else { 403 }, "switch {on}, user {id}: {}", p.body);
                assert!(p.body.contains(if may { "Invalid file type" } else { "uploads are disabled" }), "{}", p.body);
                let p = t.get("/api/comments/2/html?back=/2", Some(&ck)).await;
                assert_eq!(p.body.contains("cm-attach"), may, "switch {on}, user {id}: {}", p.body);
                let p = t.get("/2", Some(&ck)).await;
                assert_eq!(p.body.contains("comment-attach-btn"), may, "switch {on}, user {id}: the button");
                assert_eq!(p.body.contains("\"allow_fileupload_comments\":  true "), may, "switch {on}, user {id}: the page data");
            }
            // an admin sets it for themselves in the User Manager; their other overrides stay
            sqlx::raw_sql(r#"UPDATE "user" SET permissions = '{"fav": false}'::jsonb WHERE id = 12"#).execute(t.db()).await.unwrap();
            let root = format!("session={}", t.login(12).await);
            let page = t.get("/admin/users?q=root", Some(&root)).await.body;
            assert!(page.contains("name=\"perm_comment_files_always\"") && !page.contains("name=\"perm_upload_large\""), "{page}");
            for (value, may) in [("allow", true), ("inherit", on)] {
                let f = [("csrf_token", "testcsrf"), ("user_id", "12"), ("perm_comment_files_always", value)];
                let p = t.post("/api/v2/admin/users/set-permissions", &f, &root, true).await;
                assert!(p.status == 200 && p.body.contains(&format!("\"comment_files_always\":{}", value == "allow")), "{}", p.body);
                let p = t.multipart("/api/v2/comments/upload", &[("csrf_token", "testcsrf")], Some(("file", "x.bin", b"x")), &root, true).await;
                assert_eq!(p.status, if may { 400 } else { 403 }, "switch {on}, {value}: {}", p.body);
                let kept: bool = sqlx::query_scalar(r#"SELECT permissions->>'fav' = 'false' FROM "user" WHERE id = 12"#).fetch_one(t.db()).await.unwrap();
                assert!(kept);
            }
            // the switch on, the permission for it taken away: only comment_files_always is left
            if on {
                sqlx::raw_sql(r#"UPDATE "user" SET permissions = '{"comment_files": false}'::jsonb WHERE id = 10"#).execute(t.db()).await.unwrap();
                let ck = format!("session={}", t.login(10).await);
                let p = t.multipart("/api/v2/comments/upload", &[("csrf_token", "testcsrf")], Some(("file", "x.bin", b"x")), &ck, true).await;
                assert!(p.status == 403 && p.body.contains("\"permission\":\"comment_files\""), "{}", p.body);
            }
            t.finish().await;
        }
    }

    /// Admin notifications without an item are read once the admin opens their page.
    #[tokio::test]
    async fn admin_pages_mark_their_notifications_read() {
        let Some(t) = open(|_| {}).await else { return };
        for ty in ["invite_request", "account_application", "server_error"] {
            sqlx::query("INSERT INTO notifications (user_id, type, reference_id) VALUES (12, $1, 0)").bind(ty).execute(t.db()).await.unwrap();
        }
        let root = format!("session={}", t.login(12).await);
        for (page, ty) in [("/admin/tokens", "invite_request"), ("/admin/applications", "account_application"), ("/admin/errors", "server_error")] {
            assert_eq!(t.get(page, Some(&root)).await.status, 200, "{page}");
            let unread: i64 = sqlx::query_scalar("SELECT count(*) FROM notifications WHERE user_id = 12 AND type = $1 AND NOT is_read")
                .bind(ty)
                .fetch_one(t.db())
                .await
                .unwrap();
            assert_eq!(unread, 0, "{page} marks {ty} read");
        }
        t.finish().await;
    }

    /// The settings page saves a section's form: changed values (checked, audited), with
    /// JavaScript (JSON) and without (a redirect back); a value that doesn't fit is refused by name.
    #[tokio::test]
    async fn site_settings_save_and_check_values() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#uploads"), ("section", "uploads")];
            f.extend_from_slice(fields);
            f
        };
        // with JavaScript: the whole section is sent, only the changes are saved
        let p = t
            .post(
                "/api/v2/admin/settings",
                &form(&[
                    ("set:main.upload_limit", "12"),
                    ("set:websrv.shitpost_mode", "off"),
                    ("set:websrv.shitpost_mode", "on"),
                    ("set:default_upload_visibility", "1"),
                ]),
                &ck,
                true,
            )
            .await;
        assert!(p.body.contains("\"success\":true") && p.body.contains("3 settings saved."), "{}", p.body);
        assert_eq!(t.st.cfg().int("main.upload_limit"), Some(12));
        assert!(t.st.cfg().truthy("websrv.shitpost_mode"));
        assert_eq!(t.st.cfg().int("default_upload_visibility"), Some(1));
        let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'update_settings'").fetch_one(t.db()).await.unwrap();
        assert_eq!(audited, 1);
        // a value that doesn't fit: refused, named, nothing saved
        let p = t.post("/api/v2/admin/settings", &form(&[("set:main.upload_limit", "-3"), ("set:websrv.swf_thumb", "/new.png")]), &ck, true).await;
        assert!(
            p.body.contains("Uploads per 12 hours: has to be a whole number from 0 to 100000") && p.body.contains("\"field\":\"main.upload_limit\""),
            "{}",
            p.body
        );
        assert_eq!(t.st.cfg().str_or("websrv.swf_thumb", ""), "/s/img/swf.png", "nothing of the refused form is saved");
        // without JavaScript: a redirect back to the section
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.swf_thumb", "/new.png")]), &ck, false).await;
        assert!(p.status == 302 || p.status == 303, "{}", p.status);
        assert!(p.location.as_deref().is_some_and(|l| l.starts_with("/admin/settings")), "{:?}", p.location);
        assert_eq!(t.st.cfg().str_or("websrv.swf_thumb", ""), "/new.png");
        // the page shows the values and marks them changed
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("name=\"set:main.upload_limit\" class=\"adm-number adm-number-wide\" value=\"12\""));
        assert!(page.contains("<option value=\"1\" selected>Unlisted</option>"));
        assert!(page.contains("data-key=\"main.upload_limit\"") && page.contains("adm-site-row adm-feature-changed\" data-key=\"main.upload_limit\""));
        // only admins
        let alice = format!("session={}", t.login(10).await);
        assert_ne!(t.get("/admin/settings", Some(&alice)).await.status, 200);
        let p = t.post("/api/v2/admin/settings", &form(&[("set:main.upload_limit", "1")]), &alice, true).await;
        assert_ne!(p.status, 200);
        assert_eq!(t.st.cfg().int("main.upload_limit"), Some(12));
        t.finish().await;
    }

    /// The comment settings: a size entered in MB is kept in bytes, host and type lists are cleaned
    /// up and checked line by line.
    #[tokio::test]
    async fn site_settings_comments_section() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let form = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("csrf_token", "testcsrf"), ("back", "/admin/settings#comments"), ("section", "comments")];
            f.extend_from_slice(fields);
            f
        };
        let p = t
            .post(
                "/api/v2/admin/settings",
                &form(&[
                    ("set:websrv.fileupload_comments_size", "2,5"),
                    ("set:websrv.allowed_comment_images", "https://Tenor.com/\n\nmedia.giphy.com\n"),
                    ("set:websrv.fileupload_comments_mimes", "image\nvideo/mp4"),
                ]),
                &ck,
                true,
            )
            .await;
        assert!(p.body.contains("3 settings saved."), "{}", p.body);
        let cfg = t.st.cfg();
        assert_eq!(cfg.int("websrv.fileupload_comments_size"), Some(2_621_440), "2.5 MB in bytes");
        assert_eq!(cfg.str_list("websrv.allowed_comment_images"), Some(vec!["tenor.com".to_string(), "media.giphy.com".to_string()]));
        assert_eq!(cfg.str_list("websrv.fileupload_comments_mimes"), Some(vec!["image".to_string(), "video/mp4".to_string()]));
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains("value=\"2.5\" min=\"0.01\""), "shown in MB");
        assert!(page.contains(">tenor.com\nmedia.giphy.com</textarea>"));
        // a line that isn't a host is named
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.allowed_comment_images", "tenor.com\nnot a host")]), &ck, true).await;
        assert!(p.body.contains("Image hosts: has to be host names, one per line (like tenor.com), not \\\"not a host\\\""), "{}", p.body);
        let p = t.post("/api/v2/admin/settings", &form(&[("set:websrv.fileupload_comments_size", "lots")]), &ck, true).await;
        assert!(p.body.contains("File size: has to be a size in MB"), "{}", p.body);
        t.finish().await;
    }

    /// An image setting takes an upload (here an SVG: no ImageMagick needed), shows it, refuses an
    /// unsafe file and unknown keys, and goes back to the default, deleting our file.
    #[tokio::test]
    async fn site_settings_images_upload_and_reset() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let upload = |key: &str, svg: &str| {
            let b = "----f0ckmtest";
            let body = format!(
                "--{b}\r\nContent-Disposition: form-data; name=\"key\"\r\n\r\n{key}\r\n--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"t.svg\"\r\nContent-Type: image/svg+xml\r\n\r\n{svg}\r\n--{b}--\r\n"
            );
            axum::http::Request::builder()
                .method("POST")
                .uri("/admin/settings/image/upload")
                .header("cookie", ck.clone())
                .header("content-type", format!("multipart/form-data; boundary={b}"))
                .header("x-csrf-token", "testcsrf")
                .header("x-requested-with", "XMLHttpRequest")
                .header("accept", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };
        let send = |req| async {
            http_body_util::BodyExt::collect(crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await.into_body())
                .await
                .unwrap()
                .to_bytes()
        };
        let ok = String::from_utf8_lossy(&send(upload("websrv.swf_thumb", "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"/>")).await)
            .into_owned();
        assert!(ok.contains("\"success\":true"), "{ok}");
        let url = crate::site_config::value(&t.st, "websrv.swf_thumb").as_str().unwrap().to_string();
        assert!(url.starts_with("/s/img/navbar/setting-websrv-swf-thumb.") && url.ends_with(".svg"), "{url}");
        let file = t.st.cfg().paths.s.join("img/navbar").join(url.trim_start_matches("/s/img/navbar/"));
        assert!(file.exists());
        assert_eq!(t.st.cfg().str_or("websrv.swf_thumb", ""), url, "the code sees it");
        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(page.contains(&format!("<img src=\"{url}\" alt=\"\" class=\"adm-site-preview\"")), "the preview");
        // an SVG with script, and a key that isn't an image setting
        let bad = String::from_utf8_lossy(&send(upload("websrv.swf_thumb", "<svg><script>alert(1)</script></svg>")).await).into_owned();
        assert!(bad.contains("SVG contains scripts"), "{bad}");
        let wrong = String::from_utf8_lossy(&send(upload("main.upload_limit", "<svg/>")).await).into_owned();
        assert!(wrong.contains("Unknown image setting"), "{wrong}");
        assert_eq!(crate::site_config::value(&t.st, "websrv.swf_thumb").as_str(), Some(url.as_str()));
        // back to the default: our file is gone
        let p = t.post("/admin/settings/image/delete", &[("csrf_token", "testcsrf"), ("key", "websrv.swf_thumb")], &ck, true).await;
        assert!(p.body.contains("the default again"), "{}", p.body);
        assert_eq!(t.st.cfg().str_or("websrv.swf_thumb", ""), "/s/img/swf.png");
        assert!(!file.exists(), "our upload is deleted");
        t.finish().await;
    }

    /// Köpfe are uploaded, shown and deleted on the settings page, with and without JavaScript; an
    /// address from the old list shows next to them until it is deleted.
    #[tokio::test]
    async fn koepfe_are_managed_on_the_settings_page() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let ck = format!("session={}", t.login(12).await);
        let up = "/api/v2/admin/koepfe/upload";
        const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
        crate::site_config::save(&t.st, &[("websrv.koepfe", serde_json::json!(["/s/img/404.gif"]))]).await.unwrap();

        let p = t.multipart_as(up, Some(("file", "kopf.png", GIF)), &ck).await;
        assert!(p.body.contains("Picture uploaded"), "{}", p.body);
        let files = crate::koepfe::files(&t.st.cfg());
        assert!(files.len() == 1 && files[0].ends_with(".gif"), "named after what it is: {files:?}");
        let p = t.multipart_as(up, Some(("file", "x.png", b"<svg/>")), &ck).await;
        assert!(p.body.contains("x.png: not a PNG"), "{}", p.body);
        // a plain form: its own token, back to the page
        let back = "/admin/settings#set-websrv-koepfe";
        let p = t.multipart(up, &[("csrf_token", "testcsrf"), ("back", back)], Some(("file", "b.gif", GIF)), &ck, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some(back)), "{}", p.body);
        let p = t.multipart(up, &[("csrf_token", "wrong"), ("back", back)], Some(("file", "b.gif", GIF)), &ck, false).await;
        assert_eq!(p.status, 403);
        let alice = format!("session={}", t.login(10).await);
        assert_eq!(t.multipart_as(up, Some(("file", "b.gif", GIF)), &alice).await.status, 403);
        assert_eq!(crate::koepfe::files(&t.st.cfg()).len(), 2);

        let page = t.get("/admin/settings", Some(&ck)).await.body;
        assert_eq!(page.matches("form=\"koepfe-delete\"").count(), 3);
        assert!(page.contains(&format!("src=\"/s/koepfe/{}\"", files[0])) && page.contains("src=\"/s/img/404.gif\""));
        assert!(!page.contains("name=\"set:websrv.koepfe\""), "no list of addresses any more");
        let old = t.get("/admin/koepfe", Some(&ck)).await;
        assert_eq!(old.location.as_deref(), Some("/admin/settings#set-websrv-show-koepfe"));

        let del = "/api/v2/admin/koepfe/delete";
        for name in [files[0].as_str(), "/s/img/404.gif"] {
            let p = t.post(del, &[("csrf_token", "testcsrf"), ("filename", name), ("back", back)], &ck, false).await;
            assert_eq!(p.location.as_deref(), Some(back), "{}", p.body);
        }
        let p = t.post(del, &[("csrf_token", "testcsrf"), ("filename", "../config.yaml")], &ck, true).await;
        assert!(p.body.contains("no such picture"), "{}", p.body);
        assert_eq!(crate::koepfe::pictures(&t.st.cfg()).len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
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
            assert_eq!(nav(&t, "/2", Some(&alice)).await, [r(1), r(3), r(1), r(15)], "slugs {slugs}");
            assert_eq!(nav(&t, "/1", Some(&alice)).await, ["#".into(), r(2), r(0), r(15)], "slugs {slugs}");
            assert_eq!(nav(&t, "/0", Some(&alice)).await, ["#".into(), r(1), "#".into(), r(15)], "slugs {slugs}");
            t.finish().await;
        }
    }

    /// Guests: only active, public, unexpired SFW items, in their pages and in every link.
    #[tokio::test]
    async fn guests_see_only_public_sfw_items() {
        let Some(t) = open(|_| {}).await else { return };
        let r = |id: u32| format!("/edgeItem{id:03}");
        // 2 → 3 → (4-9 skipped: unrated, unlisted, private, admin-only, inactive, expired) → 10
        assert_eq!(nav(&t, "/2", None).await, [r(1), r(3), r(1), r(15)]);
        assert_eq!(nav(&t, "/3", None).await, [r(1), r(10), r(2), r(15)]);
        assert_eq!(nav(&t, "/15", None).await, [r(1), "#".into(), r(12), "#".into()]);
        // a private item (6) answers like one that doesn't exist (99999)
        for (path, status) in [("/0", 200), ("/4", 200), ("/13", 200), ("/5", 404), ("/6", 404), ("/7", 404), ("/8", 404), ("/99999", 404)] {
            let p = t.get(path, Some("frontend=w0bm")).await;
            assert_eq!(p.status, status, "{path}");
            assert!(p.body.contains("currently not visible"), "{path}");
        }
        t.finish().await;
    }

    /// Items with a tag on the NSFP list get no link preview at all (no og:, twitter: or description
    /// tags, no thumbnail) in any frontend, on the "not visible" page, on an unlisted item's page and
    /// in the scroller. Discord once showed the blurred thumbnail.
    #[tokio::test]
    async fn nsfp_items_have_no_link_preview() {
        let Some(t) = open(|_| {}).await else { return };
        t.st.settings.set_nsfp_ids(&[2, 3]);
        // unlisted alone is no reason: 5 has a preview until it gets the tag
        for fe in ["f0ckm", "f0ckv2", "w0bm", "f0ckgle", "f0ckyou"] {
            let p = t.get("/edgeItem005", Some(&format!("frontend={fe}"))).await;
            assert!(p.body.lines().any(|l| l.contains("og:image") && l.contains(&crate::thumbs::url(5))), "{fe}");
        }
        // 3 (public) and 5 (unlisted) by their own tag, 11 by the tag of one album entry
        sqlx::query("INSERT INTO tags_assign (item_id, tag_id) VALUES (3, 3), (5, 3)").execute(t.db()).await.unwrap();
        sqlx::query("INSERT INTO album_items_tags_assign (album_item_id, tag_id) SELECT id, 3 FROM album_items WHERE dest = 'edge11b.jpg'")
            .execute(t.db())
            .await
            .unwrap();
        let preview = |b: &str| ["property=\"og:", "\"twitter:", "name=\"description\"", "_blur.webp"].into_iter().find(|m| b.contains(m));
        for fe in ["f0ckm", "f0ckv2", "w0bm", "f0ckgle", "f0ckyou"] {
            let ck = format!("frontend={fe}");
            for path in ["/3", "/edgeItem003", "/edgeItem005", "/11", "/13", "/abyss/3", "/abyss/11", "/abyss/13"] {
                let p = t.get(path, Some(&ck)).await;
                assert_eq!(p.status, 200, "{fe} {path}");
                assert_eq!(preview(&p.body), None, "{fe} {path}");
            }
            for (path, image) in [("/2", crate::thumbs::url(2)), ("/abyss/2", crate::thumbs::url(2))] {
                let p = t.get(path, Some(&ck)).await;
                assert!(p.body.lines().any(|l| l.contains("og:image") && l.contains(&image)), "{fe} {path}");
            }
        }
        // off the list: the blurred preview of a rating guests may not see stays
        t.st.settings.set_nsfp_ids(&[3]);
        let p = t.get("/13", None).await;
        assert!(p.body.lines().any(|l| l.contains("og:image") && l.contains(&crate::thumbs::blur_file(13))), "{}", p.body);
        t.finish().await;
    }

    /// The scroller's feed has every entry of an album, only those the viewer may see, and with a
    /// type or tag filter the matching ones. It once showed an album's first entry only.
    #[tokio::test]
    async fn the_scroller_has_every_album_entry() {
        let Some(t) = open(|_| {}).await else { return };
        // the file names of album 11 in the feed (None: the album isn't in it)
        async fn album(t: &TestDb, query: &str, ck: Option<&str>) -> Option<Vec<String>> {
            let p = t.get(&format!("/api/v2/scroller/feed?limit=30&{query}"), ck).await;
            let v: Value = serde_json::from_str(&p.body).unwrap_or_else(|e| panic!("{e}: {}", p.body));
            assert_eq!(v["success"], true, "{}", p.body);
            let item = v["items"].as_array().unwrap().iter().find(|i| i["id"] == 11)?.clone();
            let names = item["album"].as_array().unwrap().iter().map(|e| e["dest"].as_str().unwrap().rsplit('/').next().unwrap().to_string());
            Some(names.collect())
        }
        let names = |l: &str| Some(l.chars().map(|c| format!("edge11{c}.jpg")).collect::<Vec<_>>());
        let run = |q: &'static str| sqlx::query(q).execute(t.db());
        let alice = format!("session={}", t.login(10).await);
        let alice = Some(alice.as_str());
        for q in ["orderby=newest", "orderby=oldest", "orderby=random", "anchor=11", "anchor=11-2"] {
            assert_eq!(album(&t, q, None).await, names("abc"), "{q}");
        }
        assert_eq!(t.get("/abyss/11-2", None).await.status, 200);

        // b is NSFW, c a video with the tag cats
        run("INSERT INTO album_items_tags_assign (album_item_id, tag_id) SELECT id, 2 FROM album_items WHERE dest = 'edge11b.jpg'").await.unwrap();
        run("INSERT INTO album_items_tags_assign (album_item_id, tag_id) SELECT a.id, t.id FROM album_items a, tags t WHERE a.dest = 'edge11c.jpg' AND t.tag = 'cats'")
            .await
            .unwrap();
        run("INSERT INTO tags_assign (item_id, tag_id) SELECT 11, id FROM tags WHERE tag = 'cats'").await.unwrap();
        run("UPDATE album_items SET mime = 'video/mp4' WHERE dest = 'edge11c.jpg'").await.unwrap();
        assert_eq!(album(&t, "", None).await, names("ac"));
        assert_eq!(album(&t, "mode=3", None).await, names("ac"), "guests can't ask for more");
        assert_eq!(album(&t, "mode=3", alice).await, names("abc"));
        assert_eq!(album(&t, "mode=0", alice).await, names("ac"));
        assert_eq!(album(&t, "mode=3&mime=video", alice).await, names("c"));
        assert_eq!(album(&t, "mode=3&mime=image", alice).await, names("ab"));
        assert_eq!(album(&t, "mode=3&mime=audio", alice).await, None);
        assert_eq!(album(&t, "mode=3&tag=cats", alice).await, names("c"));
        assert_eq!(album(&t, "mode=3&tag=cats&anchor=11", alice).await, names("abc"), "a link shows the whole album");

        // every entry hidden: no album, and the next page goes on after it
        run("INSERT INTO album_items_tags_assign (album_item_id, tag_id) SELECT id, 2 FROM album_items WHERE item_id = 11 ON CONFLICT DO NOTHING")
            .await
            .unwrap();
        assert_eq!(album(&t, "", None).await, None);
        let p = t.get("/api/v2/scroller/feed?orderby=newest&limit=1&after=12", None).await;
        assert!(p.body.contains("\"items\":[]") && p.body.contains("\"nextCursor\":11"), "{}", p.body);
        t.finish().await;
    }

    /// Someone else's private item: the "not visible" page (it once was an nginx 502 for guests), the
    /// gate for guests of a private society; its owner sees it.
    #[tokio::test]
    async fn private_items_are_not_visible_to_others() {
        let Some(t) = open(|_| {}).await else { return };
        let alice = format!("session={}", t.login(10).await);
        let bob = format!("session={}", t.login(11).await);
        let root = format!("session={}", t.login(12).await);
        for path in ["/6", "/edgeItem006"] {
            for (who, ck) in [("guest", None), ("bob", Some(bob.as_str()))] {
                let p = t.get(path, ck).await;
                assert_eq!(p.status, 404, "{who} {path}");
                assert!(p.body.contains("currently not visible") && !p.body.contains("502 Bad Gateway"), "{who} {path}: {}", p.body);
            }
            let p = t.get(path, Some(&alice)).await;
            assert_eq!(p.status, 200, "alice {path}");
            assert!(!p.body.contains("currently not visible"), "alice {path}");
        }
        let on = vec![("csrf_token", "testcsrf"), ("section", "private"), ("set:websrv.private_society", "on")];
        assert!(t.post("/api/v2/admin/settings", &on, &root, true).await.body.contains("\"success\":true"));
        // the configured gate (here the Cloudflare page), as for any other page
        let p = t.get("/edgeItem006", None).await;
        assert!(p.body.contains("gate-cloudflare") && !p.body.contains("currently not visible"), "{}", p.body);
        let p = t.get("/edgeItem006", Some(&bob)).await;
        assert_eq!(p.status, 404);
        assert!(p.body.contains("currently not visible"), "{}", p.body);
        t.finish().await;
    }

    /// `related:<id or slug>` finds the item and searches by it. Reading its id once failed ("Rust type
    /// Option<i64> is not compatible with SQL type INT4": items.id is an integer), so every
    /// `related:` naming an existing f0ck was an internal error, on the page and in the preview.
    #[tokio::test]
    async fn related_search_names_an_item() {
        let Some(t) = open(|_| {}).await else { return };
        let root = format!("session={}", t.login(12).await);
        for q in ["related:2", "related:edgeItem002"] {
            let p = t.get(&format!("/search?q={}", crate::util::encode_uri_component(q)), Some(&root)).await;
            assert_eq!(p.status, 200, "{q}: {}", p.body);
            assert!(!p.body.contains("Internal Error") && !p.body.contains("there is no f0ck"), "{q}");
            let p = t.get(&format!("/api/v2/search/preview?q={}", crate::util::encode_uri_component(q)), Some(&root)).await;
            assert_eq!(p.status, 200, "preview {q}: {}", p.body);
            assert!(!p.body.contains("Internal Error") && !p.body.contains("there is no f0ck"), "preview {q}: {}", p.body);
        }
        // one that names no f0ck: a note, no error
        let p = t.get("/api/v2/search/preview?q=related%3A99999", Some(&root)).await;
        assert_eq!(p.status, 200, "{}", p.body);
        assert!(p.body.contains("there is no f0ck"), "{}", p.body);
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

    /// Files of album 14 (edge case 130): (folder, name).
    static ALBUM_14: std::sync::LazyLock<[(&str, String); 9]> = std::sync::LazyLock::new(|| {
        [
            ("b", "edge14a.jpg".to_string()),
            ("b", "2dge14b.jpg".to_string()),
            ("b", "6dge14c.mp3".to_string()),
            ("t", crate::thumbs::file(14)),
            ("t", crate::thumbs::blur_file(14)),
            ("t", "edge14a.webp".to_string()),
            ("t", "2dge14b.webp".to_string()),
            ("t", "6dge14c.webp".to_string()),
            ("ca", "6dge14c.webp".to_string()),
        ]
    });

    /// How many of album 14's files are in the public, pending and deleted folders.
    fn album_14_files(st: &AppState) -> (usize, usize, usize) {
        let p = &st.cfg().paths;
        let public = |sub: &str| match sub {
            "b" => p.b.clone(),
            "t" => p.t.clone(),
            _ => p.ca.clone(),
        };
        let n = |dir: &dyn Fn(&str) -> PathBuf| ALBUM_14.iter().filter(|(sub, f)| dir(sub).join(f).exists()).count();
        (n(&public), n(&|s| p.pending.join(s)), n(&|s| p.deleted.join(s)))
    }

    fn write_album_14(st: &AppState, pending: bool) {
        let p = &st.cfg().paths;
        for (sub, f) in ALBUM_14.iter() {
            let dir = match *sub {
                _ if pending => p.pending.join(sub),
                "b" => p.b.clone(),
                "t" => p.t.clone(),
                _ => p.ca.clone(),
            };
            std::fs::write(dir.join(f), f).unwrap();
        }
    }

    /// A private album's entries are as private as the album, by file and by thumbnail, and follow
    /// its visibility. An entry's name starting with an item's id isn't taken for that item.
    #[tokio::test]
    async fn private_albums_hide_their_entries() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        write_album_14(&t.st, false);
        crate::private_items::init(&t.st).await;
        let owner = format!("session={}", t.login(11).await);
        let other = format!("session={}", t.login(10).await);
        let urls: Vec<String> = ALBUM_14.iter().map(|(d, f)| format!("/{}/{f}", if *d == "b" { "media" } else { d })).collect();
        for u in &urls {
            assert_eq!(t.get(u, None).await.status, 502, "guest {u}");
            assert_eq!(t.get(u, Some(&other)).await.status, 502, "alice {u}");
            assert_eq!(t.get(u, Some(&owner)).await.status, 200, "bob {u}");
        }
        assert!(crate::private_items::from_path(&t.st, &crate::thumbs::url(6)).is_some());
        assert!(crate::private_items::from_path(&t.st, &format!("/t/{}", crate::thumbs::blur_file(6))).is_some());
        assert!(crate::private_items::from_path(&t.st, "/t/6abc.webp").is_none(), "another album's entry");
        // unavailable, then public again
        let root = format!("session={}", t.login(12).await);
        for (visibility, status) in [("3", 451), ("0", 200)] {
            let p = t.post("/api/v2/item/visibility", &[("csrf_token", "testcsrf"), ("postid", "14"), ("visibility", visibility)], &root, true).await;
            assert!(p.body.contains("\"success\":true"), "{} {}", p.status, p.body);
            for u in &urls {
                assert_eq!(t.get(u, Some(&other)).await.status, status, "{u} at visibility {visibility}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
        t.finish().await;
    }

    /// Deleting an album takes every entry's file off the public folders, restoring brings all of
    /// them back, purging leaves none anywhere; the same for one denied while pending.
    #[tokio::test]
    async fn deleting_an_album_takes_all_its_files() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let all = ALBUM_14.len();
        let root = format!("session={}", t.login(12).await);
        let post = async |path: &str, id: &str| {
            let p = t.post(path, &[("csrf_token", "testcsrf"), ("postid", id), ("id", id), ("reason", "test")], &root, true).await;
            assert!(p.body.contains("\"success\":true"), "{path}: {} {}", p.status, p.body);
        };
        write_album_14(&t.st, false);
        // a repost of the second entry keeps the data when the album goes
        let b = t.st.cfg().paths.b.clone();
        #[cfg(unix)]
        std::os::unix::fs::symlink("2dge14b.jpg", b.join("edge2.jpg")).unwrap();
        sqlx::query("UPDATE items SET dest = 'edge2.jpg' WHERE id = 2").execute(t.db()).await.unwrap();

        post("/api/v2/admin/deletepost", "14").await;
        assert_eq!(album_14_files(&t.st), (0, 0, all), "deleted");
        assert_eq!(std::fs::read_to_string(b.join("edge2.jpg")).unwrap(), "2dge14b.jpg", "the repost has the file now");
        post("/mod/trash/restore", "14").await;
        assert_eq!(album_14_files(&t.st), (all, 0, 0), "restored");
        post("/mod/deny", "14").await;
        assert_eq!(album_14_files(&t.st), (0, 0, all), "deleted by a moderator");
        post("/mod/trash/purge", "14").await;
        assert_eq!(album_14_files(&t.st), (0, 0, 0), "purged");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM album_items WHERE item_id = 14").fetch_one(t.db()).await.unwrap();
        assert_eq!(left, 0);
        std::fs::remove_dir_all(&dir).unwrap();
        t.finish().await;
    }

    /// The same for an album still waiting for approval, and `f0ckm clean-trash` for files an
    /// earlier deletion left public.
    #[tokio::test]
    async fn pending_and_leftover_album_files() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let all = ALBUM_14.len();
        sqlx::query("UPDATE items SET active = false WHERE id = 14").execute(t.db()).await.unwrap();
        write_album_14(&t.st, true);
        crate::media::delete::trash_item(&t.st, 14, "edge14a.jpg").await.unwrap();
        assert_eq!(album_14_files(&t.st), (0, 0, all), "denied while pending");
        crate::media::delete::publish_item(&t.st, 14, "edge14a.jpg").await.unwrap();
        assert_eq!(album_14_files(&t.st), (all, 0, 0));

        sqlx::query("UPDATE items SET is_deleted = true WHERE id = 14").execute(t.db()).await.unwrap();
        let run = async |args: &[&str]| crate::cli::clean_trash_for_test(&t.st, args).await;
        run(&["--dry-run"]).await;
        assert_eq!(album_14_files(&t.st), (all, 0, 0), "a dry run changes nothing");
        run(&["--yes"]).await;
        assert_eq!(album_14_files(&t.st), (0, 0, all));
        crate::media::delete::publish_item(&t.st, 14, "edge14a.jpg").await.unwrap();
        sqlx::query("UPDATE items SET is_purged = true WHERE id = 14").execute(t.db()).await.unwrap();
        run(&["--yes"]).await;
        assert_eq!(album_14_files(&t.st), (0, 0, 0));
        std::fs::remove_dir_all(&dir).unwrap();
        t.finish().await;
    }

    /// Every failed login counts for the account, however the name is padded: a huge one used to
    /// fail to be recorded, and the guess went uncounted.
    #[tokio::test]
    async fn padded_login_names_are_counted() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::query("UPDATE \"user\" SET email = 'alice@example.com' WHERE id = 10").execute(t.db()).await.unwrap();
        for (i, pad) in [0usize, 50, 3000, 30_000].into_iter().enumerate() {
            let name = format!("{0}Alice@example.com{0}", " ".repeat(pad));
            let attempt = crate::security::begin_attempt(&t.st, "203.0.113.9", Some(&name), "login").await;
            assert!(attempt.is_some(), "padding {pad}");
            assert_eq!(crate::security::failed_attempts_for_user(&t.st, "alice@example.com", "login").await, i as i64 + 1, "padding {pad}");
        }
        for name in ["x".repeat(100_000), "ß\0".repeat(5000)] {
            assert!(crate::security::begin_attempt(&t.st, "203.0.113.9", Some(&name), "login").await.is_some());
        }
        assert_eq!(crate::security::failed_attempts(&t.st, "203.0.113.9", "login").await, 6);
        crate::security::clear_attempts(&t.st, Some("203.0.113.9"), " Alice@example.com ").await;
        assert_eq!(crate::security::failed_attempts(&t.st, "203.0.113.9", "login").await, 2);
        // through the login route: nothing recorded, no answer about the password
        sqlx::query("ALTER TABLE login_attempts ADD CONSTRAINT nope CHECK (false) NOT VALID").execute(t.db()).await.unwrap();
        let p = t.post("/login", &[("username", "alice"), ("password", "x")], "", true).await;
        assert_eq!(p.status, 503, "{}", p.body);
        t.finish().await;
    }

    /// Duplicate uploads link to a live copy, never to a deleted or pending one (its file isn't in b/).
    #[tokio::test]
    async fn reposts_link_to_live_copies_only() {
        let Some(t) = open(|_| {}).await else { return };
        let find = async || crate::media::queue::existing_copy(&t.st, "edge-2").await.unwrap();
        sqlx::query("UPDATE items SET checksum = 'edge-2_bypass_1' WHERE id = 3").execute(t.db()).await.unwrap();
        let dests: Vec<String> = sqlx::query_scalar("SELECT dest FROM items WHERE id IN (2, 3) ORDER BY id").fetch_all(t.db()).await.unwrap();
        assert_eq!(find().await.as_ref(), Some(&dests[1]), "the newest");
        sqlx::query("UPDATE items SET active = false, is_deleted = true WHERE id = 3").execute(t.db()).await.unwrap();
        assert_eq!(find().await.as_ref(), Some(&dests[0]));
        sqlx::query("UPDATE items SET active = false WHERE id = 2").execute(t.db()).await.unwrap();
        assert_eq!(find().await, None);
        t.finish().await;
    }

    /// A private list, seen through an item page and the feed: for its owner and admins only.
    #[tokio::test]
    async fn private_lists_stay_private() {
        let Some(t) = open(|c| c["websrv"]["userhalls_enabled"] = true.into()).await else { return };
        let (alice, bob, root) = (t.login(10).await, t.login(11).await, t.login(12).await);
        sqlx::raw_sql(
            "INSERT INTO user_halls (id, user_id, name, slug, description, is_private) VALUES (900, 10, 'Hush Hush', 'hush', 'nobody knows', true);
             INSERT INTO user_halls_assign (hall_id, item_id, user_id) VALUES (900, 2, 10);",
        )
        .execute(t.db())
        .await
        .unwrap();
        for (who, ck, sees) in [("guest", None, false), ("bob", Some(&bob), false), ("alice", Some(&alice), true), ("root", Some(&root), true)] {
            let ck = ck.map(|c| format!("session={c}"));
            let mut seen = false;
            for path in ["/user/alice/list/hush", "/user/alice/list/hush/2", "/ajax/items?userHall=hush&userHallOwner=alice"] {
                let b = t.get(path, ck.as_deref()).await.body;
                seen |= b.contains("Hush Hush") || b.contains("nobody knows");
            }
            assert_eq!(seen, sees, "{who}");
            let viewer = match who {
                "alice" => crate::app::user_session(&t.st, 10).await,
                "bob" => crate::app::user_session(&t.st, 11).await,
                "root" => crate::app::user_session(&t.st, 12).await,
                _ => None,
            };
            let row = crate::f0cklib::user_hall_row(&t.st, "alice", "hush", viewer.as_ref()).await.unwrap();
            assert_eq!(row.is_some(), sees, "{who}");
        }
        t.finish().await;
    }

    /// w0bm in a search: the tags it asked for lead back to the results (not the others, not negated
    /// ones), and /random from there is another result, still in the search.
    #[tokio::test]
    async fn w0bm_random_stays_in_a_search() {
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("frontend=w0bm; session={}", t.login(10).await);
        for (q, back) in [
            ("cats", ">cats</a>"),
            ("cat -lonely", ">cats</a>"),
            ("CA*", ">cats</a>"),
            ("lonely OR tag:cats", ">cats</a>"),
            ("-lonely", ">-lonely</a>"),
            ("sfw", ">sfw</a>"),
        ] {
            let q = crate::util::encode_uri_component(q);
            let b = t.get(&format!("/search/edgeItem002?q={q}"), Some(&ck)).await.body;
            assert!(b.contains("id=\"w0bm-context\" href=\"/random\""), "{q}");
            let marked: Vec<&str> = b.split("w0bm-searched").skip(1).map(|r| r.split("</a>").next().unwrap()).collect();
            assert_eq!(marked.len(), 1, "{q}");
            assert!(marked[0].contains(&format!("href=\"/search?q={q}\"")) && format!("{}</a>", marked[0]).ends_with(back), "{q}: {}", marked[0]);
        }
        // not in a search: nothing is marked
        assert!(!t.get("/tag/cats/edgeItem002", Some(&ck)).await.body.contains("w0bm-searched"));

        let req = axum::http::Request::builder()
            .uri("/random")
            .header("user-agent", BROWSER_UA)
            .header("cookie", &ck)
            .header("referer", "http://localhost/search/edgeItem002?q=cats")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await;
        assert_eq!(resp.headers()["location"], "/search/edgeItem003?q=cats");
        t.finish().await;
    }

    /// Unlisted items aren't in the ranking, and their number doesn't lead to their link.
    #[tokio::test]
    async fn unlisted_links_are_not_given_away() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql("INSERT INTO favorites (user_id, item_id) VALUES (10, 5), (11, 5), (12, 5), (13, 5), (10, 6), (11, 6), (12, 6), (13, 6)")
            .execute(t.db())
            .await
            .unwrap();
        let (alice, bob, root) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await), format!("session={}", t.login(12).await));
        for ck in [Some(alice.as_str()), Some(root.as_str())] {
            let b = t.get("/ranking", ck).await.body;
            assert!(b.contains("edgeItem002") && !b.contains("edgeItem005") && !b.contains("edgeItem006"), "{b}");
        }
        // bob guesses the number: no subscription, no comment
        let on = [("csrf_token", "testcsrf"), ("subscribed", "1")];
        assert_eq!(t.post("/api/subscribe/5", &on, &bob, true).await.status, 403);
        let comment = [("csrf_token", "testcsrf"), ("item_id", "5"), ("content", "hello")];
        assert_eq!(t.post("/api/comments", &comment, &bob, true).await.status, 403);
        // one from before that check doesn't show the link either
        sqlx::query("INSERT INTO comment_subscriptions (user_id, item_id) VALUES (11, 5), (11, 6), (11, 2)").execute(t.db()).await.unwrap();
        let b = t.get("/subscriptions", Some(&bob)).await.body;
        assert!(b.contains("edgeItem002") && !b.contains("edgeItem005") && !b.contains("edgeItem006"), "{b}");
        // through the link everything works
        assert_eq!(t.get("/edgeItem005", Some(&bob)).await.status, 200);
        for _ in 0..50 {
            let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM user_video_views WHERE user_id = 11 AND video_id = 5").fetch_one(t.db()).await.unwrap();
            if seen > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(t.post("/api/subscribe/5", &on, &bob, true).await.status, 200);
        assert_eq!(t.post("/api/comments", &comment, &bob, true).await.status, 200);
        assert!(t.get("/subscriptions", Some(&bob)).await.body.contains("edgeItem005"));
        // the owner needs no link
        assert_eq!(t.post("/api/subscribe/5", &on, &alice, true).await.status, 200);
        assert!(t.get("/subscriptions", Some(&alice)).await.body.contains("edgeItem005"));
        t.finish().await;
    }

    /// The picture of an unlisted item can't be found by its number, and no page, API answer or
    /// frontend tells its name to someone without the link.
    #[tokio::test]
    async fn unlisted_pictures_are_not_given_away() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let paths = t.st.cfg().paths.clone();
        for id in [2, 5] {
            std::fs::write(paths.t.join(crate::thumbs::file(id)), format!("PICTURE{id}")).unwrap();
        }
        // 5 is alice's; what bob may have to do with it: a favourite, a subscription and a notification
        // from before it was unlisted
        sqlx::raw_sql(
            "INSERT INTO favorites (user_id, item_id) VALUES (10, 5), (11, 5), (11, 2) ON CONFLICT DO NOTHING;
             INSERT INTO comment_subscriptions (user_id, item_id) VALUES (11, 5), (11, 2) ON CONFLICT DO NOTHING;
             INSERT INTO comments (id, item_id, user_id, content) VALUES (9101, 5, 10, 'on the unlisted one'), (9102, 2, 10, 'open words');",
        )
        .execute(t.db())
        .await
        .unwrap();
        let (alice, bob, root) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await), format!("session={}", t.login(12).await));
        let (open, secret) = (crate::thumbs::url(2), crate::thumbs::url(5));

        // by number: only through the lookup, which knows what the visitor may open
        for p in ["/t/2.webp", "/t/5.webp", "/ca/5.webp", "/t/5_blur.webp"] {
            assert_eq!(t.get(p, Some(&root)).await.status, 404, "{p}");
        }
        for (ck, sees) in [(None, false), (Some(&bob), false), (Some(&alice), true), (Some(&root), true)] {
            let ck = ck.map(String::as_str);
            assert_eq!(t.get("/api/v2/thumb/2", ck).await.location.as_deref(), Some(open.as_str()), "{ck:?}");
            for (p, to) in [("thumb/5", secret.clone()), ("thumb/5?blur=1", secret.replace(".webp", "_blur.webp")), ("cover/5", secret.replace("/t/", "/ca/"))]
            {
                let r = t.get(&format!("/api/v2/{p}"), ck).await;
                assert_eq!((r.status, r.location), if sees { (302, Some(to)) } else { (404, None) }, "{p} {ck:?}");
            }
        }
        assert_eq!(t.get(&open, None).await.body, "PICTURE2");
        assert_eq!(t.get(&secret, None).await.body, "PICTURE5", "with its name, which its page has");
        assert!(t.get("/edgeItem005", None).await.body.contains(&crate::thumbs::stem(5)));

        // as an avatar it would be shown to everyone
        let set = async |who: &str, id: &str| t.form("PUT", "/api/v2/settings/setAvatar", &[("csrf_token", "testcsrf"), ("avatar", id)], who, true).await;
        assert_eq!(set(&bob, "5").await.status, 404);
        let r = set(&bob, "2").await;
        assert!(r.status == 200 && r.body.contains(&format!("\"avatar_thumb\":\"{open}\"")), "{}", r.body);

        let pages = [
            "/",
            "/5",
            "/2",
            "/abyss",
            "/abyss/5",
            "/scroller",
            "/ranking",
            "/search?q=e",
            "/tags",
            "/tag/sfw",
            "/lists",
            "/user/alice",
            "/user/alice/uploads",
            "/user/alice/favs",
            "/user/bob/favs",
            "/user/alice/comments",
            "/user/alice/comments?json=true",
            "/activity",
            "/activity?json=true",
            "/subscriptions",
            "/notifications",
            "/api/notifications",
            "/api/v2/item/5",
            "/api/v2/item/2",
            "/api/v2/items/get",
            "/api/v2/recommendations",
            "/api/v2/random",
            "/api/v2/favs-feed?user=alice",
            "/api/v2/favs-feed?user=bob",
            "/api/v2/tag-feed?tag=sfw",
            "/ajax/item/5",
            "/ajax/item/2",
        ];
        let stem = crate::thumbs::stem(5);
        let mut shown = 0;
        for who in [None, Some(&bob)] {
            for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou"] {
                let ck = format!("{}frontend={fe}", who.map(|w| format!("{w}; ")).unwrap_or_default());
                for p in pages {
                    let r = t.get(p, Some(&ck)).await;
                    assert!(!r.body.contains(&stem), "{fe} {p} as {who:?}");
                    assert!(!r.body.contains("/t/2.webp") && !r.body.contains("/t/3.webp"), "{fe} {p}: a picture by number");
                    shown += usize::from(r.body.contains(&open));
                }
            }
        }
        assert!(shown > 60, "the public one's picture is on the pages: {shown}");
        std::fs::remove_dir_all(dir).unwrap();
        t.finish().await;
    }

    /// The key of the names is made once and kept, and files from before get their names at the start.
    #[tokio::test]
    async fn old_thumbnails_are_renamed_at_the_start() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let p = t.st.cfg().paths.clone();
        for d in [p.t.clone(), p.ca.clone(), p.pending.join("t"), p.deleted.join("t")] {
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("2.webp"), "PICTURE").unwrap();
        }
        let key = async || sqlx::query_scalar::<_, String>("SELECT value FROM site_settings WHERE key = 'secret:thumb_names'").fetch_all(t.db()).await.unwrap();
        crate::thumbs::init(&t.st).await.unwrap();
        let first = key().await;
        crate::thumbs::init(&t.st).await.unwrap();
        assert!(first.len() == 1 && first[0].len() == 64 && first == key().await);
        for d in [p.t.clone(), p.ca.clone(), p.pending.join("t"), p.deleted.join("t")] {
            assert!(!d.join("2.webp").exists() && d.join(crate::thumbs::file(2)).exists(), "{}", d.display());
        }
        let root = format!("session={}", t.login(12).await);
        for u in [crate::thumbs::url(2), "/mod/pending/t/2.webp".into(), "/mod/deleted/t/2.webp".into()] {
            assert_eq!(t.get(&u, Some(&root)).await.body, "PICTURE", "{u}");
        }
        // it isn't shown anywhere
        for u in ["/admin", "/admin/settings"] {
            assert!(!t.get(u, Some(&root)).await.body.contains(&first[0]), "{u}");
        }
        std::fs::remove_dir_all(dir).unwrap();
        t.finish().await;
    }

    /// The duplicates box lists only what the viewer can open.
    #[tokio::test]
    async fn duplicates_box_hides_what_the_viewer_cannot_open() {
        let Some(t) = open(|_| {}).await else { return };
        // 2 and 3 public, 5 unlisted, 6 private (both alice's), 7 admin-only, 8 inactive
        sqlx::query("UPDATE items SET phash = $1 WHERE id IN (2, 3, 5, 6, 7, 8)").bind("a7".repeat(128)).execute(t.db()).await.unwrap();
        // and an exact copy of item 2, private to alice
        sqlx::query("UPDATE items SET checksum = 'edge-2_bypass_1', visibility = 2, username = 'alice' WHERE id = 10").execute(t.db()).await.unwrap();
        for (uid, ids) in [(11, vec![3]), (10, vec![3, 5, 6, 10]), (12, vec![3, 5, 6, 7, 10])] {
            let s = crate::app::user_session(&t.st, uid).await.unwrap();
            let o = crate::f0cklib::FeedOpts { itemid: Some("2".into()), session: Some(&s), mode: Some(3), ..Default::default() };
            let v = crate::f0cklib::getf0ck(&t.st, &o).await.unwrap();
            let got: Vec<i64> = v["item"]["reposts"].as_array().unwrap().iter().filter_map(|r| r["id"].as_i64()).collect();
            assert_eq!(got, ids, "user {uid}: {v}");
        }
        t.finish().await;
    }

    /// /ajax/near (skipping through items fast, f0ck-core.js) names the same items in the same order as
    /// pressing next on every single one, in every kind of feed.
    #[tokio::test(flavor = "multi_thread")]
    async fn near_is_the_order_next_walks() {
        let Some(t) = super::open(|_| {}).await else { return };
        let bob = format!("session={}", t.login(11).await);
        let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap();
        let next = regex::Regex::new(r#"class="nav-next" href="[^"]*/([A-Za-z0-9_-]+)(?:\?[^"]*)?""#).unwrap();
        let mut walked = 0;
        for who in [None, Some(bob.as_str())] {
            for feed in ["mode=0", "mode=0&user=alice", "mode=0&tag=sfw", "mode=0&search=id:%3E0", "mode=3"] {
                let near = json(&t.get(&format!("/ajax/near/2?{feed}"), who).await.body);
                assert_eq!(near["success"], true, "{feed}: {near}");
                let list = near["near"].as_array().unwrap().clone();
                if list.is_empty() {
                    continue; // the search doesn't find it
                }
                let own = list.iter().position(|e| e["id"] == 2).unwrap_or_else(|| panic!("{feed}: {near}"));
                for pair in list[own..].windows(2) {
                    let key = pair[0]["key"].as_str().unwrap();
                    let item = json(&t.get(&format!("/ajax/item/{key}?{feed}"), who).await.body);
                    let html = item["html"].as_str().unwrap_or_else(|| panic!("{feed} {key}: {item}"));
                    assert_eq!(next.captures(html).map(|c| c[1].to_string()).as_deref(), pair[1]["key"].as_str(), "{feed} after {key}");
                    assert!(pair[1]["thumb"].as_str().unwrap().starts_with("/t/"), "{near}");
                    walked += 1;
                }
            }
        }
        assert!(walked > 5, "{walked}");
        // with the size, so the thumbnail can be shown in the item's proportions
        sqlx::raw_sql("UPDATE items SET width = 1600, height = 900 WHERE id = 2").execute(t.db()).await.unwrap();
        let near = json(&t.get("/ajax/near/2", None).await.body);
        let own = near["near"].as_array().unwrap().iter().find(|e| e["id"] == 2).unwrap().clone();
        assert_eq!((&own["w"], &own["h"], &own["image"]), (&1600.into(), &900.into(), &true.into()), "{own}");
        // the title for the window that turns along; without one, whether the visitor could give it one
        sqlx::raw_sql("UPDATE items SET title = '<b>two</b>' WHERE id = 2; UPDATE items SET title = NULL WHERE id = 1").execute(t.db()).await.unwrap();
        let admin = format!("session={}", t.login(12).await);
        for (who, edit) in [(None, false), (Some(admin.as_str()), true)] {
            let near = json(&t.get("/ajax/near/2?mode=3", who).await.body);
            let list = near["near"].as_array().unwrap();
            let own = list.iter().find(|e| e["id"] == 2).unwrap();
            assert_eq!((&own["title"], &own["edit"]), (&"<b>two</b>".into(), &serde_json::Value::Null), "{own}");
            assert!(own.get("username").is_none());
            if let Some(bare) = list.iter().find(|e| e["title"].is_null()) {
                assert_eq!(bare["edit"], edit, "{bare}");
            }
        }
        // no order to skip through in random mode; an item the visitor can't open tells nothing
        assert_eq!(json(&t.get("/ajax/near/2?random=1", None).await.body)["near"], serde_json::json!([]));
        assert!(json(&t.get("/ajax/near/5", None).await.body)["near"].is_null());
        t.finish().await;
    }

    /// With names shown too, a Telegram chat isn't named: a private one is called like the person.
    #[tokio::test]
    async fn telegram_chats_are_not_named() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(
            "UPDATE items SET usernetwork = 'telegram', userchannel = 'zqchat' WHERE id = 2;
             UPDATE items SET usernetwork = 'irc.example', userchannel = '#zqroom' WHERE id = 3;",
        )
        .execute(t.db())
        .await
        .unwrap();
        for (page, room) in [("/2", "zqchat"), ("/api/v2/item/2", "zqchat"), ("/3", "#zqroom"), ("/api/v2/item/3", "#zqroom")] {
            let r = t.get(page, Some("frontend=f0ckv2")).await;
            assert_eq!((r.status, r.body.contains(room)), (200, room == "#zqroom"), "{page}");
        }
    }

    /// With names hidden from guests, no page, API answer or frontend tells who uploaded, favourited,
    /// tagged or commented.
    #[tokio::test]
    async fn anonymized_guests_see_no_names() {
        let Some(t) = open(|c| {
            c["main"]["guest_anonymize"] = true.into();
            c["enable_anonymous_access"] = true.into();
            c["anonymous_permissions"] = serde_json::json!({ "anonymize_users": true });
            c["websrv"]["userhalls_enabled"] = true.into();
            c["websrv"]["halls_enabled"] = true.into();
        })
        .await
        else {
            return;
        };
        sqlx::raw_sql(
            r#"UPDATE items SET username = 'zqname' WHERE username = 'alice';
               UPDATE "user" SET "user" = 'zqname', login = 'zqname' WHERE id = 10;
               INSERT INTO user_options (user_id, display_name, mode, theme) VALUES (10, 'ZqName', 0, 'f0ck') ON CONFLICT (user_id) DO UPDATE SET display_name = 'ZqName';
               INSERT INTO favorites (user_id, item_id) VALUES (10, 2), (10, 3) ON CONFLICT DO NOTHING;
               INSERT INTO comments (item_id, user_id, content) VALUES (2, 10, 'hello there'), (3, 10, 'hi');
               UPDATE tags_assign SET user_id = 10;
               -- a private chat is named after the person; f0ck-rs wrote the network in lower case
               UPDATE items SET usernetwork = 'telegram', userchannel = 'zqname' WHERE id = 2;
               UPDATE items SET usernetwork = 'irc.example', userchannel = 'zqname' WHERE id = 3;
               INSERT INTO "user" (id, login, "user", password, admin, is_moderator, activated) VALUES (77, 'anon_77', 'anon_77', '!', false, false, true);
               INSERT INTO user_options (user_id, mode, theme) VALUES (77, 3, 'f0ck');
               INSERT INTO anon_identities (user_id, credential_id, fingerprint) VALUES (77, 'c77', 'f77');
               INSERT INTO notifications (user_id, type, reference_id, item_id) SELECT 77, 'mention', id, item_id FROM comments WHERE user_id = 10 AND content = 'hello there';"#,
        )
        .execute(t.db())
        .await
        .unwrap();
        // bob quotes zqname: as the button writes it, with the quoted text taken out, and quoting the quote
        sqlx::raw_sql(
            r#"INSERT INTO comments (id, item_id, user_id, content) VALUES (9100, 2, 10, 'quote me');
               INSERT INTO comments (id, item_id, user_id, content) VALUES
                 (9101, 2, 11, E'>>9100 \n>ZqName\n>quote me\nbutton'),
                 (9102, 2, 11, E'>>9100\r\n>zqname\r\nedited'),
                 (9103, 2, 11, E'>>9101 \n>bob\n>>>9100 \n>>ZqName\n>>quote me\n>button\nnested'),
                 (9104, 2, 11, E'>>9100 \n>just green\nkept'),
                 (9105, 2, 11, '@zqname and [@ZqName] me@example.com');
               INSERT INTO notifications (user_id, type, reference_id, item_id) SELECT 77, 'mention', id, item_id FROM comments WHERE id > 9100;"#,
        )
        .execute(t.db())
        .await
        .unwrap();
        let anon = format!("; session={}", t.login(77).await);
        let mut hits = vec![];
        let pages = [
            "/",
            "/2",
            "/3",
            "/edgeItem002",
            "/random",
            "/ranking",
            "/search?q=e",
            "/search?q=user:zqnam",
            "/tags",
            "/tag/sfw",
            "/tag/sfw/2",
            "/tag/sfw?tagger=zqnam",
            "/lists",
            "/scroller",
            "/abyss",
            "/image",
            "/audio",
            "/video",
            "/picdump",
            "/upload",
            "/about",
            "/comments",
            "/activity",
            "/ajax/activity",
            "/activity-frame",
            "/ajax/items",
            "/ajax/item/2",
            "/ajax/item/3",
            "/ajax/item/random",
            "/ajax/search?q=e",
            "/item-lists/2",
            "/2?meta=1",
            "/api/comments/2",
            "/api/comments/2/html",
            "/api/comments/3",
            "/api/comment/1",
            "/api/comment/2",
            "/api/comment/3",
            "/api/comment/9101",
            "/api/comment/9102",
            "/api/comment/9103",
            "/api/comment/9105",
            "/notifications",
            "/activity?json=true",
            "/api/comments/recent",
            "/api/activity",
            "/api/notifications",
            "/api/tags?q=s",
            "/api/v2/random",
            "/api/v2/items/get",
            "/api/v2/item/2",
            "/api/v2/item/3",
            "/api/v2/item-page?id=2",
            "/api/v2/orakel/user",
            "/api/v2/favs-feed",
            "/api/v2/random-pool",
            "/api/v2/tag-feed?tag=sfw",
            "/api/v2/recommendations",
            "/api/v2/search/preview?q=e",
            "/api/v2/items/suggest?q=2",
            "/api/v2/users/suggest?q=zq",
            "/api/v2/scroller/feed",
            "/api/v2/scroller/tags",
            "/api/v2/scroller/meta",
            "/api/v2/tags/2",
            "/api/v2/favs/2",
            "/api/v2/item/2/favs",
            "/api/v2/recommend",
            "/api/v2/recommendations/2",
            "/api/v2/search?q=zq",
            "/api/v2/tags/suggest?q=s",
            "/api/v2/user/zqnam",
            "/api/v2/ranking",
            "/api/v2/sidebar",
            "/manifest.json",
        ];
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou"] {
            for (who, p) in ["", anon.as_str()].into_iter().flat_map(|w| pages.map(|p| (w, p))) {
                let r = t.get(p, Some(&format!("frontend={fe}{who}"))).await;
                let low = r.body.to_lowercase();
                if let Some(i) = low.find("zqname") {
                    let from = (0..=i.saturating_sub(110)).rev().find(|n| low.is_char_boundary(*n)).unwrap_or(0);
                    hits.push(format!("{fe}{} {p} ({}): …{}", if who.is_empty() { "" } else { " anon" }, r.status, low[from..i + 6].replace('\n', " ")));
                }
            }
        }
        assert!(hits.is_empty(), "{} pages show the name:\n{}", hits.len(), hits.join("\n"));
        // the quotes are there, without the name; whoever may see names still reads them
        let list = async |who: Option<&str>| t.get("/api/comments/2", who).await.body;
        let guest = list(None).await;
        for part in [
            r">>9100 \n>anonymous\n>quote me\nbutton",
            r">>9100\r\n>anonymous\r\nedited",
            r">>>9100 \n>>anonymous\n>>quote me",
            r">just green\nkept",
            "@anonymous and [@anonymous] me@example.com",
        ] {
            assert!(guest.contains(part), "{part}: {guest}");
        }
        assert!(list(Some(&format!("session={}", t.login(12).await))).await.contains(r">>9100 \n>ZqName\n>quote me"));
        // nor does the author's number or picture, or asking for the items of a name
        for p in ["/api/comments/2", "/activity?json=true"] {
            let v: Value = serde_json::from_str(&t.get(p, None).await.body).unwrap();
            let list = v["comments"].as_array().unwrap();
            assert!(!list.is_empty(), "{p}");
            for c in list {
                assert!(c["user_id"].is_null() && c["banner_file"].is_null() && c["avatar_file"].is_null(), "{p}: {c}");
            }
        }
        for who in [None, Some(&anon[2..])] {
            for p in ["/ajax/items?user=zqname", "/ajax/items?user=zqname&fav=true", "/ajax/items?tag=sfw&tagger=zqname"] {
                let b = t.get(p, who).await.body;
                assert!(!b.contains("edgeItem0"), "{p}: {b}");
            }
            assert!(t.get("/ajax/items", who).await.body.contains("edgeItem002"));
            for p in ["/api/v2/random?user=zqname", "/api/v2/favs-feed?user=zqname"] {
                let v: Value = serde_json::from_str(&t.get(p, who).await.body).unwrap();
                assert!(v["items"].as_array().is_none_or(Vec::is_empty), "{p}: {v}");
            }
            assert_eq!(t.get("/ajax/item/2?user=zqname", who).await.status, 200, "the item itself opens");
        }
        t.finish().await;
    }

    /// An item someone can't open: no fav, no list entry, and a notification about it says so.
    #[tokio::test]
    async fn closed_items_stay_closed() {
        let Some(t) = open(|c| c["websrv"]["userhalls_enabled"] = true.into()).await else { return };
        let bob = format!("session={}", t.login(11).await);
        sqlx::raw_sql(
            "INSERT INTO user_halls (user_id, name, slug) VALUES (11, 'Mine', 'mine');
             INSERT INTO comments (id, item_id, user_id, content) VALUES (9001, 6, 10, 'private words'), (9002, 2, 10, 'open words');
             INSERT INTO notifications (user_id, type, reference_id, item_id) VALUES (11, 'mention', 9001, 6), (11, 'mention', 9002, 2);",
        )
        .execute(t.db())
        .await
        .unwrap();
        // 2 is public, 5 unlisted (bob doesn't have its link), 6 private
        for (id, open) in [("2", true), ("5", false), ("6", false)] {
            let r = t.post("/api/v2/togglefav", &[("csrf_token", "testcsrf"), ("postid", id), ("action", "add")], &bob, true).await;
            assert_eq!(r.status == 200, open, "fav {id}: {}", r.body);
            let r = t.post("/api/v2/me/list-items", &[("csrf_token", "testcsrf"), ("item_id", id), ("hall", "mine"), ("action", "add")], &bob, true).await;
            assert_eq!(r.status == 200, open, "list {id}: {}", r.body);
        }
        let favs: Vec<i32> = sqlx::query_scalar("SELECT item_id FROM favorites WHERE user_id = 11 AND item_id IN (5, 6)").fetch_all(t.db()).await.unwrap();
        assert!(favs.is_empty());
        let b = t.get("/api/notifications", Some(&bob)).await.body;
        assert!(b.contains("open words") && b.contains("\"unavailable\":true") && !b.contains("private words") && !b.contains("edgeItem006"), "{b}");
        for fe in ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou"] {
            let b = t.get("/notifications?tab=user", Some(&format!("{bob}; frontend={fe}"))).await.body;
            assert!(
                b.to_lowercase().contains("unavailable") && b.contains("edgeItem002") && !b.contains("edgeItem006") && !b.contains("private words"),
                "{fe}"
            );
        }
        t.finish().await;
    }

    /// "Already uploaded" names the existing item only to those who can open it.
    #[tokio::test]
    async fn duplicates_name_no_closed_item() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::query("UPDATE items SET src = 'https://example.com/' || id WHERE id IN (2, 5, 6)").execute(t.db()).await.unwrap();
        let (alice, bob) = (t.login(10).await, t.login(11).await);
        // 2 is public, 5 unlisted, 6 private; both of the latter are alice's
        for (id, bob_sees) in [(2, true), (5, false), (6, false)] {
            for (who, sees) in [(&alice, true), (&bob, bob_sees)] {
                let url = format!("https://example.com/{id}");
                let f = [("csrf_token", "testcsrf"), ("url", url.as_str()), ("rating", "sfw"), ("tags", "one,two,three,four,five")];
                let r = t.post("/api/v2/upload-url", &f, &format!("session={who}"), true).await;
                assert_eq!(r.status, 409, "{id}: {}", r.body);
                assert_eq!(r.body.contains(&format!("\"repost\":{id}")), sees, "{id}: {}", r.body);
            }
            let public = crate::f0cklib::openable_id(&t.st, None, id).await.unwrap();
            assert_eq!(public.is_some(), id == 2, "a chat is told of public ones: {id}");
        }
        t.finish().await;
    }

    /// Unused invites take a slot, requests sent together can't share the last one, and invites
    /// asked for on Matrix count the same.
    #[tokio::test]
    async fn invites_take_slots() {
        let Some(t) = open(|c| {
            c["websrv"]["enable_user_invites"] = true.into();
            c["websrv"]["user_invite_slots"] = 2.into();
            c["websrv"]["invite_criteria"] = serde_json::json!({ "uploads": 0, "age_days": 0, "comments": 0, "tags": 0 });
        })
        .await
        else {
            return;
        };
        let bob = format!("session={}", t.login(11).await);
        let create = async || t.post("/api/v2/settings/invites/create", &[("csrf_token", "testcsrf")], &bob, true).await;
        let made = futures::future::join_all((0..6).map(|_| create())).await;
        assert_eq!(made.iter().filter(|r| r.status == 200).count(), 2, "{:?}", made.iter().map(|r| &r.body).collect::<Vec<_>>());
        let b = t.get("/api/v2/settings/invites", Some(&bob)).await.body;
        assert!(b.contains("\"slots_consumed\":2") && b.contains("\"slots_available\":0"), "{b}");
        let session = crate::app::user_session(&t.st, 11).await.unwrap();
        let matrix =
            async || crate::routes::apiv2::settings::create_invite(&t.st, &session, Some((crate::bot::Kind::Matrix, "@bob:example.org"))).await.unwrap();
        assert!(matrix().await.is_err());
        // deleted: free again
        let id: i32 = sqlx::query_scalar("SELECT min(id) FROM invite_tokens WHERE created_by = 11").fetch_one(t.db()).await.unwrap();
        let r = t.post("/api/v2/settings/invites/delete", &[("csrf_token", "testcsrf"), ("id", &id.to_string())], &bob, true).await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(matrix().await.is_ok() && matrix().await.is_err());
        // used 31 days ago, or run out unused: free as well
        sqlx::raw_sql(
            "UPDATE invite_tokens SET is_used = true, used_at = now() - interval '31 days' WHERE created_by_matrix IS NOT NULL;
             UPDATE invite_tokens SET created_at = 1 WHERE created_by_matrix IS NULL;",
        )
        .execute(t.db())
        .await
        .unwrap();
        assert!(matrix().await.is_ok() && matrix().await.is_ok() && matrix().await.is_err());
        // admins have no limit
        let root = crate::app::user_session(&t.st, 12).await.unwrap();
        for _ in 0..3 {
            assert!(crate::routes::apiv2::settings::create_invite(&t.st, &root, None).await.unwrap().is_ok());
        }
        t.finish().await;
    }

    /// The criteria hold for `!invite` too.
    #[tokio::test]
    async fn invites_need_the_criteria() {
        let Some(t) = open(|c| {
            c["websrv"]["enable_user_invites"] = true.into();
            c["websrv"]["invite_criteria"] = serde_json::json!({ "uploads": 100_000, "age_days": 0, "comments": 0, "tags": 0 });
        })
        .await
        else {
            return;
        };
        let bob = crate::app::user_session(&t.st, 11).await.unwrap();
        assert!(crate::routes::apiv2::settings::create_invite(&t.st, &bob, Some((crate::bot::Kind::Matrix, "@bob:example.org"))).await.unwrap().is_err());
        t.finish().await;
    }

    /// The API tells a file's original name and sums to its uploader and staff, unless switched on.
    #[tokio::test]
    async fn api_keeps_raw_data() {
        for on in [false, true] {
            let Some(t) = open(|c| c["websrv"]["api_raw_data"] = on.into()).await else { return };
            sqlx::query("UPDATE items SET original_filename = 'holiday.jpg', username = 'alice' WHERE id = 2").execute(t.db()).await.unwrap();
            for (uid, own) in [(10, true), (11, false), (12, true)] {
                let b = t.get("/api/v2/item/2", Some(&format!("session={}", t.login(uid).await))).await.body;
                assert_eq!(b.contains("holiday.jpg") && b.contains("\"checksum\""), own || on, "user {uid}, on: {on}: {b}");
            }
            t.finish().await;
        }
    }

    /// `_` and `%` in a profile's address are letters, not wildcards.
    #[tokio::test]
    async fn profile_names_are_no_patterns() {
        let Some(t) = open(|_| {}).await else { return };
        let bob = format!("session={}", t.login(11).await);
        assert_eq!(t.get("/user/ALICE", Some(&bob)).await.status, 200);
        for p in ["/user/a_ice", "/user/al%25"] {
            assert_eq!(t.get(p, Some(&bob)).await.status, 404, "{p}");
        }
        t.finish().await;
    }

    /// Only approved uploads count towards the trusted threshold.
    #[tokio::test]
    async fn pending_uploads_earn_no_trust() {
        let Some(t) = open(|_| {}).await else { return };
        t.st.settings.set_trusted_uploads(&serde_json::json!(3));
        let below = async || crate::routes::uploads::below_trust(&t.st, "newbie").await;
        assert!(below().await);
        sqlx::raw_sql(
            "INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active) \
             SELECT i, '', 'n' || i, 'image/jpeg', 1, 'n-' || i, 'newbie', 'web', 'web', 1700000000, false FROM generate_series(900, 904) i",
        )
        .execute(t.db())
        .await
        .unwrap();
        assert!(below().await, "five waiting uploads");
        sqlx::query("UPDATE items SET active = true WHERE id IN (900, 901, 902)").execute(t.db()).await.unwrap();
        assert!(!below().await, "three approved");
        sqlx::query("UPDATE items SET is_deleted = true WHERE id = 900").execute(t.db()).await.unwrap();
        assert!(below().await, "one of them deleted");
        t.finish().await;
    }

    /// Uploads arriving together can't all slip under the quota.
    #[tokio::test]
    async fn upload_quota_holds_for_parallel_uploads() {
        let Some(t) = open(|_| {}).await else { return };
        let up = async |i: i32| {
            let q = crate::sql!(
                "INSERT INTO items (src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active) VALUES ('', ",
                format!("q{i}"),
                ", 'image/jpeg', 1, ",
                format!("q-{i}"),
                ", 'eager', 'web', 'web', ",
                crate::util::now_secs() as i32,
                ", true) RETURNING id"
            );
            crate::routes::uploads::insert_in_quota(&t.st, "eager", Some(2), q).await.unwrap()
        };
        let ids = futures::future::join_all((0..6).map(up)).await;
        assert_eq!(ids.iter().flatten().count(), 2, "{ids:?}");
        assert_eq!(crate::routes::uploads::count_recent_uploads(&t.st, "eager").await.unwrap(), 2);
        t.finish().await;
    }

    /// Attempts from one IPv6 network count together.
    #[tokio::test]
    async fn login_attempts_count_per_ipv6_network() {
        let Some(t) = open(|_| {}).await else { return };
        for i in 1..=5 {
            crate::security::record_attempt(&t.st, &format!("2001:db8:1:2::{i}"), Some(&format!("user{i}")), "login", false).await;
        }
        assert!(crate::security::is_rate_limited(&t.st, "2001:db8:1:2:ffff::9", None, "login").await);
        assert!(!crate::security::is_rate_limited(&t.st, "2001:db8:1:3::1", None, "login").await);
        t.finish().await;
    }

    /// /admin/logins lists the locks as the login enforces them, finds an address by its IP, and its
    /// button lets that address (only that one) in again.
    #[tokio::test]
    async fn admins_remove_login_locks() {
        use crate::security::{AuthGate, auth_gate, record_attempt};
        let Some(t) = open(|_| {}).await else { return };
        let ck = format!("session={}", t.login(12).await);
        let captcha = crate::cap::kind(&t.st.cfg(), crate::cap::Place::Login, None) != crate::cap::Kind::Off;
        let max = if captcha { 30 } else { 5 };
        for _ in 0..max {
            record_attempt(&t.st, "203.0.113.9", Some("alice"), "login", false).await;
        }
        assert!(matches!(auth_gate(&t.st, "203.0.113.9", "login", captcha, false).await, AuthGate::Locked));
        let rule = crate::security::lock_rules(&t.st.cfg()).into_iter().find(|r| r.kind == "login" && r.column == "ip_hash").unwrap();
        assert_eq!(rule.locked, Some(max), "the page's limit is the login's");
        for _ in 0..30 {
            record_attempt(&t.st, "203.0.113.10", Some("bob"), "login", false).await;
        }
        // older than the window: listed, but no part of the lock
        sqlx::query("INSERT INTO login_attempts (ip_hash, username, type, success, attempted_at) SELECT ip_hash, 'old-try', 'login', false, now() - interval '3 days' FROM login_attempts WHERE username = 'alice' LIMIT 1")
            .execute(t.db())
            .await
            .unwrap();
        let hash = &crate::security::attempt_hashes(&t.st.cfg(), "203.0.113.9").unwrap()[0];

        let all = t.get("/admin/logins", Some(&ck)).await;
        assert_eq!(all.status, 200);
        assert!(all.body.contains(">alice</span>") && all.body.contains(">bob</span>") && all.body.matches("Unlock</button>").count() == 2);
        assert!(!all.body.contains(" older</span>"), "every attempt is accounted for");
        for q in ["203.0.113.9", "alice", hash] {
            let p = t.get(&format!("/admin/logins?q={q}"), Some(&ck)).await.body;
            assert!(p.contains(">alice</span>") && !p.contains(">bob</span>"), "{q}");
        }
        let p = t.get("/admin/logins?q=old-try", Some(&ck)).await.body;
        assert!(p.contains("old-try") && p.contains("no such account"));
        assert!(t.get("/admin/logins?q=203.0.113.77", Some(&ck)).await.body.contains("Nothing matches these filters."));

        let fields = [("by", "ip"), ("value", hash.as_str()), ("csrf_token", "testcsrf")];
        let alice = format!("session={}", t.login(10).await);
        t.post("/api/v2/admin/logins/unlock", &fields, &alice, true).await;
        assert!(matches!(auth_gate(&t.st, "203.0.113.9", "login", captcha, false).await, AuthGate::Locked), "only admins");
        assert_ne!(t.get("/admin/logins", Some(&alice)).await.status, 200);

        let p = t.post("/api/v2/admin/logins/unlock", &fields, &ck, true).await;
        assert!(p.body.contains("Unlocked."), "{} {}", p.status, p.body);
        assert!(matches!(auth_gate(&t.st, "203.0.113.9", "login", captcha, false).await, AuthGate::Open { failures: 0, .. }));
        assert!(matches!(auth_gate(&t.st, "203.0.113.10", "login", captcha, false).await, AuthGate::Locked));
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM login_attempts WHERE username = 'old-try'").fetch_one(t.db()).await.unwrap();
        assert_eq!(left, 1, "older attempts stay in the list");
        let logged: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'admin_remove_login_lock'").fetch_one(t.db()).await.unwrap();
        assert_eq!(logged, 1);

        // the board password's limit counts the running try too, so it locks at four stored ones
        for _ in 0..4 {
            record_attempt(&t.st, "203.0.113.11", None, "board_delete", false).await;
        }
        let p = t.get("/admin/logins?kind=board_delete", Some(&ck)).await.body;
        assert!(p.contains("Unlock</button>"));
        t.finish().await;
    }

    /// Bans from /admin/logins: the hash of an address or of its subnet is enough, for IPv6 too.
    #[tokio::test]
    async fn bans_from_the_failed_logins() {
        use crate::security::{is_ip_banned, record_attempt};
        for hashed in [true, false] {
            let Some(t) = open(|c| c["websrv"]["hash_user_ips"] = hashed.into()).await else { return };
            let ck = format!("session={}", t.login(12).await);
            for ip in ["203.0.113.9", "203.0.113.9", "203.0.113.20", "198.51.100.1", "2001:db8:1:2::1"] {
                record_attempt(&t.st, ip, Some("alice"), "login", false).await;
            }
            let stored: Vec<(String, String)> = sqlx::query_as("SELECT ip_hash, subnet FROM login_attempts ORDER BY id").fetch_all(t.db()).await.unwrap();
            assert_eq!(stored[0].1, stored[2].1, "one subnet");
            assert_ne!(stored[0].1, stored[3].1);
            assert!(stored[0].1.ends_with("/24") && stored[4].1.ends_with("/48"));

            let p = t.get("/admin/logins?view=subnets&sort=most", Some(&ck)).await.body;
            assert!(p.contains("3&times; from 2 addresses") && p.contains("from 3 subnets"));
            assert!(p.find(&stored[0].1) < p.find(&stored[3].1), "the worst first");
            // a real address finds its subnet
            let p = t.get("/admin/logins?view=subnets&q=203.0.113.77", Some(&ck)).await.body;
            assert!(p.contains(&stored[0].1) && !p.contains(&stored[3].1));

            let send = |path: &'static str, ip: String| {
                let (t, ck) = (&t, &ck);
                async move { t.post(path, &[("ip", ip.as_str()), ("duration", "permanent"), ("csrf_token", "testcsrf")], ck, true).await.body }
            };
            let (ban, unban) = ("/api/v2/admin/bans/ip/ban", "/api/v2/admin/bans/ip/unban");
            // one address
            assert!(send(ban, stored[0].0.clone()).await.contains("true"));
            assert!(is_ip_banned(&t.st, "203.0.113.9").await.is_some() && is_ip_banned(&t.st, "203.0.113.20").await.is_none());
            assert!(t.get("/admin/logins", Some(&ck)).await.body.contains(">IP banned<"));
            // its subnet
            assert!(send(ban, stored[0].1.clone()).await.contains("true"));
            assert!(is_ip_banned(&t.st, "203.0.113.200").await.is_some() && is_ip_banned(&t.st, "203.0.114.9").await.is_none());
            assert!(t.get("/admin/logins", Some(&ck)).await.body.contains(">Subnet banned<"));
            assert!(t.get("/admin/bans", Some(&ck)).await.body.contains(&stored[0].1));
            for ip in [&stored[0].0, &stored[0].1] {
                assert!(send(unban, ip.clone()).await.contains("true"));
            }
            assert!(is_ip_banned(&t.st, "203.0.113.9").await.is_none());
            // an IPv6 row stands for a /64
            assert!(send(ban, stored[4].0.clone()).await.contains("true"));
            assert!(is_ip_banned(&t.st, "2001:db8:1:2:ffff::9").await.is_some() && is_ip_banned(&t.st, "2001:db8:1:3::1").await.is_none());
            // never the admin's own
            let own = crate::security::hash_ip(&t.st.cfg(), "127.0.0.1");
            assert!(send(ban, own).await.contains("your own address"));
            assert!(crate::security::subnet_hash(&t.st.cfg(), "127.0.0.1").is_none());
            t.finish().await;
        }
    }

    /// A banned address can't log in, register or reset a password without a session either, and is
    /// told why; its tries never reach the password check.
    #[tokio::test]
    async fn banned_guests_cant_try_passwords() {
        let Some(t) = open(|c| c["test_ban_localhost"] = true.into()).await else { return };
        let fields = [("username", "alice"), ("password", "wrong-guess")];
        let tries = || async { sqlx::query_scalar::<_, i64>("SELECT count(*) FROM login_attempts").fetch_one(t.db()).await.unwrap() };
        assert!(!t.post("/login", &fields, "", true).await.body.contains("banned"));
        assert_eq!(tries().await, 1);

        sqlx::query("INSERT INTO banned_ips (ip, ip_hash, reason) VALUES ($1, $1, 'guessing')")
            .bind(crate::security::hash_ip(&t.st.cfg(), "127.0.0.1"))
            .execute(t.db())
            .await
            .unwrap();
        for path in ["/login", "/login/", "/register", "/register/passkey", "/forgot-password", "/reset-password"] {
            let p = t.post(path, &fields, "", true).await;
            assert!(p.body.contains("\"banned\":true") && p.body.contains("guessing"), "{path}: {} {}", p.status, p.body);
            let p = t.post(path, &fields, "", false).await;
            assert_eq!((p.status, p.location.as_deref()), (303, Some("/banned")), "{path}");
        }
        assert_eq!(tries().await, 1, "nothing was checked");
        assert!(t.get("/banned", None).await.body.contains("guessing"));
        t.finish().await;
    }

    /// Address ranges can be banned and unbanned, with hashed IPs as well.
    #[tokio::test]
    async fn subnet_bans() {
        for hashed in [false, true] {
            let Some(t) = open(|c| c["websrv"]["hash_user_ips"] = hashed.into()).await else { return };
            let root = format!("session={}", t.login(12).await);
            let banned = async |ip: &str| crate::security::is_ip_banned(&t.st, ip).await.is_some();
            let ban = async |ip: &str| {
                let f = [("csrf_token", "testcsrf"), ("ip", ip), ("reason", "abuse"), ("duration", "24")];
                t.post("/api/v2/admin/bans/ip/ban", &f, &root, true).await.body
            };
            for ip in ["203.0.113.77/24", "2001:db8:5::1/48", "198.51.100.7", "192.0.2.4/32"] {
                let b = ban(ip).await;
                assert!(b.contains("\"success\":true"), "{ip}: {b}");
            }
            for ip in ["203.0.113.1", "::ffff:203.0.113.200", "2001:db8:5:99::1", "198.51.100.7", "192.0.2.4"] {
                assert!(banned(ip).await, "{ip} (hashed: {hashed})");
            }
            for ip in ["203.0.114.1", "2001:db8:6::1", "198.51.100.8", "192.0.2.5", "unknown"] {
                assert!(!banned(ip).await, "{ip} (hashed: {hashed})");
            }
            // refused: nonsense, half the internet, the admin's own network
            for ip in ["203.0.113.0/99", "0.0.0.0/0", "127.0.0.0/8"] {
                let b = ban(ip).await;
                assert!(b.contains("\"success\":false"), "{ip}: {b}");
            }
            let page = t.get("/admin/bans", Some(&root)).await.body;
            assert!(page.contains("203.0.113.0/24"), "{page}");
            assert_eq!(page.contains("192.0.2.4"), !hashed, "a /32 is a single address");
            t.post("/api/v2/admin/bans/ip/unban", &[("csrf_token", "testcsrf"), ("ip", "203.0.113.0/24")], &root, true).await;
            assert!(!banned("203.0.113.1").await);
            sqlx::query("UPDATE banned_ips SET expires_at = now() - interval '1 minute'").execute(t.db()).await.unwrap();
            assert!(!banned("2001:db8:5:99::1").await, "run out");
            t.finish().await;
        }
    }

    /// An open session alone can't set a password on a passkey-only account.
    #[tokio::test]
    async fn passkey_only_accounts_confirm_a_new_password() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(
            "INSERT INTO webauthn_credentials (id, user_id, cred_id, user_handle, passkey) VALUES (900, 11, 'x', '00000000-0000-0000-0000-000000000001', '{}')",
        )
        .execute(t.db())
        .await
        .unwrap();
        sqlx::query(r#"UPDATE "user" SET password = $1 WHERE id = 11"#).bind(crate::routes::apiv2::settings::PASSWORD_DISABLED).execute(t.db()).await.unwrap();
        let bob = format!("session={}", t.login(11).await);
        let pw = "a long enough password 1";
        let f = [("csrf_token", "testcsrf"), ("new_password", pw), ("new_password_confirm", pw)];
        let p = t.form("PUT", "/api/v2/settings/password", &f, &bob, true).await;
        assert_eq!(p.status, 403, "{}", p.body);
        assert!(p.body.contains("\"reauth\":\"passkey\""), "{}", p.body);
        let now: String = sqlx::query_scalar(r#"SELECT password FROM "user" WHERE id = 11"#).fetch_one(t.db()).await.unwrap();
        assert_eq!(now, crate::routes::apiv2::settings::PASSWORD_DISABLED);
        t.finish().await;
    }

    /// Private society and maintenance: nothing but the login page itself under the login page's address.
    #[tokio::test]
    async fn gates_have_no_way_around() {
        const PATHS: [&str; 6] =
            ["/activity?json=true", "/api/comments/2", "/api/comment/1", "/api/comments/2/html", "/user/alice/comments?json=true", "/messages/alice"];
        for maintenance in [false, true] {
            let Some(t) = open(|c| c["websrv"]["private_society"] = (!maintenance).into()).await else { return };
            let root = format!("session={}", t.login(12).await);
            if maintenance {
                t.st.settings.update(|s| s.maintenance.enabled = true);
            }
            for before in ["", "/login", "/logout", "/register", "/banned", "/forgot-password", "/api/cap", "/api/v2/auth", "/activate", "/x"] {
                for path in PATHS {
                    let p = t.get(&format!("{before}{path}"), None).await;
                    assert!(p.status != 200 || !p.body.contains("alice"), "{before}{path}: {} {}", p.status, p.body);
                    assert!(!p.body.contains("\"comments\"") && !p.body.contains("\"comment\""), "{before}{path}: {}", p.body);
                }
            }
            assert_ne!(t.get("/login?form", None).await.status, 502, "signing in stays possible");
            assert_eq!(t.get("/activity?json=true", Some(&root)).await.status, 200, "members still see it");
            t.finish().await;
        }
    }

    /// Wrong logins from elsewhere can't lock an account's owner out: the captcha they then need is
    /// one the server gives them.
    #[tokio::test]
    async fn failed_logins_elsewhere_dont_lock_the_owner_out() {
        let Some(t) = open(|_| {}).await else { return };
        let pw = "correct horse battery staple 1";
        sqlx::query(r#"UPDATE "user" SET password = $1 WHERE id = 11"#).bind(crate::util::hash_password(pw.into()).await).execute(t.db()).await.unwrap();
        let login = async |ip: &str, pw: &str, token: &str| {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/login")
                .header("host", "localhost")
                .header("x-real-ip", ip)
                .header("x-requested-with", "XMLHttpRequest")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from(format!("username=bob&password={}&cap-token={token}", pw.replace(' ', "+"))))
                .unwrap();
            let r = crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await;
            let signed_in =
                r.headers().get_all("set-cookie").iter().any(|c| c.to_str().is_ok_and(|c| c.starts_with("session=") && !c.starts_with("session=;")));
            let body = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
            (signed_in, String::from_utf8_lossy(&body).into_owned())
        };
        let (owner, attacker) = ("203.0.113.50", "198.51.100.10");
        for _ in 0..5 {
            assert!(!login(attacker, "wrong", "").await.0);
        }
        // the owner needs a captcha, and the kind their address gets is enough
        let (ok, body) = login(owner, pw, "").await;
        assert!(!ok && body.contains("\"captcha\":true"), "{body}");
        assert!(!crate::security::needs_hard_captcha(&t.st, owner).await);
        assert!(login(owner, pw, &crate::cap::test_token(false)).await.0);
        // the address with the failures still needs a hard one
        assert!(crate::security::needs_hard_captcha(&t.st, attacker).await);
        assert!(!login(attacker, pw, &crate::cap::test_token(false)).await.0);
        assert!(login(attacker, pw, &crate::cap::test_token(true)).await.0);
        t.finish().await;
    }

    /// A private society's files are as closed as its pages.
    #[tokio::test]
    async fn private_society_files_need_a_login() {
        for private in [false, true] {
            let Some(t) = open(|c| c["websrv"]["private_society"] = private.into()).await else { return };
            let dir = t.scratch_storage();
            let paths = t.st.cfg().paths.clone();
            std::fs::write(paths.t.join(crate::thumbs::file(2)), "THUMBMARK").unwrap();
            std::fs::write(paths.b.join("edge2.jpg"), "FILEMARK").unwrap();
            let bob = format!("session={}", t.login(11).await);
            for (path, mark) in [(crate::thumbs::url(2).as_str(), "THUMBMARK"), ("/media/edge2.jpg", "FILEMARK")] {
                assert_eq!(t.get(path, None).await.body.contains(mark), !private, "guest, private {private}: {path}");
                assert!(t.get(path, Some("session=nonsense")).await.body.contains(mark) != private, "{path}");
                assert!(t.get(path, Some(&bob)).await.body.contains(mark), "member, private {private}: {path}");
            }
            std::fs::remove_dir_all(dir).unwrap();
            t.finish().await;
        }
    }

    /// Item media is at /media/; links from when it was /b/ lead there, also in a private society
    /// (embeds elsewhere), and a config.yaml that still says /b gives the new address.
    /// The delete button of a comment's file sends the file's address (comment_render.rs), also an old one.
    #[tokio::test]
    async fn comment_files_are_deleted_by_address() {
        let Some(t) = open(|_| {}).await else { return };
        let root = format!("session={}", t.login(12).await);
        let item: i32 = sqlx::query_scalar("SELECT min(id) FROM items").fetch_one(t.db()).await.unwrap();
        for (i, url) in ["/media/ab.png", "/c/ab.png", "ab.png"].iter().enumerate() {
            let id = 9001 + i as i32;
            sqlx::query("INSERT INTO comments (id, item_id, user_id, content) VALUES ($1, $2, 10, 'see /c/ab.png and /media/ab.png#gif')")
                .bind(id)
                .bind(item)
                .execute(t.db())
                .await
                .unwrap();
            sqlx::query("INSERT INTO comment_files (comment_id, user_id, dest, mime, size, checksum) VALUES ($1, 10, 'ab.png', 'image/png', 5, 'x')")
                .bind(id)
                .execute(t.db())
                .await
                .unwrap();
            let p = t.post("/api/comments/attachment/delete", &[("csrf_token", "testcsrf"), ("filename", url)], &root, true).await;
            assert_eq!(p.status, 200, "{url}: {}", p.body);
            let text: String = sqlx::query_scalar("SELECT content FROM comments WHERE id = $1").bind(id).fetch_one(t.db()).await.unwrap();
            assert_eq!(text, "see [attachment removed] and [attachment removed]", "{url}");
        }
        t.finish().await;
    }

    #[tokio::test]
    async fn old_media_links_redirect() {
        let Some(t) = open(|c| c["websrv"]["private_society"] = true.into()).await else { return };
        let p = t.get("/b/edge2.jpg?x=1", None).await;
        assert_eq!((p.status, p.location.as_deref()), (301, Some("/media/edge2.jpg?x=1")));
        for other in ["/b", "/b/thread/1", "/b/catalog", "/b/x/y.png", "/b/.jpg"] {
            assert_ne!(t.get(other, None).await.status, 301, "{other}");
        }
        t.finish().await;
    }

    /// A moderator's ban of an address range doesn't reach admins, and can't be huge.
    #[tokio::test]
    async fn moderators_cannot_ban_admins_out() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(r#"UPDATE "user" SET is_moderator = true WHERE id = 11"#).execute(t.db()).await.unwrap();
        let (alice, bob, root) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await), format!("session={}", t.login(12).await));
        let ban = async |ip: &str, who: &str| {
            let f = [("csrf_token", "testcsrf"), ("ip", ip), ("reason", "abuse"), ("duration", "24")];
            t.post("/api/v2/admin/bans/ip/ban", &f, who, true).await.body
        };
        for (range, ok) in [("198.0.0.0/8", false), ("2001:d00::/24", false), ("198.51.0.0/16", true), ("2001:db8::/32", true)] {
            let b = ban(range, &bob).await;
            assert_eq!(b.contains("\"success\":true"), ok, "{range}: {b}");
        }
        assert!(ban("203.0.0.0/8", &root).await.contains("\"success\":true"));
        let from = async |ip: &str, ck: &str| {
            let req = axum::http::Request::builder()
                .uri("/about")
                .header("host", "localhost")
                .header("x-real-ip", ip)
                .header("cookie", ck)
                .body(axum::body::Body::empty())
                .unwrap();
            crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await.status().as_u16()
        };
        assert_eq!(from("198.51.7.7", &alice).await, 307, "to /banned");
        assert_eq!(from("192.0.2.1", &alice).await, 200);
        assert_eq!(from("198.51.7.7", &root).await, 200);
        t.finish().await;
    }

    /// Comments, tags and metadata of an unlisted or burn-after-read item don't come by its number.
    #[tokio::test]
    async fn numbers_say_nothing_about_unlisted_items() {
        let Some(t) = open(|c| c["websrv"]["enable_comment_polls"] = true.into()).await else { return };
        let dir = t.scratch_storage();
        std::fs::write(t.st.cfg().paths.b.join("edge5.jpg"), "x").unwrap();
        std::fs::write(t.st.cfg().paths.b.join("edge5901.jpg"), "x").unwrap();
        sqlx::raw_sql(
            "INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug, burn_after_read, visibility) VALUES
               (5901, '', 'edge5901.jpg', 'image/jpeg', 1, 'edge-5901', 'alice', 'web', 'web', 1700000010, true, 'edgeItm5901', true, 1);
             UPDATE items SET original_filename = 'SECRETNAME.jpg' WHERE id IN (5, 5901);
             INSERT INTO tags (id, tag) VALUES (5900, 'secrettag');
             INSERT INTO tags_assign (item_id, tag_id) VALUES (5, 5900), (5901, 5900), (5901, 1);
             INSERT INTO comments (id, item_id, user_id, content) VALUES (5905, 5, 10, 'SECRETWORDS'), (5906, 5901, 10, 'SECRETWORDS');
             INSERT INTO comment_polls (id, comment_id, question) VALUES (5905, 5905, 'SECRETPOLL'), (5906, 5906, 'SECRETPOLL');",
        )
        .execute(t.db())
        .await
        .unwrap();
        let (alice, bob, root) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await), format!("session={}", t.login(12).await));
        let read = async |item: i32, comment: i32, who: Option<&str>| {
            let mut found = vec![];
            for p in [
                format!("/api/comments/{item}"),
                format!("/api/comments/{item}/html"),
                format!("/api/comment/{comment}"),
                format!("/api/polls/{comment}"),
                format!("/api/v2/tags/{item}"),
                format!("/api/v2/meta/extract/item/{item}"),
                format!("/api/v2/audio-metadata?id={item}"),
            ] {
                if t.get(&p, who).await.body.to_lowercase().contains("secret") {
                    found.push(p);
                }
            }
            found
        };
        let none: Vec<String> = vec![];
        for (item, comment) in [(5, 5905), (5901, 5906)] {
            for who in [None, Some(bob.as_str()), Some("f0ck_link_5=x; f0ck_link_5901=x")] {
                assert_eq!(read(item, comment, who).await, none, "{who:?}");
            }
            for who in [&alice, &root] {
                assert_eq!(read(item, comment, Some(who)).await.len(), 7, "{item} {who}");
            }
        }
        // With the link: at once (the cookie), for guests too (they get no tag list and no suggestions)
        let cookies = |p: &Page| p.cookies.iter().filter_map(|c| c.split(';').next()).collect::<Vec<_>>().join("; ");
        let opened = t.get("/edgeItem005", None).await;
        assert_eq!(opened.status, 200);
        let guest = cookies(&opened);
        assert!(guest.contains("f0ck_link_5="), "{guest}");
        let got = read(5, 5905, Some(&guest)).await;
        assert_eq!(got.len(), 5, "{got:?}");
        assert_eq!(read(5901, 5906, Some(&guest)).await, none, "only that item");
        let member = format!("{bob}; {}", cookies(&t.get("/edgeItem005", Some(&bob)).await));
        assert_eq!(read(5, 5905, Some(&member)).await.len(), 7);
        // The burn item: its first viewer, nobody after them, link or not; reading didn't burn it
        let opened = t.get("/edgeItm5901", Some(&bob)).await;
        assert_eq!(opened.status, 200);
        let first = format!("{bob}; {}", cookies(&opened));
        assert_eq!(read(5901, 5906, Some(&first)).await.len(), 7);
        assert_eq!(read(5901, 5906, Some(&bob)).await, none);
        crate::burn::forget(5901);
        std::fs::remove_dir_all(dir).unwrap();
        t.finish().await;
    }

    /// `main.hide_comments_from_public`: no comment and no poll for guests, anywhere.
    #[tokio::test]
    async fn hidden_comments_are_hidden_everywhere() {
        for hide in [false, true] {
            let Some(t) = open(|c| {
                c["main"]["hide_comments_from_public"] = hide.into();
                c["websrv"]["enable_comment_polls"] = true.into();
            })
            .await
            else {
                return;
            };
            sqlx::raw_sql(
                "INSERT INTO comments (id, item_id, user_id, content) VALUES (5905, 2, 10, 'SECRETWORDS');
                 INSERT INTO comment_polls (id, comment_id, question) VALUES (5905, 5905, 'SECRETPOLL');
                 INSERT INTO comment_poll_options (id, poll_id, text) VALUES (5905, 5905, 'yes');",
            )
            .execute(t.db())
            .await
            .unwrap();
            let bob = format!("session={}", t.login(11).await);
            for p in
                ["/activity?json=true", "/activity", "/activity-frame", "/api/polls/5905", "/api/comments/2", "/api/comments/2/html", "/api/comment/5905", "/2"]
            {
                let shown = t.get(p, None).await.body.contains("SECRET");
                assert!(!(hide && shown), "{p}");
            }
            assert_eq!(t.get("/activity?json=true", None).await.body.contains("SECRET"), !hide);
            assert_eq!(t.get("/api/polls/5905", None).await.status, if hide { 404 } else { 200 });
            assert!(t.get("/activity?json=true", Some(&bob)).await.body.contains("SECRETWORDS"));
            t.finish().await;
        }
    }

    /// The thumbnail of an album entry is made once, and a file that gives none isn't tried again.
    #[tokio::test]
    async fn album_thumbnails_are_made_once() {
        let Some(t) = open(|_| {}).await else { return };
        if std::process::Command::new("magick").arg("-version").output().is_err() {
            eprintln!("no ImageMagick: skipped");
            return t.finish().await;
        }
        let dir = t.scratch_storage();
        let paths = t.st.cfg().paths.clone();
        std::fs::write(paths.b.join("edge11b.jpg"), "not a picture").unwrap();
        assert_eq!(t.get("/t/edge11b.webp", None).await.status, 404);
        let make =
            |name: &str| assert!(std::process::Command::new("magick").args(["-size", "40x30", "xc:red"]).arg(paths.b.join(name)).status().unwrap().success());
        make("edge11b.jpg");
        assert_eq!(t.get("/t/edge11b.webp", None).await.status, 404, "not tried again for a while");
        make("edge11c.jpg");
        let all = futures::future::join_all((0..8).map(|_| t.get("/t/edge11c.webp", None))).await;
        assert!(all.iter().all(|p| p.status == 200 && p.body.contains("WEBP")));
        let left: Vec<_> = std::fs::read_dir(&paths.t).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(left, ["edge11c.webp"], "nothing half made stays behind");
        // its blurred address never gives the sharp picture, not even when there is none to blur
        let sharp = std::fs::read(paths.t.join("edge11c.webp")).unwrap();
        assert_eq!(t.get("/t/edge11c_blur.webp", None).await.status, 200);
        assert_ne!(std::fs::read(paths.t.join("edge11c_blur.webp")).unwrap(), sharp);
        assert_eq!(t.get("/t/edge11b_blur.webp", None).await.status, 404);
        std::fs::remove_dir_all(dir).unwrap();
        t.finish().await;
    }

    /// A raw request with exactly these headers (plus a body, as a form).
    async fn raw_request(t: &TestDb, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Page {
        let mut b = axum::http::Request::builder().method(method).uri(path).header("host", "localhost");
        if method != "GET" {
            b = b.header("content-type", "application/x-www-form-urlencoded");
        }
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = b.body(axum::body::Body::from(body.to_string())).unwrap();
        let resp = crate::app::handle(State(t.st.clone()), ConnectInfo("127.0.0.1:5555".parse().unwrap()), req).await;
        let status = resp.status().as_u16();
        let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        let cookies = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect();
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        Page { status, location, body: String::from_utf8_lossy(&body).into_owned(), cookies }
    }

    async fn set_password(t: &TestDb, user_id: i32, password: &str) {
        let hash = crate::util::hash_password(password.to_string()).await;
        sqlx::query(r#"UPDATE "user" SET password = $1 WHERE id = $2"#).bind(hash).bind(user_id).execute(t.db()).await.unwrap();
    }

    async fn count(t: &TestDb, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(t.db()).await.unwrap()
    }

    /// Another site's form can't log a visitor in, however the address is written.
    #[tokio::test]
    async fn other_sites_cant_log_visitors_in() {
        let Some(t) = open(|c| c["cap"]["enabled"] = false.into()).await else { return };
        set_password(&t, 11, "a password of bob's own").await;
        let body = "username=bob&password=a%20password%20of%20bob%27s%20own";
        for path in ["/login", "/login/", "/login?x=1", "/login/?x=1", "/login//?x=1", "/login/.?x=1", "/login/."] {
            let p = raw_request(&t, "POST", path, &[("origin", "https://evil.example"), ("user-agent", BROWSER_UA)], body).await;
            assert!(!p.cookies.iter().any(|c| c.starts_with("session=") && !c.starts_with("session=;")), "{path}: {} {:?}", p.status, p.cookies);
        }
        let p = raw_request(&t, "POST", "/login/?x=1", &[("origin", "http://localhost"), ("user-agent", BROWSER_UA)], body).await;
        assert!(p.cookies.iter().any(|c| c.starts_with("session=") && !c.starts_with("session=;")), "the site's own form works: {} {}", p.status, p.body);
        t.finish().await;
    }

    /// Members get tag and list pictures with NSFP items, visitors ones without, and neither gets the
    /// other's from a cache. Once NSFP items were left out for everyone: a tag on the NSFP list had no
    /// picture at all, and neither had anything in nsfw mode.
    #[tokio::test]
    async fn nsfp_pictures_are_for_members() {
        if std::process::Command::new("magick").arg("-version").output().is_err() {
            return;
        }
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        t.st.settings.set_nsfp_ids(&[2, 3, 4]);
        // 3: sfw + nsfp, 13: nsfw; one site list and one of bob's with both
        sqlx::raw_sql(
            "INSERT INTO tags_assign (item_id, tag_id) VALUES (3, 3);
             INSERT INTO halls (id, name, slug) VALUES (900, 'Pics', 'pics');
             INSERT INTO halls_assign (hall_id, item_id) VALUES (900, 3), (900, 13);
             INSERT INTO user_halls (id, user_id, name, slug) VALUES (900, 11, 'Mine', 'mine');
             INSERT INTO user_halls_assign (hall_id, item_id, user_id) VALUES (900, 3, 11), (900, 13, 11);",
        )
        .execute(t.db())
        .await
        .unwrap();
        for id in [3, 13] {
            let f = t.st.cfg().paths.t.join(crate::thumbs::file(id));
            assert!(std::process::Command::new("magick").args(["-size", "40x30", "xc:red"]).arg(f).status().unwrap().success());
        }
        let bob = format!("session={}", t.login(11).await);
        let anon = format!("session={}", t.login(13).await);
        let pictures = [
            "/tag_image/nsfp?m=0",
            "/tag_image/nsfp?m=3",
            "/tag_image/nsfw?m=1",
            "/list_image/pics?m=0",
            "/list_image/pics?m=1",
            "/user_list_image/11/mine?m=0",
        ];
        // twice: built, then from the cache; visitors before and after the members
        for _ in 0..2 {
            for path in pictures {
                for ck in [None, Some(anon.as_str())] {
                    assert!(t.get(path, ck).await.body.starts_with("<svg"), "visitor {ck:?} {path}");
                }
                let p = t.get(path, Some(&bob)).await;
                assert!(p.body.starts_with("RIFF"), "member {path}: {}", p.status);
            }
        }
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Following a link never rebuilds the tag pictures; the dashboard's button does.
    #[tokio::test]
    async fn tag_pictures_are_rebuilt_by_a_post_only() {
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let admin = format!("session={}", t.login(12).await);
        for path in ["/admin/tag_image/regenerate_all", "/admin/tag_image/regenerate/sfw"] {
            let p = t.get(path, Some(&admin)).await;
            assert!(!p.body.contains("\"success\":true"), "GET {path}: {} {}", p.status, p.body);
            let p = t.post(path, &[], &admin, true).await;
            assert_eq!(p.status, 403, "without the token {path}: {}", p.body);
        }
        let bob = format!("session={}", t.login(11).await);
        let p = t.post("/admin/tag_image/regenerate_all", &[("csrf_token", "testcsrf")], &bob, true).await;
        assert!(!p.body.contains("\"success\":true"), "members can't: {}", p.body);
        let p = t.post("/admin/tag_image/regenerate_all", &[("csrf_token", "testcsrf")], &admin, true).await;
        assert!(p.status == 200 && p.body.contains("\"success\":true"), "{} {}", p.status, p.body);
        // without JavaScript: back to the dashboard
        let p = t.post("/admin/tag_image/regenerate_all", &[("csrf_token", "testcsrf"), ("back", "/admin")], &admin, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/admin")));
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Who favourited a closed post stays unknown, and so does who hides behind the ghost.
    #[tokio::test]
    async fn favs_name_nobody_who_hides() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(
            "DELETE FROM favorites;
             INSERT INTO favorites (item_id, user_id) VALUES (6, 12), (2, 12), (6, 11);
             INSERT INTO user_options (user_id, mode, theme, hide_fav_badge) VALUES (12, 3, 'amoled', true) ON CONFLICT (user_id) DO UPDATE SET hide_fav_badge = true;",
        )
        .execute(t.db())
        .await
        .unwrap();
        let alice = format!("session={}", t.login(10).await);
        let bob = format!("session={}", t.login(11).await);
        let root = format!("session={}", t.login(12).await);
        let fav = |id: &'static str, action: &'static str| [("csrf_token", "testcsrf"), ("postid", id), ("action", action)];
        // item 6 is alice's private one: bob can still take his old fav back, but learns nothing
        let p = t.post("/api/v2/togglefav", &fav("6", "remove"), &bob, true).await;
        assert!(p.status == 200 && !p.body.contains("root"), "{}", p.body);
        assert_eq!(count(&t, "SELECT count(*) FROM favorites WHERE item_id = 6 AND user_id = 11").await, 0);
        let p = t.post("/api/v2/togglefav", &fav("6", "remove"), &bob, true).await;
        assert!(p.status == 404 && !p.body.contains("root"), "{}", p.body);
        // a public one: the ghost has no name, except for its owner
        let p = t.post("/api/v2/togglefav", &fav("2", "add"), &alice, true).await;
        assert!(p.status == 200 && p.body.contains("alice") && p.body.contains("\"hide_fav_badge\":true") && !p.body.contains("root"), "{}", p.body);
        let p = t.post("/api/v2/togglefav", &fav("2", "add"), &root, true).await;
        assert!(p.body.contains("root") && p.body.contains("alice"), "{}", p.body);
        t.finish().await;
    }

    /// Guests get no more from the API than from the pages.
    #[tokio::test]
    async fn the_api_keeps_ratings_from_guests() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(
            "UPDATE items SET title = 'findme ' || id, visibility = 0, active = true, is_deleted = false WHERE id IN (2, 3, 4);
             UPDATE items SET title = 'findme burn' WHERE id = 10;
             DELETE FROM tags_assign WHERE item_id IN (2, 3, 4);
             INSERT INTO tags_assign (item_id, tag_id, user_id) VALUES (2, 1, 10), (3, 2, 10);",
        )
        .execute(t.db())
        .await
        .unwrap();
        // 2 sfw, 3 nsfw, 4 unrated
        for (id, open) in [(2, true), (3, false), (4, false)] {
            let p = t.get(&format!("/api/v2/item/{id}"), None).await;
            assert_eq!(p.body.contains(&format!("findme {id}")), open, "{id}: {}", p.body);
        }
        let p = t.get("/api/v2/items/suggest?q=findme", None).await;
        assert!(p.body.contains("findme 2") && !p.body.contains("findme 3") && !p.body.contains("findme 4") && !p.body.contains("burn"), "{}", p.body);
        let next: Value = serde_json::from_str(&t.get("/api/v2/item/2", None).await.body).unwrap();
        for k in ["next", "prev"] {
            assert!(![3, 4].map(Value::from).contains(&next["rows"][k]), "{next}");
        }
        // members find them all, but not the one that burns
        let bob = format!("session={}", t.login(11).await);
        let p = t.get("/api/v2/items/suggest?q=findme", Some(&bob)).await;
        assert!(p.body.contains("findme 3") && p.body.contains("findme 4") && !p.body.contains("burn"), "{}", p.body);
        assert!(t.get("/api/v2/item/4", Some(&bob)).await.body.contains("findme 4"));
        t.finish().await;
    }

    /// Forgot password: nothing happens without a mail server, and asking tells nobody whose
    /// address it is.
    #[tokio::test]
    async fn forgot_password_gives_nothing_away() {
        const ALICE: &str = "alice@example.org";
        async fn ask(t: &TestDb, email: &str) -> String {
            t.post("/forgot-password", &[("email", email)], "", true).await.body
        }
        for on in [false, true] {
            let Some(t) = open(|c| {
                c["smtp"] = serde_json::json!({ "enabled": true, "host": "127.0.0.1", "port": 1, "from": "a@example.org", "mail_reset_password": on });
            })
            .await
            else {
                return;
            };
            sqlx::query(r#"UPDATE "user" SET email = $1 WHERE id = 10"#).bind(ALICE).execute(t.db()).await.unwrap();
            set_password(&t, 10, "a password of alice's own").await;
            let attempts = async |name: &'static str| {
                sqlx::query("DELETE FROM login_attempts").execute(t.db()).await.unwrap();
                sqlx::query("INSERT INTO login_attempts (ip_hash, username, type, success) SELECT 'other' || n, $1, 'password_reset_request', true FROM generate_series(1, 3) n")
                    .bind(name)
                    .execute(t.db())
                    .await
                    .unwrap();
            };
            if !on {
                let b = ask(&t, ALICE).await;
                assert!(b.contains("\"success\":false"), "{b}");
                assert_eq!(count(&t, r#"SELECT count(*) FROM "user" WHERE reset_token IS NOT NULL"#).await, 0);
                t.finish().await;
                continue;
            }
            // requests with the login name don't use up the address's
            attempts("alice").await;
            let b = ask(&t, ALICE).await;
            assert!(b.contains("\"success\":true"), "{b}");
            assert_eq!(count(&t, r#"SELECT count(*) FROM "user" WHERE reset_token IS NOT NULL"#).await, 1);
            // and the limit answers the same for an address nobody has
            attempts(ALICE).await;
            let known = ask(&t, ALICE).await;
            attempts("nobody@example.org").await;
            assert_eq!(known, ask(&t, "nobody@example.org").await);
            assert!(known.contains("\"success\":false"), "{known}");
            t.finish().await;
        }
    }

    /// A stolen session can't try passwords: after a few wrong ones it is over. The owner's other
    /// session stays.
    #[tokio::test]
    async fn guessing_the_password_ends_the_session() {
        let Some(t) = open(|_| {}).await else { return };
        set_password(&t, 10, "a password of alice's own").await;
        let (stolen, own) = (t.login(10).await, t.login(10).await);
        let (stolen, own) = (format!("session={stolen}"), format!("session={own}"));
        let change = |current: &'static str| {
            [
                ("csrf_token", "testcsrf"),
                ("current_password", current),
                ("new_password", "the next password of alice"),
                ("new_password_confirm", "the next password of alice"),
            ]
        };
        // sent together, so none of them sees the others' result; one of each kind of question
        let (wrong, fields) = (change("wrong"), [("csrf_token", "testcsrf"), ("current_password", "wrong"), ("email", "thief@example.org")]);
        let mut guesses = vec![];
        for i in 0..9 {
            guesses.push(match i % 3 {
                0 => t.form("PUT", "/api/v2/settings/password", &wrong, &stolen, true),
                1 => t.form("PUT", "/api/v2/settings/email", &fields, &stolen, true),
                _ => t.form("POST", "/api/v2/settings/password/disable", &fields, &stolen, true),
            });
        }
        let out = futures::future::join_all(guesses).await;
        let tried = out.iter().filter(|p| p.body.contains("Incorrect current password")).count();
        assert!(tried <= 5, "{tried} guesses: {:?}", out.iter().map(|p| (p.status, p.body.clone())).collect::<Vec<_>>());
        assert_eq!(count(&t, "SELECT count(*) FROM user_sessions WHERE user_id = 10").await, 1, "the guessing session is over");
        let p = t.form("PUT", "/api/v2/settings/password", &change("a password of alice's own"), &own, true).await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        t.finish().await;
    }

    /// A new password takes the API key away, whoever sets it; a banned address can't use one.
    #[tokio::test]
    async fn api_keys_end_with_the_password() {
        let Some(t) = open(|c| {
            c["websrv"]["enable_user_api_keys"] = true.into();
            c["test_ban_localhost"] = true.into();
        })
        .await
        else {
            return;
        };
        let key = |uid: i32| {
            let hash = crate::util::sha256(&format!("key{uid}"));
            sqlx::query("INSERT INTO user_api_keys (user_id, key_hash, key_tail, created_at) VALUES ($1, $2, 'tail', now()) ON CONFLICT DO NOTHING")
                .bind(uid)
                .bind(hash)
                .execute(t.db())
        };
        set_password(&t, 10, "a password of alice's own").await;
        key(10).await.unwrap();
        key(11).await.unwrap();
        // the key works: an upload without a file is only missing the file
        let upload = |k: &'static str| async {
            let p = raw_request(&t, "POST", "/api/v2/upload", &[("x-api-key", k)], "").await;
            (p.status, p.body)
        };
        let (status, body) = upload("key10").await;
        assert!(status == 400, "{status} {body}");
        sqlx::query("INSERT INTO banned_ips (ip, reason) VALUES ('127.0.0.1', 'spam')").execute(t.db()).await.unwrap();
        let (status, body) = upload("key10").await;
        assert_eq!(status, 403, "{body}");
        let p = raw_request(&t, "GET", "/api/v2/uploads/2/status", &[("x-api-key", "key10")], "").await;
        assert!(!p.body.contains("\"success\":true"), "{}", p.body);
        sqlx::query("DELETE FROM banned_ips").execute(t.db()).await.unwrap();

        let alice = format!("session={}", t.login(10).await);
        let f = [
            ("csrf_token", "testcsrf"),
            ("current_password", "a password of alice's own"),
            ("new_password", "the next password of alice"),
            ("new_password_confirm", "the next password of alice"),
        ];
        let p = t.form("PUT", "/api/v2/settings/password", &f, &alice, true).await;
        assert!(p.body.contains("\"success\":true") && p.body.contains("API key"), "{}", p.body);
        assert_eq!(count(&t, "SELECT count(*) FROM user_api_keys WHERE user_id = 10").await, 0);
        assert_eq!(upload("key10").await.0, 401);
        let root = format!("session={}", t.login(12).await);
        let p = t
            .post("/api/v2/admin/users/set-password", &[("csrf_token", "testcsrf"), ("user_id", "11"), ("password", "set by an admin just now")], &root, true)
            .await;
        assert!(p.body.contains("\"success\":true"), "{} {}", p.status, p.body);
        assert_eq!(count(&t, "SELECT count(*) FROM user_api_keys").await, 0);
        t.finish().await;
    }

    /// A session used in another browser than its own is over; an update or the "desktop site"
    /// switch isn't another browser.
    #[tokio::test]
    async fn a_session_stays_in_its_browser() {
        const ANDROID: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36";
        const DESKTOP_SITE: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";
        const FIREFOX: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
        for check in [true, false] {
            let Some(t) = open(|c| c["websrv"]["session_browser_check"] = check.into()).await else { return };
            let cookie = format!("session={}", t.login(10).await);
            let sessions = || count(&t, "SELECT count(*) FROM user_sessions WHERE user_id = 10");
            sqlx::query("UPDATE user_sessions SET browser = $1 WHERE user_id = 10").bind(ANDROID).execute(t.db()).await.unwrap();
            for ua in [ANDROID, DESKTOP_SITE] {
                let p = raw_request(&t, "GET", "/settings", &[("cookie", &cookie), ("user-agent", ua)], "").await;
                assert_eq!((p.status, sessions().await), (200, 1), "{ua}");
            }
            for ua in [FIREFOX, "curl/8.9.1"] {
                let p = raw_request(&t, "GET", "/settings", &[("cookie", &cookie), ("user-agent", ua)], "").await;
                assert_eq!((p.status == 200, sessions().await), (!check, i64::from(!check)), "{ua}: {}", p.status);
            }
            t.finish().await;
        }
    }

    /// Every try at a share link's password counts before it is checked: sent together, no more
    /// than the limit get an answer.
    #[tokio::test]
    async fn share_passwords_cant_be_raced() {
        let Some(t) = open(|c| c["websrv"]["private_society"] = true.into()).await else { return };
        let token = "A".repeat(crate::share::TOKEN_LEN);
        let hash = crate::util::hash_password("sesame".to_string()).await;
        sqlx::query("INSERT INTO item_shares (token, item_id, created_by, created_at, password_hash) VALUES ($1, 2, 10, extract(epoch from now())::int, $2)")
            .bind(&token)
            .bind(hash)
            .execute(t.db())
            .await
            .unwrap();
        let path = format!("/{token}");
        let wrong = [("password", "nope")];
        let out = futures::future::join_all((0..15).map(|_| t.post(&path, &wrong, "", false))).await;
        let checked = out.iter().filter(|p| p.status == 403).count();
        assert_eq!(checked as i64, crate::share::PW_TRIES, "{:?}", out.iter().map(|p| p.status).collect::<Vec<_>>());
        assert_eq!(t.post(&path, &[("password", "sesame")], "", false).await.status, 429);
        // after the wait: the right one, and it doesn't count as a wrong one
        sqlx::query("UPDATE item_shares SET pw_fails_at = 1").execute(t.db()).await.unwrap();
        assert_eq!(t.post(&path, &[("password", "sesame")], "", false).await.status, 303);
        assert_eq!(count(&t, "SELECT pw_fails::int8 FROM item_shares").await, 0);
        t.finish().await;
    }

    /// Tags only a closed post has show nowhere: not as a suggestion, not through `related:`.
    #[tokio::test]
    async fn tags_of_closed_posts_stay_closed() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(
            "INSERT INTO tags (id, tag) VALUES (9001, 'secretplace'), (9002, 'openplace');
             INSERT INTO tags_assign (item_id, tag_id, user_id) VALUES (6, 9001, 10), (2, 9002, 10);",
        )
        .execute(t.db())
        .await
        .unwrap();
        let bob = format!("session={}", t.login(11).await);
        let b = t.get("/api/v2/tags/suggest?q=place", Some(&bob)).await.body;
        assert!(b.contains("openplace") && !b.contains("secretplace"), "{b}");
        for (item, open) in [("2", true), ("6", false), ("5", false), ("edgeItem005", true), ("edgeItem006", false)] {
            let b = t.get(&format!("/api/v2/search/preview?q=related:{item}"), Some(&bob)).await.body;
            assert_eq!(!b.contains("there is no f0ck"), open, "{item}: {b}");
        }
        t.finish().await;
    }

    /// A tag used once is suggested although many popular ones match as well.
    #[tokio::test]
    async fn new_tags_are_suggested() {
        let Some(t) = open(|_| {}).await else { return };
        sqlx::raw_sql(
            "INSERT INTO tags (id, tag) SELECT 9100 + n, 'some pink thing ' || n FROM generate_series(1, 30) n;
             INSERT INTO tags_assign (item_id, tag_id, user_id) SELECT i, 9100 + n, 10 FROM generate_series(1, 30) n, unnest(ARRAY[2, 3]) i;
             INSERT INTO tags (id, tag) VALUES (9200, 'pinkii');
             INSERT INTO tags_assign (item_id, tag_id, user_id) VALUES (2, 9200, 10);",
        )
        .execute(t.db())
        .await
        .unwrap();
        let bob = format!("session={}", t.login(11).await);
        for u in ["/api/v2/tags/suggest?q=pink", "/api/v2/scroller/tags?q=pink"] {
            let b = t.get(u, Some(&bob)).await.body;
            assert!(b.contains("pinkii"), "{u}: {b}");
        }
        // Alice's own newest one comes first, even from a private item; nobody else gets that one
        sqlx::raw_sql(
            "INSERT INTO tags (id, tag) VALUES (9201, 'a long tag with pink somewhere in it');
             INSERT INTO tags_assign (item_id, tag_id, user_id) VALUES (6, 9201, 10);",
        )
        .execute(t.db())
        .await
        .unwrap();
        let alice = format!("session={}", t.login(10).await);
        for u in ["/api/v2/tags/suggest?q=pink", "/api/v2/scroller/tags?q=pink"] {
            let b = t.get(u, Some(&alice)).await.body;
            let v: serde_json::Value = serde_json::from_str(&b).unwrap();
            let list = v.get("suggestions").unwrap_or(&v);
            assert_eq!(list[0]["tag"], "a long tag with pink somewhere in it", "{u}: {b}");
            assert_eq!(list[1]["tag"], "pinkii", "{u}: {b}");
            // (one use each, the private item counts for her)
            for r in [&list[0], &list[1]] {
                let n = r.get("tagged").or(r.get("uses")).unwrap();
                assert!(n == "1" || n == 1, "{u}: {b}");
            }
            let b = t.get(u, Some(&bob)).await.body;
            assert!(!b.contains("a long tag"), "{u}: {b}");
        }
        // Accents, spaces and punctuation don't matter
        sqlx::raw_sql(
            "INSERT INTO tags (id, tag) VALUES (9202, 'Pokémon'), (9203, 'half-life'), (9204, 'Döner');
             INSERT INTO tags_assign (item_id, tag_id, user_id) SELECT 2, n, 10 FROM generate_series(9202, 9204) n;",
        )
        .execute(t.db())
        .await
        .unwrap();
        for (q, tag) in [("pokemon", "Pokémon"), ("half%20li", "half-life"), ("d%C3%B6ner", "Döner"), ("doner", "Döner")] {
            for u in ["/api/v2/tags/suggest?q=", "/api/v2/scroller/tags?q="] {
                let b = t.get(&format!("{u}{q}"), Some(&bob)).await.body;
                assert!(b.contains(tag), "{u}{q}: {b}");
            }
        }
        t.finish().await;
    }

    /// "Replace file": the item keeps its number and gets the other file with all that depends on it; a
    /// repost that shares the old file keeps it; only admins may, only by the same kind
    /// of file. The audit log has it.
    #[tokio::test]
    async fn a_video_is_replaced() {
        use crate::db::RowExt;
        use serde_json::{Value, json};
        if ["ffmpeg", "magick", "file"].iter().any(|c| std::process::Command::new(c).arg("-version").output().is_err()) {
            return;
        }
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let paths = t.st.cfg().paths.clone();
        let make = async |name: &str, source: &str, crf: &str| {
            let out = dir.join(name).to_string_lossy().into_owned();
            let args = ["-y", "-f", "lavfi", "-i", source, "-f", "lavfi", "-i", "sine", "-t", "2", "-pix_fmt", "yuv420p", "-crf", crf, &out];
            crate::proc::spawn("ffmpeg", &args).await.unwrap();
            std::fs::read(&out).unwrap()
        };
        let (first, again, other) = tokio::join!(
            make("first.mp4", "testsrc=size=160x120:rate=10", "30"),
            make("again.mp4", "testsrc=size=320x240:rate=10", "20"),
            make("other.mp4", "mandelbrot=size=160x120:rate=10", "30")
        );
        std::fs::write(paths.b.join("edge1.mp4"), &first).unwrap();
        // item 0 is a repost of the same file
        std::os::unix::fs::symlink("edge1.mp4", paths.b.join("edge0.mp4")).unwrap();
        // the first file's look is known, so its better copy is a duplicate for others
        let look = crate::media::queue::generate_phash(&paths.b.join("edge1.mp4")).await;
        crate::sql!("UPDATE items SET phash = ", look, " WHERE id = 1").execute(t.db()).await.unwrap();
        crate::sql!("UPDATE items SET mime = 'video/mp4', dest = 'edge6.mp4' WHERE id = 6").execute(t.db()).await.unwrap();
        std::fs::write(paths.b.join("edge6.mp4"), &first).unwrap();
        crate::private_items::init(&t.st).await;
        crate::sql!("UPDATE \"user\" SET is_moderator = true WHERE id = 11").execute(t.db()).await.unwrap();
        let [alice, moderator, root] = [t.login(10).await, t.login(11).await, t.login(12).await].map(|s| format!("session={s}"));
        let send = async |item: i32, data: &[u8], ck: &str| {
            let p = t.multipart_as(&format!("/api/v2/items/{item}/file"), Some(("file", "fixed.mp4", data)), ck).await;
            (p.status, serde_json::from_str::<Value>(&p.body).unwrap_or_else(|_| panic!("{}", p.body)))
        };
        let row = async |id: i32| {
            crate::sql!("SELECT dest, mime, codec, size, width, height, duration, checksum, original_filename FROM items WHERE id = ", id)
                .fetch_optional(t.db())
                .await
                .unwrap()
                .unwrap()
        };

        for (ck, who) in [(&alice, "the uploader"), (&moderator, "a moderator")] {
            assert_eq!(send(1, &again, ck).await, (403, json!({ "success": false, "msg": "Only admins can replace files" })), "{who}");
        }
        assert_eq!(send(99999, &again, &root).await.0, 404);
        assert_eq!(
            send(2, &again, &root).await,
            (400, json!({ "success": false, "msg": "Please pick a picture: a file can only be replaced by one of the same kind" })),
            "a picture"
        );
        assert_eq!(send(1, b"not a video", &root).await.0, 400);
        let p = t.multipart("/api/v2/items/1/file", &[("csrf_token", "wrong")], Some(("file", "fixed.mp4", &again)), &root, false).await;
        assert!(p.status == 403 && row(1).await.string("dest") == "edge1.mp4", "a wrong token");
        let p = t.multipart("/api/v2/items/1/file", &[], Some(("file", "fixed.mp4", &again)), &root, true).await;
        assert!(p.status == 403 && row(1).await.string("dest") == "edge1.mp4", "no token");

        // a better copy of the same picture
        let (code, r) = send(1, &again, &root).await;
        assert_eq!((code, r["success"].as_bool()), (200, Some(true)), "{r}");
        let i = row(1).await;
        let dest = i.string("dest");
        assert_eq!((r["file"]["old"].as_str(), r["file"]["file"].as_str()), (Some("edge1.mp4"), Some(dest.as_str())));
        assert_eq!(std::fs::read(paths.b.join(&dest)).unwrap(), again);
        assert_eq!((i.i64("width"), i.i64("height"), i.i64("size")), (Some(320), Some(240), Some(again.len() as i64)));
        assert_eq!(i.string("original_filename"), "fixed.mp4");
        assert_eq!((i.string("codec"), r["file"]["codec"].as_str()), ("h264".to_string(), Some("h264")));
        assert!(paths.t.join(crate::thumbs::file(1)).exists() && paths.t.join(crate::thumbs::blur_file(1)).exists());
        // the background task reads a codec that isn't known yet; '' without a file to read
        crate::sql!("UPDATE items SET codec = NULL WHERE id = 1").execute(t.db()).await.unwrap();
        while crate::media::codec::fill(&t.st).await {}
        assert_eq!(row(1).await.string("codec"), "h264");
        crate::sql!("UPDATE items SET codec = NULL, dest = 'gone.mp4' WHERE id = 1").execute(t.db()).await.unwrap();
        while crate::media::codec::fill(&t.st).await {}
        assert_eq!(row(1).await.str("codec"), Some(""));
        crate::sql!("UPDATE items SET codec = 'h264', views = 41, dest = ", dest.clone(), " WHERE id = 1").execute(t.db()).await.unwrap();
        // both are in f0ckm's info box
        let page = t.get("/edgeItem001", Some(&format!("{root}; frontend=f0ckm"))).await.body;
        assert!(page.contains("data-f0ck-file=\"codec\" data-item=\"1\">h264<"), "the codec");
        assert!(page.contains("id=\"info-item-views\" data-item=\"1\">41<"), "the views");
        // pinned from the info box without JavaScript: back to the post, which offers the opposite
        for (path, next) in [("/mod/pin?id=1", "action=\"/mod/unpin?id=1\""), ("/mod/unpin?id=1", "action=\"/mod/pin?id=1\"")] {
            let p = t.post(path, &[("csrf_token", "testcsrf"), ("back", "/edgeItem001")], &root, false).await;
            assert_eq!((p.status, p.location.as_deref()), (303, Some("/edgeItem001")), "{path} {}", p.body);
            assert!(t.get("/edgeItem001", Some(&format!("{root}; frontend=f0ckm"))).await.body.contains(next), "{path}");
        }
        assert!(!t.get("/edgeItem001", Some(&format!("{alice}; frontend=f0ckm"))).await.body.contains("info-pin-btn"), "staff only");
        // the repost has the old file for itself now
        assert!(!paths.b.join("edge1.mp4").exists());
        assert_eq!(std::fs::read(paths.b.join("edge0.mp4")).unwrap(), first);

        assert_eq!(send(1, &again, &root).await.0, 409, "the same file again");
        assert_eq!(send(0, &again, &root).await.0, 409, "another item has that file");

        // without JavaScript: back to the item, with the message. A private item's new file is private too
        let fields = [("csrf_token", "testcsrf"), ("back", "/edgeItem006")];
        let p = t.multipart("/api/v2/items/6/file", &fields, Some(("file", "o.mp4", &other)), &root, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/edgeItem006")), "{}", p.body);
        assert!(p.cookies.iter().any(|c| c.contains("File%20replaced")), "{:?}", p.cookies);
        let dest = row(6).await.string("dest");
        assert_ne!(dest, "edge6.mp4");
        assert!(crate::private_items::from_path(&t.st, &format!("/media/{dest}")).is_some());
        assert!(std::fs::read_dir(&paths.tmp).unwrap().next().is_none(), "nothing is left in tmp");

        // a picture; a song: its cover comes and goes with the file
        let args = |more: &[&str], out: &str| -> Vec<String> {
            let out = dir.join(out).to_string_lossy().into_owned();
            more.iter().map(|a| a.to_string()).chain([out]).collect()
        };
        let png = dir.join("cover.png").to_string_lossy().into_owned();
        let tone = ["-y", "-f", "lavfi", "-i", "sine=frequency=300"];
        for a in [
            args(&["-y", "-f", "lavfi", "-i", "mandelbrot=size=300x200", "-frames:v", "1"], "cover.png"),
            args(&[&tone[..], &["-i", &png, "-map", "0", "-map", "1", "-c:v", "copy", "-t", "2"]].concat(), "covered.mp3"),
            args(&[&tone[..], &["-t", "3"]].concat(), "bare.mp3"),
        ] {
            crate::proc::spawn("ffmpeg", &a.iter().map(String::as_str).collect::<Vec<_>>()).await.unwrap();
        }
        let read = |f: &str| std::fs::read(dir.join(f)).unwrap();
        let (code, r) = send(2, &read("cover.png"), &root).await;
        assert_eq!((code, r["file"]["mime"].as_str(), r["file"]["width"].as_i64()), (200, Some("image/png"), Some(300)), "{r}");
        assert_eq!(send(2, &read("bare.mp3"), &root).await.0, 400, "a song for a picture");
        crate::sql!("UPDATE items SET mime = 'audio/mpeg', dest = 'edge4.mp3' WHERE id = 4").execute(t.db()).await.unwrap();
        for (file, cover) in [("covered.mp3", true), ("bare.mp3", false)] {
            let (code, r) = send(4, &read(file), &root).await;
            assert_eq!((code, r["file"]["mime"].as_str(), r["file"]["cover"].is_string()), (200, Some("audio/mpeg"), cover), "{r}");
            assert_eq!(paths.ca.join(crate::thumbs::file(4)).exists(), cover);
        }
        let log =
            crate::sql!("SELECT target_id, details FROM audit_log WHERE action = 'replace_file' AND user_id = 12 ORDER BY id").fetch_all(t.db()).await.unwrap();
        assert_eq!(log.iter().map(|r| r.string("target_id")).collect::<Vec<_>>(), ["1", "6", "2", "4", "4"]);
        let d = log[2].val("details");
        assert_eq!((d["old_file"].as_str(), d["old_type"].as_str(), d["type"].as_str()), (Some("edge2.jpg"), Some("image/jpeg"), Some("image/png")), "{d}");
        assert!(t.get("/mod/audit", Some(&root)).await.body.contains("Replaced file"));

        // the item page has the form for admins, in every frontend, and for nobody else
        for fe in ["f0ckm", "f0ckgle", "f0ckyou", "chan", "f0ckv2", "w0bm"] {
            for (ck, shown) in [(&root, true), (&alice, false), (&moderator, false)] {
                let page = t.get("/edgeItem001", Some(&format!("{ck}; frontend={fe}"))).await.body;
                assert_eq!(page.contains("action=\"/api/v2/items/1/file\""), shown, "{fe}");
            }
            let page = t.get("/edgeItem002", Some(&format!("{root}; frontend={fe}"))).await.body;
            assert!(page.contains("accept=\"image/*\"") && page.contains("<span>Replace image</span>"), "{fe}: a picture");
        }
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Cover art of more pixels than an uploaded picture may have isn't unpacked; a normal one is.
    #[tokio::test]
    async fn huge_cover_art_is_left_alone() {
        if ["ffmpeg", "magick"].iter().any(|c| std::process::Command::new(c).arg("-version").output().is_err()) {
            return;
        }
        let Some(t) = open(|_| {}).await else { return };
        let dir = t.scratch_storage();
        let cfg = t.st.cfg();
        for (id, side, fits) in [(9001, "11000", false), (9002, "300", true)] {
            let (png, audio) = (dir.join("cover.png"), cfg.paths.b.join(format!("{id}.mp3")));
            let (png, audio) = (png.to_string_lossy().into_owned(), audio.to_string_lossy().into_owned());
            // one bit a pixel: small as a file, and quick to write
            let size = format!("{side}x{side}");
            crate::proc::spawn("magick", &["-size", &size, "xc:white", "-monochrome", "-depth", "1", &png]).await.unwrap();
            let args = ["-y", "-f", "lavfi", "-i", "anullsrc", "-i", &png, "-map", "0", "-map", "1", "-c:v", "copy", "-c:a", "libmp3lame", "-t", "1", &audio];
            crate::proc::spawn("ffmpeg", &args).await.unwrap();
            let made = crate::media::queue::gen_thumbnail(&cfg, &format!("{id}.mp3"), "audio/mpeg", id, "", false, 128).await;
            assert_eq!((made.cover_extracted, made.ok), (fits, true), "{side}");
        }
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Admin → Chat bots: the bots are taken over from config.yaml once, then the page decides; what
    /// it saves reaches the config the bots use, tokens never come back out, members stay out.
    #[tokio::test]
    async fn chat_bots_are_set_on_their_page() {
        use serde_json::{Value, json};
        let Some(t) = open(|c| {
            c["clients"] = json!([
                { "type": "tg", "enabled": false, "token": "" },
                { "type": "irc", "enabled": true, "network": "n", "host": "127.0.0.1", "port": 1, "nickname": "bot", "password": "SECRETPW", "channels": ["#a"] },
            ]);
            c["admins"] = json!([{}, { "prefix": "al!1@Telegram", "level": 100 }]);
        })
        .await
        else {
            return;
        };
        let st = &t.st;
        let ck = format!("session={}", t.login(12).await);
        let page = async || t.get("/admin/chatbots", Some(&ck)).await;
        let send = async |what: &str, fields: &[(&str, &str)]| {
            let mut f = vec![("csrf_token", "testcsrf")];
            f.extend(fields);
            t.post(&format!("/api/v2/admin/chatbots/{what}"), &f, &ck, true).await.body
        };
        let bots = || st.cfg().get("clients").as_array().unwrap().clone();
        assert_eq!(bots().len(), 1, "the example's empty entry is left out");
        let p = page().await;
        assert_eq!(p.status, 200);
        assert!(p.body.contains("IRC: n") && p.body.contains("al!1@Telegram") && p.body.contains("set:main.telegram_forwards"));
        assert!(!p.body.contains("SECRETPW") && p.body.contains("empty keeps it"));
        let site = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(!site.contains("set:main.telegram_forwards") && site.contains("<code>clients</code>") && site.contains("<code>admins</code>"));

        // a new one: off, then filled in
        assert!(send("add", &[("type", "matrix")]).await.contains("\"success\":true"));
        assert!(send("add", &[("type", "icq")]).await.contains("Unknown kind"));
        let (irc, id) = (bots()[0]["id"].as_str().unwrap().to_string(), bots()[1]["id"].as_str().unwrap().to_string());
        assert_eq!(bots()[1]["enabled"], json!(false));
        assert!(send("save", &[("id", &id), ("enabled", "off"), ("enabled", "on")]).await.contains("\"field\":\"token\""), "not without a token");
        let r = send(
            "save",
            &[
                ("id", &id),
                ("enabled", "off"),
                ("enabled", "on"),
                ("baseUrl", "http://127.0.0.1:1/"),
                ("token", "SECRETTOKEN"),
                ("notification_channel_id", "!r:x"),
            ],
        )
        .await;
        assert!(r.contains("\"success\":true") && !r.contains("SECRET"), "{r}");
        assert_eq!(st.cfg().client("matrix").unwrap()["token"], json!("SECRETTOKEN"));
        // an address of someone else's doesn't get the saved token
        let r = send("save", &[("id", &id), ("enabled", "on"), ("baseUrl", "https://evil.example"), ("token", "")]).await;
        assert!(r.contains("\"field\":\"token\"") && st.cfg().client("matrix").unwrap()["baseUrl"] == json!("http://127.0.0.1:1"), "{r}");
        assert!(!page().await.body.contains("SECRET"));
        let log: Vec<String> = sqlx::query_scalar("SELECT details::text FROM audit_log WHERE action = 'update_chatbots'").fetch_all(t.db()).await.unwrap();
        assert!(log.len() == 2 && log.iter().any(|l| l.contains("token")) && !log.iter().any(|l| l.contains("SECRET")), "{log:?}");

        // the running bots follow: those not touched keep running, one that is switched off stops
        crate::bot::start(st);
        let state = async |id: &str| {
            let r: Value = serde_json::from_str(&t.get("/api/v2/admin/chatbots/status", Some(&ck)).await.body).unwrap();
            r["bots"][id]["state"].as_str().unwrap().to_string()
        };
        assert_eq!(st.bot.clients().len(), 2);
        for _ in 0..100 {
            if state(&irc).await == "error" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(state(&irc).await, "error", "nothing listens there");
        send("save", &[("id", &id), ("enabled", "off")]).await;
        assert_eq!((st.bot.clients().len(), state(&id).await.as_str(), state(&irc).await.as_str()), (1, "off", "error"));
        // the upload settings are saved like the site's
        let f = [("csrf_token", "testcsrf"), ("section", "bots"), ("set:main.trigger", "!up")];
        assert!(t.post("/api/v2/admin/settings", &f, &ck, true).await.body.contains("\"success\":true"));
        assert_eq!(st.cfg().str("main.trigger"), Some("!up"));

        // YouTube cookies: checked, kept, never shown again
        let yt = async |fields: &[(&str, &str)]| {
            let mut f = vec![("csrf_token", "testcsrf")];
            f.extend(fields);
            t.post("/api/v2/admin/settings/youtube", &f, &ck, true).await.body
        };
        assert!(yt(&[("cookies", "nonsense")]).await.contains("Netscape"));
        let r = yt(&[("cookies", ".youtube.com\tTRUE\t/\tTRUE\t1893456000\tLOGIN_INFO\tSECRETCOOKIE")]).await;
        assert!(r.contains("\"success\":true"), "{r}");
        crate::site_config::reload(st).await;
        assert!(crate::media::youtube_cookies::saved(&st.cfg()));
        let p = t.get("/admin/settings", Some(&ck)).await.body;
        assert!(!p.contains("SECRETCOOKIE") && p.contains("Remove the saved cookies"));
        let logged: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE details::text LIKE '%SECRETCOOKIE%'").fetch_one(t.db()).await.unwrap();
        assert_eq!(logged, 0);
        assert!(yt(&[("clear", "on")]).await.contains("\"success\":true"));
        assert!(!crate::media::youtube_cookies::saved(&st.cfg()));

        // a second start, config.yaml still saying otherwise: the page's bots stay
        let mut file = example_config(&root());
        file.raw["clients"] = json!([{ "type": "tg", "enabled": true, "token": "old" }]);
        st.cfg.store(Arc::new(file));
        crate::site_config::init(st).await;
        assert!(st.cfg().client("tg").is_none() && bots().len() == 2);

        // without JavaScript, and the bot admins
        let back = [("csrf_token", "testcsrf"), ("back", "/admin/chatbots#bots-list"), ("id", irc.as_str())];
        let p = t.post("/api/v2/admin/chatbots/remove", &back, &ck, false).await;
        assert_eq!((p.status, p.location.as_deref()), (303, Some("/admin/chatbots#bots-list")));
        assert!(st.bot.clients().is_empty() && bots().len() == 1);
        send("admins/set", &[("prefix", "al!1@Telegram"), ("level", "50")]).await;
        send("admins/set", &[("prefix", "bo!2@Telegram"), ("level", "20")]).await;
        assert!(send("admins/set", &[("prefix", "bo"), ("level", "20")]).await.contains("\"field\":\"prefix\""));
        let level = |p: &str| crate::bot::get_level(&st.cfg(), &crate::bot::User { prefix: p.into(), ..Default::default() }).0;
        assert_eq!((level("al!1@Telegram"), level("bo!2@Telegram")), (50, 20));
        send("admins/remove", &[("prefix", "al!1@Telegram")]).await;
        assert_eq!(level("al!1@Telegram"), 0);

        // members can't
        let alice = format!("session={}", t.login(10).await);
        for p in ["/admin/chatbots", "/api/v2/admin/chatbots/status"] {
            assert_ne!(t.get(p, Some(&alice)).await.status, 200, "{p}");
        }
        t.post("/api/v2/admin/chatbots/remove", &[("csrf_token", "testcsrf"), ("id", &id)], &alice, true).await;
        assert_eq!(bots().len(), 1);
        t.finish().await;
    }

    /// A bot follows its settings while the server runs: it connects when it is switched on, comes
    /// back with a new nick, stays connected when nothing about its connection changed, and says
    /// goodbye when it is removed. (A small IRC server that notes what it is told.)
    #[tokio::test]
    async fn a_chat_bot_follows_its_settings() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let Some(t) = open(|_| {}).await else { return };
        let irc = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = irc.local_addr().unwrap().port().to_string();
        let (heard, mut told) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Ok((sock, _)) = irc.accept().await {
                let heard = heard.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = sock.into_split();
                    let mut lines = BufReader::new(rd).lines();
                    let mut nick = String::new();
                    while let Ok(Some(l)) = lines.next_line().await {
                        if let Some(n) = l.strip_prefix("NICK ") {
                            nick = n.to_string();
                        }
                        if l.starts_with("USER ") {
                            wr.write_all(format!(":srv 001 {nick} :Welcome\r\n").as_bytes()).await.unwrap();
                        }
                        if let Some(c) = l.strip_prefix("JOIN ") {
                            for c in c.split(',') {
                                wr.write_all(format!(":{nick}!u@h JOIN {c}\r\n").as_bytes()).await.unwrap();
                            }
                        }
                        if l.starts_with("PRIVMSG nobody ") {
                            wr.write_all(format!(":srv 401 {nick} nobody :No such nick\r\n").as_bytes()).await.unwrap();
                        }
                        let _ = heard.send(l);
                    }
                    let _ = heard.send("gone".into());
                });
            }
        });
        let mut until = async |want: &str| {
            let wait = async { while told.recv().await.unwrap() != want {} };
            assert!(tokio::time::timeout(std::time::Duration::from_secs(10), wait).await.is_ok(), "never heard: {want}");
        };
        let ck = format!("session={}", t.login(12).await);
        let send = async |what: &str, fields: &[(&str, &str)]| {
            let mut f = vec![("csrf_token", "testcsrf")];
            f.extend(fields);
            let r = t.post(&format!("/api/v2/admin/chatbots/{what}"), &f, &ck, true).await.body;
            assert!(r.contains("\"success\":true"), "{r}");
        };
        let status = || crate::bot::config::page(&t.st)["bots"][0]["status"].clone();
        crate::bot::start(&t.st);
        send("add", &[("type", "irc")]).await;
        let id = t.st.cfg().get("clients")[0]["id"].as_str().unwrap().to_string();
        assert_eq!(status()["state"], "off");
        let bot = |nick: &'static str| {
            vec![
                ("id", id.as_str()),
                ("enabled", "on"),
                ("network", "n"),
                ("host", "127.0.0.1"),
                ("port", port.as_str()),
                ("nickname", nick),
                ("channels", "#a\n#b"),
            ]
        };
        send("save", &bot("bot")).await;
        until("NICK bot").await;
        until("JOIN #a,#b").await;
        until("WHO #b").await;
        assert_eq!(status(), serde_json::json!({ "state": "online", "text": "Connected as bot in #a, #b" }));
        // the console: into a channel it is in, to a nick, not elsewhere and no commands
        let here = format!("{id} #a");
        let say = async |to: &str, other: &str, text: &str| {
            let f = [("csrf_token", "testcsrf"), ("to", to), ("other", other), ("text", text)];
            t.post("/api/v2/admin/chatbots/say", &f, &ck, true).await.body
        };
        assert!(t.get("/admin/chatbots", Some(&ck)).await.body.contains(&format!("<option value=\"{id} #a\">#a</option>")));
        send("say", &[("to", &here), ("text", "hello you")]).await;
        until("PRIVMSG #a :hello you").await;
        send("say", &[("to", &here), ("text", "/me waves")]).await;
        until("PRIVMSG #a :\u{1}ACTION waves\u{1}").await;
        send("say", &[("to", &here), ("other", "NickServ"), ("text", "identify hunter2")]).await;
        until("PRIVMSG NickServ :identify hunter2").await;
        assert!(say(&here, "", "/msg NickServ identify hunter2").await.contains("only command"));
        assert!(say(&here, "nobody", "hi").await.contains("No such nick"));
        assert!(say(&here, "#elsewhere", "hi").await.contains("isn't in #elsewhere"));
        assert!(say(&here, "x\r\nQUIT", "hi").await.contains("no channel or nick"));
        assert!(say("gone #a", "", "hi").await.contains("isn't connected"));
        assert!(say(&here, "", " ").await.contains("Nothing to send"));
        let alice = format!("session={}", t.login(10).await);
        let r = t.post("/api/v2/admin/chatbots/say", &[("csrf_token", "testcsrf"), ("to", &here), ("text", "hi")], &alice, true).await;
        assert!(!r.body.contains("\"success\":true"), "members can't");
        let log: Vec<String> =
            sqlx::query_scalar("SELECT details::text FROM audit_log WHERE action = 'chatbot_message' ORDER BY id").fetch_all(t.db()).await.unwrap();
        assert!(log.len() == 3 && log[0].contains("hello you") && log[2].contains("NickServ") && !log[2].contains("hunter2"), "{log:?}");
        // the same again, or another setting: still the same connection
        send("save", &bot("bot")).await;
        crate::site_config::save(&t.st, &[("main.trigger", serde_json::json!("!up"))]).await.unwrap();
        assert_eq!(status()["state"], "online");
        send("save", &bot("other")).await;
        until("QUIT :bye").await;
        until("gone").await;
        until("NICK other").await;
        until("JOIN #a,#b").await;
        until("WHO #b").await;
        assert_eq!(status()["text"], "Connected as other in #a, #b");
        send("remove", &[("id", &id)]).await;
        until("QUIT :bye").await;
        until("gone").await;
        t.finish().await;
    }

    /// The Discord bot against a small Discord of our own (gateway, API and files): it logs in, links
    /// an account by direct message only, takes an attached file as an upload, announces it, resumes
    /// a dropped connection where it was, writes what the console sends and says goodbye.
    #[tokio::test]
    async fn a_discord_bot_talks_and_uploads() {
        use axum::extract::ws::{Message as Ws, WebSocketUpgrade};
        use axum::extract::{Path, State};
        use axum::routing::{any, get, post};
        use serde_json::{Value, json};
        use tokio::sync::{Mutex, mpsc};
        if ["ffmpeg", "magick", "file"].iter().any(|c| std::process::Command::new(c).arg("--version").output().is_err()) {
            return;
        }
        const UP: &str = "100000000000000001";
        const NEWS: &str = "100000000000000002";
        const OTHER: &str = "100000000000000003";
        const DM: &str = "100000000000000004";
        const AL: &str = "200000000000000001";
        const BO: &str = "200000000000000002";

        type Calls = mpsc::UnboundedSender<(String, Value)>;
        #[derive(Clone)]
        struct Fake {
            url: String,
            calls: Calls,
            /// what the gateway sends next; null: it hangs up
            push: Arc<Mutex<mpsc::UnboundedReceiver<Value>>>,
            png: Arc<Vec<u8>>,
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let api = format!("http://{addr}");
        let Some(t) = open(|c| {
            c["clients"] = json!([{ "type": "discord", "enabled": true, "token": "TOK.EN", "api": api, "webhook_url": format!("{api}/hook"),
                                    "upload_channel_id": UP, "notification_channel_id": NEWS }]);
        })
        .await
        else {
            return;
        };
        let st = &t.st;
        let dir = t.scratch_storage();
        let png = dir.join("in.png").to_string_lossy().into_owned();
        crate::proc::spawn("magick", &["-size", "64x64", "plasma:red-blue", &png]).await.unwrap();

        let (calls, mut called) = mpsc::unbounded_channel();
        let (push, pushed) = mpsc::unbounded_channel::<Value>();
        let fake = Fake { url: api.clone(), calls, push: Arc::new(Mutex::new(pushed)), png: Arc::new(std::fs::read(&png).unwrap()) };
        async fn gateway(State(f): State<Fake>, ws: WebSocketUpgrade) -> axum::response::Response {
            ws.on_upgrade(async move |mut s| {
                let mut push = f.push.lock().await;
                let ev = |n: i64, t: &str, d: Value| Ws::text(json!({ "op": 0, "s": n, "t": t, "d": d }).to_string());
                s.send(Ws::text(json!({ "op": 10, "d": { "heartbeat_interval": 200 } }).to_string())).await.unwrap();
                let mut n = 10;
                loop {
                    tokio::select! {
                        m = s.recv() => match m {
                            Some(Ok(Ws::Text(m))) => {
                                let v: Value = serde_json::from_str(&m).unwrap();
                                match v["op"].as_i64().unwrap() {
                                    1 => s.send(Ws::text(r#"{"op":11}"#)).await.unwrap(),
                                    2 => {
                                        let ws = f.url.replace("http", "ws") + "/gw";
                                        s.send(ev(1, "READY", json!({ "session_id": "SESS", "resume_gateway_url": ws, "user": { "id": "9", "username": "f0ck" },
                                            "application": { "id": "8" }, "guilds": [{ "id": "7", "unavailable": true }] }))).await.unwrap();
                                        let ch = |id: &str, name: &str| json!({ "id": id, "name": name, "type": 0 });
                                        s.send(ev(2, "GUILD_CREATE", json!({ "id": "7", "name": "Srv", "threads": [],
                                            "channels": [ch(UP, "uploads"), ch(NEWS, "news"), ch(OTHER, "talk")] }))).await.unwrap();
                                        f.calls.send(("identify".into(), v["d"].clone())).unwrap();
                                    }
                                    6 => {
                                        s.send(ev(50, "RESUMED", json!({}))).await.unwrap();
                                        f.calls.send(("resume".into(), v["d"].clone())).unwrap();
                                    }
                                    _ => {}
                                }
                            }
                            Some(Ok(Ws::Close(c))) => {
                                f.calls.send(("bye".into(), json!(c.map(|c| c.code)))).unwrap();
                                return;
                            }
                            Some(Ok(_)) => {}
                            _ => return,
                        },
                        d = push.recv() => match d {
                            Some(Value::Null) | None => return,
                            Some(d) => { n += 1; let t = if d["token"].is_string() { "INTERACTION_CREATE" } else { "MESSAGE_CREATE" }; s.send(ev(n, t, d)).await.unwrap(); }
                        }
                    }
                }
            })
        }
        async fn rest(
            State(f): State<Fake>,
            m: axum::http::Method,
            Path(p): Path<String>,
            h: axum::http::HeaderMap,
            b: axum::body::Bytes,
        ) -> axum::Json<Value> {
            assert_eq!(h["authorization"], "Bot TOK.EN");
            assert!(h["user-agent"].to_str().unwrap().starts_with("DiscordBot ("));
            let mut v: Value = serde_json::from_slice(&b).unwrap_or_default();
            if h.get("content-type").is_some_and(|c| c.to_str().unwrap().starts_with("multipart/")) {
                let b = String::from_utf8_lossy(&b);
                let json = b.split("name=\"payload_json\"\r\n\r\n").nth(1).unwrap().split("\r\n--").next().unwrap();
                v = serde_json::from_str(json).unwrap();
                assert!(b.contains("name=\"files[0]\"; filename=\"preview.webp\"") && b.contains("WEBP"));
            }
            let _ = f.calls.send((format!("{m} {p}"), v));
            let ch = p.split('/').next().unwrap_or("").to_string();
            axum::Json(json!({ "id": "300000000000000001", "channel_id": ch }))
        }
        let app = axum::Router::new()
            .route(
                "/gateway/bot",
                get(|State(f): State<Fake>| async move {
                    axum::Json(json!({ "url": f.url.replace("http", "ws") + "/gw", "session_start_limit": { "remaining": 9 } }))
                }),
            )
            .route("/gw", any(gateway))
            .route("/channels/{*p}", any(rest))
            .route("/interactions/{*p}", any(rest))
            .route("/users/@me/channels", post(|| async { axum::Json(json!({ "id": DM })) }))
            .route(
                "/hook",
                post(|State(f): State<Fake>, axum::Json(b): axum::Json<Value>| async move {
                    let _ = f.calls.send(("hook".into(), b));
                }),
            )
            .route(
                "/attachments/{*p}",
                get(|State(f): State<Fake>, h: axum::http::HeaderMap| async move {
                    assert!(h.get("authorization").is_none(), "files don't get the token");
                    f.png.to_vec()
                }),
            )
            .with_state(fake);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // the next call of a kind; those before it are kept for the message on failure
        let mut next = async |want: &str| {
            let mut seen = vec![];
            let find = async {
                loop {
                    let (what, body) = called.recv().await.unwrap();
                    if what == want {
                        return body;
                    }
                    seen.push((what, body));
                }
            };
            let r = tokio::time::timeout(std::time::Duration::from_secs(30), find).await;
            r.unwrap_or_else(|_| panic!("never came: {want}; but {seen:?}"))
        };
        let message = |who: &str, ch: &str, text: &str, more: Value| {
            let mut m = json!({ "id": "400000000000000001", "type": 0, "channel_id": ch, "content": text, "timestamp": chrono::Utc::now().to_rfc3339(),
                                "author": { "id": who, "username": if who == AL { "al" } else { "bo" } } });
            if ch != DM {
                m["guild_id"] = json!("7");
            }
            m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            push.send(m).unwrap();
        };
        let to = |ch: &str| format!("POST {ch}/messages");
        let says = |b: &Value, what: &str| assert!(b["content"].as_str().unwrap().contains(what), "{b}");

        crate::bot::start(st);
        let hello = next("identify").await;
        assert_eq!((&hello["token"], &hello["intents"]), (&json!("TOK.EN"), &json!(37377)));
        let bot = || crate::bot::config::page(st)["bots"][0].clone();
        for _ in 0..100 {
            if bot()["status"]["state"] == "online" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(bot()["status"], json!({ "state": "online", "text": "Connected as f0ck in 1 server" }));
        assert!(!bot().to_string().contains("TOK.EN"));

        // help, and who one is
        message(BO, OTHER, "<@9> !help", json!({}));
        let r = next(&to(OTHER)).await;
        says(&r, "!w ");
        assert_eq!((&r["message_reference"]["message_id"], &r["allowed_mentions"]), (&json!("400000000000000001"), &json!({ "parse": [] })));
        message(AL, DM, "!self", json!({}));
        says(&next(&to(DM)).await, "al!200000000000000001@Discord");

        // linking: a token shown to everyone is void, one in a direct message links
        for tok in ["SHOWN", "GOOD"] {
            sqlx::query("INSERT INTO link_token (user_id, token) VALUES (10, $1)").bind(tok).execute(t.db()).await.unwrap();
        }
        message(BO, OTHER, "!link SHOWN", json!({}));
        says(&next(&to(OTHER)).await, "Never post your token");
        message(BO, DM, "!link SHOWN", json!({}));
        says(&next(&to(DM)).await, "Invalid or expired");
        message(AL, DM, "!link GOOD", json!({}));
        says(&next(&to(DM)).await, "Successfully linked");

        // uploads: nothing outside the upload channel, not without an account, not other people's
        let file = json!({ "attachments": [{ "url": format!("{api}/attachments/1/2/cat.png?ex=SIGNED"), "filename": "cat.png" }] });
        let cmd = "!w -sfw -t one, two, three";
        message(AL, OTHER, cmd, file.clone());
        message(BO, UP, cmd, file.clone());
        says(&next(&to(UP)).await, "link your Discord account");
        message(AL, UP, "!w", json!({}));
        says(&next(&to(UP)).await, "with a link or a file");
        message(AL, UP, cmd, file.clone());
        says(&next(&to(UP)).await, "downloading");
        let news = next(&to(NEWS)).await;
        says(&news, "alice uploaded a new");
        assert_eq!(next("hook").await["content"], news["content"]);
        next(&format!("DELETE {UP}/messages/300000000000000001")).await;
        says(&next(&to(UP)).await, "link: ");
        let items: Vec<(String, String, String, String)> =
            sqlx::query_as("SELECT username, src, dest, mime FROM items WHERE usernetwork = 'Discord'").fetch_all(t.db()).await.unwrap();
        assert_eq!(items.len(), 1);
        let (user, src, dest, mime) = &items[0];
        assert_eq!((user.as_str(), src.as_str(), mime.as_str()), ("alice", "", "image/png"));
        assert!(dest.ends_with(".png") && st.cfg().paths.b.join(dest).exists());
        // the same again, as a reply to it: the message says so in place
        message(AL, UP, cmd, json!({ "type": 19, "referenced_message": { "author": { "id": BO }, "content": "", "attachments": file["attachments"] } }));
        says(&next(&format!("PATCH {UP}/messages/300000000000000001")).await, "repost");

        let ck = format!("session={}", t.login(12).await);
        let id = bot()["id"].as_str().unwrap().to_string();
        // linking switched off, while it stays connected: people without an account upload under
        // their chat name
        let link = |on: &'static str| [("csrf_token", "testcsrf"), ("id", id.as_str()), ("enabled", "on"), ("require_link", on)];
        assert!(t.post("/api/v2/admin/chatbots/save", &link("off"), &ck, true).await.body.contains("\"success\":true"));
        assert_eq!(bot()["status"]["state"], "online");
        sqlx::query("UPDATE items SET checksum = 'x', phash = NULL WHERE usernetwork = 'Discord'").execute(t.db()).await.unwrap();
        message(BO, UP, cmd, file.clone());
        says(&next(&to(NEWS)).await, "discord:bo uploaded a new");
        next(&format!("DELETE {UP}/messages/300000000000000001")).await;
        says(&next(&to(UP)).await, "link: ");
        let who: Vec<String> = sqlx::query_scalar("SELECT username FROM items WHERE usernetwork = 'Discord' ORDER BY id").fetch_all(t.db()).await.unwrap();
        assert_eq!(who, ["alice", "discord:bo"]);
        let shown = async || -> Vec<Option<String>> {
            sqlx::query_scalar("SELECT chat_name FROM items WHERE usernetwork = 'Discord' ORDER BY id").fetch_all(t.db()).await.unwrap()
        };
        assert_eq!(shown().await, [None, Some("bo".to_string())]);
        assert!(t.post("/api/v2/admin/chatbots/save", &link("on"), &ck, true).await.body.contains("\"success\":true"));
        message(BO, UP, cmd, file.clone());
        says(&next(&to(UP)).await, "link your Discord account");

        // without rating and tags: 👀 and a menu, which only its owner can use; it becomes the outcome
        sqlx::query("UPDATE items SET checksum = 'y' || id, phash = NULL WHERE usernetwork = 'Discord'").execute(t.db()).await.unwrap();
        message(AL, UP, "!w", file.clone());
        next(&format!("PUT {UP}/messages/400000000000000001/reactions/👀/@me")).await;
        let menu = next(&to(UP)).await;
        let shows = |v: &Value, what: &str| assert!(v.to_string().contains(what), "{what}: {v}");
        shows(&menu, "New upload");
        assert_eq!(menu["message_reference"]["message_id"], "400000000000000001");
        let button = |menu: &Value, what: &str| {
            let v = menu.to_string();
            let at = v.find(&format!(":{what}\"")).unwrap();
            let from = v[..at].rfind('"').unwrap() + 1;
            format!("{}:{what}", &v[from..at])
        };
        let click = |who: &str, id: &str, more: Value| {
            let mut data = json!({ "custom_id": id });
            data.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            push.send(json!({ "id": "77", "token": "CLICK", "member": { "user": { "id": who } }, "data": data,
                              "message": { "id": "300000000000000001", "channel_id": UP } }))
                .unwrap();
        };
        let answered = "POST 77/CLICK/callback";
        click(BO, &button(&menu, "sfw"), json!({}));
        assert_eq!(next(answered).await["data"]["flags"], 64);
        click(AL, &button(&menu, "sfw"), json!({}));
        shows(&next(answered).await["data"], "✓ SFW");
        click(AL, &button(&menu, "type"), json!({}));
        let window = next(answered).await;
        assert_eq!(window["type"], 9);
        let typed = json!({ "components": [{ "type": 18, "component": { "type": 4, "custom_id": "tags", "value": "big city, two, three" } }] });
        click(AL, window["data"]["custom_id"].as_str().unwrap(), typed);
        let ready = next(answered).await;
        shows(&ready, "\"disabled\":false");
        click(AL, &button(&menu, "go"), json!({}));
        let r = next(answered).await;
        shows(&r["data"], "### Uploading");
        assert!(!r.to_string().contains("custom_id"));
        says(&next(&to(NEWS)).await, "alice uploaded a new");
        // the card has the address, and no buttons any more
        let done = next(&format!("PATCH {UP}/messages/300000000000000001")).await;
        let last: i64 = sqlx::query_scalar("SELECT max(id)::bigint FROM items").fetch_one(t.db()).await.unwrap();
        shows(&done, &format!("### Uploaded\\n{}\"", crate::bot::item_url(st, last).await));
        assert!(!done.to_string().contains("custom_id"));
        // with the site's thumbnail
        shows(&done, "attachment://preview.webp");
        assert_eq!(done["attachments"][0]["filename"], "preview.webp");
        // the same again: the card says so
        message(AL, UP, "!w", file.clone());
        let menu = next(&to(UP)).await;
        click(AL, &button(&menu, "sfw"), json!({}));
        let w = next(answered).await;
        assert_eq!(w["type"], 7);
        click(AL, &button(&menu, "type"), json!({}));
        let window = next(answered).await;
        let typed = json!({ "components": [{ "type": 18, "component": { "type": 4, "custom_id": "tags", "value": "a, b, c" } }] });
        click(AL, window["data"]["custom_id"].as_str().unwrap(), typed);
        next(answered).await;
        click(AL, &button(&menu, "go"), json!({}));
        shows(&next(&format!("PATCH {UP}/messages/300000000000000001")).await, "Already on the site");
        let tags: Vec<String> =
            sqlx::query_scalar("SELECT t.tag FROM tags_assign a JOIN tags t ON t.id = a.tag_id WHERE a.item_id = (SELECT max(id) FROM items) ORDER BY t.tag")
                .fetch_all(t.db())
                .await
                .unwrap();
        assert_eq!(tags, ["big city", "sfw", "three", "two"]);
        // cancelled: the menu and the 👀 go
        message(AL, UP, "!w", file.clone());
        let again = next(&to(UP)).await;
        let id_of = again["components"][0]["components"][7]["components"][1]["custom_id"].as_str().unwrap();
        click(AL, id_of, json!({}));
        next(&format!("DELETE {UP}/messages/300000000000000001")).await;
        next(&format!("DELETE {UP}/messages/400000000000000001/reactions/👀/@me")).await;
        // switched off: how to write it, as before
        let off = [("csrf_token", "testcsrf"), ("id", id.as_str()), ("enabled", "on"), ("upload_menu", "off")];
        assert!(t.post("/api/v2/admin/chatbots/save", &off, &ck, true).await.body.contains("\"success\":true"));
        assert_eq!(bot()["status"]["state"], "online");
        message(AL, UP, "!w", file.clone());
        says(&next(&to(UP)).await, "!w -sfw");

        // a command of its own, at once; the one for all bots does nothing here then
        let own = [("csrf_token", "testcsrf"), ("id", id.as_str()), ("enabled", "on"), ("trigger", "yoink")];
        assert!(t.post("/api/v2/admin/chatbots/save", &own, &ck, true).await.body.contains("\"success\":true"));
        message(AL, UP, "!w", json!({}));
        message(AL, UP, "yoink", json!({}));
        says(&next(&to(UP)).await, "yoink ");
        message(AL, UP, "!help", json!({}));
        says(&next(&to(UP)).await, "yoink ");

        // the console
        let page = t.get("/admin/chatbots", Some(&ck)).await.body;
        assert!(page.contains(&format!("<option value=\"{id} {OTHER}\">Srv #talk</option>")) && !page.contains("TOK.EN"));
        let f = [("csrf_token", "testcsrf"), ("to", &format!("{id} {OTHER}")), ("text", "/me waves")];
        assert!(t.post("/api/v2/admin/chatbots/say", &f, &ck, true).await.body.contains("\"success\":true"));
        assert_eq!(next(&to(OTHER)).await["content"], "*waves*");
        let settings = t.get("/settings", Some(&format!("session={}", t.login(10).await))).await.body;
        assert!(settings.contains("<strong>Discord:</strong>") && !settings.contains("<strong>IRC"));

        // hung up on: it goes on where it was
        push.send(Value::Null).unwrap();
        let r = next("resume").await;
        assert_eq!(r["session_id"], "SESS");
        assert!(r["seq"].as_i64().unwrap() > 10, "{r}");
        message(BO, OTHER, "!help", json!({}));
        next(&to(OTHER)).await;
        assert_eq!(bot()["status"]["state"], "online");

        let f = [("csrf_token", "testcsrf"), ("id", id.as_str())];
        t.post("/api/v2/admin/chatbots/remove", &f, &ck, true).await;
        assert_eq!(next("bye").await, json!(1000));
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The Telegram bot against a small Bot API of our own: the upload menu from the command to the
    /// picture, with the tags as a reply.
    #[tokio::test]
    async fn a_telegram_bot_asks_with_buttons() {
        use axum::extract::{Path, State};
        use serde_json::{Value, json};
        use tokio::sync::{Mutex, mpsc};
        if ["ffmpeg", "magick", "file"].iter().any(|c| std::process::Command::new(c).arg("--version").output().is_err()) {
            return;
        }
        #[derive(Clone)]
        struct Fake {
            calls: mpsc::UnboundedSender<(String, Value)>,
            updates: Arc<Mutex<mpsc::UnboundedReceiver<Value>>>,
            sent: Arc<std::sync::atomic::AtomicI64>,
        }
        async fn api(State(f): State<Fake>, Path((bot, method)): Path<(String, String)>, b: axum::body::Bytes) -> axum::Json<Value> {
            assert_eq!(bot, "bot1:TOKEN");
            let ok = |r: Value| axum::Json(json!({ "ok": true, "result": r }));
            let v: Value = serde_json::from_slice(&b).unwrap_or_default();
            match method.as_str() {
                "getMe" => return ok(json!({ "id": 1, "first_name": "f0ck", "username": "f0ckbot" })),
                "getUpdates" => {
                    assert_eq!(v["allowed_updates"], json!(["message", "callback_query"]));
                    let u = f.updates.lock().await.recv().await;
                    return ok(json!([u.unwrap_or_default()]));
                }
                _ => {}
            }
            let chat = v["chat_id"].clone();
            let _ = f.calls.send((method.clone(), v));
            match method.as_str() {
                "sendMessage" => ok(json!({ "message_id": f.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed), "chat": { "id": chat } })),
                _ => ok(json!(true)),
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let Some(t) = open(|c| {
            c["clients"] = json!([{ "type": "tg", "enabled": true, "token": "1:TOKEN", "api": url, "require_link": false }]);
        })
        .await
        else {
            return;
        };
        let st = &t.st;
        let dir = t.scratch_storage();
        let (calls, mut called) = mpsc::unbounded_channel();
        let (push, updates) = mpsc::unbounded_channel::<Value>();
        let fake = Fake { calls, updates: Arc::new(Mutex::new(updates)), sent: Arc::new(100.into()) };
        let app = axum::Router::new().route("/{bot}/{method}", axum::routing::post(api)).with_state(fake);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut next = async |want: &str| {
            let mut seen = vec![];
            let find = async {
                loop {
                    let (what, body) = called.recv().await.unwrap();
                    if what == want {
                        return body;
                    }
                    seen.push((what, body));
                }
            };
            let r = tokio::time::timeout(std::time::Duration::from_secs(40), find).await;
            r.unwrap_or_else(|_| panic!("never came: {want}; but {seen:?}"))
        };
        let n = std::cell::Cell::new(1);
        let update = |k: &str, v: Value| {
            n.set(n.get() + 1);
            push.send(json!({ "update_id": n.get(), k: v })).unwrap();
        };
        let group = json!({ "id": -500, "type": "supergroup", "title": "uploads" });
        let says = |who: i64, id: i64, text: &str, more: Value| {
            let mut m = json!({ "message_id": id, "date": chrono::Utc::now().timestamp(), "chat": group, "text": text,
                                "from": { "id": who, "first_name": "Al", "username": format!("al{who}") } });
            m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            update("message", m);
        };
        let tap = |who: i64, menu: &Value, what: &str| {
            let rows = menu["reply_markup"]["inline_keyboard"].as_array().unwrap();
            let id =
                rows.iter().flat_map(|r| r.as_array().unwrap()).filter_map(|b| b["callback_data"].as_str()).find(|d| d.ends_with(&format!(":{what}"))).unwrap();
            update("callback_query", json!({ "id": "q", "from": { "id": who }, "data": id, "message": { "message_id": 100, "chat": group } }));
        };
        let has = |v: &Value, what: &str| assert!(v.to_string().contains(what), "{what}: {v}");

        // the edits of an upload: its animation, then what became of it
        macro_rules! finished {
            () => {{
                let mut frames = vec![];
                loop {
                    let v = next("editMessageText").await;
                    let text = v["text"].as_str().unwrap().to_string();
                    if !text.to_lowercase().contains("lazor") {
                        break (v, frames);
                    }
                    frames.push(text);
                }
            }};
        }

        crate::bot::start(st);
        let link = "https://youtu.be/abcdefghijk";
        says(7, 1, &format!("{link} !w"), json!({}));
        assert_eq!(next("setMessageReaction").await["reaction"][0]["emoji"], "👀");
        let menu = next("sendMessage").await;
        has(&menu, "To upload");
        assert_eq!((&menu["chat_id"], &menu["reply_parameters"]["message_id"]), (&json!(-500), &json!(1)));

        // not theirs; too early
        tap(8, &menu, "sfw");
        has(&next("answerCallbackQuery").await, "Only the person");
        tap(7, &menu, "go");
        has(&next("answerCallbackQuery").await, "To upload, pick a rating.");
        tap(7, &menu, "sfw");
        has(&next("editMessageText").await, "To upload");
        has(&next("editMessageText").await, "✓ SFW");

        // the tags are a reply to the bot's question; both go afterwards
        tap(7, &menu, "type");
        let ask = next("sendMessage").await;
        assert_eq!((&ask["reply_markup"]["force_reply"], &ask["reply_parameters"]["message_id"]), (&json!(true), &json!(1)));
        says(7, 2, "big city, two, three", json!({ "reply_to_message": { "message_id": 101 } }));
        let ready = next("editMessageText").await;
        has(&ready, "<code>big city</code>");
        has(&ready, "primary");
        assert_eq!((next("deleteMessage").await["message_id"].clone(), next("deleteMessage").await["message_id"].clone()), (json!(101), json!(2)));

        tap(7, &menu, "go");
        let (done, frames) = finished!();
        // however quick it was
        assert!(frames.len() >= 4 && frames.windows(2).all(|f| f[0] != f[1]), "{frames:?}");
        assert!(frames.iter().any(|f| f.contains("lazor...")), "{frames:?}");
        let last: i64 = sqlx::query_scalar("SELECT max(id)::bigint FROM items").fetch_one(t.db()).await.unwrap();
        let at = crate::bot::item_url(st, last).await;
        assert_eq!((&done["text"], &done["message_id"]), (&json!(format!("<a href=\"{at}\">{at}</a>")), &json!(100)));
        assert_eq!(done["link_preview_options"]["is_disabled"], true);
        let tags: Vec<String> = sqlx::query_scalar("SELECT t.tag FROM tags_assign a JOIN tags t ON t.id = a.tag_id WHERE a.item_id = $1 ORDER BY t.tag")
            .bind(last as i32)
            .fetch_all(t.db())
            .await
            .unwrap();
        assert_eq!(tags, ["big city", "sfw", "three", "two"]);

        // here already: no menu. Then one that is cancelled
        says(7, 3, &format!("{link} !w"), json!({}));
        has(&next("sendMessage").await, "repost");
        says(7, 4, "https://youtu.be/bbbbbbbbbbb !w", json!({}));
        let menu = next("sendMessage").await;
        tap(7, &menu, "cancel");
        next("deleteMessage").await;
        assert_eq!(next("setMessageReaction").await["reaction"], json!([]));

        // forwarded messages get a menu too, an album one for all of it. Whether they need an
        // account is their own setting, not the bot's
        let ck = format!("session={}", t.login(12).await);
        let id = crate::bot::config::page(st)["bots"][0]["id"].as_str().unwrap().to_string();
        let on = [("csrf_token", "testcsrf"), ("id", id.as_str()), ("enabled", "on"), ("upload_menu", "on"), ("require_link", "on")];
        assert!(t.post("/api/v2/admin/chatbots/save", &on, &ck, true).await.body.contains("\"success\":true"));
        let from = json!({ "type": "hidden_user", "sender_user_name": "Bo" });
        for (id, link) in [(10, "https://youtu.be/ddddddddddd"), (11, "https://youtu.be/eeeeeeeeeee")] {
            says(7, id, &format!("look, nice {link}"), json!({ "forward_origin": from, "media_group_id": "fw" }));
        }
        let menu = next("sendMessage").await;
        has(&menu, "<b>Items</b>  2");
        has(&menu, "none yet");
        tap(7, &menu, "nsfw");
        has(&next("editMessageText").await, "✓ NSFW");
        tap(7, &menu, "go");
        let (done, _) = finished!();
        assert_eq!(done["text"].as_str().unwrap().lines().count(), 2);

        // switched off: how to write it, as before
        let off = [("csrf_token", "testcsrf"), ("id", id.as_str()), ("enabled", "on"), ("upload_menu", "off")];
        assert!(t.post("/api/v2/admin/chatbots/save", &off, &ck, true).await.body.contains("\"success\":true"));
        says(7, 5, "https://youtu.be/ccccccccccc !w", json!({}));
        has(&next("sendMessage").await, "-sfw");
        t.finish().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Private messages: sending, the list, the thread in parts, editing, reading, deleting, and
    /// the pages without JavaScript.
    #[tokio::test]
    async fn private_messages() {
        let on = |c: &mut Value| c["websrv"]["private_messages"] = true.into();
        let Some(t) = open(on).await else { return };
        let (alice, bob) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await));
        let v = |p: &Page| serde_json::from_str::<Value>(&p.body).unwrap_or_else(|_| panic!("{} {}", p.status, p.body));
        let csrf = ("csrf_token", "testcsrf");
        let mut ids = Vec::new();
        for n in 0..60 {
            let p = t.post("/api/dm/send/11", &[csrf, ("ciphertext", &format!("c{n}")), ("iv", "aXY")], &alice, true).await;
            ids.push(v(&p)["id"].as_i64().unwrap_or_else(|| v(&p)["id"].as_str().unwrap().parse().unwrap()));
        }
        // plain text only where the site stores it
        assert_eq!(t.post("/api/dm/send/11", &[csrf, ("text", "hi")], &alice, true).await.status, 400);

        let list = v(&t.get("/api/dm/conversations", Some(&bob)).await);
        assert_eq!(list["conversations"].as_array().unwrap().len(), 1);
        assert_eq!(list["conversations"][0]["last_ciphertext"], "c59");
        assert_eq!(list["conversations"][0]["last_sender_id"], 10);

        let thread = v(&t.get("/api/dm/thread/10", Some(&bob)).await);
        let rows = thread["messages"].as_array().unwrap();
        assert_eq!((rows.len(), thread["hasMore"].as_bool()), (50, Some(true)));
        assert_eq!(rows[49]["ciphertext"], "c59");
        let older = v(&t.get(&format!("/api/dm/thread/10?before={}", ids[10]), Some(&bob)).await);
        let rows = older["messages"].as_array().unwrap();
        assert_eq!((rows.len(), older["hasMore"].as_bool()), (10, Some(false)));
        assert_eq!((&rows[0]["ciphertext"], &rows[9]["ciphertext"]), (&serde_json::json!("c0"), &serde_json::json!("c9")));
        let one = v(&t.get(&format!("/api/dm/thread/10?only={}", ids[5]), Some(&bob)).await);
        assert_eq!(one["messages"].as_array().unwrap().len(), 1);
        // somebody else's message isn't in reach by its id
        let root = format!("session={}", t.login(12).await);
        let none = v(&t.get(&format!("/api/dm/thread/10?only={}", ids[5]), Some(&root)).await);
        assert_eq!(none["messages"], serde_json::json!([]));

        // the page says what it can't show; an unknown member is a 404, oneself leads to the list
        let page = t.get("/messages/alice", Some(&bob)).await;
        assert_eq!(page.status, 200);
        assert!(page.body.contains("id=\"dm-thread\"") && page.body.contains(&format!("?before={}", ids[10])));
        assert_eq!(t.get("/messages/nobody-here", Some(&bob)).await.status, 404);
        assert_eq!(t.get("/messages/bob", Some(&bob)).await.location.as_deref(), Some("/messages"));
        assert_eq!(t.get("/messages?to=Alice", Some(&bob)).await.location.as_deref(), Some("/messages/alice"));

        // who can be found: everyone for admins, for others those they have messages with, until they
        // get the permission
        let found = |p: &Page| v(p)["people"].as_array().unwrap().iter().map(|u| u["username"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(found(&t.get("/api/dm/people?q=ali", Some(&root)).await), ["alice"]);
        assert_eq!(found(&t.get("/api/dm/people?q=ali", Some(&bob)).await), ["alice"]);
        assert!(found(&t.get("/api/dm/people?q=roo", Some(&bob)).await).is_empty());
        assert!(t.get("/messages", Some(&bob)).await.body.contains("Find a conversation"));
        sqlx::raw_sql(r#"UPDATE "user" SET permissions = '{"find_members": true}'::jsonb WHERE id = 11"#).execute(t.db()).await.unwrap();
        let granted = format!("session={}", t.login(11).await);
        assert_eq!(found(&t.get("/api/dm/people?q=roo", Some(&granted)).await), ["root"]);
        assert!(found(&t.get("/api/dm/people?q=bo", Some(&granted)).await).is_empty());
        assert!(t.get("/messages", Some(&granted)).await.body.contains("Find or start a conversation"));
        assert_ne!(t.get("/api/dm/people?q=ali", None).await.status, 200);

        assert_eq!(t.post("/api/dm/read/10", &[csrf], &bob, true).await.status, 200);
        let rows = v(&t.get("/api/dm/thread/11", Some(&alice)).await);
        assert!(rows["messages"].as_array().unwrap().iter().all(|m| m["is_read"] == true));
        t.finish().await;
    }

    /// Where messages are stored unencrypted, the plain form writes them and the page shows them,
    /// as text, whoever reads without JavaScript.
    #[tokio::test]
    async fn plain_private_messages() {
        let Some(t) = open(|c| {
            c["websrv"]["private_messages"] = true.into();
            c["websrv"]["dm_unencrypted"] = true.into();
        })
        .await
        else {
            return;
        };
        let (alice, bob) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await));
        let sent = t.post("/api/dm/send/11", &[("csrf_token", "testcsrf"), ("text", "a <b>bold</b> hello"), ("back", "/messages/bob")], &alice, false).await;
        assert_eq!(sent.location.as_deref(), Some("/messages/bob"));
        for path in ["/messages/alice", "/messages"] {
            let page = t.get(path, Some(&bob)).await.body;
            assert!(page.contains("a &lt;b&gt;bold"), "{path}");
            assert!(page.contains("dm-convo-badge"), "{path}");
        }
        // the writer has nothing unread
        assert!(!t.get("/messages", Some(&alice)).await.body.contains("dm-convo-badge"));
        t.finish().await;
    }

    /// A key that is in use is only replaced on purpose, and the old one stays known: the other
    /// side needs it for the messages from before.
    #[tokio::test]
    async fn dm_keys_are_not_lost() {
        let Some(t) = open(|c| c["websrv"]["private_messages"] = true.into()).await else { return };
        let (alice, bob) = (format!("session={}", t.login(10).await), format!("session={}", t.login(11).await));
        let key = |c: char| serde_json::json!({ "kty": "EC", "crv": "P-256", "x": c.to_string().repeat(43), "y": c.to_string().repeat(43) }).to_string();
        let put = async |k: &str, more: &[(&str, &str)]| {
            let fields = [&[("csrf_token", "testcsrf"), ("pubkey", k)], more].concat();
            t.post("/api/dm/pubkey", &fields, &alice, true).await.status
        };
        assert_eq!(put(&key('a'), &[]).await, 200);
        // never used: another browser's key may take its place
        assert_eq!(put(&key('b'), &[]).await, 200);
        t.post("/api/dm/send/11", &[("csrf_token", "testcsrf"), ("ciphertext", "x"), ("iv", "aXY")], &alice, true).await;
        assert_eq!(put(&key('b'), &[]).await, 200);
        assert_eq!(put(&key('c'), &[]).await, 409);
        assert_eq!(put(&key('c'), &[("replace", "1")]).await, 200);
        let now: Value = serde_json::from_str(&t.get("/api/dm/pubkey/10", Some(&bob)).await.body).unwrap();
        assert!(now["pubkey"].as_str().unwrap().contains("ccc"));
        assert!(now["old"].to_string().contains("bbb"), "{now}");
        t.finish().await;
    }

    /// The message key locked with a passkey: only one's own passkeys, only the current key, gone
    /// with the passkey or a new key.
    #[tokio::test]
    async fn dm_keys_with_passkeys() {
        let Some(t) = open(|c| c["websrv"]["private_messages"] = true.into()).await else { return };
        let ck = format!("session={}", t.login(10).await);
        for (id, user, cred) in [(901, 10, "mine"), (902, 10, "mine2"), (903, 11, "bobs")] {
            sqlx::query(
                "INSERT INTO webauthn_credentials (id, user_id, cred_id, user_handle, passkey) VALUES ($1, $2, $3, '00000000-0000-0000-0000-000000000001', '{}')",
            )
            .bind(id)
            .bind(user)
            .bind(cred)
            .execute(t.db())
            .await
            .unwrap();
        }
        let point = |c: char| c.to_string().repeat(43);
        let key = |c: char| serde_json::json!({ "kty": "EC", "crv": "P-256", "x": point(c), "y": point(c) }).to_string();
        let csrf = ("csrf_token", "testcsrf");
        let lock = async |cred: &str, c: char| {
            let id = format!("{0}.{0}", point(c));
            t.post("/api/dm/keyvault/passkey", &[csrf, ("cred_id", cred), ("key_id", &id), ("iv", "aXY"), ("ciphertext", "locked")], &ck, true).await.status
        };
        let vault = async || {
            let p = t.get("/api/dm/keyvault", Some(&ck)).await;
            let v: Value = serde_json::from_str(&p.body).unwrap();
            (p.status, v["passkeys"].as_array().unwrap().len(), v["credentials"].as_array().unwrap().len())
        };
        assert_eq!(lock("mine", 'a').await, 409); // no key yet
        assert_eq!(t.post("/api/dm/pubkey", &[csrf, ("pubkey", &key('a'))], &ck, true).await.status, 200);
        assert_eq!(lock("bobs", 'a').await, 409);
        assert_eq!(lock("mine", 'b').await, 409);
        assert_eq!((lock("mine", 'a').await, lock("mine2", 'a').await, lock("mine", 'a').await), (200, 200, 200));
        assert_eq!(vault().await, (404, 2, 2));
        // a locked copy is something to lose
        assert_eq!(t.post("/api/dm/pubkey", &[csrf, ("pubkey", &key('b'))], &ck, true).await.status, 409);

        sqlx::query("DELETE FROM webauthn_credentials WHERE cred_id = 'mine2'").execute(t.db()).await.unwrap();
        assert_eq!(vault().await, (404, 1, 1));
        assert_eq!(t.post("/api/dm/pubkey", &[csrf, ("pubkey", &key('b')), ("replace", "1")], &ck, true).await.status, 200);
        assert_eq!(vault().await, (404, 0, 1));
        t.finish().await;
    }

    /// f0ckv2's /tags has pages with links (its endless scroll follows them, and it works without
    /// JavaScript); in the other frontends the page always starts with the most used tags.
    #[tokio::test]
    async fn f0ckv2_tags_have_pages() {
        let Some(t) = crate::testdb::open(|_| {}).await else { return };
        sqlx::raw_sql(
            "INSERT INTO tags (id, tag) SELECT 50000 + n, 'pagedtag' || n FROM generate_series(1, 120) n;
             INSERT INTO tags_assign (tag_id, item_id, user_id) SELECT 50000 + n, 2, 10 FROM generate_series(1, 120) n;",
        )
        .execute(t.db())
        .await
        .unwrap();
        let tags = |body: &str| body.split("href=\"/tag/").skip(1).map(|r| r.split('"').next().unwrap().to_string()).collect::<Vec<_>>();
        let next = |body: &str| body.split("<a href=\"").find(|a| a.contains("btn next\"")).map(|a| a.split('"').next().unwrap().to_string());

        let mut seen = std::collections::BTreeSet::new();
        let (mut url, mut pages) = ("/tags".to_string(), 0);
        loop {
            let p = t.get(&url, Some("frontend=f0ckv2")).await;
            assert_eq!(p.status, 200, "{url}");
            let list = tags(&p.body);
            assert!(!list.is_empty() && list.len() <= 50, "{url}: {}", list.len());
            for tag in list {
                assert!(seen.insert(tag.clone()), "{url}: {tag} again");
            }
            pages += 1;
            assert!(pages < 10);
            // the endless scroll needs the marker under the grid (f0ck.js <infinite>)
            assert_eq!(p.body.contains("id=\"footbar\""), next(&p.body).is_some(), "{url}");
            match next(&p.body) {
                Some(n) => url = n,
                None => break,
            }
        }
        assert!(pages >= 3 && seen.iter().filter(|s| s.starts_with("pagedtag")).count() == 120, "{pages} pages, {}", seen.len());

        let first = tags(&t.get("/tags", Some("frontend=w0bm")).await.body);
        assert!(first.len() >= 50);
        assert_eq!(tags(&t.get("/tags?page=2", Some("frontend=w0bm")).await.body), first);
        t.finish().await;
    }
}
