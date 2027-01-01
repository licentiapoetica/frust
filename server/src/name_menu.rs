//! The menu behind the small arrow next to a name, on every comment and item page in every frontend:
//! profile, uploads, comments, a message; for who may ban also the post history and a ban
//! (routes/mod_history.rs). Who posts nameless has an arrow only for moderators: to everybody else there
//! is nothing to say about them.
//!
//! The entries are made here (`views/snippets/name-menu.html` prints them); f0ckm's comments, drawn in
//! the browser, build the same ones in public/s/js/name-menu.js.

use crate::db::RowExt;
use crate::i18n::Translator;
use crate::perms::{self, P};
use crate::session::Session;
use crate::sql;
use crate::state::AppState;
use crate::util::encode_uri_component;
use serde_json::{Value, json};

/// Who wrote it.
pub struct Author<'a> {
    pub user: &'a str,
    /// `None`: an old name without an account
    pub id: Option<i64>,
    /// Shown without their name: a guest, or an anonymous passkey account
    pub anon: bool,
    /// A guest of the shared account (crate::guest), known by their address only
    pub guest: bool,
}

/// The entries for a post (`kind`: comment or item, `id`), `null` when the viewer has none.
pub fn entries(st: &AppState, tr: &Translator, viewer: Option<&Session>, a: &Author, kind: &str, id: i64) -> Value {
    if a.user.is_empty() || (!a.anon && crate::boards::is_system_login(a.user)) {
        return Value::Null;
    }
    let me = viewer.is_some_and(|s| a.id == Some(s.id));
    let staff = a.id.is_some() && !me && perms::can(st, viewer, P::ModBan);
    let mut list = vec![];
    if !a.anon {
        let home = format!("/user/{}", encode_uri_component(&a.user.to_lowercase()));
        list.push(json!({ "label": tr.t("name_menu.profile"), "href": home }));
        list.push(json!({ "label": tr.t("name_menu.uploads"), "href": format!("{home}/uploads") }));
        if a.id.is_some() && st.cfg().enabled("enable_comments") {
            list.push(json!({ "label": tr.t("name_menu.comments"), "href": format!("{home}/comments") }));
        }
        if a.id.is_some() && !me && viewer.is_some_and(|s| !s.is_anon) && st.settings.private_messages() {
            list.push(json!({ "label": tr.t("name_menu.message"), "href": format!("/messages/{}", encode_uri_component(a.user)) }));
        }
    }
    if staff {
        let page = format!("/mod/history/{kind}/{id}");
        list.push(json!({ "label": tr.t("name_menu.history"), "href": page, "staff": true }));
        let ban = if a.guest { "name_menu.ban_ip" } else { "name_menu.ban" };
        list.push(json!({ "label": tr.t(ban), "href": format!("{page}#ban"), "act": "ban" }));
    }
    if list.is_empty() { Value::Null } else { json!(list) }
}

/// `item_menu` for an item page. `real`: the session, also when the page shows a visitor's view.
pub async fn for_item(st: &AppState, data: &mut Value, lang: &str, real: Option<&Session>) {
    let item = &data["item"];
    let Some(id) = item["id"].as_i64().and_then(|i| i32::try_from(i).ok()) else { return };
    if crate::config::truthy(&item["is_chan"]) || crate::settings::is_anonymize_session(&st.cfg(), real) {
        return;
    }
    // (from the database: the page's data may hold a stand-in for the name)
    let found = sql!(
        r#"SELECT COALESCE(u."user", i.username) AS name, u.id, i.uploader_ip IS NOT NULL AS address,
                  EXISTS (SELECT 1 FROM anon_identities ai WHERE ai.user_id = u.id) AS anon
             FROM items i LEFT JOIN "user" u ON u.login = lower(i.username) OR u."user" = i.username WHERE i.id = "#,
        id,
        " ORDER BY u.login = lower(i.username) DESC NULLS LAST LIMIT 1"
    )
    .fetch_optional(&st.db)
    .await;
    let row = match found {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(e) => {
            tracing::error!("[NAME MENU] {e}");
            return;
        }
    };
    let user = row.string("name");
    let guest = user == crate::guest::LOGIN;
    // (uploads from before guests could post, or whose address was forgotten: nothing to go by)
    if guest && !row.bool("address") {
        return;
    }
    let author = Author { user: &user, id: row.i64("id"), anon: guest || row.bool("anon"), guest };
    data["item_menu"] = entries(st, &st.i18n.translator(lang), real.filter(|s| !s.user.is_empty()), &author, "item", i64::from(id));
}

#[cfg(test)]
mod tests {
    use crate::testdb;

    const FRONTENDS: [&str; 6] = ["f0ckm", "w0bm", "f0ckv2", "f0ckgle", "f0ckyou", "chan"];

