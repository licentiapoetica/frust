//! The boards against a real database (crate::testdb): the whole way through the request pipeline.

use super::*;
use crate::testdb::{Page, TestDb, open};
use std::path::PathBuf;

const PNG: &[u8] = include_bytes!("../../tests/data/board.png");
const CSRF: (&str, &str) = ("csrf_token", "testcsrf");

struct Site {
    t: TestDb,
    dir: PathBuf,
    root: String,
    alice: String,
    bob: String,
}

/// A site without a captcha whose visitors can use the chan frontend; `None` without a database or
/// the programs that make thumbnails.
async fn site() -> Option<Site> {
    site_with(|_| {}).await
}

async fn site_with(config: impl FnOnce(&mut Value)) -> Option<Site> {
    if ["ffmpeg", "magick", "file"].iter().any(|c| std::process::Command::new(c).arg("--version").output().is_err()) {
        eprintln!("ffmpeg, ImageMagick or file missing: board test skipped");
        return None;
    }
    let t = open(|c| {
        c["cap"]["enabled"] = false.into();
        config(c);
    })
    .await?;
    let dir = t.scratch_storage();
    std::fs::create_dir_all(&t.st.cfg().paths.c).unwrap();
    let mut cookies = Vec::new();
    for id in [12, 10, 11] {
        cookies.push(format!("frontend=chan; session={}", t.login(id).await));
    }
    let [root, alice, bob] = cookies.try_into().unwrap();
    Some(Site { t, dir, root, alice, bob })
}

fn json_of(p: &Page) -> Value {
    serde_json::from_str(&p.body).unwrap_or_else(|_| panic!("no JSON ({}): {}", p.status, p.body))
}

/// The guest cookie of a first post, as the Cookie header of the next requests.
fn guest(p: &Page) -> String {
    let c = p.cookies.iter().find(|c| c.starts_with(GUEST_COOKIE)).expect("a guest cookie");
    format!("frontend=chan; {}", c.split(';').next().unwrap())
}

/// A number alone means one on /b/, where most of these tests are.
fn on_b(f: &mut Vec<(&str, &str)>) {
    if !f.iter().any(|(k, _)| *k == "board") {
        f.push(("board", "b"));
    }
}

impl Site {
    /// Save a board as the admin: open to everyone and without waiting times, unless `with` says otherwise.
    async fn save(&self, slug: &str, with: &[(&str, &str)]) -> Page {
        let id = find(&self.t.st, slug).map_or(0, |b| b.id).to_string();
        let mut f = vec![CSRF, ("id", id.as_str()), ("slug", slug), ("name", "Random"), ("post_access", "everyone"), ("names", "1")];
        f.extend([("thread_cooldown", "0"), ("reply_cooldown", "0")]);
        for (k, v) in with {
            f.retain(|(n, _)| n != k);
            f.push((k, v));
        }
        self.t.post("/api/v2/admin/boards", &f, &self.root, true).await
    }

    async fn board(&self, slug: &str, with: &[(&str, &str)]) -> Board {
        let p = self.save(slug, with).await;
        assert_eq!(json_of(&p)["success"], true, "{}", p.body);
        find(&self.t.st, slug).expect("the board")
    }

    async fn send(&self, who: &str, fields: &[(&str, &str)], file: bool) -> Page {
        let mut f = vec![CSRF];
        f.extend(fields);
        on_b(&mut f);
        self.t.multipart("/api/v2/boards/post", &f, file.then_some(("file", "cat.png", PNG)), who, true).await
    }

    /// The new post's number.
    async fn ok(&self, who: &str, fields: &[(&str, &str)], file: bool) -> i64 {
        let p = self.send(who, fields, file).await;
        assert_eq!(p.status, 200, "{fields:?}: {}", p.body);
        json_of(&p)["no"].as_i64().unwrap()
    }

    async fn thread(&self, who: &str, slug: &str, text: &str) -> i64 {
        self.ok(who, &[("board", slug), ("com", text)], true).await
    }

    async fn reply(&self, who: &str, thread: i64, text: &str) -> i64 {
        self.ok(who, &[("thread", &thread.to_string()), ("com", text)], false).await
    }

    async fn item(&self, no: i64) -> i32 {
        let q = "SELECT p.item_id FROM board_posts p JOIN boards b ON b.id = p.board_id WHERE b.slug = 'b' AND p.no = $1";
        sqlx::query_scalar(q).bind(no as i32).fetch_one(self.t.db()).await.unwrap()
    }

    /// The comment a post on /b/ is.
    async fn cid(&self, no: i64) -> i32 {
        let q = "SELECT p.comment_id FROM board_posts p JOIN boards b ON b.id = p.board_id WHERE b.slug = 'b' AND p.no = $1";
        sqlx::query_scalar(q).bind(no as i32).fetch_one(self.t.db()).await.unwrap()
    }

    async fn archived(&self, no: i64) -> bool {
        let q = "SELECT archived_at IS NOT NULL FROM board_threads WHERE item_id = $1";
        sqlx::query_scalar(q).bind(self.item(no).await).fetch_one(self.t.db()).await.unwrap()
    }

    /// The live threads of a board, top first.
    async fn order(&self, b: &Board) -> Vec<i32> {
        let q = "SELECT p.no FROM board_threads t JOIN board_posts p ON p.item_id = t.item_id AND p.is_op
                  WHERE t.board_id = $1 AND t.archived_at IS NULL ORDER BY t.bumped_at DESC";
        sqlx::query_scalar(q).bind(b.id as i32).fetch_all(self.t.db()).await.unwrap()
    }

    async fn sql(&self, q: &'static str) {
        sqlx::raw_sql(q).execute(self.t.db()).await.unwrap();
    }

    async fn staff(&self, path: &str, fields: &[(&str, &str)]) -> Page {
        let mut f = vec![CSRF];
        f.extend(fields);
        if path.starts_with("/api/v2/boards/") {
            on_b(&mut f);
        }
        self.t.post(path, &f, &self.root, true).await
    }

    async fn finish(self) {
        std::fs::remove_dir_all(&self.dir).unwrap();
        self.t.finish().await;
    }
}

