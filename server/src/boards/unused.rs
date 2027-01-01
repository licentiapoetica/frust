//! What the admin panel greys out in `chan` ([`in_chan`]: the admin looks at the site in it, or it is
//! the site's own frontend): the options that only matter for classic uploads (tags, lists, item pages, the grid) or for another
//! frontend's look. They stay usable, since visitors may still switch frontends.
//!
//! Only what the boards and the pages chan links to really don't use belongs here. In doubt leave it
//! out: a greyed option that does something is worse than one too many in full colour. Not here on
//! purpose, although they sound like it: the approval queue, video sound, PDF, Flash and archive
//! uploads, the site chat, the chat bots (they announce new threads) and the default theme (the
//! maintenance page has it).

use crate::config::Config;
use crate::http::Req;
use crate::perms::P;
use crate::state::AppState;
use serde_json::{Map, Value, json};

/// Settings (crate::site_config) without effect in chan.
const SETTINGS: &[&str] = &[
    // lists, uploads by form or link, item pages
    "websrv.halls_enabled",
    "websrv.userhalls_enabled",
    "websrv.enable_userhall_image_upload",
    "websrv.albums_enabled",
    "websrv.enable_item_title",
    "websrv.enable_oc",
    "websrv.abyss_enabled",
    "websrv.meme_creator",
    "websrv.enable_youtube_upload",
    "websrv.enable_dynamic_thumbs",
    "main.upload_limit",
    "guest_posting.upload",
    "guest_posting.tag",
    "main.downloads_per_user",
    "websrv.web_url_upload",
    "main.youtube_direct",
    "main.ytdlp_height",
    "main.ytdlp_fps",
    "main.ytdlp_codec",
    "main.ytdlp_video_kbit",
    "main.ytdlp_audio_codec",
    "main.ytdlp_audio_kbit",
    "main.ytdlp_max_minutes",
    "main.ytdlp_rate_kb",
    "websrv.web_meta_extraction",
    "websrv.location_lookup",
    "websrv.location_lookup_url",
    "websrv.bypass_duplicate_check",
    "enable_private_uploads",
    "default_upload_visibility",
    "allow_user_upload_visibility",
    "enable_expiring_uploads",
    "websrv.shitpost_mode",
    "websrv.shitpost_require_rating",
    "websrv.shitpost_min_tags",
    "websrv.show_mime_picker",
    // comments under items (a board's posts have their own form, files and limits)
    "websrv.allow_fileupload_comments",
    "websrv.enable_comment_polls",
    "websrv.comment_polls_unvote",
    "websrv.enable_danmaku",
    "websrv.embed_youtube_in_comments",
    "websrv.default_comment_display_mode",
    "websrv.fileupload_comments_multifile",
    "websrv.fileupload_comments_max",
    "websrv.fileupload_comments_size",
    "websrv.fileupload_comments_mimes",
    "websrv.user_banner_enabled",
    "websrv.comment_banner_enabled",
    "websrv.comment_banner_max_height",
    // guests: a thread always has its board's rating, and there are no tags or type filters
    "websrv.public_untagged",
    "websrv.expose_repost_links_to_guests",
    "anonymous_permissions.exclude_tags",
    "anonymous_permissions.allowed_mimes",
    // f0ckm's look
    "websrv.enable_autoplay",
    "websrv.enable_swiping",
    "websrv.hide_sidebar_default",
    "websrv.sidebar_comments_max",
    "websrv.themes",
    "websrv.default_font",
    "websrv.default_thumb_size",
    "websrv.eps",
    "websrv.background",
    "websrv.user_alternative_infobox",
    "websrv.user_alternative_steuerung",
    "onara",
    // (chan opens a new page per item)
    "websrv.video_echo.level",
    "websrv.video_echo.length",
    "websrv.video_echo.tone",
    "websrv.video_echo.next",
    "websrv.phrases",
    // uploads through the chat bots
    "main.trigger",
    "main.upload_channel_keyword",
    "main.bot_youtube_download",
    // the mirror makes classic uploads
    "remote.enabled",
    "remote.mode",
    "remote.types",
    "remote.keep_ids",
    "remote.interval",
    "remote.watch",
    "remote.redact_src",
    "remote.store_media",
    "remote.max_media_mb",
    "remote.push_tags",
    "remote.push_uploads",
];

/// The same, except that the gate of a private society (shared by every frontend) shows them.
const SETTINGS_BUT_GATE: &[&str] = &["websrv.default_layout", "websrv.show_content_warning", "websrv.show_koepfe", "websrv.koepfe"];

/// Permissions that only classic uploads ask for. The boards ask for `board_post`, `upload_large`,
/// `upload_skip_approval`, `report` and the moderators' powers.
const PERMS: &[P] = &[
    P::Upload,
    P::UploadUrl,
    P::UploadUnlimited,
    P::EditOwnItems,
    P::Comment,
    P::CommentFiles,
    P::CommentFilesAlways,
    P::CommentPoll,
    P::PollVote,
    P::CommentDelete,
    P::Fav,
    P::Tag,
    P::Rate,
    P::RateAny,
    P::Lists,
    P::Meme,
    P::Chan,
    P::ModTags,
    P::ModLists,
];

/// chan is the frontend of this request (picked by the admin themselves) or the site's own.
pub fn in_chan(st: &AppState, req: Option<&Req>) -> bool {
    let cfg = st.cfg();
    cfg.str("websrv.frontend") == Some("chan") || crate::tpl::frontend_for(st, &cfg, req) == "chan"
}

/// The setting does nothing in chan. `chan`: [`in_chan`].
pub fn setting(chan: bool, cfg: &Config, key: &str) -> bool {
    chan && (SETTINGS.contains(&key) || (SETTINGS_BUT_GATE.contains(&key) && !cfg.truthy("websrv.private_society")))
}

/// `{ perm key: true }` for every permission that does nothing in chan (admin pages). `chan`: [`in_chan`].
pub fn perms_json(chan: bool) -> Value {
    if !chan {
        return json!({});
    }
    Value::Object(PERMS.iter().map(|p| (crate::perms::info(*p).key.to_string(), json!(true))).collect::<Map<_, _>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(private: bool) -> Config {
        crate::media::test_cfg(&format!("websrv: {{ private_society: {private} }}"))
    }

    #[test]
    fn listed_settings_exist_once() {
        let mut seen = std::collections::HashSet::new();
        for k in SETTINGS.iter().chain(SETTINGS_BUT_GATE) {
            assert!(crate::site_config::SETTINGS.iter().any(|s| s.key == *k), "no setting {k}");
            assert!(seen.insert(k), "{k} twice");
        }
    }

    #[test]
    fn only_in_chan() {
        let open = cfg(false);
        assert!(setting(true, &open, "websrv.halls_enabled") && setting(true, &open, "websrv.show_koepfe"));
        assert!(!setting(true, &open, "websrv.frontend") && !setting(true, &open, "websrv.require_video_sound"));
        assert!(!setting(true, &cfg(true), "websrv.show_koepfe"), "the gate shows them");
        assert!(perms_json(true)["tag"] == json!(true) && perms_json(true)["board_post"].is_null());
        assert!(!setting(false, &open, "websrv.halls_enabled") && perms_json(false) == json!({}));
    }
}
