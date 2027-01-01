//! The moving captcha (`cap::Kind::Letters`): characters made of drifting dots on a ground of dots that drift
//! the other way, as an animated GIF. People see them at once, because they see motion.
//!
//! **Every single frame is pure noise.** Both the characters and the ground are cut out of random
//! black and white dots, half of each, so a screenshot holds nothing, however good the eyes looking at
//! it. The usual ways to combine frames give nothing either: both parts are as bright on average
//! (summing frames) and change as often (subtracting neighbours). `tests::*_show_nothing` measure all
//! three.
//!
//! What it is not: proof against a program written for it. Following the dots from frame to frame finds
//! the characters in a few lines of code; replacing dots and turning the drift only makes that a little
//! harder. What movement shows to people, it shows to such a program too.

/// Dots; the page shows each as 2 x 2 pixels, so the picture has the size of the still one. `H` is one
/// row of characters: a picture with two rows is twice as high.
pub const W: usize = 170;
pub const H: usize = 50;
/// Two greys, not quite black and white: easier on the eyes. The widget asks for its theme's (cap_image.rs).
pub const GREYS: [[u8; 3]; 2] = [[0x2a; 3], [0xd8; 3]];
const FRAMES: usize = 72;
/// Hundredths of a second per frame.
const DELAY: u16 = 4;

/// One field of dots that wraps around at its edges.
struct Field {
    dots: Vec<bool>,
    x: i32,
    y: i32,
    h: usize,
}

impl Field {
    fn new(h: usize, rng: &mut impl FnMut() -> u64) -> Field {
        Field { dots: (0..W * h).map(|_| rng() >> 63 == 1).collect(), x: 0, y: 0, h }
    }

    /// One step: everything moves by a dot, one in thirty dots is a new one.
    fn step(&mut self, (dx, dy): (i32, i32), rng: &mut impl FnMut() -> u64) {
        self.x -= dx;
        self.y -= dy;
        for _ in 0..W * self.h / 30 {
            let r = rng();
            self.dots[(r >> 8) as usize % (W * self.h)] = r >> 63 == 1;
        }
    }

    fn at(&self, x: usize, y: usize) -> bool {
        let x = (x as i32 + self.x).rem_euclid(W as i32) as usize;
        let y = (y as i32 + self.y).rem_euclid(self.h as i32) as usize;
        self.dots[y * W + x]
    }
}

/// The frames: true = a light dot. `mask` (W wide, one or more rows of H) says where the characters are.
fn frames(mask: &[bool], rng: &mut impl FnMut() -> u64) -> Vec<Vec<bool>> {
    const WAYS: [(i32, i32); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];
    let h = mask.len() / W;
    let (mut text, mut ground) = (Field::new(h, rng), Field::new(h, rng));
    let mut way = (rng() >> 40) as usize % 8;
    let mut left = 0;
    (0..FRAMES)
        .map(|_| {
            if left == 0 {
                // Another direction, a quarter to a half turn away
                way = (way + 2 + (rng() >> 40) as usize % 5) % 8;
                left = 12 + (rng() >> 40) as usize % 7;
            }
            left -= 1;
            let (dx, dy) = WAYS[way];
            text.step((dx, dy), rng);
            ground.step((-dx, -dy), rng);
            (0..W * h)
                .map(|i| {
                    let r = rng();
                    // One dot in ten flickers
                    if (r >> 8).is_multiple_of(10) {
                        r >> 63 == 1
                    } else if mask[i] {
                        text.at(i % W, i / W)
                    } else {
                        ground.at(i % W, i / W)
                    }
                })
                .collect()
        })
        .collect()
}

/// The moving picture of `mask` as a GIF that repeats for ever.
/// `colors`: the ground's and the dots', as RGB.
pub fn gif(mask: &[bool], colors: [[u8; 3]; 2], mut rng: impl FnMut() -> u64) -> Vec<u8> {
    let h = mask.len() / W;
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&(W as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.extend_from_slice(&[0x80, 0, 0]);
    out.extend_from_slice(colors.as_flattened());
    out.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    for f in frames(mask, &mut rng) {
        out.extend_from_slice(&[0x21, 0xf9, 4, 4]);
        out.extend_from_slice(&DELAY.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0x2c, 0, 0, 0, 0]);
        out.extend_from_slice(&(W as u16).to_le_bytes());
        out.extend_from_slice(&(h as u16).to_le_bytes());
        out.push(0);
        lzw(&f, &mut out);
    }
    out.push(0x3b);
    out
}