#[tokio::test]
async fn boards_are_made_changed_and_deleted() {
    let Some(s) = site().await else { return };
    // the page with no board yet, then with one; members don't get there
    let p = s.t.get("/admin/boards", Some(&s.root)).await;
    assert!(p.status == 200 && p.body.contains("No boards yet") && p.body.contains("name=\"slug\""), "{} {}", p.status, p.body);
    assert_ne!(s.t.get("/admin/boards", Some(&s.alice)).await.status, 200);
    let p = s.t.post("/api/v2/admin/boards", &[CSRF, ("id", "0"), ("slug", "x"), ("name", "X")], &s.alice, true).await;
    assert!(p.status != 200 && find(&s.t.st, "x").is_none());

    let b = s.board("b", &[("type_image", "1"), ("purge_days", "3"), ("category", "Odd <b>stuff</b>")]).await;
    assert_eq!((b.file_types.as_slice(), b.purge_days, b.max_threads, b.names, b.poster_ids), (&["image".to_string()][..], 3, 150, true, false));
    let p = s.t.get("/admin/boards", Some(&s.root)).await;
    assert!(p.body.contains(&format!("id=\"board-{}\"", b.id)) && p.body.contains("captcha is switched off"), "{}", p.body);
    assert!(!p.body.contains("<b>stuff</b>"));

    // without JavaScript: back to the page with a message
    let id = b.id.to_string();
    let f = [CSRF, ("back", "/admin/boards#boards"), ("id", &id), ("slug", "rand"), ("name", "Renamed"), ("bump_limit", "7")];
    let p = s.t.post("/api/v2/admin/boards", &f, &s.root, false).await;
    assert_eq!((p.status, p.location.as_deref()), (303, Some("/admin/boards#boards")));
    let now = by_id(&s.t.st, b.id).unwrap();
    assert_eq!((now.slug.as_str(), now.name.as_str(), now.bump_limit, now.names, now.file_types.len()), ("rand", "Renamed", 7, false, 0));
    assert_eq!(s.t.get("/rand", Some(&s.alice)).await.status, 200);
    assert_ne!(s.t.get("/b", Some(&s.alice)).await.status, 200);

    // deleted: with the address typed; its threads stay as uploads (or go too: a_deleted_board_takes_its_files_along)
    s.thread(&s.alice, "rand", "kept").await;
    let item: i32 = sqlx::query_scalar("SELECT max(item_id) FROM board_threads").fetch_one(s.t.db()).await.unwrap();
    let p = s.staff("/api/v2/admin/boards/delete", &[("id", &id), ("confirm", "b"), ("threads", "delete")]).await;
    assert_eq!(p.status, 400);
    let p = s.staff("/api/v2/admin/boards/delete", &[("id", &id), ("confirm", "rand")]).await;
    assert_eq!(p.status, 400, "it has to be said what happens to the threads");
    let p = s.staff("/api/v2/admin/boards/delete", &[("id", &id), ("confirm", "rand"), ("threads", "keep")]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert!(list(&s.t.st).is_empty());
    let q = "SELECT is_deleted FROM items WHERE id = $1";
    assert!(!sqlx::query_scalar::<_, bool>(q).bind(item).fetch_one(s.t.db()).await.unwrap());
    assert_eq!(s.t.get(&format!("/{item}"), Some(&s.alice)).await.status, 200, "a normal item now");
    s.finish().await;
}

#[tokio::test]
async fn addresses_of_boards() {
    let Some(s) = site().await else { return };
    let long = "a".repeat(17);
    for bad in ["", "123", "admin", "random", "upload", "about", "b_b", "ä", "abcdefghijk", "search", "tags", long.as_str()] {
        let p = s.save(bad, &[]).await;
        assert_eq!(p.status, 400, "{bad}: {}", p.body);
    }
    s.board("b", &[]).await;
    let p = s.t.post("/api/v2/admin/boards", &[CSRF, ("id", "0"), ("slug", "/B/"), ("name", "again")], &s.root, true).await;
    assert!(p.status == 400 && p.body.contains("already"), "{}", p.body);

    // boards called like folders of files: pages with and without a session, and the files are still files
    let paths = s.t.st.cfg().paths.clone();
    std::fs::write(paths.t.join("x.webp"), "THUMB").unwrap();
    std::fs::write(paths.c.join("x.png"), "COMMENT").unwrap();
    for slug in ["a", "c", "s", "t"] {
        s.board(slug, &[("name", &format!("Board {slug}"))]).await;
        for path in [format!("/{slug}"), format!("/{slug}/1"), format!("/{slug}/catalog"), format!("/{slug}/archive")] {
            for who in ["frontend=chan", s.alice.as_str()] {
                let p = s.t.get(&path, Some(who)).await;
                assert!(p.status == 200 && p.body.contains(&format!("Board {slug}")), "{path} {who}: {}", p.status);
            }
        }
        assert_eq!(s.t.get(&format!("/{slug}/99999"), Some(&s.alice)).await.status, 404);
    }
    assert_eq!(s.t.get("/t/x.webp", None).await.body, "THUMB");
    assert_eq!(s.t.get("/media/x.png", None).await.body, "COMMENT");
    assert_eq!(s.t.get("/c/x.png?a=1", None).await.location.as_deref(), Some("/media/x.png?a=1"), "the old address");
    // another frontend has no board pages
    let p = s.t.get("/a", Some("frontend=f0ckm")).await;
    assert_eq!(p.location.as_deref(), Some("/"));
    s.finish().await;
}

#[tokio::test]
async fn a_guest_posts_without_an_account() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    // what a thread needs
    assert_eq!(s.send("frontend=chan", &[("board", "b"), ("com", "no file")], false).await.status, 400);
    assert_eq!(s.send("frontend=chan", &[("board", "b")], true).await.status, 400);
    assert_eq!(s.send("frontend=chan", &[("board", "nope"), ("com", "x")], true).await.status, 404);

    // the plain form: on to the new thread
    let f = [("board", "b"), ("sub", "My <i>subject</i>"), ("com", "first & words\n>green"), ("back", "/b")];
    let p = s.t.multipart("/api/v2/boards/post", &f, Some(("file", "cat.png", PNG)), "frontend=chan", false).await;
    assert_eq!(p.status, 303, "{}", p.body);
    let me = guest(&p);
    let url = p.location.unwrap();
    let no: i64 = url.rsplit_once("#p").unwrap().1.parse().unwrap();
    assert_eq!(url, format!("/b/thread/{no}#p{no}"));
    let item = s.item(no).await;
    let paths = s.t.st.cfg().paths.clone();
    assert!(paths.t.join(crate::thumbs::board_file(item)).exists(), "the whole thumbnail");

    // a reply with a file, from the plain form
    let f = [("board", "b".into()), ("thread", no.to_string()), ("com", format!(">>{no}\nhello")), ("spoiler", "1".into())];
    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let p = s.t.multipart("/api/v2/boards/post", &f, Some(("file", "re.png", PNG)), &me, false).await;
    let re: i64 = p.location.as_deref().and_then(|l| l.rsplit_once("#p")).unwrap_or_else(|| panic!("{} {}", p.status, p.body)).1.parse().unwrap();
    let (w, h, spoiler): (i32, i32, bool) =
        sqlx::query_as("SELECT width, height, spoiler FROM comment_files WHERE comment_id = $1").bind(s.cid(re).await).fetch_one(s.t.db()).await.unwrap();
    assert_eq!((w, h, spoiler), (300, 150, true));

    let page = s.t.get(&format!("/b/thread/{no}"), Some("frontend=chan")).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("My &lt;i&gt;subject&lt;") && page.body.contains("cat.png") && page.body.contains("re.png"), "{}", page.body);
    assert!(page.body.contains("class=\"ch-quote\""), "the quote is a link");
    for path in ["/b", "/b/catalog", "/"] {
        let p = s.t.get(path, Some("frontend=chan")).await;
        assert!(p.status == 200 && p.body.contains(&format!("/b/thread/{no}")), "{path}: {}", p.status);
    }
    // a reply's number leads to its thread
    let p = s.t.get(&format!("/b/thread/{re}"), Some("frontend=chan")).await;
    assert_eq!(p.location, Some(format!("/b/thread/{no}#p{re}")));
    // new posts for the script
    let v = json_of(&s.t.get(&format!("/api/v2/boards/b/thread/{no}?after={no}"), Some(&me)).await);
    assert_eq!((v["new"][0]["no"].as_i64(), v["new"][0]["you"].as_bool(), v["live"].as_array().unwrap().len()), (Some(re), Some(true), 2));
    let v = json_of(&s.t.get(&format!("/api/v2/boards/watch?t=b/{no}:{no},b/999999:0,nonsense"), Some("frontend=chan")).await);
    assert_eq!((v["threads"][format!("b/{no}")]["new"].as_i64(), v["threads"]["b/999999"]["gone"].as_bool()), (Some(1), Some(true)));

    // a refused plain form goes back with its message
    let p = s.t.multipart("/api/v2/boards/post", &[("board", "b"), ("back", "/b")], None, &me, false).await;
    assert_eq!((p.status, p.location.as_deref()), (303, Some("/b")));

    // so does one with a file over the site's limit, which is refused before the form is read
    s.t.st.settings.update(|x| x.max_file_size = 1024);
    let page = s.t.get(&format!("/b/thread/{no}"), Some(&me)).await.body;
    assert!(page.contains(r#"data-max="1024" data-max-text="1 kB""#), "the form says the limit");
    let i = page.find("/api/v2/boards/post?back=").expect("the form's address has the page");
    let action = page[i..].split('"').next().unwrap().replace("&#x2f;", "/");
    let big = vec![0u8; 400 * 1024];
    let p = s.t.multipart(&action, &[("thread", &no.to_string())], Some(("file", "big.png", &big)), &me, false).await;
    assert_eq!((p.status, p.location), (303, Some(format!("/b/thread/{no}"))));
    assert!(p.cookies.iter().any(|c| c.contains("too%20large%20(max%201%20kB)")), "{:?}", p.cookies);
    let p = s.t.multipart("/api/v2/boards/post?back=//evil.example", &[], Some(("file", "big.png", &big)), &me, false).await;
    assert_eq!(p.location.as_deref(), Some("/"), "only pages of this site");
    s.finish().await;
}

#[tokio::test]
async fn a_guest_solves_the_captcha() {
    let Some(s) = site_with(|c| c["cap"]["enabled"] = true.into()).await else { return };
    s.board("b", &[]).await;
    let p = s.send("frontend=chan", &[("board", "b"), ("com", "x")], true).await;
    assert_eq!((p.status, json_of(&p)["captcha_required"].is_string()), (403, true), "{}", p.body);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM board_posts").fetch_one(s.t.db()).await.unwrap();
    assert_eq!(n, 0);
    s.finish().await;
}

/// A board's own captcha: moving letters, with the site's captcha off, and nothing easier counts.
#[tokio::test]
async fn a_board_with_moving_letters() {
    let Some(s) = site_with(|c| c["enable_anonymous_access"] = true.into()).await else { return };
    let anon = format!("frontend=chan; session={}", s.t.login(13).await);
    let guest_ck = "frontend=chan".to_string();
    let asked = |p: &Page| p.status == 403 && json_of(p)["captcha_required"] == "board";
    s.board("a", &[]).await;
    s.board("b", &[("captcha", "anon")]).await;
    let no = s.thread(&s.alice, "b", "members don't solve one").await.to_string();
    let post = [("thread", no.as_str()), ("com", "x")];
    for who in [&guest_ck, &anon] {
        assert!(asked(&s.send(who, &post, false).await), "{who}");
        let page = s.t.get(&format!("/b/thread/{no}"), Some(who)).await.body;
        assert!(page.contains("<cap-letters") && page.contains("/s/cap/human.js") && !page.contains("cap.min.js"));
        assert!(page.contains("/frame?letters=1") && page.contains("name=\"cap-image-id\""));
    }
    assert!(!s.t.get("/a", Some(&guest_ck)).await.body.contains("<cap-letters"), "only that board");
    let there = s.thread(&s.alice, "a", "x").await.to_string();
    s.ok(&guest_ck, &[("board", "a"), ("thread", &there), ("com", "no captcha here")], false).await;

    // the widget's way
    let letters = async || {
        let id = json_of(&s.t.get("/api/cap/human", None).await)["id"].as_str().unwrap().to_string();
        assert!(s.t.get(&format!("/api/cap/image/{id}"), None).await.body.starts_with("GIF89a"));
        let answer = crate::cap_image::answer_of(&id);
        json_of(&s.t.post("/api/cap/human", &[("id", &id), ("answer", &answer)], "", true).await)["token"].as_str().unwrap().to_string()
    };
    let easy = crate::cap::test_token(false);
    assert!(asked(&s.send(&guest_ck, &[post[0], post[1], ("cap-token", &easy)], false).await), "a puzzle's token");
    s.ok(&guest_ck, &[post[0], post[1], ("cap-token", &letters().await)], false).await;
    s.ok(&anon, &[post[0], post[1], ("cap-token", &letters().await)], false).await;

    // without JavaScript: the frame's picture; a still one doesn't count
    s.t.st.cfg.store({
        let mut c = (*s.t.st.cfg()).clone();
        c.raw["cap"]["enabled"] = true.into();
        std::sync::Arc::new(c)
    });
    for (id, query, ok) in [("00000000000000a1", "?letters=1", true), ("00000000000000a2", "", false)] {
        assert_eq!(s.t.get(&format!("/api/cap/image/{id}{query}"), None).await.body.starts_with("GIF89a"), ok);
        let answer = crate::cap_image::answer_of(id);
        let p = s.send(&guest_ck, &[post[0], post[1], ("cap-image-id", id), ("cap-image-answer", &answer)], false).await;
        assert_eq!((p.status == 200, asked(&p)), (ok, !ok), "{id}: {}", p.body);
    }

    // everyone: members too, staff not; one answer covers a while
    s.board("b", &[("captcha", "all")]).await;
    assert!(asked(&s.send(&s.bob, &post, false).await));
    s.reply(&s.root, no.parse().unwrap(), "staff").await;
    let p = s.send(&s.bob, &[post[0], post[1], ("cap-token", &letters().await)], false).await;
    let pass = p.cookies.iter().find(|c| c.starts_with(PASS_COOKIE)).expect("a pass").split(';').next().unwrap().to_string();
    assert_eq!(s.send(&format!("{}; {pass}", s.bob), &post, false).await.status, 200);
    assert!(asked(&s.send(&format!("{}; {pass}", s.alice), &post, false).await), "somebody else's pass");
    let p = s.save("c", &[("captcha", "nonsense")]).await;
    assert_eq!(p.status, 400, "{}", p.body);
    s.finish().await;
}

#[tokio::test]
async fn who_may_post() {
    let Some(s) = site_with(|c| c["enable_anonymous_access"] = true.into()).await else { return };
    let anon = format!("frontend=chan; session={}", s.t.login(13).await);
    let guest = "frontend=chan".to_string();
    for (access, allowed) in [
        ("everyone", [true, true, true, true]),
        ("accounts", [false, true, true, true]),
        ("members", [false, false, true, true]),
        ("staff", [false, false, false, true]),
    ] {
        s.board("b", &[("post_access", access)]).await;
        for (who, ok) in [&guest, &anon, &s.alice, &s.root].into_iter().zip(allowed) {
            let p = s.send(who, &[("board", "b"), ("com", access)], true).await;
            assert_eq!(p.status, if ok { 200 } else { 403 }, "{access} {who}: {}", p.body);
        }
    }
    // closed: staff only
    s.board("b", &[("closed", "1")]).await;
    assert_eq!(s.send(&s.alice, &[("board", "b"), ("com", "x")], true).await.status, 403);
    s.thread(&s.root, "b", "x").await;
    // a session's form needs its token
    s.board("b", &[]).await;
    let f = [("board", "b"), ("com", "x"), ("csrf_token", "wrong")];
    let p = s.t.multipart("/api/v2/boards/post", &f, Some(("file", "a.png", PNG)), &s.alice, true).await;
    assert_eq!(p.status, 403);
    // a board of a rating guests don't get: neither its pages nor posting
    s.board("x", &[("rating", "nsfw")]).await;
    let no = s.thread(&s.alice, "x", "adults").await;
    for path in ["/x".to_string(), "/x/catalog".into(), format!("/x/thread/{no}")] {
        let p = s.t.get(&path, Some(&guest)).await;
        assert!(p.status == 403 && !p.body.contains("adults"), "{path} {}", p.status);
    }
    assert_eq!(s.t.get(&format!("/api/v2/boards/x/thread/{no}"), Some(&guest)).await.status, 404);
    assert_eq!(s.t.get(&format!("/api/v2/boards/x/post/{no}"), Some(&guest)).await.status, 404);
    assert_eq!(s.send(&guest, &[("board", "x"), ("thread", &no.to_string()), ("com", "x")], false).await.status, 403);
    s.finish().await;
}

#[tokio::test]
async fn nobody_sees_who_wrote_a_post() {
    let Some(s) = site().await else { return };
    s.board("b", &[("poster_ids", "1")]).await;
    s.sql(
        "UPDATE \"user\" SET \"user\" = 'Zaphodia', login = 'zaphodia' WHERE id = 10; UPDATE user_options SET display_name = 'Zaphodia B' WHERE user_id = 10;",
    )
    .await;
    let no = s.thread(&s.alice, "b", "who am I").await;
    let re = s.reply(&s.alice, no, "still me").await;
    let item = s.item(no).await;
    let anon = anon_session(&s.t.st).unwrap().id;
    let (user_id, username): (i32, String) =
        sqlx::query_as("SELECT c.user_id, i.username::text FROM comments c JOIN items i ON i.id = c.item_id WHERE c.id = $1")
            .bind(s.cid(re).await)
            .fetch_one(s.t.db())
            .await
            .unwrap();
    assert_eq!((i64::from(user_id), username.as_str()), (anon, ANON_LOGIN));

    let mut pages = vec!["/b".to_string(), "/b/catalog".into(), "/".into(), format!("/b/thread/{no}")];
    pages.push(format!("/api/v2/boards/b/thread/{no}?after=0"));
    pages.push(format!("/api/v2/boards/b/post/{re}"));
    pages.push(format!("/api/v2/boards/watch?t=b/{no}:0"));
    pages.push(format!("/api/comments/{item}"));
    pages.push(format!("/api/comments/{item}/html"));
    pages.push(format!("/{item}"));
    pages.push(format!("/api/v2/item/{item}"));
    let guest_key = format!("u:{}", 10);
    for path in &pages {
        for fe in ["chan", "f0ckm", "w0bm", "f0ckv2"] {
            // staff too: only the logged lookup tells them
            for who in [None, Some(&s.bob), Some(&s.root)] {
                let ck = match who {
                    Some(w) => w.replace("frontend=chan", &format!("frontend={fe}")),
                    None => format!("frontend={fe}"),
                };
                let body = s.t.get(path, Some(&ck)).await.body;
                assert!(!body.to_lowercase().contains("zaphodia") && !body.contains(&guest_key), "{path} as {ck}: {body}");
                for id in ["\"user_id\":10,", "\"author_id\"", "\"guest_key\"", "\"uploader_ip\"", "data-user-id=\"10\""] {
                    assert!(!body.contains(id), "{path} as {ck}: {id}");
                }
            }
        }
    }
    // ... but the author knows their own
    let v = json_of(&s.t.get(&format!("/api/v2/boards/b/thread/{no}?after=0"), Some(&s.alice)).await);
    assert!(v["new"].as_array().unwrap().iter().all(|p| p["you"] == true));
    let v = json_of(&s.t.get(&format!("/api/v2/boards/b/thread/{no}?after=0"), Some(&s.bob)).await);
    assert!(v["new"].as_array().unwrap().iter().all(|p| p["you"] == false));

    // the author's own profile and comments don't list them either
    for path in ["/user/zaphodia", "/user/zaphodia/comments"] {
        let body = s.t.get(path, Some(&s.bob.replace("chan", "f0ckm"))).await.body;
        assert!(!body.contains("still me") && !body.contains("who am I"), "{path}");
    }
    // IDs: the same in a thread, another in the next one
    let ids: Vec<(i32, String)> = sqlx::query_as("SELECT comment_id, poster_id FROM board_posts ORDER BY 1").fetch_all(s.t.db()).await.unwrap();
    assert!(ids[0].1 == ids[1].1 && ids[0].1.len() == 8);
    let other = s.thread(&s.alice, "b", "elsewhere").await;
    let id: String = sqlx::query_scalar("SELECT poster_id FROM board_posts WHERE no = $1").bind(other as i32).fetch_one(s.t.db()).await.unwrap();
    assert_ne!(id, ids[0].1);

    // the lookup: moderators only, and in the audit log
    let look = format!("/mod/boards/post/b/{re}");
    for who in [None, Some(s.bob.as_str())] {
        assert!(!s.t.get(&look, who).await.body.contains("Zaphodia"));
    }
    let logged =
        || async { sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE action = 'board_post_author'").fetch_one(s.t.db()).await.unwrap() };
    assert_eq!(logged().await, 0);
    for fe in ["chan", "f0ckm"] {
        let p = s.t.get(&look, Some(&s.root.replace("chan", fe))).await;
        assert!(p.status == 200 && p.body.contains("/user/zaphodia") && p.body.contains("audit log") && p.body.contains("who am I"), "{} {}", p.status, p.body);
    }
    assert_eq!(logged().await, 2);
    s.finish().await;
}

#[tokio::test]
async fn names_and_tripcodes() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.ok(&s.alice, &[("board", "b"), ("com", "x"), ("name", "Tripper#secretword"), ("capcode", "1")], true).await;
    let p = s.t.get(&format!("/b/thread/{no}"), Some("frontend=chan")).await;
    let trip: String = sqlx::query_scalar("SELECT tripcode FROM board_posts WHERE no = $1").bind(no as i32).fetch_one(s.t.db()).await.unwrap();
    assert!(trip.starts_with('!') && p.body.contains("Tripper") && p.body.contains(&trip) && !p.body.contains("secretword"), "{trip}");
    let cap = |no: i64| sqlx::query_scalar::<_, Option<String>>("SELECT capcode FROM board_posts WHERE no = $1").bind(no as i32);
    assert_eq!(cap(no).fetch_one(s.t.db()).await.unwrap(), None, "a member has no capcode");
    let re = s.ok(&s.root, &[("thread", &no.to_string()), ("com", "x"), ("capcode", "1")], false).await;
    assert_eq!(cap(re).fetch_one(s.t.db()).await.unwrap().as_deref(), Some("Admin"));
    // a board without names
    s.board("b", &[("names", "")]).await;
    assert!(!s.t.get(&format!("/b/thread/{no}"), Some("frontend=chan")).await.body.contains("Tripper"));
    s.finish().await;
}

/// A board that needs an account shows its name, and nobody but an admin can write under another one.
#[tokio::test]
async fn account_boards_show_the_account() {
    let Some(s) = site().await else { return };
    s.sql("UPDATE user_options SET display_name = 'Zaphodia <B>' WHERE user_id = 10; UPDATE user_options SET display_name = NULL WHERE user_id = 11;").await;
    let name = async |no: i64| {
        let q = "SELECT name, tripcode FROM board_posts WHERE no = $1";
        sqlx::query_as::<_, (Option<String>, Option<String>)>(q).bind(no as i32).fetch_one(s.t.db()).await.unwrap()
    };
    // open to everyone: typed names, or none
    s.board("b", &[]).await;
    let before = s.ok(&s.alice, &[("board", "b"), ("com", "x")], true).await;
    let typed = s.ok(&s.alice, &[("board", "b"), ("com", "x"), ("name", "Me")], true).await;
    assert_eq!((name(before).await.0, name(typed).await.0.as_deref()), (None, Some("Me")));
    for access in ["accounts", "members", "staff"] {
        s.board("b", &[("post_access", access)]).await;
        let no = s.ok(&s.root, &[("board", "b"), ("com", "x")], true).await;
        let (own, trip) = name(no).await;
        assert!(own.is_some() && trip.is_none(), "{access}");
        // an admin's form has the account's name in it, to change
        let page = s.t.get("/b", Some(&s.root)).await.body;
        assert!(page.contains("name=\"name\"") && page.contains(&format!("value=\"{}\"", own.as_deref().unwrap())));
        for (typed, want) in [(own.as_deref().unwrap(), own.as_deref()), ("Somebody", Some("Somebody")), ("", None)] {
            let no = s.ok(&s.root, &[("board", "b"), ("com", "x"), ("name", typed)], true).await;
            assert_eq!(name(no).await, (want.map(str::to_string), None), "{access}: {typed}");
        }
    }
    s.board("b", &[("post_access", "accounts")]).await;
    let page = s.t.get("/b", Some(&s.alice)).await.body;
    assert!(page.contains("id=\"ch-account-name\">Zaphodia &lt;B&gt;<") && !page.contains("name=\"name\"") && !page.contains("Nobody sees who you are"));
    let no = s.ok(&s.alice, &[("board", "b"), ("com", "x"), ("name", "Bob##x")], true).await;
    assert_eq!(name(no).await, (Some("Zaphodia <B>".into()), None));
    // without a display name: the user name; also from another frontend's comment form
    let bob: String = sqlx::query_scalar("SELECT \"user\"::text FROM \"user\" WHERE id = 11").fetch_one(s.t.db()).await.unwrap();
    let re = s.reply(&s.bob, no, "hi").await;
    assert_eq!(name(re).await.0.as_deref(), Some(bob.as_str()));
    let item = s.item(no).await.to_string();
    let r = s.t.post("/api/comments", &[CSRF, ("item_id", &item), ("content", "from outside")], &s.bob, true).await;
    assert_eq!(json_of(&r)["success"], true, "{}", r.body);
    let last: Option<String> = sqlx::query_scalar("SELECT name FROM board_posts ORDER BY comment_id DESC LIMIT 1").fetch_one(s.t.db()).await.unwrap();
    assert_eq!(last.as_deref(), Some(bob.as_str()));
    let page = s.t.get(&format!("/b/thread/{no}"), None).await;
    let page = if page.status == 200 { page.body } else { s.t.get(&format!("/b/thread/{no}"), Some("frontend=chan")).await.body };
    assert!(page.contains("Zaphodia &lt;B&gt;") && page.contains(&bob));
    // posts from before keep what they had; without names everyone is anonymous
    assert_eq!(name(before).await.0, None);
    s.board("b", &[("post_access", "accounts"), ("names", "")]).await;
    let no = s.ok(&s.alice, &[("board", "b"), ("com", "x")], true).await;
    assert_eq!(name(no).await.0, None);
    s.finish().await;
}

#[tokio::test]
async fn deleting_posts() {
    // (a fresh install takes the permission from this setting)
    let Some(s) = site_with(|c| c["websrv"]["allow_comment_deletion"] = true.into()).await else { return };
    s.board("b", &[]).await;
    let p = s.send("frontend=chan", &[("board", "b"), ("com", "guest thread"), ("password", "pw")], true).await;
    let (me, no) = (guest(&p), json_of(&p)["no"].as_i64().unwrap());
    let del = async |who: &str, no: i64, more: &[(&str, &str)]| {
        let n = no.to_string();
        let mut f = vec![CSRF, ("board", "b"), ("no", n.as_str())];
        f.extend(more);
        s.t.post("/api/v2/boards/delete", &f, who, true).await
    };
    let gone =
        async |no: i64| sqlx::query_scalar::<_, bool>("SELECT is_deleted FROM comments WHERE id = $1").bind(s.cid(no).await).fetch_one(s.t.db()).await.unwrap();

    let mine = s.ok(&me, &[("thread", &no.to_string()), ("com", "mine"), ("password", "pw")], true).await;
    let hers = s.reply(&s.alice, no, "hers").await;
    for (who, n) in [("frontend=chan", mine), (s.bob.as_str(), mine), (me.as_str(), hers), (s.alice.as_str(), mine)] {
        assert_eq!(del(who, n, &[]).await.status, 403, "{who}");
        assert!(!gone(n).await);
    }
    // the file alone, then the post
    let files = async || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM comment_files").fetch_one(s.t.db()).await.unwrap();
    assert_eq!(files().await, 1);
    assert_eq!(del(&me, mine, &[("file_only", "1"), ("password", "pw")]).await.status, 200);
    assert_eq!((files().await, gone(mine).await), (0, false));
    assert_eq!(std::fs::read_dir(&s.t.st.cfg().paths.c).unwrap().count(), 0, "the file is gone too");
    assert_eq!(del(&me, mine, &[]).await.status, 403, "the cookie alone isn't enough");
    assert_eq!(del(&me, mine, &[("password", "pw")]).await.status, 200);
    let p = del(&s.alice, hers, &[]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert!(gone(mine).await && gone(hers).await);

    // staff: anyone's, logged
    let other = s.reply(&me, no, "spam").await;
    assert_eq!(del(&s.root, other, &[]).await.status, 200);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'board_post_delete'").fetch_one(s.t.db()).await.unwrap();
    assert!(gone(other).await && n == 1);

    // the thread with its first post
    assert_eq!(del(&me, no, &[("file_only", "1"), ("password", "pw")]).await.status, 403);
    assert_eq!(del(&me, no, &[("password", "pw")]).await.status, 200);
    assert_eq!(s.t.get(&format!("/b/thread/{no}"), Some(&me)).await.status, 404);
    assert!(!s.t.get("/b", Some(&me)).await.body.contains("guest thread"));
    assert_eq!(s.send(&me, &[("thread", &no.to_string()), ("com", "x")], false).await.status, 404);

    // everything of one author
    let (a, b) = (s.thread(&me, "b", "one").await, s.thread(&s.alice, "b", "two").await);
    let c = s.reply(&me, b, "three").await;
    let p = s.staff("/api/v2/boards/delete-by", &[("no", &c.to_string()), ("hours", "24")]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert!(gone(c).await && !gone(b).await);
    assert_eq!(s.t.get(&format!("/b/thread/{a}"), Some(&me)).await.status, 404);
    assert_eq!(s.t.get(&format!("/b/thread/{b}"), Some(&me)).await.status, 200);
    s.finish().await;
}

#[tokio::test]
async fn posters_wait_between_posts() {
    let Some(s) = site().await else { return };
    s.board("b", &[("thread_cooldown", "100"), ("reply_cooldown", "100")]).await;
    let no = s.thread(&s.alice, "b", "one").await;
    let p = s.send(&s.alice, &[("board", "b"), ("com", "two")], true).await;
    let wait = json_of(&p)["wait"].as_i64().unwrap_or(0);
    assert!(p.status == 429 && (90..=100).contains(&wait), "{} {}", p.status, p.body);
    // threads and replies apart; the refused one didn't count; staff don't wait
    s.reply(&s.alice, no, "a").await;
    assert_eq!(s.send(&s.alice, &[("thread", &no.to_string()), ("com", "b")], false).await.status, 429);
    s.sql("UPDATE login_attempts SET attempted_at = now() - interval '101 seconds' WHERE type = 'board_reply'").await;
    s.reply(&s.alice, no, "c").await;
    s.reply(&s.root, no, "d").await;
    s.reply(&s.root, no, "e").await;
    // guests by their address too: a new cookie doesn't help
    let p = s.send("frontend=chan", &[("thread", &no.to_string()), ("com", "g")], false).await;
    assert_eq!(p.status, 429, "same address as the others");
    s.finish().await;
}

#[tokio::test]
async fn bans() {
    // (in development 127.0.0.1, where these requests come from, is never banned otherwise)
    let set = |c: &mut Value| {
        c["test_ban_localhost"] = true.into();
        c["websrv"]["log_user_ips"] = true.into();
    };
    let Some(s) = site_with(set).await else { return };
    s.board("b", &[]).await;
    let p = s.send("frontend=chan", &[("board", "b"), ("com", "bad")], true).await;
    let (me, no) = (guest(&p), json_of(&p)["no"].as_i64().unwrap());
    let n = no.to_string();
    let look = format!("/mod/boards/post/b/{no}");
    let page = s.t.get(&look, Some(&s.root)).await.body;
    assert!(page.contains("Ban this guest"), "{page}");

    let ban = [("no", n.as_str()), ("reason", "spam <3"), ("duration", "24h")];
    assert_eq!(s.staff("/api/v2/boards/ban", &ban).await.status, 200);
    let p = s.send(&me, &[("thread", &n), ("com", "x")], false).await;
    assert!(p.status == 403 && p.body.contains("spam <3") && json_of(&p)["redirect"] == "/banned", "{}", p.body);
    // the plain form goes to the page that says why, from where (also boards they can't see) and until when
    s.board("x", &[("rating", "nsfw")]).await;
    let p = s.t.multipart("/api/v2/boards/post", &[("board", "b"), ("thread", &n), ("com", "x"), ("back", "/b")], None, &me, false).await;
    assert_eq!((p.status, p.location.as_deref()), (303, Some("/banned")));
    let page = s.t.get("/banned", Some(&me)).await.body;
    assert!(
        page.contains("spam &lt;3")
            && page.contains("Posting on all boards: ")
            && page.contains("/b/")
            && page.contains("/x/")
            && page.contains("(in 24 hours)")
            && page.contains("Banned since"),
        "{page}"
    );
    assert!(s.t.get("/banned", Some("frontend=chan")).await.body.contains("class=\"banned-container banned-page-hidden\""), "others aren't banned");
    s.reply("frontend=chan", no, "someone else").await;
    let page = s.t.get(&look, Some(&s.root)).await.body;
    assert!(page.contains("Unban this guest") && page.contains("spam &lt;3"), "{page}");
    assert_eq!(s.staff("/api/v2/boards/unban", &[("no", &n)]).await.status, 200);
    assert_eq!(s.staff("/api/v2/boards/unban", &[("no", &n)]).await.status, 404);
    s.reply(&me, no, "back").await;

    // over: posting works again
    assert_eq!(s.staff("/api/v2/boards/ban", &ban).await.status, 200);
    s.sql("UPDATE board_bans SET expires_at = now() - interval '1 minute'").await;
    s.reply(&me, no, "back again").await;

    // an account's post: the account is banned instead, with the page's own form
    let hers = s.reply(&s.alice, no, "hers").await;
    assert_eq!(s.staff("/api/v2/boards/ban", &[("no", &hers.to_string())]).await.status, 400, "no length");
    let page = s.t.get(&format!("/mod/boards/post/b/{hers}"), Some(&s.root)).await.body;
    assert!(page.contains("action=\"/api/v2/admin/ban\"") && page.contains("name=\"user_id\" value=\"10\""), "{page}");
    let p = s.staff("/api/v2/admin/ban", &[("user_id", "10"), ("reason", "r"), ("duration", "24h")]).await;
    assert!(p.body.contains("\"success\":true"), "{}", p.body);
    // their session is over (once its copy in memory, 5 seconds at most, is); without it they are a guest
    s.t.st.invalidate_session_cache(&crate::util::sha256(s.alice.split("session=").nth(1).unwrap()));
    let p = s.send(&s.alice, &[("thread", &n), ("com", "x")], false).await;
    assert!(p.status == 307 && p.cookies.iter().any(|c| c.starts_with("session=;")), "{} {}", p.status, p.body);
    // the account's ban, as the browser keeps it (f0ck-frontend.js) or a refused login leaves it
    for (until, shown) in [("\"2099-01-02T03:04:05Z\"", "2099"), ("null", "Permanent")] {
        let c = crate::util::encode_uri_component(&format!(r#"{{"banned":true,"reason":"r <3","expires":"Permanent","until":{until}}}"#));
        let page = s.t.get("/banned", Some(&format!("frontend=chan; f0ck_banned={c}"))).await.body;
        assert!(
            page.contains("r &lt;3") && page.contains("The whole site, with all its boards: ") && page.contains(shown) && !page.contains("Invalid"),
            "{page}"
        );
    }
    let old = crate::util::encode_uri_component(r#"{"banned":true,"reason":"r","until":"2020-01-01T00:00:00Z"}"#);
    let page = s.t.get("/banned", Some(&format!("frontend=chan; f0ck_banned={old}"))).await.body;
    assert!(page.contains("banned-container banned-page-hidden"), "run out");
    s.board("b", &[("post_access", "accounts")]).await;
    assert_eq!(s.send("frontend=chan", &[("thread", &n), ("com", "x")], false).await.status, 403);
    s.board("b", &[]).await;

    // with the address: a new cookie doesn't help
    // (not one's own address: these requests all come from the same one, so ban another, then use it)
    let with_ip = [("no", n.as_str()), ("duration", "24h"), ("ip", "1")];
    let p = s.staff("/api/v2/boards/ban", &with_ip).await;
    assert!(p.status == 400 && p.body.contains("your own IP address"), "{}", p.body);
    s.sql("UPDATE board_posts SET ip = '203.0.113.9' WHERE guest_key IS NOT NULL").await;
    let p = s.staff("/api/v2/boards/ban", &with_ip).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert!(crate::security::is_ip_banned(&s.t.st, "203.0.113.9").await.is_some());
    s.finish().await;
}

/// Staff can't lock themselves out: not their account, not their guest cookie, not their address.
#[tokio::test]
async fn nobody_bans_themselves() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.root, "b", "mine").await;
    let page = s.t.get(&format!("/mod/boards/post/b/{no}"), Some(&s.root)).await.body;
    assert!(page.contains("This is your own post") && !page.contains("/api/v2/admin/ban\""), "{page}");
    let p = s.staff("/api/v2/admin/ban", &[("user_id", "12"), ("reason", "gt"), ("duration", "24h")]).await;
    assert!(p.status == 403 && p.body.contains("can't ban yourself"), "{}", p.body);
    let banned: bool = sqlx::query_scalar(r#"SELECT banned FROM "user" WHERE id = 12"#).fetch_one(s.t.db()).await.unwrap();
    assert!(!banned);
    // written logged out, with this browser
    let p = s.send("frontend=chan", &[("board", "b"), ("com", "mine too")], true).await;
    let (me, no) = (guest(&p), json_of(&p)["no"].to_string());
    let ck = format!("{}; {}", s.root, me);
    let p = s.t.post("/api/v2/boards/ban", &[("csrf_token", "testcsrf"), ("board", "b"), ("no", &no), ("duration", "24h")], &ck, true).await;
    assert!(p.status == 400 && p.body.contains("your own post"), "{}", p.body);
    let p = s.staff("/api/v2/admin/bans/ip/ban", &[("ip", "127.0.0.1"), ("duration", "24h")]).await;
    assert!(p.body.contains("your own address"), "{}", p.body);
    s.finish().await;
}

#[tokio::test]
async fn bumps_sage_and_the_bump_limit() {
    let Some(s) = site().await else { return };
    let b = s.board("b", &[("bump_limit", "2"), ("image_limit", "2")]).await;
    let (one, two) = (s.thread(&s.alice, "b", "one").await, s.thread(&s.alice, "b", "two").await);
    let (t1, t2) = (one as i32, two as i32);
    assert_eq!(s.order(&b).await, [t2, t1]);
    s.ok(&s.bob, &[("thread", &one.to_string()), ("com", "x"), ("options", "Sage")], false).await;
    assert_eq!(s.order(&b).await, [t2, t1], "sage doesn't bump");
    s.reply(&s.bob, one, "x").await;
    assert_eq!(s.order(&b).await, [t1, t2]);
    s.reply(&s.bob, two, "x").await;
    s.reply(&s.bob, one, "x").await;
    assert_eq!(s.order(&b).await, [t2, t1], "the third reply is past the bump limit");

    // the file limit counts the first file; staff may go over it
    let f = [("thread", two.to_string())];
    let f = [(f[0].0, f[0].1.as_str())];
    s.ok(&s.bob, &f, true).await;
    let p = s.send(&s.bob, &f, true).await;
    assert!(p.status == 400 && p.body.contains("file limit"), "{}", p.body);
    s.ok(&s.root, &f, true).await;

    // pinned: first on the page whatever the bumps
    let state = async |no: i64, action: &str| s.staff("/api/v2/boards/mod", &[("no", &no.to_string()), ("action", action)]).await.status;
    assert_eq!(state(one, "sticky").await, 200);
    let page = s.t.get("/b", Some(&s.alice)).await.body;
    assert!(page.find(&format!("id=\"t{one}\"")).unwrap() < page.find(&format!("id=\"t{two}\"")).unwrap());
    // closed: only staff reply
    assert_eq!(state(two, "lock").await, 200);
    assert_eq!(s.send(&s.bob, &[("thread", &two.to_string()), ("com", "x")], false).await.status, 403);
    s.reply(&s.root, two, "x").await;
    // moved: the old address leads to the new one
    s.board("c", &[]).await;
    let p = s.staff("/api/v2/boards/mod", &[("no", &two.to_string()), ("action", "move"), ("to", "c")]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert_eq!(s.t.get(&format!("/b/thread/{two}"), Some(&s.bob)).await.location, Some("/c/thread/1".to_string()), "its numbers there are new");
    // members can't do any of it
    let p = s.t.post("/api/v2/boards/mod", &[CSRF, ("board", "b"), ("no", &one.to_string()), ("action", "lock")], &s.bob, true).await;
    assert_ne!(p.status, 200);
    s.finish().await;
}

#[tokio::test]
async fn threads_are_archived_and_purged() {
    let Some(s) = site().await else { return };
    s.board("b", &[("max_threads", "5"), ("threads_per_page", "2")]).await;
    let mut nos = Vec::new();
    for i in 0..5 {
        nos.push(s.thread(&s.alice, "b", &format!("thread {i}")).await);
    }
    s.staff("/api/v2/boards/mod", &[("no", &nos[0].to_string()), ("action", "sticky")]).await;
    nos.push(s.thread(&s.alice, "b", "thread 5").await);
    for no in &nos {
        assert!(!s.archived(*no).await, "five and a pinned one");
    }
    nos.push(s.thread(&s.alice, "b", "thread 6").await);
    assert!(!s.archived(nos[0]).await && s.archived(nos[1]).await && !s.archived(nos[2]).await, "the oldest that isn't pinned");
    let old = nos[1];
    let expires = async |no: i64| {
        let item = s.item(no).await;
        sqlx::query_scalar::<_, Option<i64>>("SELECT expires_at::bigint FROM items WHERE id = $1").bind(item).fetch_one(s.t.db()).await.unwrap()
    };
    assert_eq!(expires(old).await, None, "purge_days 0 keeps it");
    // read, listed, not answered, not deleted by its author
    assert_eq!(s.t.get(&format!("/b/thread/{old}"), Some(&s.bob)).await.status, 200);
    assert!(s.t.get("/b/archive", Some(&s.bob)).await.body.contains(&format!("/b/thread/{old}")));
    assert!(!s.t.get("/b/catalog", Some(&s.bob)).await.body.contains(&format!("/b/thread/{old}")));
    for who in [&s.bob, &s.root] {
        assert_eq!(s.send(who, &[("thread", &old.to_string()), ("com", "x")], false).await.status, 403);
    }
    let p = s.t.post("/api/v2/boards/delete", &[CSRF, ("board", "b"), ("no", &old.to_string())], &s.alice, true).await;
    assert_eq!(p.status, 403);
    // six live threads of two a page: a third page, no fourth
    assert_eq!(s.t.get("/b/3", Some(&s.bob)).await.status, 200);
    assert_eq!(s.t.get("/b/4", Some(&s.bob)).await.status, 404);

    // hours without a bump
    let b = s.board("b", &[("max_threads", "5"), ("threads_per_page", "2"), ("archive_hours", "2")]).await;
    assert!(lifetime::enforce(&s.t.st, &b).await.unwrap().is_empty());
    sqlx::query("UPDATE board_threads SET bumped_at = now() - interval '3 hours' WHERE item_id IN ($1, $2)")
        .bind(s.item(nos[0]).await)
        .bind(s.item(nos[2]).await)
        .execute(s.t.db())
        .await
        .unwrap();
    lifetime::run_once(&s.t.st).await.unwrap();
    assert!(!s.archived(nos[0]).await && s.archived(nos[2]).await);

    // purge_days: also for what is archived already, and for what comes
    s.board("b", &[("max_threads", "5"), ("purge_days", "3")]).await;
    let now = crate::util::now_secs();
    let in_days = |at: Option<i64>, d: i64| at.is_some_and(|a| (a - now - d * 86400).abs() < 120);
    assert!(in_days(expires(old).await, 3), "{:?}", expires(old).await);
    s.staff("/api/v2/boards/mod", &[("no", &nos[3].to_string()), ("action", "archive")]).await;
    assert!(in_days(expires(nos[3]).await, 3));
    // back on its board
    let p = s.staff("/api/v2/boards/mod", &[("no", &nos[3].to_string()), ("action", "unarchive")]).await;
    assert_eq!((p.status, expires(nos[3]).await), (200, None));
    s.ok(&s.bob, &[("thread", &nos[3].to_string()), ("com", "again")], true).await;
    s.staff("/api/v2/boards/mod", &[("no", &nos[3].to_string()), ("action", "archive")]).await;

    // due: the item, its files and the replies are gone, the others stay
    let item = s.item(nos[3]).await;
    sqlx::query("UPDATE items SET expires_at = 1 WHERE id = $1").bind(item).execute(s.t.db()).await.unwrap();
    let paths = s.t.st.cfg().paths.clone();
    let thumb = paths.t.join(crate::thumbs::board_file(item));
    assert!(thumb.exists() && std::fs::read_dir(&paths.c).unwrap().count() == 1);
    crate::media::delete::purge_expired_uploads(&s.t.st).await;
    lifetime::run_once(&s.t.st).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE item_id = $1").bind(item).fetch_one(s.t.db()).await.unwrap();
    assert_eq!(left, 0);
    assert!(!thumb.exists() && std::fs::read_dir(&paths.c).unwrap().count() == 0);
    assert_eq!(s.t.get(&format!("/b/thread/{}", nos[3]), Some(&s.bob)).await.status, 404);
    assert_eq!(s.t.get(&format!("/b/thread/{old}"), Some(&s.bob)).await.status, 200);

    // the authors' addresses go after the site's time for them
    s.sql("UPDATE board_posts SET ip = 'x', created_at = now() - interval '31 days' WHERE is_op").await;
    crate::retention::run_retention(&s.t.st).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM board_posts WHERE is_op AND ip IS NOT NULL").fetch_one(s.t.db()).await.unwrap();
    assert_eq!(left, 0);
    s.finish().await;
}

#[tokio::test]
async fn threads_in_the_other_frontends() {
    let Some(s) = site().await else { return };
    let b = s.board("b", &[]).await;
    let no = s.thread(&s.alice, "b", "over there").await;
    let item = s.item(no).await;
    let id = item.to_string();
    // chan shows it as a thread, the others the item
    let p = s.t.get(&format!("/{item}"), Some(&s.bob)).await;
    assert_eq!((p.status, p.location), (302, Some(format!("/b/thread/{no}"))));
    for fe in ["f0ckm", "f0ckv2", "w0bm"] {
        let who = s.bob.replace("chan", fe);
        let p = s.t.get(&format!("/b/thread/{no}"), Some(&who)).await;
        assert_eq!(p.location, Some(format!("/{item}#c{}", s.cid(no).await)), "{fe}");
        assert_eq!(s.t.get(&format!("/{item}"), Some(&who)).await.status, 200, "{fe}");
    }
    // a comment there is a nameless reply here
    let two = s.thread(&s.alice, "b", "newer").await;
    let bob = s.bob.replace("chan", "f0ckm");
    let p = s.t.post("/api/comments", &[CSRF, ("item_id", &id), ("content", "from outside"), ("parent_id", &s.cid(no).await.to_string())], &bob, true).await;
    let v = json_of(&p);
    assert_eq!(v["success"], true, "{}", p.body);
    let re = v["comment"]["id"].as_i64().unwrap();
    assert!(v["comment"]["user_id"].as_i64() != Some(11) && !p.body.to_lowercase().contains("\"bob\""), "{}", p.body);
    let (user, author): (i32, i32) = sqlx::query_as("SELECT c.user_id, p.author_id FROM comments c JOIN board_posts p ON p.comment_id = c.id WHERE c.id = $1")
        .bind(re as i32)
        .fetch_one(s.t.db())
        .await
        .unwrap();
    assert_eq!((i64::from(user), author), (anon_session(&s.t.st).unwrap().id, 11));
    assert_eq!(s.order(&b).await, [no as i32, two as i32], "it bumps");
    let subs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM comment_subscriptions WHERE item_id = $1 AND user_id = 11").bind(item).fetch_one(s.t.db()).await.unwrap();
    assert_eq!(subs, 0);
    // the board's rules hold there too
    let send = async |text: &str| s.t.post("/api/comments", &[CSRF, ("item_id", &id), ("content", text)], &bob, true).await.status;
    s.board("b", &[("reply_cooldown", "100")]).await;
    assert_eq!((send("first").await, send("second").await), (200, 429));
    s.board("b", &[("post_access", "staff")]).await;
    assert_eq!(send("x").await, 403);
    // a file that waits: of a type and number the board takes
    s.board("b", &[("type_image", "1"), ("image_limit", "2")]).await;
    s.sql("INSERT INTO comment_files (id, user_id, dest, mime, size, checksum) VALUES (901, 11, 'v.mp4', 'video/mp4', 5, 'v'), (902, 11, 'i.png', 'image/png', 5, 'i'), (903, 11, 'j.png', 'image/png', 5, 'j')").await;
    let attach = async |f: &str| s.t.post("/api/comments", &[CSRF, ("item_id", &id), ("content", "file"), ("file_ids", f)], &bob, true).await;
    for (f, status) in [("901", 400), ("902,903", 400), ("902", 200), ("903", 400)] {
        let p = attach(f).await;
        assert_eq!(p.status, status, "{f}: {}", p.body);
    }
    // archived: closed for everyone
    s.board("b", &[]).await;
    s.staff("/api/v2/boards/mod", &[("no", &no.to_string()), ("action", "archive")]).await;
    assert_eq!(send("late").await, 403);
    let root = s.root.replace("chan", "f0ckm");
    let p = s.t.post("/api/comments", &[CSRF, ("item_id", &id), ("content", "late")], &root, true).await;
    assert_eq!(p.status, 403, "{}", p.body);
    s.finish().await;
}

#[tokio::test]
async fn quoted_authors_are_told() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.root, "b", "op").await;
    let hers = s.reply(&s.alice, no, "quote me").await;
    let notes = async |user: i32| {
        sqlx::query_as::<_, (String, i32)>(
            "SELECT type::text, reference_id FROM notifications WHERE user_id = $1 AND type IN ('comment_reply', 'subscription') ORDER BY id",
        )
        .bind(user)
        .fetch_all(s.t.db())
        .await
        .unwrap()
    };
    assert_eq!(notes(12).await, [("subscription".to_string(), s.cid(hers).await)], "who made the thread follows it");
    assert_eq!(notes(10).await, []);
    let re = s.reply(&s.bob, no, &format!(">>{hers}\n>>{hers} >>{no} yes")).await;
    assert_eq!(notes(10).await, [("comment_reply".to_string(), s.cid(re).await)]);
    assert_eq!(notes(12).await.last(), Some(&("comment_reply".to_string(), s.cid(re).await)), "quoted, not told twice");
    assert_eq!(notes(12).await.len(), 2);
    // oneself: no note; an answer in another frontend's tree: one
    s.reply(&s.alice, no, &format!(">>{hers} me again")).await;
    assert_eq!(notes(10).await.len(), 1);
    let item = s.item(no).await.to_string();
    let f = [CSRF, ("item_id", item.as_str()), ("content", "tree"), ("parent_id", &s.cid(hers).await.to_string())];
    assert_eq!(s.t.post("/api/comments", &f, &s.bob, true).await.status, 200);
    assert_eq!(notes(10).await.len(), 2);
    // the notifications don't say who
    for path in ["/notifications", "/api/notifications"] {
        let p = s.t.get(path, Some(&s.alice)).await;
        assert!(!p.body.contains("\"from_user\":\"bob\"") && !p.body.contains("/user/bob"), "{path}: {}", p.body);
    }
    // opening the thread reads them
    s.t.get(&format!("/b/thread/{no}"), Some(&s.alice)).await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM notifications WHERE user_id = 10 AND NOT is_read AND type = 'comment_reply'")
        .fetch_one(s.t.db())
        .await
        .unwrap();
    assert_eq!(n, 0);
    s.finish().await;
}

#[tokio::test]
async fn watching_a_thread_notifies() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.root, "b", "op").await;
    let n = no.to_string();
    let watch = async |who: &str, on: &str| s.t.post("/api/v2/boards/subscribe", &[CSRF, ("board", "b"), ("no", &n), ("watch", on)], who, true).await;
    let notes = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM notifications WHERE user_id = 11 AND type = 'subscription'").fetch_one(s.t.db()).await.unwrap()
    };
    let list = async || json_of(&s.t.get("/api/v2/boards/watched", Some(&s.bob)).await)["threads"].as_array().unwrap().len();
    assert_eq!(watch("frontend=chan", "1").await.status, 401);
    assert_eq!(s.t.get("/api/v2/boards/watched", Some("frontend=chan")).await.status, 401);
    s.reply(&s.alice, no, "nobody told").await;
    assert_eq!((notes().await, list().await), (0, 0));
    // twice is once
    for _ in 0..2 {
        assert_eq!(watch(&s.bob, "1").await.status, 200);
    }
    assert_eq!(list().await, 1);
    let page = async || s.t.get(&format!("/b/thread/{no}"), Some(&s.bob)).await.body;
    assert!(page().await.contains(">Stop watching</button>"));
    s.reply(&s.alice, no, "told").await;
    s.reply(&s.bob, no, "not about oneself").await;
    assert_eq!(notes().await, 1);
    assert_eq!(watch(&s.bob, "0").await.status, 200);
    s.reply(&s.alice, no, "not any more").await;
    assert_eq!((notes().await, list().await), (1, 0));
    assert!(page().await.contains(">Watch</button>"));
    // without the permission: only stopping
    watch(&s.bob, "1").await;
    s.sql(r#"UPDATE "user" SET permissions = '{"subscribe": false}'::jsonb WHERE id = 11"#).await;
    let bob = format!("frontend=chan; session={}", s.t.login(11).await);
    assert_eq!((watch(&bob, "1").await.status, watch(&bob, "0").await.status), (403, 200));
    assert_eq!(list().await, 0);
    s.finish().await;
}

#[tokio::test]
async fn threads_wait_for_approval() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    s.sql("INSERT INTO site_settings (key, value) VALUES ('manual_approval', 'true') ON CONFLICT (key) DO UPDATE SET value = 'true'").await;
    crate::settings::load_from_db(&s.t.st).await;
    let p = s.send("frontend=chan", &[("board", "b"), ("com", "wait for me")], true).await;
    let v = json_of(&p);
    assert_eq!((p.status, v["pending"].as_bool(), v["url"].as_str()), (200, Some(true), Some("/b")), "{}", p.body);
    let no = v["no"].as_i64().unwrap();
    assert!(!s.t.get("/b", Some(&s.alice)).await.body.contains("wait for me"));
    assert_eq!(s.t.get(&format!("/b/thread/{no}"), Some(&s.alice)).await.status, 404);
    let item = s.item(no).await;
    let p = s.staff("/api/v2/mod/approve", &[("id", &item.to_string()), ("postid", &item.to_string())]).await;
    let p = if p.status == 404 { s.staff("/mod/approve", &[("id", &item.to_string()), ("postid", &item.to_string())]).await } else { p };
    assert!(s.t.get(&format!("/b/thread/{no}"), Some(&s.alice)).await.status == 200, "{} {}", p.status, p.body);
    let paths = s.t.st.cfg().paths.clone();
    assert!(paths.t.join(crate::thumbs::board_file(item)).exists(), "its whole thumbnail came along");
    s.finish().await;
}

/// The same picture again shares its data with the first one, and outlives it.
#[tokio::test]
async fn a_repost_outlives_the_first_file() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.alice, "b", "first").await;
    let t = no.to_string();
    let one = s.ok(&s.alice, &[("thread", &t), ("com", "one")], true).await;
    let two = s.ok(&s.bob, &[("thread", &t), ("com", "two")], true).await;
    let dest: String = sqlx::query_scalar("SELECT dest FROM comment_files WHERE comment_id = $1").bind(s.cid(two).await).fetch_one(s.t.db()).await.unwrap();
    // an older repost: a symlink
    let c = s.t.st.cfg().paths.c.clone();
    let first: String = sqlx::query_scalar("SELECT dest FROM comment_files WHERE comment_id = $1").bind(s.cid(one).await).fetch_one(s.t.db()).await.unwrap();
    std::fs::remove_file(c.join(&dest)).unwrap();
    std::os::unix::fs::symlink(&first, c.join(&dest)).unwrap();

    let p = s.t.post("/api/v2/boards/delete", &[CSRF, ("board", "b"), ("no", &one.to_string())], &s.alice, true).await;
    assert_eq!(json_of(&p)["success"], true, "{}", p.body);
    assert!(!c.join(&first).exists(), "the deleted post's file is gone");
    assert_eq!(std::fs::read(c.join(&dest)).unwrap(), PNG, "the repost's is not");

    // no whole thumbnail (made before, or it failed): the square one
    let item = s.item(no).await;
    let whole = crate::thumbs::board_file(item);
    std::fs::remove_file(s.t.st.cfg().paths.t.join(&whole)).unwrap();
    assert_eq!(s.t.get(&format!("/t/{whole}"), None).await.status, 200);

    // the item's row in the API: never the uploader's address
    s.sql("UPDATE items SET uploader_ip = '203.0.113.7'").await;
    let p = s.t.get(&format!("/api/v2/item/{item}"), Some(&s.bob)).await;
    assert!(p.status == 200 && json_of(&p)["success"] == true && !p.body.contains("uploader_ip") && !p.body.contains("203.0.113.7"), "{}", p.body);
    s.finish().await;
}

