//! The file names of the items' thumbnails and cover arts: `t/<name>.webp`, `t/<name>_blur.webp` and
//! `ca/<name>.webp` (also in the pending and deleted folders).
//!
//! The name looks as random as the media files' names, so nobody finds the pictures of unlisted
//! items by counting. It isn't stored: it is made from the item's id with a secret key that only the
//! database has ([`init`]), and [`id_of`] turns it back, which is how the access checks know the item
//! behind `/t/…`. 12 bytes of HMAC over the id, then the id masked with an HMAC over those: a name
//! nobody was given can't be guessed, and a made up one is no item's.
//!
//! Album entries' pictures have the stem of their media file, which is random already.
//!
//! Whoever is given a name can see the picture (as far as the rating allows), so it only goes to
//! someone who may see the item: never next to the id of an unlisted item whose link is withheld.

use crate::sql;
use crate::state::AppState;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// In `site_settings`. Lost, all thumbnails have to be made again (`f0ckm regen --all`).
pub const SETTING: &str = "secret:thumb_names";
static KEY: OnceLock<Vec<u8>> = OnceLock::new();

fn key() -> &'static [u8] {
    #[cfg(test)]
    KEY.get_or_init(|| b"the key of the tests".to_vec());
    KEY.get().expect("thumbs::init comes before the first thumbnail")
}

fn mac(what: &str, data: &[u8]) -> Vec<u8> {
    let mut m = what.as_bytes().to_vec();
    m.extend_from_slice(data);
    hex::decode(crate::util::hmac_sha256_hex(key(), &m)).unwrap_or_default()
}

fn mask(tag: &[u8], id: [u8; 4]) -> [u8; 4] {
    let m = mac("id:", tag);
    std::array::from_fn(|i| id[i] ^ m[i])
}

/// The name of item `id`'s pictures, without folder and extension: 32 hex digits.
pub fn stem(id: impl Into<i64>) -> String {
    let id = (id.into() as i32).to_be_bytes();
    let tag = &mac("name:", &id)[..12];
    hex::encode([tag, &mask(tag, id)].concat())
}

/// `<name>.webp`
pub fn file(id: impl Into<i64>) -> String {
    format!("{}.webp", stem(id))
}

/// `<name>_blur.webp`
pub fn blur_file(id: impl Into<i64>) -> String {
    format!("{}_blur.webp", stem(id))
}

/// `<name>_board.webp`: the whole picture (not cut to a square) for a thread on a board
/// ([`crate::boards`]).
pub fn board_file(id: impl Into<i64>) -> String {
    format!("{}_board.webp", stem(id))
}

/// `<name>_pre.webp`: a small preview of the whole picture ([`crate::media::preview`]).
pub fn preview_file(id: impl Into<i64>) -> String {
    format!("{}_pre.webp", stem(id))
}

/// `<name>_pre_blur.webp`
pub fn preview_blur_file(id: impl Into<i64>) -> String {
    format!("{}_pre_blur.webp", stem(id))
}

/// Everything item `id` can have in `t/`.
pub fn all_files(id: i64) -> Vec<String> {
    vec![file(id), blur_file(id), board_file(id), preview_file(id), preview_blur_file(id)]
}

/// A picture's name without what says which of the item's pictures it is.
pub fn base_of(stem: &str) -> &str {
    let s = stem.strip_suffix("_blur").unwrap_or(stem);
    s.strip_suffix("_board").or_else(|| s.strip_suffix("_pre")).unwrap_or(s)
}

/// `/t/<name>.webp`
pub fn url(id: impl Into<i64>) -> String {
    format!("/t/{}", file(id))
}

/// The item whose [`stem`] this is.
pub fn id_of(stem: &str) -> Option<i64> {
    // (one spelling only: a name in capitals isn't the file's)
    if stem.len() != 32 || !stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let raw = hex::decode(stem).ok()?;
    let (tag, masked) = raw.split_at(12);
    let id = mask(tag, masked.try_into().ok()?);
    crate::util::ct_eq(&hex::encode(&mac("name:", &id)[..12]), &stem[..24]).then(|| i32::from_be_bytes(id).into())
}

/// The key from the database (made on the first start), then the files that still have their old
/// names get the new ones. Before anything uses a thumbnail; safe to run on several servers at once.
pub async fn init(st: &AppState) -> Result<()> {
    let new = crate::util::random_hex(32);
    sql!("INSERT INTO site_settings (key, value) VALUES (", SETTING, ", ", new, ") ON CONFLICT (key) DO NOTHING")
        .execute(&st.db)
        .await
        .context("the key of the thumbnail names")?;
    let stored: Option<String> =
        sql!("SELECT value FROM site_settings WHERE key = ", SETTING).fetch_scalar(&st.db).await.context("the key of the thumbnail names")?;
    let key = stored.and_then(|k| hex::decode(k).ok()).filter(|k| k.len() == 32).context("site_settings has no usable secret:thumb_names")?;
    let _ = KEY.set(key);
    rename_old(st).await
}

