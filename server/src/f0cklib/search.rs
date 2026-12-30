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

/// `search(obj, word)`: rows with a `tag` key, scored, without non-matches, best first.
/// `None` for non-list input (the old function returned `false`).
pub fn search(rows: &Value, word: &str) -> Option<Vec<Value>> {
    let list = rows.as_array()?;
    let mut out: Vec<Value> = list
        .iter()
        .filter_map(|row| {
            let tag = row.get("tag").and_then(Value::as_str).unwrap_or("");
            let sc = score(tag, word);
            let mut r = match row {
                Value::Object(m) => m.clone(),
                _ => serde_json::Map::new(),
            };
            // NaN > 0 is false, as in JS
            (sc > 0.0).then(|| {
                r.insert("score".into(), json!(sc));
                Value::Object(r)
            })
        })
        .collect();
    // Array.prototype.sort is stable
    out.sort_by(|a, b| {
        let (x, y) = (a["score"].as_f64().unwrap_or(0.0), b["score"].as_f64().unwrap_or(0.0));
        y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal)
    });
    Some(out)
}

/// The `total` rows worth suggesting for `word`, in their old order: the first half stays as it is
/// (`rows` come most used first), the other half are the best matches among the rest. A new tag,
/// used once, is found next to many popular ones that way.
pub fn pick(rows: Vec<Value>, word: &str, total: usize) -> Vec<Value> {
    if rows.len() <= total {
        return rows;
    }
    let used = total.div_ceil(2);
    let mut rest: Vec<(usize, f64)> =
        rows.iter().enumerate().skip(used).map(|(i, r)| (i, score(r.get("tag").and_then(Value::as_str).unwrap_or(""), word))).collect();
    rest.sort_by(|a, b| b.1.total_cmp(&a.1));
    let keep: std::collections::HashSet<usize> = (0..used).chain(rest.into_iter().take(total - used).map(|(i, _)| i)).collect();
    rows.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, r)| r).collect()
}

/// How many of the visitor's own newest tags go first in the suggestions.
const OWN_FIRST: usize = 3;

/// The suggestions for `word`, scored: the tag typed in full, then the newest tags the visitor has
/// used (`own`, by `id`; both keys are taken out), then what [`pick`] chooses, `total` in all.
/// `rows` come most used first; `by_score` sorts the last part by score instead.
pub fn suggest(rows: Vec<Value>, word: &str, total: usize, by_score: bool) -> Vec<Value> {
    let word = word.trim();
    let mut newest: Vec<i64> = rows.iter().filter(|r| r["own"] == true).filter_map(|r| r["id"].as_i64()).collect();
    newest.sort_unstable_by(|a, b| b.cmp(a));
    newest.truncate(OWN_FIRST);
    let typed = units(word);
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for mut row in rows {
        let tag = row["tag"].as_str().unwrap_or("").to_string();
        let rank = if units(&tag) == typed { Some(0) } else { newest.iter().position(|&id| row["id"] == id).map(|p| p + 1) };
        if let Some(m) = row.as_object_mut() {
            m.remove("own");
            m.remove("id");
        }
        match rank {
            Some(rank) => {
                row["score"] = json!(score(&tag, word));
                first.push((rank, row));
            }
            None => rest.push(row),
        }
    }
    first.sort_by_key(|(rank, _)| *rank);
    let mut out: Vec<Value> = first.into_iter().map(|(_, r)| r).take(total).collect();
    let rest = pick(rest, word, total - out.len());
    out.extend(if by_score { search(&Value::Array(rest), word).unwrap_or_default() } else { rest });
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
        let got = pick(rows.clone(), "pink", 15);
        assert_eq!(got.len(), 15);
        assert_eq!(got[..8], rows[..8]);
        assert_eq!(got[14]["tag"], "pinkii");
        assert_eq!(pick(rows[..3].to_vec(), "pink", 15), rows[..3]);
    }

    #[test]
    fn scores() {
        assert_eq!(score("abc", "x"), 0.0);
        assert!(score("cat", "cat") > score("concatenate", "cat"));
        // empty word: rscore / 0 → NaN in JS as well
        assert!(score("cat", "").is_nan());
        let r = search(&json!([{"tag": "dog"}, {"tag": "cat"}, {"tag": "catalog"}]), "cat").unwrap();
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
        let r = search(&json!([{"tag":"cat"},{"tag":"concatenate"},{"tag":"Ünïcode cat"},{"tag":"big cat"},{"tag":"c a t"}]), "cat").unwrap();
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