/// The rating is the board's; its threads follow it.
#[tokio::test]
async fn threads_have_their_boards_rating() {
    let Some(s) = site().await else { return };
    s.board("b", &[("rating", "nsfw")]).await;
    s.board("g", &[]).await;
    let no = s.thread(&s.alice, "b", "hello").await;
    let item = s.item(no).await;
    let rating = async || {
        let q = "SELECT tag_id FROM tags_assign WHERE item_id = $1 ORDER BY tag_id";
        sqlx::query_scalar::<_, i32>(q).bind(item).fetch_all(s.t.db()).await.unwrap()
    };
    assert_eq!(rating().await, [2]);
    // nobody changes it on the thread, staff neither
    let id = item.to_string();
    let p = s.t.post(&format!("/api/v2/item/{id}/rating"), &[CSRF, ("rating", "sfw")], &s.root, true).await;
    assert!(p.status == 400 && p.body.contains(RATED_BY_BOARD), "{}", p.body);
    let req = axum::http::Request::post("/api/v2/tags/bulk")
        .header("cookie", &s.root)
        .header("content-type", "application/json")
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .header("user-agent", "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0")
        .header("accept", "application/json")
        .body(axum::body::Body::from(serde_json::json!({ "action": "set_rating", "rating": "sfw", "item_ids": [item], "csrf_token": "testcsrf" }).to_string()))
        .unwrap();
    let peer = axum::extract::ConnectInfo("127.0.0.1:5555".parse().unwrap());
    assert_eq!(crate::app::handle(axum::extract::State(s.t.st.clone()), peer, req).await.status(), 400);
    assert_eq!(rating().await, [2]);
    // the board's changes, the thread moves, a tag goes missing: it follows
    s.board("b", &[("rating", "sfw")]).await;
    assert_eq!(rating().await, [1]);
    s.board("g", &[("rating", "nsfw")]).await;
    s.staff("/api/v2/boards/mod", &[("no", &no.to_string()), ("action", "move"), ("to", "g")]).await;
    assert_eq!(rating().await, [2]);
    s.sql("DELETE FROM tags_assign WHERE tag_id = 2").await;
    lifetime::run_once(&s.t.st).await.unwrap();
    assert_eq!(rating().await, [2]);
    s.finish().await;
}

