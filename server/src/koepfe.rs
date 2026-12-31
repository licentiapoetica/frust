//! Köpfe: the random picture that peeks in (`websrv.show_koepfe`, public/s/js/koepfe.js). Admins
//! upload and delete the pictures on the settings page (Appearance, Köpfe). `websrv.koepfe` holds
//! picture addresses from before uploads: they show along with the uploads and can only be removed.

use crate::config::Config;
use serde_json::{Value, json};

const EXTS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif"];

fn is_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    EXTS.iter().any(|e| lower.ends_with(e))
}

/// The uploaded pictures' file names, sorted.
pub fn files(cfg: &Config) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(&cfg.paths.koepfe) else { return vec![] };
    let mut v: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| is_image(n)).collect();
    v.sort();
    v
}

/// The addresses in `websrv.koepfe`.
pub fn addresses(cfg: &Config) -> Vec<String> {
    cfg.str_list("websrv.koepfe").unwrap_or_default()
}

/// Every picture as `{ filename, url }`, uploads first; an address is its own `filename`.
pub fn pictures(cfg: &Config) -> Vec<Value> {
    let uploads = files(cfg).into_iter().map(|f| json!({ "filename": f, "url": format!("/s/koepfe/{f}") }));
    uploads.chain(addresses(cfg).into_iter().map(|u| json!({ "filename": u, "url": u }))).collect()
}

/// Every picture's address, for the page script.
pub fn urls(cfg: &Config) -> Vec<Value> {
    pictures(cfg).into_iter().map(|p| p["url"].clone()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn image_names() {
        assert!(super::is_image("A.JPG") && super::is_image("x.avif") && !super::is_image("x.svg"));
    }
}
