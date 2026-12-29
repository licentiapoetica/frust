//! The converter of /encoding: the ffmpeg command for the smallest file that still looks good, under a
//! size if one is wanted.

use serde_json::{Value, json};

const MIB: f64 = 1024.0 * 1024.0;
/// Part of the wanted size that is planned with: the rest is for the MP4's index and for the
/// encoder being a little off, as the file must not end up over a limit.
const USABLE: f64 = 0.965;
/// x264's quality (`-crf`): hardly to be told from the original, and a small file.
const QUALITY: u32 = 23;
/// With this many times the bitrate of [`STEPS`] a size isn't tight: the quality decides.
const PLENTY: f64 = 2.0;
/// More than this (kbit/s) isn't visible at 1080p.
const MAX_VIDEO: f64 = 12000.0;
/// Below this (kbit/s) there is no picture left to speak of.
const MIN_VIDEO: f64 = 80.0;
/// Picture sizes (the shorter side) with the video bitrate from which on each looks good.
const STEPS: [(u32, f64); 5] = [(1080, 2500.0), (720, 1100.0), (480, 500.0), (360, 250.0), (240, 0.0)];

/// What the form asks for. Texts come from the address, so everything is parsed and nothing is put
/// into the command as it came.
#[derive(Default)]
pub struct Ask {
    /// Biggest wanted size in MB (as the site counts them: 1024 * 1024 bytes); empty: no matter.
    pub size: String,
    /// Length: seconds, m:ss or h:mm:ss.
    pub len: String,
    /// Shorter side of the picture, or anything else for "whatever fits".
    pub pic: String,
    pub mute: bool,
    /// The video's own width and height, when a script could read them.
    pub width: u32,
    pub height: u32,
    /// The original's size in bytes, 0 if not known.
    pub have: u64,
    /// The visitor's upload limit in bytes.
    pub limit: f64,
}

/// `83`, `83.5`, `1:23` or `1:02:03` in seconds.
pub fn seconds(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for p in parts {
        total = total * 60.0 + number(p)?;
    }
    (total > 0.0 && total <= 86400.0).then_some(total)
}

/// A plain positive number, with a decimal point or comma.
fn number(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    t.parse().ok()
}

/// kbit/s for the sound when there are `total` for everything.
fn sound(total: f64, mute: bool) -> f64 {
    match total {
        _ if mute => 0.0,
        t if t >= 1200.0 => 160.0,
        t if t >= 600.0 => 128.0,
        t if t >= 300.0 => 96.0,
        _ => 64.0,
    }
}