/// "Style:" is a cookie of its own; without one the light / dark choice of the other frontends counts.
#[tokio::test]
async fn a_style_is_remembered() {
    let Some(s) = site().await else { return };
    s.board("b", &[("rating", "sfw")]).await;
    s.thread(&s.root, "b", "op").await;
    let on = async |more: &str| {
        let p = s.t.get("/b", Some(&format!("{}; {more}", s.root))).await.body;
        p.split("data-style=\"").nth(1).unwrap().split('"').next().unwrap().to_string()
    };
    assert_eq!((on("x=1").await.as_str(), on("scheme=dark").await.as_str()), ("default", "tomorrow"));
    assert_eq!(on("scheme=dark; ch_style=teletext").await, "teletext");
    assert_eq!(on("ch_style=nonsense").await, "default");
    let p = s.t.get("/scheme/chan?style=outrun", None).await;
    assert!(p.status == 303 && p.cookies.iter().any(|c| c.starts_with("ch_style=outrun")), "{:?}", p.cookies);
    assert!(s.t.get("/scheme/chan?style=nonsense", None).await.cookies.iter().all(|c| !c.contains("ch_style")));
    let page = s.t.get("/b", Some(&s.root)).await.body;
    assert_eq!(page.matches("data-ch-style").count(), 1, "one selector on a page");
    s.finish().await;
}

