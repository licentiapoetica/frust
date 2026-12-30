//! Fuzzy tag search scoring (port of src/inc/routeinc/search.mjs).
//!
//! Works on UTF-16 code units like the JavaScript original, so scores are identical.

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

fn units(s: &str) -> Vec<u16> {
    s.nfc().collect::<String>().to_lowercase().encode_utf16().collect()
}

/// Score of `word` against `tag` (0 = no match).
pub fn score(tag: &str, word: &str) -> f64 {
    let s = units(tag);
    let w = units(word);
    let mut rscore = 0.0;
    let mut startat = 0usize;
    for &c in &w {
        let Some(idx) = s.get(startat..).and_then(|rest| rest.iter().position(|&x| x == c)).map(|p| p + startat) else {
            return 0.0;
        };
        let mut cscore = if startat == idx {
            0.7
        } else {
            let mut v = 0.1;
            if idx > 0 && s[idx - 1] == u16::from(b' ') {
                v += 0.8;
            }
            v
        };
        if s[idx] == c {
            cscore += 0.1;
        }
        rscore += cscore;
        startat = idx + 1;
    }
    let mut score = 0.5 * (rscore / s.len() as f64 + rscore / w.len() as f64);
    if w.first() == s.first() && score < 0.85 {
        score += 0.15;
    }
    score
}

/// How many of the visitor's own newest tags go first in the suggestions.
const OWN_FIRST: usize = 3;

