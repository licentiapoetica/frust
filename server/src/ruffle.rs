//! Which Ruffle (the Flash player) plays the site's SWFs: the release from npm or einsz's build,
//! which has fixes that aren't upstream yet. Both are installed by scripts/vendor.mjs; the admin
//! picks one at /admin/settings. Only the sandboxed frame (views/flash-frame.html) loads it.

use crate::config::Config;
use crate::state::AppState;

pub const SETTING: &str = "websrv.ruffle_build";

/// The folder of the npm release, below public/s.
const UPSTREAM: &str = "ruffle";
/// The folder of github.com/einsz/ruffle's branch z0r, below public/s.
const Z0R: &str = "ruffle-z0r";

fn installed(cfg: &Config, dir: &str) -> bool {
    cfg.paths.s.join(dir).join("ruffle.js").is_file()
}

/// The setting's options.
pub fn pick_builds(st: &AppState) -> Vec<(String, String)> {
    let fork = if installed(&st.cfg(), Z0R) { "einsz's build (z0r)" } else { "einsz's build (z0r), not installed: run npm run vendor" };
    vec![("upstream".into(), "Upstream".into()), ("z0r".into(), fork.into())]
}

/// The folder below public/s the Flash frame loads Ruffle from. Without the fork's files it is
/// upstream's, so Flash keeps working.
pub fn dir(cfg: &Config) -> &'static str {
    if cfg.str_or(SETTING, "upstream") == "z0r" && installed(cfg, Z0R) { Z0R } else { UPSTREAM }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fork_is_used_when_picked_and_installed() {
        let root = std::env::temp_dir().join(format!("f0ckm-ruffle-{}", std::process::id()));
        let cfg = |yaml: &str| {
            let mut c = crate::media::test_cfg(yaml);
            c.paths.s = root.clone();
            c
        };
        let picked = cfg("websrv: { ruffle_build: z0r }");
        assert_eq!(dir(&picked), UPSTREAM, "not installed");
        std::fs::create_dir_all(root.join(Z0R)).unwrap();
        std::fs::write(root.join(Z0R).join("ruffle.js"), "").unwrap();
        let used = dir(&picked);
        let default = dir(&cfg("websrv: {}"));
        let upstream = dir(&cfg("websrv: { ruffle_build: upstream }"));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!((used, default, upstream), (Z0R, UPSTREAM, UPSTREAM));
    }
}