/// The heading of the boards' front page: the domain, a name of its own, or none.
#[tokio::test]
async fn the_heading_is_the_admins() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let save = async |name: &str, show: &str| {
        let f = [CSRF, ("section", "appearance"), ("set:websrv.chan_name", name), ("set:websrv.chan_name_show", "off"), ("set:websrv.chan_name_show", show)];
        let r = s.t.post("/api/v2/admin/settings", &f, &s.root, true).await;
        assert_eq!(json_of(&r)["success"], true, "{}", r.body);
    };
    let page = async |path: &str| s.t.get(path, Some("frontend=chan")).await.body;
    let domain = s.t.st.cfg().str_or("main.url.domain", "").to_string();
    assert!(page("/").await.contains(&format!("<h1 class=\"ch-home-logo\"><span class=\"ch-logo\">{domain}</span></h1>")));
    save("Talk <3", "on").await;
    assert!(page("/").await.contains("<h1 class=\"ch-home-logo\"><span class=\"ch-logo\">Talk &lt;3</span></h1>"));
    // hidden: no heading, but the login page still has a link home
    save("Talk <3", "off").await;
    assert!(!page("/").await.contains("ch-home-logo") && page("/?login=1").await.contains(&format!("<span class=\"ch-logo\">{domain}</span>")));
    // ... or only the picture
    crate::site_config::save(&s.t.st, &[("websrv.chan_image", "/s/img/logo.png".into())]).await.unwrap();
    let img = |alt: &str| format!("<img class=\"ch-logo-img\" src=\"/s/img/logo.png\" alt=\"{alt}\">");
    assert!(page("/").await.contains(&format!("<h1 class=\"ch-home-logo\"><span class=\"ch-logo\">{}</span></h1>", img(&domain))));
    save("", "on").await;
    assert!(page("/").await.contains(&format!("{} {domain}</span></h1>", img(""))));
    s.finish().await;
}

/// A board's file types are its own: pictures on a site whose uploads are videos only.
#[tokio::test]
async fn a_board_takes_what_the_uploads_dont() {
    // the second one doesn't even know pictures any more
    for known in [None, Some(json!({ "video/mp4": "mp4", "video/webm": "webm" }))] {
        let set = |c: &mut Value| {
            c["allowedMimes"] = json!(["video"]);
            if let Some(k) = &known {
                c["mimes"] = k.clone();
            }
        };
        let Some(s) = site_with(set).await else { return };
        // as it was: what the uploads take
        s.board("b", &[]).await;
        let r = s.send(&s.alice, &[("board", "b"), ("sub", "x")], true).await;
        assert!(r.status == 400 && r.body.contains("doesn't take files of this type (image/png)"), "{}", r.body);
        s.board("b", &[("type_image", "1"), ("type_flash", "1"), ("type_pdf", "1")]).await;
        let no = s.ok(&s.alice, &[("board", "b"), ("sub", "a picture")], true).await;
        s.ok(&s.bob, &[("thread", &no.to_string()), ("com", "another")], true).await;
        let page = s.t.get(&format!("/b/thread/{no}"), Some(&s.bob)).await.body;
        assert_eq!(page.matches("class=\"ch-thumb\"").count(), 2);
        let dests: Vec<String> =
            sqlx::query_scalar("SELECT dest FROM items WHERE title = 'a picture' UNION ALL SELECT dest FROM comment_files").fetch_all(s.t.db()).await.unwrap();
        assert!(dests.len() == 2 && dests.iter().all(|d| d.ends_with(".png")), "{dests:?}");
        // the site's uploads still don't
        assert!(crate::media::mime::allowed_mimes(&s.t.st.cfg()).iter().all(|m| m.starts_with("video/")));
        s.finish().await;
    }
}

/// A board's banners: several pictures, one of them above its pages; without any the site's picture.
#[tokio::test]
async fn a_board_has_banners() {
    let Some(s) = site().await else { return };
    let b = s.board("b", &[]).await;
    let id = b.id.to_string();
    let add = async |who: &str, id: &str, file: &[u8]| {
        s.t.multipart("/api/v2/admin/boards/banners", &[CSRF, ("id", id)], Some(("file", "a.png", file)), who, false).await
    };
    assert_ne!(add(&s.alice, &id, PNG).await.status, 200, "admins only");
    let p = s.t.multipart("/api/v2/admin/boards/banners", &[("id", &id)], Some(("file", "a.png", PNG)), &s.root, false).await;
    assert_eq!(p.status, 403, "without the token");
    assert_eq!(add(&s.root, "999", PNG).await.status, 404);
    assert_eq!(add(&s.root, &id, b"no picture").await.status, 400);
    assert!(!s.t.get("/b", Some(&s.alice)).await.body.contains("ch-banner"), "no picture, no banner");
    crate::site_config::save(&s.t.st, &[("websrv.chan_image", "/s/img/logo.png".into())]).await.unwrap();
    assert!(s.t.get("/b", Some(&s.alice)).await.body.contains("<p class=\"ch-banner\"><img src=\"/s/img/logo.png\""));
    for _ in 0..2 {
        let p = add(&s.root, &id, PNG).await;
        assert_eq!(p.status, 200, "{}", p.body);
    }
    let banners = find(&s.t.st, "b").unwrap().banners;
    let file = |u: &str| s.t.st.cfg().paths.s.join("img/navbar").join(u.rsplit('/').next().unwrap());
    assert!(banners.len() == 2 && banners[0] != banners[1] && banners.iter().all(|u| file(u).is_file()), "{banners:?}");
    let page = s.t.get("/b", Some(&s.alice)).await.body;
    assert!(banners.iter().any(|u| page.contains(&format!("<img src=\"{u}\" alt=\"\" id=\"ch-banner\">"))));
    // saving the board keeps them
    let b = s.board("b", &[("bump_limit", "7")]).await;
    assert_eq!((b.banners.len(), b.bump_limit), (2, 7));
    let del = async |u: &str| s.t.post("/api/v2/admin/boards/banners/delete", &[CSRF, ("id", &id), ("banner", u)], &s.root, true).await.status;
    assert_eq!((del(&banners[0]).await, del(&banners[0]).await), (200, 404));
    assert!(find(&s.t.st, "b").unwrap().banners == banners[1..] && !file(&banners[0]).exists());
    // gone with the board
    let p = s.t.post("/api/v2/admin/boards/delete", &[CSRF, ("id", &id), ("confirm", "b"), ("threads", "keep")], &s.root, true).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert!(!file(&banners[1]).exists());
    // nothing of the classic site in the bar and on the homepage
    let home = s.t.get("/", Some(&s.alice)).await.body;
    for link in ["/tags\"", "/lists\"", "/ranking\"", "/random\"", "/upload\"", "/mime?", "action=\"/search\""] {
        assert!(!home.contains(link), "{link}");
    }
    s.finish().await;
}

/// `f0ckm setup`: the questions of a fresh install, and the same without questions.
#[tokio::test]
async fn setup_asks_for_the_frontend_and_a_board() {
    let run = async |st: &AppState, args: &[&str], answers: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let args = crate::cli::Args::parse(&args, &[], &crate::cli::SETUP_OPTIONS).unwrap();
        let (mut left, mut asked) = (answers.iter(), 0);
        let mut ask = |_: &str| {
            asked += 1;
            Ok(left.next().unwrap_or(&"").to_string())
        };
        let r = crate::cli::setup_for_test(st, &args, &mut ask).await;
        (r.map_err(|e| e.to_string()), asked)
    };
    let Some(t) = open(|_| {}).await else { return };
    // the standard one: nothing else is asked
    assert_eq!(run(&t.st, &[], &[""]).await, (Ok(0), 1));
    assert_eq!(t.st.cfg().str("websrv.frontend"), Some("f0ckm"));

    // the imageboard: wrong answers are asked again
    let (r, asked) = run(&t.st, &[], &["9", "chan", "letters", "y", "tags", "/B/", "Anything", "2", ""]).await;
    assert_eq!((r, asked), (Ok(0), 9));
    let cfg = t.st.cfg();
    assert_eq!((cfg.str("websrv.frontend"), crate::cap::kind(&cfg, crate::cap::Place::Board, None).name()), (Some("chan"), "letters"));
    let b = find(&t.st, "b").expect("the board");
    assert_eq!((b.name.as_str(), b.post_access.as_str(), b.rating.as_str(), b.max_threads, b.names), ("Anything", "accounts", "sfw", 150, true));
    assert_eq!(t.get("/b", None).await.status, 200);
    // again: there is a board, so it isn't asked for
    assert_eq!(run(&t.st, &[], &["chan", "off"]).await, (Ok(0), 2));
    assert!(!crate::cap::enabled(&t.st.cfg()));

    // unattended
    assert_eq!(run(&t.st, &["--frontend", "chan", "--captcha", "puzzles", "--board", "g", "--board-name", "Technology"], &[]).await, (Ok(0), 0));
    let g = find(&t.st, "g").expect("the board");
    assert_eq!(
        (g.name.as_str(), g.post_access.as_str(), crate::cap::kind(&t.st.cfg(), crate::cap::Place::Board, None).name()),
        ("Technology", "everyone", "puzzles")
    );
    for bad in [
        &["--frontend", "nope"][..],
        &["--frontend", "chan", "--captcha", "nope"],
        &["--frontend", "chan", "--board", "g"],
        &["--frontend", "chan", "--board", "x", "--board-access", "nope"],
    ] {
        assert!(run(&t.st, bad, &[]).await.0.is_err(), "{bad:?}");
    }
    t.finish().await;
}