    /// Every name has the arrow, with what the viewer can do. Edge data: alice (10) wrote comment 1 on
    /// item 2, which is alice's too; bob is 11, root 12 an admin, 13 an anonymous passkey account.
    #[tokio::test]
    async fn every_name_has_its_menu() {
        let Some(t) = testdb::open(|c| {
            c["enable_anonymous_access"] = true.into();
            c["websrv"]["private_messages"] = true.into();
            c["main"]["hide_comments_from_public"] = false.into();
            c["anonymous_permissions"] = serde_json::json!({ "anonymize_users": false });
        })
        .await
        else {
            return;
        };
        sqlx::query("INSERT INTO comments (id, item_id, user_id, content) VALUES (901, 2, 13, 'nameless words')").execute(t.db()).await.unwrap();
        let mut who = std::collections::HashMap::new();
        for (name, id) in [("alice", 10), ("bob", 11), ("root", 12), ("anon", 13)] {
            who.insert(name, format!("session={}", t.login(id).await));
        }
        let (message, ban) = ("href=\"/messages/alice\"", "data-who-act=\"ban\"");
        for f in FRONTENDS {
            let see = async |name: &str| t.get("/2", Some(&format!("{}; frontend={f}", who.get(name).map_or("", String::as_str)))).await.body;
            let (bob, alice, root, anon, visitor) = (see("bob").await, see("alice").await, see("root").await, see("anon").await, see("").await);
            for (name, page) in [("bob", &bob), ("alice", &alice), ("root", &root), ("anon", &anon), ("visitor", &visitor)] {
                for kind in ["comment\" data-id=\"1", "item\" data-id=\"2"] {
                    assert!(page.contains(&format!("data-kind=\"{kind}\"")), "{f}, {name}: {kind}");
                }
                assert!(page.contains("/user/alice/uploads\">Uploads</a>"), "{f}, {name}");
                // the anonymous account has an arrow for moderators only, and keeps its name to itself
                assert_eq!(page.contains("data-kind=\"comment\" data-id=\"901\""), name == "root", "{f}, {name}: nameless");
            }
            assert!(bob.contains(message) && !bob.contains(ban) && !bob.contains("/mod/history/"), "{f}: a member");
            assert!(!alice.contains(message), "{f}: nobody writes to themselves");
            assert!(!anon.contains(message) && !visitor.contains(message), "{f}: only members write");
            assert!(!anon.contains(ban) && !visitor.contains(ban), "{f}");
            assert!(root.contains(message) && root.contains(ban) && root.contains("href=\"/mod/history/item/2\""), "{f}: an admin");
        }
        // who doesn't see the names has no menu of them either
        let mut cfg = (*t.st.cfg()).clone();
        cfg.raw["anonymous_permissions"]["anonymize_users"] = true.into();
        t.st.cfg.store(std::sync::Arc::new(cfg));
        for f in FRONTENDS {
            let page = t.get("/2", Some(&format!("{}; frontend={f}", who["anon"]))).await.body;
            assert!(!page.contains("class=\"f0ck-who\""), "{f}");
        }
        t.finish().await;
    }

    /// The post history and the ban of an account, from one of its posts.
    #[tokio::test]
    async fn members_have_a_post_history() {
        let Some(t) = testdb::open(|_| {}).await else { return };
        sqlx::query("INSERT INTO comments (id, item_id, user_id, content) VALUES (901, 2, 13, 'nameless words'), (902, 2, 12, 'admin words'), (903, 6, 10, 'private words')")
            .execute(t.db())
            .await
            .unwrap();
        sqlx::query("UPDATE \"user\" SET is_moderator = true WHERE id = 11").execute(t.db()).await.unwrap();
        let (root, bob, alice) = (format!("session={}", t.login(12).await), format!("session={}", t.login(11).await), format!("session={}", t.login(10).await));
        let page = t.get("/mod/history/comment/1", Some(&root)).await;
        assert_eq!(page.status, 200);
        assert!(page.body.contains("/user/alice") && page.body.contains("href=\"/2\""), "{}", page.body);
        assert!(!page.body.contains("private words") && !page.body.contains("href=\"/6\""), "private uploads stay private");
        assert!(!page.body.contains("name=\"posts\""), "no deleting in bulk for members");
        assert_ne!(t.get("/mod/history/comment/1", Some(&alice)).await.status, 200);
        let page = t.get("/mod/history/comment/901", Some(&root)).await.body;
        assert!(page.contains("nameless words") && page.contains("name=\"posts\""));

        let post = async |what: &str, id: &str, more: &[(&str, &str)], who: &str| {
            let f = [&[("csrf_token", "testcsrf"), ("kind", "comment"), ("id", id)], more].concat();
            t.post(&format!("/api/v2/posters/{what}"), &f, who, true).await
        };
        let banned = async |id: i32| {
            sqlx::query_scalar::<_, bool>("SELECT COALESCE(banned, false) FROM \"user\" WHERE id = $1").bind(id).fetch_one(t.db()).await.unwrap()
        };
        // what a moderator may not
        for (id, duration) in [("902", "24h"), ("1", "permanent")] {
            assert_eq!(post("ban", id, &[("duration", duration)], &bob).await.status, 403, "{id} {duration}");
        }
        assert_eq!(post("ban", "902", &[("duration", "24h")], &root).await.status, 403, "not yourself");
        assert_eq!(post("ban", "1", &[("duration", "24h"), ("delete", "all")], &root).await.status, 403);
        assert_eq!(post("delete", "1", &[("hours", "all")], &root).await.status, 403);
        assert!(!banned(10).await && !banned(12).await);

        assert_eq!(post("ban", "1", &[("duration", "24h"), ("reason", "spam")], &bob).await.status, 200);
        assert!(banned(10).await);
        let info = t.get("/api/v2/posters/ban?kind=comment&id=1", Some(&root)).await.body;
        assert!(info.contains("spam") && info.contains("\"can_lift\":true"), "{info}");
        assert_eq!(post("unban", "1", &[], &bob).await.status, 200);
        assert!(!banned(10).await);
        t.finish().await;
    }
}
