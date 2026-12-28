//! The numbers of posts. Every board counts its own from 1 (`boards.last_no`; the database gives them out:
//! triggers `board_post_number` and `board_thread_moved`), so a number says nothing without its board.
//! A number is never given out twice, and a thread that is moved gets new ones on its new board
//! (`board_moves` keeps the old ones, so links lead on).
//!
//! Inside, a post is its comment's id: in the other frontends, in reports, notifications and live events,
//! and in the text of posts, where a quote is kept as `>>` and the id. [`stored`] makes that of what was
//! typed (`>>5`, `>>>/b/5`), [`shown`] and `view::link_quotes` show the number again.

use super::Board;
use crate::db::RowExt;
use crate::sql;
use crate::state::AppState;
use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use std::collections::{HashMap, HashSet};

/// A post by its number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// The comment's id
    pub id: i64,
    pub item_id: i64,
    /// Its number now (another one than asked for when its thread was moved)
    pub no: i64,
}

/// Post `no` of a board.
pub async fn find(st: &AppState, b: &Board, no: i64) -> anyhow::Result<Option<Found>> {
    let Ok(no) = i32::try_from(no) else { return Ok(None) };
    let row = sql!(
        "SELECT p.comment_id, p.item_id, p.no FROM board_posts p WHERE p.comment_id = COALESCE((SELECT comment_id FROM board_posts WHERE board_id = ",
        b.id as i32,
        " AND no = ",
        no,
        "), (SELECT comment_id FROM board_moves WHERE board_id = ",
        b.id as i32,
        " AND no = ",
        no,
        ")) AND p.no IS NOT NULL"
    )
    .fetch_optional(&st.db)
    .await?;
    Ok(row.and_then(|r| Some(Found { id: r.i64("comment_id")?, item_id: r.i64("item_id")?, no: r.i64("no")? })))
}

static KEPT: Lazy<Regex> = Lazy::new(|| Regex::new(r">>(\d+)").expect("quote regex"));

/// The posts a text quotes (comment ids), each once. A quote of a number nobody had is kept as `>>0…`.
pub fn quoted(content: &str) -> Vec<i32> {
    let mut v: Vec<i32> = KEPT.captures_iter(content).filter(|c| !c[1].starts_with('0')).filter_map(|c| c[1].parse().ok()).collect();
    v.sort_unstable();
    v.dedup();
    v.truncate(50);
    v
}

/// A text as it is typed on board `b`, as it is kept.
pub async fn stored(st: &AppState, b: &Board, text: &str) -> anyhow::Result<String> {
    static TYPED: Lazy<Regex> = Lazy::new(|| Regex::new(r">>(?:>/([a-z0-9]{1,16})/)?(\d+)").expect("typed quote regex"));
    let board = |c: &Captures| match c.get(1) {
        Some(slug) => super::find(st, slug.as_str()),
        None => Some(b.clone()),
    };
    let mut ids: HashMap<(i64, i64), Option<i64>> = HashMap::new();
    for c in TYPED.captures_iter(text) {
        let (Some(on), Ok(no)) = (board(&c), c[2].parse::<i64>()) else { continue };
        if ids.len() < 100 && !ids.contains_key(&(on.id, no)) {
            ids.insert((on.id, no), find(st, &on, no).await?.map(|p| p.id));
        }
    }
    let out = TYPED.replace_all(text, |c: &Captures| {
        let id = board(c).zip(c[2].parse::<i64>().ok()).and_then(|(on, no)| ids.get(&(on.id, no)).copied().flatten());
        match (id, c.get(1)) {
            (Some(id), _) => format!(">>{id}"),
            (None, None) => format!(">>0{}", &c[2]),
            (None, Some(_)) => c[0].to_string(),
        }
    });
    Ok(out.into_owned())
}

/// A quoted post.
#[derive(Debug, Clone)]
pub struct Target {
    pub board: Board,
    pub no: i64,
    /// Its thread's number
    pub thread: i64,
    /// Not deleted
    pub live: bool,
}

impl Target {
    pub fn url(&self) -> String {
        self.board.post_path(self.thread, self.no)
    }
    /// `>>5`, or `>>>/b/5` on another board than `b`.
    pub fn label(&self, b: &Board) -> String {
        if self.board.id == b.id { format!(">>{}", self.no) } else { format!(">>>/{}/{}", self.board.slug, self.no) }
    }
}

/// By comment id.
pub type Targets = HashMap<i64, Target>;

/// What these texts quote.
pub async fn targets(st: &AppState, texts: impl Iterator<Item = &str>) -> anyhow::Result<Targets> {
    let ids: HashSet<i32> = texts.flat_map(quoted).collect();
    if ids.is_empty() {
        return Ok(Targets::new());
    }
    let q = sql!(
        "SELECT p.comment_id, p.board_id, p.no, o.no AS thread_no, (i.active AND NOT i.is_deleted AND NOT COALESCE(c.is_deleted, false)) AS live
           FROM board_posts p JOIN comments c ON c.id = p.comment_id JOIN items i ON i.id = p.item_id JOIN board_posts o ON o.item_id = p.item_id AND o.is_op
          WHERE p.comment_id = ANY(",
        ids.into_iter().collect::<Vec<_>>(),
        "::int[])"
    );
    Ok(q.fetch_all(&st.db)
        .await?
        .iter()
        .filter_map(|r| {
            let board = super::by_id(st, r.i64("board_id")?)?;
            Some((r.i64("comment_id")?, Target { board, no: r.i64("no")?, thread: r.i64("thread_no")?, live: r.bool("live") }))
        })
        .collect())
}

/// A kept text with the numbers as they are read on board `b`, still as plain text.
pub fn shown(text: &str, b: &Board, quotes: &Targets) -> String {
    KEPT.replace_all(text, |c: &Captures| match (c[1].strip_prefix('0'), c[1].parse().ok().and_then(|id: i64| quotes.get(&id))) {
        (Some(no), _) if !no.is_empty() => format!(">>{no}"),
        (None, Some(t)) => t.label(b),
        _ => c[0].to_string(),
    })
    .into_owned()
}