/// Boards next to a site with another frontend: open to everyone, nobody uses chan, and the threads
/// aren't among the site's uploads.
#[tokio::test]
async fn boards_apart_from_the_site() {
    let on = |c: &mut Value| c["websrv"]["boards_everywhere"] = true.into();
    let Some(s) = site_with(on).await else { return };
    let f0ckm = |c: &str| c.replace("frontend=chan; ", "");
    let bob = f0ckm(&s.bob);
    // no board yet: no link to them
    let p = s.t.get("/", Some(&bob)).await;
    assert!(!p.body.contains("href=\"/boards\""));
    let b = s.board("b", &[]).await;
    let p = s.ok(&s.alice, &[("board", "b"), ("sub", "zebrathread"), ("com", "hello there")], true).await;
    let item = s.item(p).await;

    // the pages, whoever asks, in chan's look
    for who in [None, Some(bob.as_str()), Some("frontend=w0bm"), Some("frontend=chan")] {
        for path in ["/b", "/b/catalog", &format!("/b/thread/{p}"), "/boards"] {
            let r = s.t.get(path, who).await;
            assert!(r.status == 200 && r.body.contains("/s/fe/chan/css/board.css"), "{path} {who:?}: {}", r.status);
            assert!(path == "/boards" || r.body.contains("zebrathread"), "{path}");
            assert!(r.body.contains("href=\"/boards\"") && !r.body.contains("/frontend/chan"), "{path}");
        }
        assert_eq!(s.t.get(&format!("/{item}"), who).await.location, Some(format!("/b/thread/{p}")), "{who:?}");
    }
    assert_eq!(s.t.get("/zzz/thread/1", None).await.status, 404);

    // ... but not the frontend: it can't be picked, the rest of the site stays as it is
    for (path, ck) in [("/", "frontend=chan"), ("/?frontend=chan", ""), ("/tags", "frontend=chan")] {
        let r = s.t.get(path, Some(ck)).await;
        assert!(r.status == 200 && !r.body.contains("/s/fe/chan/") && r.body.contains("href=\"/boards\""), "{path}");
        assert!(!r.cookies.iter().any(|c| c.starts_with("frontend=chan")), "{path}");
    }
    assert!(!s.t.get("/frontend/chan", None).await.cookies.iter().any(|c| c.starts_with("frontend=chan")));
    for fe in ["f0ckv2", "w0bm", "f0ckgle", "f0ckyou"] {
        for who in [format!("frontend={fe}"), format!("frontend={fe}; {bob}")] {
            assert!(s.t.get("/", Some(&who)).await.body.contains("href=\"/boards\""), "{fe}");
        }
    }

    // no listing has the thread, for nobody; an upload of the same kind is there
    s.sql("UPDATE items SET title = 'zebraupload' WHERE id = 2").await;
    let root = f0ckm(&s.root);
    let seen = listings_with(&s, item, &[&bob, &root, ""]).await;
    assert!(seen.is_empty(), "{seen:?}");
    assert!(listings_with(&s, 2, &[&bob, &root, ""]).await.len() >= 12);
    let r = s.t.get("/activity?json=true", Some(&bob)).await;
    assert!(!r.body.contains("hello there"), "{}", r.body);
    // f0ckm.js asks for the item: it has to open the address itself
    assert_eq!(json_of(&s.t.get(&format!("/ajax/item/{item}"), Some(&bob)).await)["success"], false);
    // posting works from there, and the pictures are served
    let r = s.send(&bob, &[("thread", &p.to_string()), ("com", "a reply")], false).await;
    assert_eq!(json_of(&r)["success"], true, "{}", r.body);
    assert_eq!(s.order(&b).await, [p as i32]);
    s.finish().await;

    // the same without the setting: a thread is an upload like any other
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let p = s.ok(&s.alice, &[("board", "b"), ("sub", "zebrathread"), ("com", "hello there")], true).await;
    let (bob, root) = (f0ckm(&s.bob), f0ckm(&s.root));
    let seen = listings_with(&s, s.item(p).await, &[&bob, &root, ""]).await;
    assert!(seen.len() >= 12, "{seen:?}");
    assert!(s.t.get("/activity?json=true", Some(&bob)).await.body.contains("hello there"));
    assert_eq!(s.t.get("/boards", Some(&bob)).await.location, Some("/".into()));
    s.finish().await;
}

/// The site's listings that have this item, for these visitors (cookies).
async fn listings_with(s: &Site, id: i32, who: &[&str]) -> Vec<String> {
    let marks = [format!("data-item-id=\"{id}\""), format!("\"id\":{id},"), format!("\"id\":{id}}}"), format!("href=\"/{id}\""), format!("\"{id}\"")];
    let mut out = vec![];
    for path in [
        "/",
        "/ajax/items?page=1",
        "/search?q=zebra",
        "/api/v2/items/get?mode=3",
        "/api/v2/items/get?mode=0",
        "/api/v2/items/suggest?q=zebra",
        "/api/v2/random-pool",
    ] {
        for w in who {
            let r = s.t.get(path, Some(w)).await;
            assert_eq!(r.status, 200, "{path}: {}", r.body);
            if marks.iter().any(|m| r.body.contains(m.as_str())) {
                out.push(format!("{path} as {w:?}"));
            }
        }
    }
    out
}

/// The setting: what it means for the choice of frontends.
#[test]
fn when_boards_are_apart() {
    let cfg = |v: Value| Config { raw: json!({ "websrv": v }), paths: crate::config::resolve_paths(std::path::Path::new(".")), base: ".".into() };
    assert!(!apart(&cfg(json!({}))) && apart(&cfg(json!({ "boards_everywhere": true }))));
    let on = |frontend: &str, picked: Value, switch: bool| {
        apart(&cfg(json!({ "boards_everywhere": true, "frontend": frontend, "frontends": picked, "frontend_switch": switch })))
    };
    // chan is all there is: its threads are the site
    assert!(!on("chan", json!(["chan"]), true) && !on("chan", json!([]), false));
    assert!(on("chan", json!([]), true) && on("chan", json!(["f0ckm"]), true) && on("f0ckm", json!(["chan"]), true) && on("f0ckm", json!([]), false));
}

#[tokio::test]
async fn threads_without_a_file() {
    let Some(s) = site().await else { return };
    // not by default
    s.board("b", &[]).await;
    let r = s.send(&s.alice, &[("board", "b"), ("sub", "words")], false).await;
    assert!(r.status == 400 && r.body.contains("needs a file"), "{}", r.body);
    assert!(s.t.get("/b", Some(&s.bob)).await.body.contains("required"));
    // also on a board that takes no pictures; two of them don't collide
    let b = s.board("b", &[("text_threads", "1"), ("type_video", "1"), ("image_limit", "1")]).await;
    assert!(b.text_threads);
    let r = s.send(&s.alice, &[("board", "b")], false).await;
    assert!(r.status == 400 && r.body.contains("subject or a comment"), "{}", r.body);
    let one = s.ok(&s.alice, &[("board", "b"), ("sub", "only a subject")], false).await;
    let two = s.ok(&s.alice, &[("board", "b"), ("com", "only words")], false).await;
    assert_eq!(s.order(&b).await, [two as i32, one as i32]);
    for path in ["/b", "/b/catalog", &format!("/b/thread/{one}"), &format!("/b/thread/{two}")] {
        let r = s.t.get(path, Some(&s.bob)).await;
        assert!(r.status == 200 && !r.body.contains("text-thread.png") && !r.body.contains("class=\"ch-thumb\"") && !r.body.contains("og:image"), "{path}");
    }
    let r = s.t.get("/admin/boards", Some(&s.root)).await;
    assert!(r.body.contains("name=\"text_threads\" value=\"1\" checked"));
    // its file limit is all for the replies
    let video = |no: i64| {
        sqlx::query_scalar::<_, bool>("SELECT text_only FROM board_threads t JOIN board_posts p ON p.item_id = t.item_id WHERE p.no = $1").bind(no as i32)
    };
    assert!(video(one).fetch_one(s.t.db()).await.unwrap());
    s.board("b", &[("text_threads", "1"), ("image_limit", "1")]).await;
    s.ok(&s.bob, &[("thread", &one.to_string())], true).await;
    assert_eq!(s.send(&s.bob, &[("thread", &one.to_string())], true).await.status, 400);
    // with a file as ever
    let three = s.thread(&s.alice, "b", "with a picture").await;
    assert!(s.t.get(&format!("/b/thread/{three}"), Some(&s.bob)).await.body.contains("class=\"ch-thumb\""));
    s.finish().await;
}

/// Every board counts its posts from 1, whatever happens on the others; the number means nothing without
/// its board, and quotes find their post by either.
#[tokio::test]
async fn every_board_starts_at_one() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    s.board("c", &[]).await;
    let one = s.thread(&s.alice, "b", "first").await;
    let page = async |path: &str| s.t.get(path, Some("frontend=chan")).await.body;
    assert_eq!((one, s.reply(&s.bob, 1, "second").await), (1, 2));
    assert_eq!(s.thread(&s.alice, "c", "see >>>/b/2, >>>/b/9 and >>7").await, 1, "the other board has its own");
    assert_eq!(s.thread(&s.alice, "b", "third").await, 3);
    // a refused post takes no number, a deleted one keeps its own
    assert_eq!(s.send(&s.alice, &[("thread", "1")], false).await.status, 400);
    let four = s.reply(&s.alice, 1, "four").await;
    assert_eq!(s.staff("/api/v2/boards/delete", &[("no", "4")]).await.status, 200);
    assert_eq!((four, s.reply(&s.alice, 1, ">>2 >>4 >>99 `1>>2`\n>>>/c/1 >>>/c/ >>>/b/3").await), (4, 5));

    // shown as they were typed, to where they belong
    let p = page("/b/thread/1").await;
    for part in [
        r##"<a href="/b/thread/1#p2" class="ch-quote" data-no="2" data-board="b">&gt;&gt;2</a>"##,
        r##"<span class="ch-dead" data-no="4" data-board="b">&gt;&gt;4</span>"##,
        "This post doesn't exist\">&gt;&gt;99</span>",
        "<code>1&gt;&gt;2</code>",
        r##"<a href="/c/thread/1#p1" class="ch-quote ch-cross" data-no="1" data-board="c">&gt;&gt;&gt;/c/1</a>"##,
        r##"<a href="/c" class="ch-boardlink">&gt;&gt;&gt;/c/</a>"##,
        r##"<a href="/b/thread/3#p3" class="ch-quote ch-cross" data-no="3" data-board="b">&gt;&gt;3</a>"##,
        r##"<a href="#p5" class="ch-quote ch-backlink" data-no="5">"##,
        &format!("id=\"c{}\"></span>\n  <article id=\"p2\"", s.cid(2).await),
    ] {
        assert!(p.contains(part), "{part}: {p}");
    }
    let p = page("/c/thread/1").await;
    assert!(p.contains("data-board=\"b\">&gt;&gt;&gt;/b/2</a>, ") && p.contains(">&gt;&gt;&gt;/b/9</a>") && p.contains("&gt;&gt;7</span>"), "{p}");
    // the catalog's text, the staff's page, a report: the same numbers, the right comment
    assert!(page("/c/catalog").await.contains("see &gt;&gt;&gt;/b/2, &gt;&gt;&gt;/b/9 and &gt;&gt;7<"));
    let look = s.t.get("/mod/boards/post/b/5", Some(&s.root)).await.body;
    assert!(look.contains("/b/ No.5") && look.contains("&gt;&gt;2 &gt;&gt;4 &gt;&gt;99"), "{look}");
    let p = page("/b/thread/1?report=2").await;
    assert!(p.contains(&format!("name=\"comment_id\" value=\"{}\"", s.cid(2).await)), "{p}");
    // a thread that isn't there says so; a page from before the numbers is told to reload
    let p = s.t.get("/api/v2/boards/b/thread/77?after=0", Some("frontend=chan")).await;
    assert_eq!((p.status, json_of(&p)["gone"].as_bool()), (404, Some(true)));
    let p = s.t.get("/api/v2/boards/thread/501?after=501", Some("frontend=chan")).await;
    assert!(p.status == 409 && p.body.contains("reload"), "{}", p.body);
    let v = json_of(&s.t.get("/api/v2/boards/c/post/1", Some("frontend=chan")).await);
    assert_eq!((v["board"].as_str(), v["url"].as_str()), (Some("c"), Some("/c/thread/1#p1")));

    // moved: new numbers there, the old address leads on, quotes follow
    let p = s.staff("/api/v2/boards/mod", &[("no", "1"), ("action", "move"), ("to", "c")]).await;
    assert_eq!(json_of(&p)["url"], "/c/thread/2", "{}", p.body);
    let at = async |path: &str| s.t.get(path, Some("frontend=chan")).await.location;
    assert_eq!((at("/b/thread/1").await, at("/b/thread/5").await), (Some("/c/thread/2".into()), Some("/c/thread/2#p5".into())));
    assert!(page("/c/thread/2").await.contains(r##"<a href="/c/thread/2#p3" class="ch-quote" data-no="3" data-board="c">&gt;&gt;3</a>"##));
    assert!(page("/c/thread/1").await.contains("data-board=\"c\">&gt;&gt;3</a>, "));
    let v = json_of(&s.t.get("/api/v2/boards/watch?t=b/1:1", Some("frontend=chan")).await);
    assert_eq!((v["threads"]["b/1"]["key"].as_str(), v["threads"]["b/1"]["new"].as_i64()), (Some("c/2"), Some(0)), "{v}");
    // and back: the numbers it had aren't given out again
    s.staff("/api/v2/boards/mod", &[("board", "c"), ("no", "2"), ("action", "move"), ("to", "b")]).await;
    assert_eq!((at("/b/thread/1").await, at("/c/thread/2").await), (Some("/b/thread/6".into()), Some("/b/thread/6".into())));

    // many at once: each its own, none left out
    let all = futures::future::join_all((0..8).map(|i| s.ok(if i % 2 == 0 { &s.alice } else { &s.bob }, &[("thread", "3"), ("com", "x")], false))).await;
    let mut all = all.to_vec();
    all.sort_unstable();
    assert_eq!(all, (10..18).collect::<Vec<i64>>());
    s.finish().await;
}

/// Migration 0016 on posts from before: numbered per board in their order, their quotes still right.
#[tokio::test]
async fn posts_from_before_get_numbers() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    s.board("c", &[]).await;
    s.thread(&s.alice, "b", "one").await;
    s.thread(&s.alice, "c", "other").await;
    s.reply(&s.bob, 1, "two").await;
    let (one, two) = (s.cid(1).await, s.cid(2).await);
    // as it was before
    let was = format!(
        "UPDATE comments SET content = '>>{one} and >>>/b/{one}' WHERE id = {two};
         DROP TRIGGER board_post_number ON board_posts; DROP TRIGGER board_thread_moved ON board_threads; DROP FUNCTION board_post_number(); DROP FUNCTION board_thread_moved();
         DROP TABLE board_moves; ALTER TABLE board_posts DROP COLUMN no, DROP COLUMN board_id; ALTER TABLE boards DROP COLUMN last_no;"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(was)).execute(s.t.db()).await.unwrap();
    // (twice: the second time changes nothing)
    for _ in 0..2 {
        s.sql(include_str!("../../../migrations/0016_board_post_numbers.sql")).await;
        let q = "SELECT b.slug::text, p.no, b.last_no FROM board_posts p JOIN boards b ON b.id = p.board_id ORDER BY 1, 2";
        let all: Vec<(String, i32, i32)> = sqlx::query_as(q).fetch_all(s.t.db()).await.unwrap();
        assert_eq!(all, [("b".to_string(), 1, 2), ("b".to_string(), 2, 2), ("c".to_string(), 1, 1)]);
    }
    let p = s.t.get("/b/thread/1", Some("frontend=chan")).await.body;
    assert_eq!(p.matches("data-board=\"b\">&gt;&gt;1</a>").count(), 2, "{p}");
    assert_eq!(s.reply(&s.bob, 1, "three").await, 3);
    s.finish().await;
}

/// Deleting a board deletes everything on it: no file can be opened any more, on the board or by its address.
#[tokio::test]
async fn a_deleted_board_takes_its_files_along() {
    let Some(s) = site().await else { return };
    let b = s.board("b", &[]).await;
    s.board("c", &[]).await;
    // live, archived, already deleted (in the trash), without a file; replies with files; the same file elsewhere
    for text in ["live", "archived", "trashed"] {
        let no = s.thread(&s.alice, "b", text).await.to_string();
        s.ok(&s.bob, &[("thread", &no), ("com", text)], true).await;
    }
    s.staff("/api/v2/boards/mod", &[("no", "3"), ("action", "archive")]).await;
    assert_eq!(s.staff("/api/v2/boards/delete", &[("no", "5")]).await.status, 200);
    let other = s.thread(&s.alice, "c", "stays").await;
    assert_eq!(other, 1);
    s.ok(&s.bob, &[("board", "c"), ("thread", "1")], true).await;

    let files = async |q: &'static str| sqlx::query_as::<_, (i32, String)>(q).fetch_all(s.t.db()).await.unwrap();
    let items =
        files("SELECT i.id, i.dest::text FROM items i JOIN board_threads t ON t.item_id = i.id JOIN boards b ON b.id = t.board_id WHERE b.slug = 'b'").await;
    let replies = files("SELECT f.id, f.dest::text FROM comment_files f JOIN board_posts p ON p.comment_id = f.comment_id JOIN boards b ON b.id = p.board_id WHERE b.slug = 'b'").await;
    let kept =
        files("SELECT i.id, i.dest::text FROM items i JOIN board_threads t ON t.item_id = i.id JOIN boards b ON b.id = t.board_id WHERE b.slug = 'c'").await;
    let kept_reply = files("SELECT f.id, f.dest::text FROM comment_files f JOIN board_posts p ON p.comment_id = f.comment_id JOIN boards b ON b.id = p.board_id WHERE b.slug = 'c'").await;
    assert_eq!((items.len(), replies.len(), kept.len(), kept_reply.len()), (3, 3, 1, 1));
    let mut gone: Vec<String> = items.iter().chain(&replies).map(|(_, d)| format!("/media/{d}")).collect();
    gone.extend(items.iter().map(|(id, _)| crate::thumbs::url(*id)));
    gone.extend(items.iter().map(|(id, _)| format!("/t/{}", crate::thumbs::board_file(*id))));
    gone.extend(replies.iter().map(|(_, d)| format!("/t/cf_{}.webp", d.split('.').next().unwrap())));
    let status = async |path: &str| s.t.get(path, Some("frontend=chan")).await.status;
    assert_eq!((status(&gone[0]).await, status(&gone[3]).await), (200, 200));

    let p = s.staff("/api/v2/admin/boards/delete", &[("id", &b.id.to_string()), ("confirm", "b"), ("threads", "delete")]).await;
    assert!(p.status == 200 && p.body.contains("with its threads and all their files"), "{}", p.body);
    for path in &gone {
        assert_eq!(status(path).await, 404, "{path}");
    }
    // nothing left on the disk either, wherever it was
    let names: Vec<String> = gone.iter().map(|p| p.rsplit('/').next().unwrap().split('?').next().unwrap().to_string()).collect();
    let mut dirs = vec![s.dir.clone()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap().map(Result::unwrap) {
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            } else {
                assert!(!names.contains(&e.file_name().to_string_lossy().into_owned()), "{:?}", e.path());
            }
        }
    }
    let left: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM boards WHERE slug <> 'c') + (SELECT count(*) FROM comment_files) + (SELECT count(*) FROM board_threads) + (SELECT count(*) FROM board_posts)")
        .fetch_one(s.t.db())
        .await
        .unwrap();
    assert_eq!(left, 1 + 1 + 2, "only what is on the other board");
    for d in [&kept[0].1, &kept_reply[0].1] {
        assert_eq!(status(&format!("/media/{d}")).await, 200, "the other board's files stay");
    }

    // interrupted: gone for everyone at once, the job finishes it; the address is free meanwhile
    let b = s.board("b", &[]).await;
    assert_eq!(s.thread(&s.alice, "b", "again").await, 1, "a new board starts at 1");
    lifetime::delete_board(&s.t.st, &b, None).await.unwrap();
    changed(&s.t.st).await;
    assert_eq!(status("/b/thread/1").await, 404);
    s.board("b", &[]).await;
    lifetime::run_once(&s.t.st).await.unwrap();
    let q = "SELECT (SELECT count(*) FROM boards WHERE deleted), (SELECT count(*) FROM items i WHERE i.is_purged)";
    assert_eq!(sqlx::query_as::<_, (i64, i64)>(q).fetch_one(s.t.db()).await.unwrap(), (0, 4));
    s.finish().await;
}

