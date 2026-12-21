//! The place of GPS coordinates (tag suggestions for pictures), asked from the service an admin
//! picked (`websrv.location_lookup`, `websrv.location_lookup_url`).

use crate::config::Config;
use crate::proc::{Opts, spawn_with};
use serde_json::Value;
use std::time::Duration;

const DEFAULT: &str = "https://nominatim.openstreetmap.org/reverse?lat={lat}&lon={lon}&format=json&zoom=10&addressdetails=1";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

/// The address to ask; None with the lookup switched off.
fn lookup_url(cfg: &Config, lat: f64, lon: f64) -> Option<String> {
    if cfg.is_false("websrv.location_lookup") {
        return None;
    }
    let url = cfg.str("websrv.location_lookup_url").map(str::trim).filter(|u| !u.is_empty()).unwrap_or(DEFAULT);
    Some(url.replace("{lat}", &crate::util::js_num(lat)).replace("{lon}", &crate::util::js_num(lon)))
}

/// City, state, country and country code from an answer: Nominatim's `address`, the properties of
/// Photon's first feature, or BigDataCloud's plain fields.
fn places_in(v: &Value) -> Vec<String> {
    let a = [&v["address"], &v["features"][0]["properties"], v].into_iter().find(|a| a.is_object()).unwrap_or(v);
    let first = |keys: &[&str]| keys.iter().filter_map(|k| a[*k].as_str()).map(str::trim).find(|t| !t.is_empty()).map(str::to_string);
    let mut out: Vec<String> = vec![];
    for t in [
        first(&["city", "town", "village", "hamlet", "municipality", "locality"]),
        first(&["state", "principalSubdivision"]),
        first(&["country", "countryName"]),
        first(&["country_code", "countrycode", "countryCode"]).map(|c| c.to_uppercase()),
    ]
    .into_iter()
    .flatten()
    {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// Names of the place, best effort: nothing when the service can't be reached. Through the proxy,
/// DNS included.
pub async fn places(cfg: &Config, lat: f64, lon: f64) -> Vec<String> {
    let Some(url) = lookup_url(cfg, lat, lon) else { return vec![] };
    let proxy = crate::media::proxy_url(cfg);
    let args = ["--proxy", &proxy, "-s", "--max-time", "10", "--max-filesize", "1000000", "--user-agent", UA, "--", &url];
    match spawn_with("curl", &args, Opts { timeout: Duration::from_secs(20), quiet: true, ..Default::default() }).await {
        Ok(o) => serde_json::from_slice(&o.stdout).map(|v| places_in(&v)).unwrap_or_default(),
        Err(_) => {
            tracing::warn!("[GEOCODE] The places service could not be asked");
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn asks_the_chosen_service_or_none() {
        let cfg = |y: &str| crate::media::test_cfg(y);
        assert!(lookup_url(&cfg("websrv: {}"), 52.5, 13.25).unwrap().starts_with("https://nominatim.openstreetmap.org/reverse?lat=52.5&lon=13.25&"));
        assert_eq!(lookup_url(&cfg("websrv: { location_lookup: false }"), 1.0, 2.0), None);
        let own = cfg("websrv: { location_lookup_url: 'https://geo.example/{lat}/{lon}?key=k' }");
        assert_eq!(lookup_url(&own, 52.5, -13.25).as_deref(), Some("https://geo.example/52.5/-13.25?key=k"));
    }

    #[test]
    fn reads_the_common_answers() {
        let want = ["Berlin", "Land Berlin", "Germany", "DE"];
        for v in [
            json!({ "address": { "town": "Berlin", "state": "Land Berlin", "country": "Germany", "country_code": "de" } }),
            json!({ "features": [{ "properties": { "city": "Berlin", "state": "Land Berlin", "country": "Germany", "countrycode": "DE" } }] }),
            json!({ "city": "", "locality": "Berlin", "principalSubdivision": "Land Berlin", "countryName": "Germany", "countryCode": "DE" }),
        ] {
            assert_eq!(places_in(&v), want);
        }
        assert!(places_in(&json!({ "error": "x" })).is_empty() && places_in(&json!([])).is_empty());
    }
}