/// GIF's LZW for two colours (code size 2, the smallest there is).
fn lzw(px: &[bool], out: &mut Vec<u8>) {
    const CLEAR: u16 = 4;
    const END: u16 = 5;
    let mut data = Vec::with_capacity(px.len() / 6);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut put = |code: u16, size: u32| {
        acc |= u32::from(code) << bits;
        bits += size;
        while bits >= 8 {
            data.push(acc as u8);
            acc >>= 8;
            bits -= 8;
        }
    };
    let mut next = vec![[0u16; 2]; 4096];
    let (mut free, mut size) = (END + 1, 3);
    put(CLEAR, size);
    let mut cur = u16::from(px[0]);
    for &p in &px[1..] {
        let known = next[cur as usize][usize::from(p)];
        if known != 0 {
            cur = known;
            continue;
        }
        put(cur, size);
        if free < 4096 {
            next[cur as usize][usize::from(p)] = free;
            if free == 1 << size {
                size += 1;
            }
            free += 1;
        } else {
            put(CLEAR, size);
            next.fill([0; 2]);
            (free, size) = (END + 1, 3);
        }
        cur = u16::from(p);
    }
    put(cur, size);
    put(END, size);
    put(0, 7); // the last bits
    out.push(2);
    for block in data.chunks(255) {
        out.push(block.len() as u8);
        out.extend_from_slice(block);
    }
    out.push(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(mut s: u64) -> impl FnMut() -> u64 {
        move || {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            s.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
    }

    /// A third of the picture, in strokes.
    fn mask() -> Vec<bool> {
        (0..W * H).map(|i| (i % W) % 18 < 6).collect()
    }

    /// How far apart the characters and the ground are, in standard errors of two samples of noise.
    fn told_apart(v: &[f64], mask: &[bool]) -> f64 {
        let side = |on: bool| {
            let s: Vec<f64> = v.iter().zip(mask).filter(|(_, m)| **m == on).map(|(v, _)| *v).collect();
            let mean = s.iter().sum::<f64>() / s.len() as f64;
            (mean, s.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / s.len() as f64 / s.len() as f64)
        };
        let ((a, va), (b, vb)) = (side(true), side(false));
        (a - b) / (va + vb).sqrt()
    }

    #[test]
    fn single_frames_show_nothing() {
        let m = mask();
        let f = frames(&m, &mut rng(7));
        // How bright, and how alike two neighbouring dots are (the texture)
        let bright = |f: &[bool]| told_apart(&f.iter().map(|d| f64::from(u8::from(*d))).collect::<Vec<_>>(), &m);
        assert!(f.iter().filter(|f| bright(f).abs() > 3.0).count() <= 3);
        let texture = |f: &[bool]| told_apart(&(0..W * H).map(|i| f64::from(u8::from(f[i] == f[(i + 1) % (W * H)]))).collect::<Vec<_>>(), &m);
        assert!(f.iter().filter(|f| texture(f).abs() > 3.0).count() <= 3);
    }

    #[test]
    fn sums_and_differences_show_nothing() {
        let m = mask();
        // A drifting dot leaves a streak, so one sum is patchy by itself: what would show the
        // characters is a lean that is there every time (brighter, or changing more often).
        let (mut sum, mut diff) = (0.0, 0.0);
        for seed in 1..=60 {
            let f = frames(&m, &mut rng(seed * 7919));
            let total: Vec<f64> = (0..W * H).map(|i| f.iter().filter(|f| f[i]).count() as f64).collect();
            let changes: Vec<f64> = (0..W * H).map(|i| f.windows(2).filter(|w| w[0][i] != w[1][i]).count() as f64).collect();
            sum += told_apart(&total, &m) / 60.0;
            diff += told_apart(&changes, &m) / 60.0;
        }
        assert!(sum.abs() < 1.5 && diff.abs() < 1.5, "{sum} {diff}");
    }

    /// What people see: the dots of the characters go one way together.
    #[test]
    fn the_characters_move() {
        let m = mask();
        let f = frames(&m, &mut rng(3));
        let best = (0..FRAMES - 1).map(|n| {
            let agree = |dx: i32, dy: i32| {
                let (mut same, mut all) = (0, 0);
                for y in 1..H as i32 - 1 {
                    for x in 1..W as i32 - 1 {
                        let (i, j) = ((y * W as i32 + x) as usize, ((y + dy) * W as i32 + x + dx) as usize);
                        if m[i] && m[j] {
                            all += 1;
                            same += i32::from(f[n][i] == f[n + 1][j]);
                        }
                    }
                }
                f64::from(same) / f64::from(all)
            };
            (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))).map(|(dx, dy)| agree(dx, dy)).fold(0.0, f64::max)
        });
        assert!(best.sum::<f64>() / (FRAMES - 1) as f64 > 0.75);
    }
}