/// Deleting a thread takes the files of its replies out of the public folders too, restoring it brings
/// them back, and purging it deletes them; other threads keep theirs.
#[tokio::test]
async fn a_deleted_thread_takes_its_replies_files_along() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let gone = s.thread(&s.alice, "b", "goes").await.to_string();
    let one = s.ok(&s.bob, &[("thread", &gone), ("com", "one")], true).await;
    let two = s.ok(&s.bob, &[("thread", &gone), ("com", "two")], true).await;
    let other = s.thread(&s.alice, "b", "stays").await.to_string();
    let kept = s.ok(&s.bob, &[("thread", &other), ("com", "kept")], true).await;
    let dest = async |no: i64| -> String {
        sqlx::query_scalar("SELECT dest FROM comment_files WHERE comment_id = $1").bind(s.cid(no).await).fetch_one(s.t.db()).await.unwrap()
    };
    let (a, b, k) = (dest(one).await, dest(two).await, dest(kept).await);
    let item = s.item(gone.parse().unwrap()).await;
    // older reposts are symlinks: the kept one to the first reply's file, the second reply's to the thread's own
    let (c, up) = (s.t.st.cfg().paths.c.clone(), s.t.st.cfg().paths.b.clone());
    let own: String = sqlx::query_scalar("SELECT dest FROM items WHERE id = $1").bind(item).fetch_one(s.t.db()).await.unwrap();
    for (link, to) in [(&k, c.join(&a)), (&b, up.join(&own))] {
        std::fs::remove_file(c.join(link)).unwrap();
        std::os::unix::fs::symlink(to, c.join(link)).unwrap();
    }
    // a post of the thread names a file of it: that doesn't keep the file
    s.reply(&s.bob, gone.parse().unwrap(), &format!("see /media/{a}")).await;

    let status = async |path: String| s.t.get(&path, Some("frontend=chan")).await.status;
    let paths = |d: &str| [format!("/media/{d}"), format!("/t/cf_{}.webp", d.split('.').next().unwrap())];
    let all = async |want: u16, what: &str| {
        for p in paths(&a).into_iter().chain(paths(&b)) {
            assert_eq!(status(p.clone()).await, want, "{what}: {p}");
        }
        for p in paths(&k) {
            assert_eq!(status(p.clone()).await, 200, "{what}: the other thread's {p}");
        }
    };
    all(200, "before").await;
    assert_eq!(s.staff("/api/v2/boards/delete", &[("no", &gone)]).await.status, 200);
    all(404, "deleted").await;
    assert_eq!(std::fs::read(c.join(&k)).unwrap(), PNG);
    lifetime::trash_public_replies(&s.t.st).await.unwrap();
    // the same file can be posted again meanwhile
    s.ok(&s.bob, &[("thread", &other), ("com", "again")], true).await;

    let id = item.to_string();
    let p = s.staff("/mod/trash/restore", &[("id", &id)]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    all(200, "restored").await;
    assert_eq!(std::fs::read(c.join(&b)).unwrap(), PNG);

    // one that was deleted when the files still stayed public: put right at the next start
    sqlx::query("UPDATE items SET is_deleted = true, active = false WHERE id = $1").bind(item).execute(s.t.db()).await.unwrap();
    all(200, "deleted by an earlier version").await;
    lifetime::trash_public_replies(&s.t.st).await.unwrap();
    all(404, "put right").await;

    let p = s.staff("/mod/trash/purge", &[("id", &id), ("reason", "x")]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    all(404, "purged").await;
    let trash = s.t.st.cfg().paths.deleted.clone();
    assert_eq!(["b", "c", "t"].map(|d| std::fs::read_dir(trash.join(d)).unwrap().count()), [0, 0, 0], "nothing left in the trash");
    s.finish().await;
}

/// `/admin/boards` lists the threads that deleted boards left, and deletes them for good.
#[tokio::test]
async fn threads_of_deleted_boards_can_be_cleaned_up() {
    let Some(s) = site().await else { return };
    let b = s.board("b", &[]).await;
    s.board("c", &[]).await;
    for text in ["kept one", "kept two", "in the trash"] {
        let no = s.thread(&s.alice, "b", text).await.to_string();
        s.ok(&s.bob, &[("thread", &no), ("com", text)], true).await;
    }
    s.thread(&s.alice, "c", "on a living board").await;
    let ids = [s.item(1).await, s.item(3).await, s.item(5).await];
    assert_eq!(s.staff("/api/v2/boards/delete", &[("no", "5")]).await.status, 200);
    let page = async || s.t.get("/admin/boards", Some(&format!("session={}", s.root))).await.body;
    assert!(!page().await.contains("Threads of deleted boards"));
    let files: Vec<String> = sqlx::query_scalar("SELECT f.dest::text FROM comment_files f JOIN board_posts p ON p.comment_id = f.comment_id ORDER BY f.id")
        .fetch_all(s.t.db())
        .await
        .unwrap();
    let p = s.staff("/api/v2/admin/boards/delete", &[("id", &b.id.to_string()), ("confirm", "b"), ("threads", "keep")]).await;
    assert_eq!(p.status, 200, "{}", p.body);
    let html = page().await;
    assert!(
        html.contains("Threads of deleted boards")
            && html.contains("3 threads stayed")
            && html.contains("1 reply, 1 file in them")
            && html.contains("kept two"),
        "{html}"
    );
    assert!(!html.contains("on a living board"));

    let url = "/api/v2/admin/boards/leftovers";
    let living: i32 = sqlx::query_scalar("SELECT item_id FROM board_threads").fetch_one(s.t.db()).await.unwrap();
    assert_eq!(s.staff(url, &[]).await.status, 400);
    assert_eq!(s.staff(url, &[("ids", &living.to_string())]).await.status, 404, "not a thread of a living board");
    assert_eq!(s.staff(url, &[("all", "1"), ("confirm", "")]).await.status, 400);
    let p = s.t.post(url, &[CSRF, ("all", "1"), ("confirm", "delete")], &s.alice, true).await;
    assert_ne!(p.status, 200, "admins only");
    let status = async |d: &str| s.t.get(&format!("/media/{d}"), Some("frontend=chan")).await.status;
    assert_eq!((status(&files[0]).await, status(&files[1]).await, status(&files[2]).await), (200, 200, 404));

    // the ticked ones (a form sends the name once for each)
    let p = s.staff(url, &[("ids", &ids[0].to_string()), ("ids", &ids[2].to_string())]).await;
    assert!(p.status == 200 && p.body.contains("2 threads deleted, with all files"), "{}", p.body);
    assert_eq!((status(&files[0]).await, status(&files[1]).await), (404, 200));
    let p = s.staff(url, &[("all", "1"), ("confirm", "Delete")]).await;
    assert!(p.body.contains("1 thread deleted"), "{}", p.body);
    assert_eq!(status(&files[1]).await, 404);
    assert!(!page().await.contains("Threads of deleted boards"));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM items WHERE NOT is_purged AND id = ANY($1)").bind(&ids[..]).fetch_one(s.t.db()).await.unwrap();
    assert_eq!(left, 0);

    // files an earlier version left when it purged a thread: `f0ckm clean-trash`
    let no = s.ok(&s.alice, &[("board", "c"), ("thread", "1"), ("com", "see /media/named.png")], true).await;
    assert_eq!(no, 2);
    let c = s.t.st.cfg().paths.c.clone();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    for (name, aged) in [("stray.png", true), ("named.png", true), ("fresh.png", false)] {
        std::fs::write(c.join(name), PNG).unwrap();
        if aged {
            std::fs::File::options().write(true).open(c.join(name)).unwrap().set_modified(old).unwrap();
        }
    }
    let count = || std::fs::read_dir(&c).unwrap().count();
    assert_eq!(count(), 4);
    crate::cli::clean_trash_for_test(&s.t.st, &["--dry-run"]).await;
    assert_eq!(count(), 4);
    crate::cli::clean_trash_for_test(&s.t.st, &["--yes"]).await;
    assert!(count() == 3 && !c.join("stray.png").exists());
    s.finish().await;
}

/// "register" under a board that needs an account (`/?register=1`) leads to a form in every frontend.
#[tokio::test]
async fn the_register_link_opens_the_form() {
    let Some(s) = site().await else { return };
    for fe in ["f0ckm", "w0bm"] {
        for (path, to) in [("/?register=1", "/#register-modal"), ("/?register=1&token=a%26b", "/?invite=a%26b#register-modal")] {
            let p = s.t.get(path, Some(&format!("frontend={fe}"))).await;
            assert_eq!((p.status, p.location.as_deref()), (302, Some(to)), "{fe}");
        }
        assert!(s.t.get("/", Some(&format!("frontend={fe}"))).await.body.contains("id=\"register-modal\""), "{fe}");
        assert_eq!(s.t.get("/?register=1", Some(&format!("frontend={fe}; {}", s.alice))).await.status, 200, "{fe}: logged in");
    }
    for fe in ["chan", "f0ckv2", "f0ckgle", "f0ckyou"] {
        let p = s.t.get("/?register=1", Some(&format!("frontend={fe}"))).await;
        assert!(p.status == 200 && p.body.contains("name=\"password_confirm\""), "{fe}");
    }
    s.finish().await;
}

/// A ban can be shown under the post, and last minutes.
#[tokio::test]
async fn a_ban_can_be_shown_on_the_post() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.alice, "b", "op").await;
    let n = no.to_string();
    let p = s.send("frontend=chan", &[("thread", &n), ("com", "bad")], false).await;
    let (me, bad) = (guest(&p), json_of(&p)["no"].to_string());
    let updates = async || json_of(&s.t.get(&format!("/api/v2/boards/b/thread/{no}?after=99"), Some("frontend=chan")).await);
    let page = async || s.t.get(&format!("/b/thread/{no}"), Some("frontend=chan")).await.body;

    // without the box nothing shows; minutes, and the poster is told how long
    let ban = |more: &[(&'static str, &'static str)]| {
        [&[("no", bad.as_str()), ("reason", "spam"), ("duration", "custom"), ("duration_custom", "25m")], more].concat()
    };
    assert_eq!(s.staff("/api/v2/boards/ban", &ban(&[("note_text", "unticked")])).await.status, 200);
    assert!(!page().await.contains("ch-bannote"));
    let p = s.send(&me, &[("thread", &n), ("com", "x")], false).await;
    assert!(p.status == 403 && p.body.contains("for another 25 minutes: spam"), "{}", p.body);
    let left: f64 = sqlx::query_scalar("SELECT extract(epoch FROM expires_at - now())::float8 FROM board_bans").fetch_one(s.t.db()).await.unwrap();
    assert!((1400.0..=1500.0).contains(&left), "{left}");
    assert_eq!(s.staff("/api/v2/boards/ban", &[("no", &bad), ("duration", "custom"), ("duration_custom", "soon")]).await.status, 400);

    // the usual text, or another one
    assert_eq!(s.staff("/api/v2/boards/ban", &ban(&[("note", "1"), ("note_text", " ")])).await.status, 200);
    assert!(page().await.contains("<p class=\"ch-bannote\">(User was banned for this post)</p>"));
    assert_eq!(s.staff("/api/v2/boards/ban", &ban(&[("note", "1"), ("note_text", "(GTFO <3)")])).await.status, 200);
    assert!(page().await.contains("<p class=\"ch-bannote\">(GTFO &lt;3)</p>"));
    assert_eq!(updates().await["notes"], serde_json::json!({ (bad.clone()): "(GTFO <3)" }), "open pages get it");

    // an account's ban, from the post's page: only under a post of that account
    for (user, want) in [("11", false), ("10", true)] {
        let p = s.staff("/api/v2/admin/ban", &[("user_id", user), ("reason", "r"), ("duration", "10m"), ("board", "b"), ("no", &n), ("note", "1")]).await;
        assert!(p.body.contains("\"success\":true"), "{}", p.body);
        assert_eq!(updates().await["notes"].get(&n).is_some(), want, "{user}");
    }
    let look = s.t.get(&format!("/mod/boards/post/b/{no}"), Some(&s.root)).await.body;
    assert!(look.contains("action=\"/api/v2/boards/note\""), "{look}");

    // changed and taken away later; staff only
    assert_eq!(s.staff("/api/v2/boards/note", &[("no", &n), ("note_text", "(warned)")]).await.status, 200);
    assert_eq!(updates().await["notes"][&n], "(warned)");
    assert_eq!(s.staff("/api/v2/boards/note", &[("no", &n), ("note_text", "")]).await.status, 200);
    assert!(updates().await["notes"].get(&n).is_none());
    let p = s.t.post("/api/v2/boards/note", &[CSRF, ("board", "b"), ("no", &n), ("note_text", "x")], &me, true).await;
    assert_ne!(p.status, 200);
    s.finish().await;
}

