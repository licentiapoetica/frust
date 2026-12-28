//! The boards' pages and API ([`crate::boards`]).
//!
//! * `/<board>`, `/<board>/<page>`, `/<board>/catalog`, `/<board>/archive`, `/<board>/thread/<no>`:
//!   [`pages`], called by `app::dispatch` before the router (a board can be called like a folder of
//!   files), in the `chan` frontend. The other frontends go to the thread's normal item page,
//!   unless the boards are apart from the site ([`crate::boards::apart`]): then they open for everyone,
//!   and `/boards` lists them.
//! * `/api/v2/boards/…`: posting ([`post`]), deleting, new posts of threads ([`api`]).
//! * `/admin/boards`: making and changing boards ([`admin`]).
//! * `/mod/boards/post/<board>/<no>`: who wrote a post, bans ([`staff`]).

pub mod admin;
pub mod api;
pub mod pages;
pub mod post;
pub mod staff;
pub mod view;

use crate::http::{Res, Router, json_resp};
use serde_json::json;

pub fn register(r: &mut Router) {
    r.exact(axum::http::Method::GET, "/boards", None, pages::overview);
    admin::register(r);
    api::register(r);
    post::register(r);
    staff::register(r);
}

fn fail(code: u16, msg: &str) -> Res {
    Ok(json_resp(&json!({ "success": false, "msg": msg }), code))
}