/// The answer for the template: `commands` with what was chosen, or an `error`.
///
/// Normally the quality is given (`-crf`) and the file gets as small as that allows; the wanted size,
/// the upload limit and the size of the original are only a ceiling (`-maxrate`). Only when the
/// wanted size is tight are its bits planned out in two passes, which then fill it.
pub fn plan(ask: &Ask) -> Value {
    let error = |msg: &str| json!({ "error": msg });
    let wanted = match ask.size.trim() {
        "" => None,
        t => match number(t).filter(|s| *s > 0.0 && *s <= 1024.0 * 1024.0) {
            Some(s) => Some(s * MIB),
            None => return error("Type the size in MB, for example 10, or leave it empty."),
        },
    };
    let len = match ask.len.trim() {
        "" if wanted.is_some() => return error("Type the length of the video too, for example 1:30."),
        "" => None,
        t => match seconds(t) {
            Some(l) => Some(l),
            None => return error("Type the length of the video, for example 1:30."),
        },
    };
    let ceiling = [wanted, Some(ask.limit).filter(|l| *l > 0.0)].into_iter().flatten().reduce(f64::min);
    // kbit/s for everything under the ceiling; without a length nothing can be planned
    let total = ceiling.zip(len).map(|(bytes, len)| bytes * 8.0 * USABLE / len / 1000.0);
    let audio = total.map_or(if ask.mute { 0.0 } else { 160.0 }, |t| sound(t, ask.mute));
    let room = total.map_or(f64::INFINITY, |t| (t - audio).floor());
    if room < MIN_VIDEO {
        return error("That is too small for a video this long. Take a bigger size, or cut out a part first.");
    }

    let own = ask.width.min(ask.height);
    let fits = STEPS.iter().find(|(_, from)| room >= *from).map_or(240, |s| s.0);
    let short = STEPS.iter().map(|s| s.0).find(|s| ask.pic == s.to_string()).unwrap_or(fits);
    let filter = if own == 0 {
        // size unknown: never scale up
        format!(" -vf \"scale=-2:'min({short},trunc(ih/2)*2)'\"")
    } else if own > short {
        if ask.width < ask.height { format!(" -vf \"scale={short}:-2\"") } else { format!(" -vf \"scale=-2:{short}\"") }
    } else if ask.width % 2 + ask.height % 2 > 0 {
        " -vf \"scale=trunc(iw/2)*2:trunc(ih/2)*2\"".into()
    } else {
        String::new()
    };
    let shown = if own > 0 { own.min(short) } else { short };

    // kbit/s of the original's picture: more than that can't look better
    let original = len.filter(|_| ask.have > 0).map(|len| (ask.have as f64 * 8.0 * USABLE / len / 1000.0 - audio).max(MIN_VIDEO).floor());
    let good = STEPS.iter().find(|(side, _)| shown >= *side).map_or(0.0, |s| s.1);
    let tight = room < good * PLENTY && original.is_none_or(|o| room < o);

    let audio_args = if ask.mute { "-an".to_string() } else { format!("-c:a aac -b:a {audio}k") };
    // -fps_mode: both passes must see the same frames. Left alone, the first one (-f null) keeps frames
    // that share a time and the MP4 of the second doesn't, and the file ends up too big.
    // (-nostdin: else ffmpeg reads the second line, pasted along, as its keyboard input)
    let picture_args = format!("{filter} -fps_mode vfr -pix_fmt yuv420p");
    let commands = if tight {
        let args = format!("-c:v libx264 -preset slow -b:v {room}k{picture_args}");
        vec![
            format!("ffmpeg -nostdin -i \"input.mp4\" {args} -pass 1 -an -f null -"),
            format!("ffmpeg -nostdin -y -i \"input.mp4\" {args} -pass 2 {audio_args} -movflags +faststart \"output.mp4\""),
        ]
    } else {
        // The rate may run ahead by the buffer, two seconds' worth: taken off, so the ceiling holds
        let cap = len.map(|len| (room.min(original.unwrap_or(f64::INFINITY)).min(MAX_VIDEO) * len / (len + 2.0)).floor());
        let cap = cap.map(|c| format!(" -maxrate {c}k -bufsize {}k", c * 2.0)).unwrap_or_default();
        vec![format!("ffmpeg -i \"input.mp4\" -c:v libx264 -preset slow -crf {QUALITY}{cap}{picture_args} {audio_args} -movflags +faststart \"output.mp4\"")]
    };
    json!({
        "commands": commands,
        "short": shown,
        "tight": tight,
        "rough": room < 250.0,
        "under": ceiling.filter(|_| len.is_some()).map(crate::util::format_size_f),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(size: &str, len: &str) -> Ask {
        Ask { size: size.into(), len: len.into(), ..Default::default() }
    }

    #[test]
    fn lengths() {
        assert_eq!(seconds("83"), Some(83.0));
        assert_eq!(seconds("83,5"), Some(83.5));
        assert_eq!(seconds(" 1:23 "), Some(83.0));
        assert_eq!(seconds("1:02:03"), Some(3723.0));
        for bad in ["", "0", "abc", "1:", "-5", "1e3", "NaN", "inf", "1:2:3:4", "99:99:99"] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }

    fn arg(cmd: &str, name: &str) -> f64 {
        let rest = &cmd[cmd.find(name).unwrap_or_else(|| panic!("{name} in {cmd}")) + name.len() + 1..];
        rest.split('k').next().unwrap().parse().unwrap()
    }

    fn cmds(a: &Ask) -> Vec<String> {
        let p = plan(a);
        p["commands"].as_array().unwrap_or_else(|| panic!("{p}")).iter().map(|c| c.as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn tight_sizes_are_filled() {
        for (size, len) in [("10", "60"), ("8", "2:00"), ("20", "5:00"), ("4", "30")] {
            let c = cmds(&ask(size, len));
            assert_eq!(c.len(), 2, "{size} MB, {len}");
            assert!(c.iter().all(|c| c.contains("-fps_mode vfr")));
            let mib = (arg(&c[1], "-b:v") + arg(&c[1], "-b:a")) * 1000.0 / 8.0 * seconds(len).unwrap() / MIB;
            let want: f64 = size.parse().unwrap();
            assert!(mib < want && mib > want * 0.95, "{size} MB, {len}: {mib}");
        }
    }

    #[test]
    fn otherwise_the_quality_decides() {
        // nothing known: no ceiling
        let c = cmds(&Ask { limit: 140.0 * MIB, ..Default::default() });
        assert!(c.len() == 1 && c[0].contains("-crf 23") && !c[0].contains("-maxrate"));
        // a lot of room: one pass that can't get over the limit, buffer included
        for a in [Ask { limit: 140.0 * MIB, ..ask("", "2:00") }, Ask { limit: 140.0 * MIB, ..ask("50", "28") }, ask("30", "20")] {
            let c = cmds(&a);
            assert!(c.len() == 1 && c[0].contains("-crf 23"), "{c:?}");
            let len = seconds(&a.len).unwrap();
            let most = (arg(&c[0], "-maxrate") * len + arg(&c[0], "-bufsize") + arg(&c[0], "-b:a") * len) * 1000.0 / 8.0 / MIB;
            assert!(most <= if a.size.is_empty() { 140.0 } else { a.size.parse().unwrap() }, "{most}");
        }
        // never more than the original has, and its picture isn't scaled down for that
        let small = Ask { have: 3 * 1024 * 1024, width: 1920, height: 1080, limit: 140.0 * MIB, ..ask("", "28") };
        let c = cmds(&small);
        assert!(c.len() == 1 && arg(&c[0], "-maxrate") < 900.0 && !c[0].contains("scale"), "{c:?}");
        // a size above the original's isn't tight
        assert_eq!(cmds(&Ask { size: "4".into(), ..small }).len(), 1);
        // a long video that has to be squeezed under the limit
        assert_eq!(plan(&Ask { limit: 100.0 * MIB, ..ask("", "20:00") })["tight"], true);
    }

    #[test]
    fn pictures() {
        let cmd = |a: &Ask| cmds(a).pop().unwrap();
        let sized = |w, h, pic: &str| Ask { width: w, height: h, pic: pic.into(), ..ask("10", "60") };
        assert!(cmd(&sized(1920, 1080, "")).contains("scale=-2:720\""));
        assert!(cmd(&sized(1080, 1920, "")).contains("scale=720:-2\""));
        assert!(cmd(&sized(1920, 1080, "480")).contains("scale=-2:480\""));
        // never bigger than it is; odd sizes are made even
        assert!(!cmd(&sized(640, 360, "1080")).contains("scale"));
        assert!(cmd(&sized(641, 360, "")).contains("trunc(iw/2)*2"));
        assert!(cmd(&ask("10", "60")).contains("min(720,"));
        assert!(cmd(&Ask { width: 3840, height: 2160, ..Default::default() }).contains("scale=-2:1080\""));
    }

    #[test]
    fn odd_input() {
        assert!(plan(&ask("10", ""))["error"].is_string());
        assert!(plan(&ask("x", "60"))["error"].is_string());
        assert!(plan(&ask("", "x"))["error"].is_string());
        assert!(plan(&ask("1", "1:00:00"))["error"].as_str().unwrap().contains("too small"));
        assert!(cmds(&Ask { mute: true, ..ask("10", "60") }).iter().all(|c| c.contains("-an") && !c.contains("aac")));
        // nothing from the address gets into the command
        assert!(!plan(&Ask { pic: "720; rm -rf ~".into(), ..ask("10", "60") }).to_string().contains("rm -rf"));
    }
}