/// A guest deletes a post with its password from any browser, but nobody who is banned deletes anything.
#[tokio::test]
async fn deleting_with_a_password_and_while_banned() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.alice, "b", "op").await.to_string();
    let p = s.send("frontend=chan", &[("thread", &no), ("com", "one"), ("password", "hunter2")], false).await;
    let (me, one) = (guest(&p), json_of(&p)["no"].as_i64().unwrap());
    let two = s.ok(&me, &[("thread", &no), ("com", "two"), ("password", "hunter2")], false).await;
    let bare = s.ok(&me, &[("thread", &no), ("com", "without")], false).await;
    let hers = s.ok(&s.alice, &[("thread", &no), ("com", "account"), ("password", "hunter2")], false).await;
    let del = async |who: &str, no: i64, password: &str| {
        s.t.post("/api/v2/boards/delete", &[CSRF, ("board", "b"), ("no", &no.to_string()), ("password", password)], who, true).await
    };
    let stored: Vec<Option<String>> =
        sqlx::query_scalar("SELECT password_hash FROM board_posts WHERE NOT is_op ORDER BY no").fetch_all(s.t.db()).await.unwrap();
    assert!(stored[0].as_ref().is_some_and(|h| h.starts_with("$argon2")) && stored[2].is_none() && stored[3].is_none(), "{stored:?}");
    let page = s.t.get(&format!("/b/thread/{no}"), Some("frontend=chan")).await.body;
    assert!(page.matches("type=\"password\"").count() == 2 && !page.contains("argon2"), "{page}");

    // from another browser
    for (n, password) in [(one, ""), (one, "hunter3"), (bare, "hunter2"), (hers, "hunter2")] {
        assert_eq!(del("frontend=chan", n, password).await.status, 403, "{n} {password}");
    }
    assert_eq!(del("frontend=chan", one, "hunter2").await.status, 200);
    // the browser it was posted with needs it too; without one nobody but staff deletes the post
    let p = del(&me, two, "").await;
    assert!(p.status == 403 && p.body.contains("Type the password"), "{}", p.body);
    for password in ["", "hunter2"] {
        let p = del(&me, bare, password).await;
        assert!(p.status == 403 && p.body.contains("without a password"), "{}", p.body);
    }
    let page = async |who: &str| s.t.get(&format!("/b/thread/{no}"), Some(who)).await.body;
    assert_eq!(page(&me).await.matches(" data-deletable").count(), 1, "the one with a password");
    assert_eq!(page(&s.alice).await.matches(" data-deletable").count(), 2, "an account's own");
    let ask = s.t.get(&format!("/b/thread/{no}?delete={two}"), Some(&me)).await.body;
    assert!(ask.contains(&format!("id=\"d{two}\"")) && ask.matches("type=\"password\"").count() == 3, "{ask}");
    // logged in as somebody else: nothing a moderator did
    let three = s.ok(&me, &[("thread", &no), ("com", "three"), ("password", "hunter2")], false).await;
    assert_eq!(del(&s.bob, three, "hunter2").await.status, 200);
    let logged: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'board_post_delete'").fetch_one(s.t.db()).await.unwrap();
    assert_eq!(logged, 0);

    // banned: neither with the cookie nor with the password; staff still can
    let n = two.to_string();
    assert_eq!(s.staff("/api/v2/boards/ban", &[("no", &n), ("reason", "spam"), ("duration", "5m")]).await.status, 200);
    let p = del(&me, two, "").await;
    assert!(p.status == 403 && json_of(&p)["redirect"] == "/banned", "{} {}", p.status, p.body);
    let p = s.t.post("/api/v2/boards/delete", &[CSRF, ("board", "b"), ("no", &n), ("back", "/b")], &me, false).await;
    assert_eq!((p.status, p.location.as_deref()), (303, Some("/banned")), "the plain form");
    for who in ["frontend=chan", s.bob.as_str()] {
        let p = del(who, two, "hunter2").await;
        assert!(p.status == 403 && p.body.contains("is banned"), "{} {}", p.status, p.body);
    }
    let kept: bool = sqlx::query_scalar("SELECT NOT is_deleted FROM comments WHERE id = $1").bind(s.cid(two).await).fetch_one(s.t.db()).await.unwrap();
    assert!(kept);
    s.sql("UPDATE board_bans SET expires_at = now() - interval '1 minute'").await;

    // guessing ends soon
    for _ in 0..20 {
        del("frontend=chan", two, "guess").await;
    }
    let p = del("frontend=chan", two, "hunter2").await;
    assert!(p.status == 403 && p.body.contains("Too many"), "{}", p.body);
    assert_eq!(del(&s.root, two, "").await.status, 200);
    s.finish().await;
}

/// A board's own rules, and the style it has for visitors who picked none.
#[tokio::test]
async fn a_board_has_rules_and_a_style() {
    let Some(s) = site().await else { return };
    s.board("b", &[("rules", " Be nice <3\r\n\r\nNo dogs "), ("style", "outrun")]).await;
    s.board("c", &[]).await;
    let no = s.thread(&s.alice, "b", "op").await;
    let page = async |path: &str, more: &str| s.t.get(path, Some(&format!("frontend=chan; {more}"))).await.body;
    let style = |p: &str| p.split("data-style=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    for path in ["/b".to_string(), "/b/catalog".into(), "/b/archive".into(), format!("/b/thread/{no}")] {
        let p = page(&path, "scheme=light").await;
        assert!(p.contains("<ol><li>Be nice &lt;3</li><li>No dogs</li></ol>"), "{path}: {p}");
        assert_eq!(style(&p), "outrun", "{path}");
        assert!(p.contains("data-own selected>Each board's own"), "{path}");
        // one's own pick is stronger
        let p = page(&path, "ch_style=futaba").await;
        assert!(style(&p) == "futaba" && !p.contains("selected>Each board's own"), "{path}");
    }
    let p = page("/c", "x=1").await;
    assert!(style(&p) == "default" && !p.contains("ch-boardrules") && p.contains("selected>Each board's own"));
    // back to the boards' own
    let p = s.t.get("/scheme/chan?style=auto", Some("ch_style=futaba")).await;
    assert!(p.status == 303 && p.cookies.iter().any(|c| c.starts_with("ch_style=;") && c.contains("1970")), "{:?}", p.cookies);

    // the form shows them, an unknown theme is refused; a program that sends neither keeps them
    let form = s.t.get("/admin/boards", Some(&s.root)).await.body;
    assert!(form.contains("Be nice &lt;3\nNo dogs</textarea>") && form.contains("<option value=\"outrun\" selected>"), "{form}");
    assert_eq!(s.save("b", &[("style", "nonsense")]).await.status, 400);
    assert_eq!(s.save("b", &[("rules", &"x".repeat(5001))]).await.status, 400);
    let b = s.board("b", &[]).await;
    assert_eq!((b.rules.as_str(), b.style.as_str()), ("Be nice <3\nNo dogs", "outrun"));
    let b = s.board("b", &[("rules", ""), ("style", "")]).await;
    assert!(b.rules.is_empty() && b.style.is_empty() && !page("/b", "x=1").await.contains("Each board's own"));
    s.finish().await;
}

/// "Ban user" in a post's menu bans whoever wrote it, account or guest, and doesn't tell which it was.
#[tokio::test]
async fn banning_from_the_post_menu() {
    let Some(s) = site().await else { return };
    s.board("b", &[]).await;
    let no = s.thread(&s.alice, "b", "op").await.to_string();
    let p = s.send("frontend=chan", &[("thread", &no), ("com", "guest")], false).await;
    let by_guest = json_of(&p)["no"].to_string();
    let mine = s.reply(&s.root, no.parse().unwrap(), "mine").await.to_string();
    // the menu and the dialog, also without JavaScript
    let page = s.t.get(&format!("/b/thread/{no}?ban={by_guest}"), Some(&s.root)).await.body;
    assert!(page.contains(&format!("?ban={by_guest}#b{by_guest}")) && !page.contains(&format!("?ban={mine}#")), "{page}");
    assert!(page.contains(&format!("id=\"b{by_guest}\" data-ch-ban")) && page.contains("value=\"(User was banned for this post)\""));
    let page = s.t.get(&format!("/b/thread/{no}"), Some(&s.bob)).await.body;
    assert!(!page.contains("data-ch-ban") && !page.contains("Ban user") && page.contains("?reply=1#ch-formbox"));
    let page = s.t.get(&format!("/b/thread/{no}?reply=1"), Some(&s.bob)).await.body;
    assert!(page.contains("id=\"ch-formbox\" open"), "the link at the bottom opens the form");

    let ban = async |n: &str| s.staff("/api/v2/boards/ban", &[("no", n), ("reason", "spam"), ("duration", "10m"), ("note", "1")]).await;
    assert_eq!(ban(&mine).await.status, 400);
    let (a, g) = (ban(&no).await, ban(&by_guest).await);
    assert_eq!((a.status, g.status, &a.body), (200, 200, &g.body), "the same answer");
    let banned: Vec<i32> = sqlx::query_scalar(r#"SELECT id FROM "user" WHERE banned AND ban_reason = 'spam' AND ban_expires < now() + interval '11 minutes'"#)
        .fetch_all(s.t.db())
        .await
        .unwrap();
    let guests: i64 = sqlx::query_scalar("SELECT count(*) FROM board_bans").fetch_one(s.t.db()).await.unwrap();
    assert_eq!((banned, guests), (vec![10], 1));
    let page = s.t.get(&format!("/b/thread/{no}"), Some(&s.bob)).await.body;
    assert_eq!(page.matches("class=\"ch-bannote\"").count(), 2);
    let p = s.t.post("/api/v2/boards/ban", &[CSRF, ("board", "b"), ("no", &no), ("duration", "10m")], &s.bob, true).await;
    assert_ne!(p.status, 200, "not for everyone");

    // the dialog knows, and unbans either
    let state = async |n: &str, who: &str| s.t.get(&format!("/api/v2/boards/ban?board=b&no={n}"), Some(who)).await;
    assert_ne!(state(&no, &s.bob).await.status, 200);
    assert!(json_of(&state(&mine, &s.root).await)["ban"].is_null());
    // (the address the guest wrote from, banned too)
    s.sql("UPDATE board_posts SET ip = '203.0.113.9' WHERE guest_key IS NOT NULL").await;
    let f = [("no", by_guest.as_str()), ("reason", "spam"), ("duration", "10m"), ("ip", "1")];
    assert_eq!(s.staff("/api/v2/boards/ban", &f).await.status, 200);
    for (n, text) in [(&no, "Banned for another 10 minutes: spam"), (&by_guest, "Banned for another 10 minutes, with the IP address: spam")] {
        let ban = json_of(&state(n, &s.root).await)["ban"].clone();
        assert_eq!(ban, serde_json::json!({ "text": text, "note": true }));
        let page = s.t.get(&format!("/b/thread/{no}?ban={n}"), Some(&s.root)).await.body;
        assert!(page.contains(text) && page.contains(">Change the ban<"), "without JavaScript");
    }
    assert_eq!(s.staff("/api/v2/boards/unban", &[("no", &no)]).await.status, 200);
    assert_eq!(s.staff("/api/v2/boards/unban", &[("no", &by_guest), ("clear_note", "1")]).await.status, 200);
    assert_eq!(s.staff("/api/v2/boards/unban", &[("no", &no)]).await.status, 404);
    let left: i64 =
        sqlx::query_scalar(r#"SELECT (SELECT count(*) FROM "user" WHERE banned) + (SELECT count(*) FROM board_bans) + (SELECT count(*) FROM banned_ips)"#)
            .fetch_one(s.t.db())
            .await
            .unwrap();
    assert_eq!(left, 0);
    let page = s.t.get(&format!("/b/thread/{no}"), Some(&s.bob)).await.body;
    assert_eq!(page.matches("class=\"ch-bannote\"").count(), 1, "kept where nobody asked to take it away");
    s.finish().await;
}