/// `<id>.webp` and `<id>_blur.webp`, as all of them were called before.
fn old_name(file: &str) -> Option<(i64, bool)> {
    let s = file.strip_suffix(".webp")?;
    let (n, blur) = s.strip_suffix("_blur").map_or((s, false), |n| (n, true));
    if n.is_empty() || (n.len() > 1 && n.starts_with('0')) || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse::<i32>().ok().map(|id| (id.into(), blur))
}

/// `<id>.webp` / `<id>_blur.webp` -> the name the file has.
pub fn by_id(file: &str) -> Option<String> {
    old_name(file).map(|(id, blur)| if blur { blur_file(id) } else { self::file(id) })
}

async fn rename_old(st: &AppState) -> Result<()> {
    let p = &st.cfg().paths;
    let mut dirs = vec![p.t.clone(), p.ca.clone()];
    dirs.extend([&p.pending, &p.deleted].iter().flat_map(|d| [d.join("t"), d.join("ca")]));
    // An album entry's file can be called like a number too (imported ones), and so is its picture
    let entries: Vec<String> = sql!(r"SELECT dest FROM album_items WHERE dest ~ '^\d+\.'").fetch_scalar_list(&st.db).await?;
    let keep: HashSet<String> = entries.iter().map(|d| crate::media::mime::file_stem(d).to_string()).collect();
    let (done, failed) = tokio::task::spawn_blocking(move || rename_in(&dirs, &keep)).await?;
    if done > 0 {
        tracing::info!("[THUMBS] Gave {done} thumbnails and cover arts their new names");
    }
    if failed > 0 {
        tracing::error!("[THUMBS] {failed} thumbnails and cover arts couldn't be renamed and won't show; tried again at the next start");
    }
    Ok(())
}

fn rename_in(dirs: &[PathBuf], keep: &HashSet<String>) -> (usize, usize) {
    let (mut done, mut failed) = (0, 0);
    for dir in dirs {
        // The names first: renaming while reading a folder can list a file twice
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        let names: Vec<String> = rd.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        for name in names {
            let Some((id, blur)) = old_name(&name) else { continue };
            if keep.contains(&id.to_string()) {
                continue;
            }
            let to = dir.join(if blur { blur_file(id) } else { file(id) });
            match rename_one(&dir.join(&name), &to) {
                Ok(()) => done += 1,
                // another server was faster
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    failed += 1;
                    if failed <= 5 {
                        tracing::error!("[THUMBS] {}: {e}", dir.join(&name).display());
                    }
                }
            }
        }
    }
    (done, failed)
}

/// A picture that is there under the new name is the newer one and stays.
fn rename_one(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::metadata(to).is_ok_and(|m| m.len() > 0) { std::fs::remove_file(from) } else { std::fs::rename(from, to) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_back() {
        let mut seen = HashSet::new();
        for id in (0..2000).chain([56_660, i32::MAX as i64]) {
            let s = stem(id);
            assert!(s.len() == 32 && seen.insert(s.clone()), "{s}");
            assert_eq!(id_of(&s), Some(id));
        }
        for f in all_files(7) {
            assert_eq!(id_of(base_of(f.strip_suffix(".webp").unwrap())), Some(7), "{f}");
        }
        let s = stem(7);
        for i in 0..32 {
            let mut c = s.clone().into_bytes();
            c[i] = if c[i] == b'0' { b'1' } else { b'0' };
            assert_eq!(id_of(std::str::from_utf8(&c).unwrap()), None, "changed at {i}");
        }
        for no in ["7", "", "7_blur", &s.to_uppercase().replace(|c: char| c.is_ascii_digit(), "A"), &s[1..], &format!("{s}0")] {
            assert_eq!(id_of(no), None, "{no}");
        }
    }

    #[test]
    fn old_files_are_renamed() {
        let d = std::env::temp_dir().join(format!("f0ckm-thumbs-{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(&d).unwrap();
        for (n, c) in [("5.webp", "5"), ("5_blur.webp", "5b"), ("6.webp", "old"), ("77.webp", "entry"), ("cf_1.webp", "c"), ("0a1b.webp", "a"), ("8.png", "p")]
        {
            std::fs::write(d.join(n), c).unwrap();
        }
        std::fs::write(d.join(file(6)), "new").unwrap();
        let keep = HashSet::from(["77".to_string()]);
        let dirs = [d.clone(), d.join("missing")];
        assert_eq!(rename_in(&dirs, &keep), (3, 0));
        assert_eq!(rename_in(&dirs, &keep), (0, 0), "a second time there is nothing to do");
        let read = |n: &str| std::fs::read_to_string(d.join(n)).ok();
        assert_eq!(read(&file(5)).as_deref(), Some("5"));
        assert_eq!(read(&blur_file(5)).as_deref(), Some("5b"));
        assert_eq!(read(&file(6)).as_deref(), Some("new"));
        assert!(["5.webp", "5_blur.webp", "6.webp"].iter().all(|n| read(n).is_none()));
        assert!(["77.webp", "cf_1.webp", "0a1b.webp", "8.png"].iter().all(|n| read(n).is_some()));
        std::fs::remove_dir_all(d).unwrap();
    }
}
