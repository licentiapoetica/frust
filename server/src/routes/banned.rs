//! `/banned`: whether and why this visitor is banned, from where and until when.

use crate::boards;
use crate::db::RowExt;
use crate::http::{Req, Res, Router, html};
use crate::sql;
use crate::state::AppState;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub fn register(r: &mut Router) {
    r.get(r"^\/banned\/?$", banned);
}

/// The cookie that remembers an account's ban after its session is over: `reason`, `expires` (as
/// text), `until` (the exact time).
const COOKIE: &str = "f0ck_banned";

#[derive(Default)]
struct Ban {
    reason: Option<String>,
    since: Option<String>,
    /// a time, or a text somebody else has formatted already
    expires: Option<String>,
    /// from posting on the boards only, not from the site
    boards_only: bool,
}

/// The value of the [`COOKIE`] for an account that may not log in.
pub fn remember(req: &Req, reason: &str, expires: Option<&str>) {
    let v = json!({ "banned": true, "reason": reason, "until": expires });
    req.set_cookie(format!("{COOKIE}={}; Path=/; Max-Age=31536000; SameSite=Lax", crate::util::encode_uri_component(&v.to_string())));
}

async fn find(st: &AppState, req: &Req, ip: &str) -> anyhow::Result<Option<Ban>> {
    let from_row = |b: &crate::db::Row| Ban {
        reason: b.str("reason").map(str::to_string),
        since: b.str("since").map(str::to_string),
        expires: b.str("expires").map(str::to_string),
        boards_only: false,
    };
    if let Some(fp) = req.session().and_then(|s| s.fingerprint.clone().or_else(|| s.anon_fingerprint.clone())) {
        if let Some(b) = crate::security::is_fingerprint_banned(st, &fp).await {
            return Ok(Some(from_row(&b)));
        }
    }
    if let Some(b) = crate::security::is_ip_banned(st, ip).await {
        return Ok(Some(from_row(&b)));
    }
    if let Some(s) = req.session().filter(|s| s.banned) {
        return Ok(Some(Ban { reason: s.ban_reason.clone(), expires: s.ban_expires.clone(), ..Ban::default() }));
    }
    if req.session().is_none() {
        if let Some(key) = boards::guest_of(req) {
            let row = sql!(
                "SELECT reason, created_at AS since, expires_at AS expires FROM board_bans WHERE guest_key = ",
                key,
                " AND (expires_at IS NULL OR expires_at > now())"
            )
            .fetch_optional(&st.db)
            .await?;
            if let Some(b) = row {
                return Ok(Some(Ban { boards_only: true, ..from_row(&b) }));
            }
        }
        // (when somebody is logged in it is left over from an earlier ban)
        let cookie = req.cookie(COOKIE).and_then(|c| serde_json::from_str::<Value>(&crate::util::decode_lossy(c)).ok());
        if let Some(b) = cookie.filter(|b| ["reason", "banned"].iter().any(|k| crate::config::truthy(&b[*k]))) {
            let text = |k: &str| b[k].as_str().filter(|t| !t.is_empty()).map(str::to_string);
            let ban = Ban { reason: text("reason"), expires: text("until").or_else(|| text("expires")), ..Ban::default() };
            if !time(ban.expires.as_deref()).is_some_and(|t| t < Utc::now()) {
                return Ok(Some(ban));
            }
        }
    }
    Ok(None)
}

fn time(t: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(t?).ok().map(|d| d.with_timezone(&Utc))
}

fn local(t: DateTime<Utc>) -> String {
    crate::tpl::locale_string_str(&t.with_timezone(&chrono::Local), None)
}

/// "3 days" until a ban is over.
pub(crate) fn left(until: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let m = ((until - now).num_seconds().max(0) + 59) / 60;
    let (n, unit) = match m {
        0..=119 => (m.max(1), "minute"),
        120..=2879 => ((m + 30) / 60, "hour"),
        _ => ((m + 720) / 1440, "day"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

async fn banned(st: AppState, req: Req) -> Res {
    // Bans of an address don't apply to admins (app.rs)
    let client_ip = if req.session().is_some_and(|s| s.admin) { String::new() } else { req.real_ip() };
    let ban = find(&st, &req, &client_ip).await?;
    let is_banned = ban.is_some();
    let ban = ban.unwrap_or_default();
    let until = time(ban.expires.as_deref());
    // all of them: the ones this visitor can't see are in the boards' navigation too
    let slugs: Vec<Value> = boards::list(&st).iter().map(|b| json!({ "slug": b.slug })).collect();

    let body = crate::tpl::render(
        &st,
        Some(&req),
        "banned",
        json!({
            "session": req.session_value(),
            "reason": ban.reason.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| "No reason given".into()),
            "since": time(ban.since.as_deref()).map(local),
            "expires": until.map(local).or(ban.expires).unwrap_or_else(|| "Permanent".into()),
            "expires_in": until.map(|u| left(u, Utc::now())),
            "boards_only": ban.boards_only,
            "ban_boards": slugs,
            "isBanned": is_banned,
            "clientIp": client_ip,
            "page_meta": { "title": if is_banned { "Banned" } else { "Ban Status" } }
        }),
    );
    Ok(html(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left() {
        let now = Utc::now();
        let l = |minutes: i64| left(now + chrono::Duration::minutes(minutes), now);
        assert_eq!([l(0), l(1), l(60), l(119)], ["1 minute", "1 minute", "60 minutes", "119 minutes"]);
        assert_eq!([l(120), l(24 * 60), l(48 * 60), l(7 * 24 * 60)], ["2 hours", "24 hours", "2 days", "7 days"]);
    }
}