/// The best `total` suggestions for `word` among `rows` (tags the database found, most used first),
/// each with its `score`:
/// 1. the tag typed in full, then the newest ones the visitor has used (`own`, by `id`);
/// 2. half of the other places for the most used, half for the best matches among the rest, so
///    that a rarely used tag is found next to many popular ones.
///
/// The database ignores accents, spaces and punctuation (`normalized` contains `slug`, `word`
/// normalized), so a tag spelled differently than typed is scored by those ("pokemon" → "Pokémon").
/// `own`, `id` and `slug` are taken out. `by_score` sorts the second part by score.
pub fn suggest(rows: Vec<Value>, word: &str, total: usize, by_score: bool) -> Vec<Value> {
    let word = word.trim();
    let typed = units(word);
    let mut newest: Vec<i64> = rows.iter().filter(|r| r["own"] == true).filter_map(|r| r["id"].as_i64()).collect();
    newest.sort_unstable_by(|a, b| b.cmp(a));
    newest.truncate(OWN_FIRST);

    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for mut row in rows {
        let tag = row["tag"].as_str().unwrap_or("");
        let (normalized, slug) = (row["normalized"].as_str().unwrap_or(""), row["slug"].as_str().unwrap_or(""));
        let mut sc = score(tag, word);
        if sc <= 0.0 && !slug.is_empty() {
            sc = score(normalized, slug);
        }
        // (NaN too)
        if !matches!(sc.partial_cmp(&0.0), Some(std::cmp::Ordering::Greater)) {
            continue;
        }
        let full = units(tag) == typed || (!slug.is_empty() && normalized == slug);
        let rank = if full { Some(0) } else { newest.iter().position(|&id| row["id"] == id).map(|p| p + 1) };
        if let Some(m) = row.as_object_mut() {
            for k in ["own", "id", "slug"] {
                m.remove(k);
            }
            m.insert("score".into(), json!(sc));
        }
        match rank {
            Some(rank) => first.push((rank, row)),
            None => rest.push((sc, row)),
        }
    }
    first.sort_by_key(|(rank, _)| *rank);
    let mut out: Vec<Value> = first.into_iter().map(|(_, r)| r).take(total).collect();

    let places = total - out.len();
    if rest.len() > places {
        let mut others = rest.split_off(places.div_ceil(2));
        others.sort_by(|a, b| b.0.total_cmp(&a.0));
        rest.extend(others.into_iter().take(places / 2));
    }
    if by_score {
        // (stable: equally good ones stay most used first)
        rest.sort_by(|a, b| b.0.total_cmp(&a.0));
    }
    out.extend(rest.into_iter().map(|(_, r)| r));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_newest_tags_go_first() {
        let mut rows: Vec<Value> = (0..40).map(|i| json!({ "id": i, "own": i < 2, "tag": format!("cat number {i}") })).collect();
        rows.push(json!({ "id": 50, "own": true, "tag": "a very long tag about a cat" }));
        rows.push(json!({ "id": 3, "own": false, "tag": "Cat" }));
        for by_score in [true, false] {
            let got = suggest(rows.clone(), "cat", 15, by_score);
            let tags: Vec<&str> = got.iter().filter_map(|r| r["tag"].as_str()).collect();
            assert_eq!(got.len(), 15);
            assert_eq!(tags[..4], ["Cat", "a very long tag about a cat", "cat number 1", "cat number 0"]);
            assert!(got.iter().all(|r| r.get("own").is_none() && r.get("id").is_none()));
        }
    }

    #[test]
    fn a_new_tag_is_picked_next_to_popular_ones() {
        let mut rows: Vec<Value> = (0..40).map(|i| json!({ "tag": format!("some pink thing {i}") })).collect();
        rows.push(json!({ "tag": "pinkii" }));
        let got = suggest(rows.clone(), "pink", 15, false);
        assert_eq!(got.len(), 15);
        assert!((0..8).all(|i| got[i]["tag"] == rows[i]["tag"]));
        assert_eq!(got[8]["tag"], "pinkii");
        assert_eq!(suggest(rows, "pink", 15, true)[0]["tag"], "pinkii");
    }

    /// Everything the database found is suggested, however it is spelled.
    #[test]
    fn spelling_does_not_hide_tags() {
        for (tag, normalized, typed, slug) in [
            ("Pokémon", "pokemon", "pokemon", "pokemon"),
            ("half-life", "halflife", "half life", "halflife"),
            ("big tits", "bigtits", "big-ti", "bigti"),
            ("Preußens Gloria", "preussensgloria", "preussen", "preussen"),
        ] {
            let got = suggest(vec![json!({ "id": 1, "tag": tag, "normalized": normalized, "slug": slug })], typed, 15, true);
            assert_eq!(got.len(), 1, "{typed}");
            assert_eq!(got[0]["tag"], tag);
        }
        // nothing but punctuation typed: the database finds everything
        assert!(suggest(vec![json!({ "id": 1, "tag": "cat", "normalized": "cat", "slug": "" })], "!!", 15, true).is_empty());
    }

    #[test]
    fn scores() {
        assert_eq!(score("abc", "x"), 0.0);
        assert!(score("cat", "cat") > score("concatenate", "cat"));
        // empty word: rscore / 0 → NaN in JS as well
        assert!(score("cat", "").is_nan());
        let r = suggest(serde_json::from_value(json!([{"tag": "dog"}, {"tag": "cat"}, {"tag": "catalog"}])).unwrap(), "cat", 15, true);
        assert_eq!(r[0]["tag"], "cat");
        assert_eq!(r.len(), 2);
    }
}

#[cfg(test)]
mod parity {
    use super::*;

    /// Values computed with the old search.mjs.
    #[test]
    fn matches_js() {
        let r = suggest(
            serde_json::from_value(json!([{"tag":"cat"},{"tag":"concatenate"},{"tag":"Ünïcode cat"},{"tag":"big cat"},{"tag":"c a t"}])).unwrap(),
            "cat",
            15,
            true,
        );
        let got: Vec<(String, f64)> = r.iter().map(|x| (x["tag"].as_str().unwrap().to_string(), x["score"].as_f64().unwrap())).collect();
        let want = [
            ("cat", 0.95),
            ("c a t", 0.8966666666666666),
            ("big cat", 0.619047619047619),
            ("concatenate", 0.5318181818181817),
            ("Ünïcode cat", 0.2545454545454545),
        ];
        assert_eq!(got.len(), want.len());
        for ((t, s), (wt, ws)) in got.iter().zip(want) {
            assert_eq!(t, wt);
            assert_eq!(*s, ws, "{t}");
        }
    }
}
