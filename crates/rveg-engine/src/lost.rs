//! Someone who turns away: their face is not seen any more, but they are still there. Head and
//! shoulders are followed from look to look by their colors, forward from the last time the face was
//! seen, and backward from the first, until they change too much or leave.

use rveg_video::Frame;
use rveg_video::faces::Face;

use crate::watch::Look;

/// Size of the pictures in which they are looked for.
const W: usize = 64;
const H: usize = 36;
/// Samples each way of what is followed.
const N: usize = 12;
/// How sure these faces are said to be: less than any that is seen.
pub const GUESS: f32 = 0.3;
/// Below this likeness, it is not them any more.
const ALIKE: f32 = 0.7;
/// Smallest face that can be followed (of the height of the picture).
const LEAST: f32 = 0.07;
/// Looks during which someone can be followed without being seen again (10 s).
const LONG: usize = 60;
/// Pictures kept, at most: an hour of video.
pub const KEPT: usize = 21_600;

/// A small picture of a look.
pub struct Mini(Vec<[u8; 3]>);

impl Mini {
    pub fn new(f: &Frame) -> Mini {
        let (w, h) = (f.size().0 as usize, f.size().1 as usize);
        let mut sum = vec![[0.0f32; 4]; W * H];
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let (p, o) = (f.pixels()[y * w + x], &mut sum[y * H / h * W + x * W / w]);
                *o = [o[0] + p.r.clamp(0.0, 1.0), o[1] + p.g.clamp(0.0, 1.0), o[2] + p.b.clamp(0.0, 1.0), o[3] + 1.0];
            }
        }
        Mini(sum.into_iter().map(|s| std::array::from_fn(|c| (s[c] / s[3].max(1.0) * 255.0).round() as u8)).collect())
    }

    /// The color at `x`, `y` (0..1), the nearest beyond the edges.
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let (x, y) = ((x * W as f32 - 0.5).clamp(0.0, W as f32 - 1.001), (y * H as f32 - 0.5).clamp(0.0, H as f32 - 1.001));
        let (i, j) = (x as usize, y as usize);
        let (u, v) = (x - i as f32, y - j as f32);
        let p = |i: usize, j: usize, c: usize| f32::from(self.0[j * W + i][c]);
        std::array::from_fn(|c| (p(i, j, c) * (1.0 - u) + p(i + 1, j, c) * u) * (1.0 - v) + (p(i, j + 1, c) * (1.0 - u) + p(i + 1, j + 1, c) * u) * v)
    }

    /// The head and the shoulders under the face `f`, around their own mean, one unit long.
    fn bust(&self, f: &Face) -> Vec<f32> {
        let at = |k: usize| (k as f32 + 0.5) / N as f32 - 0.5;
        let mut out = Vec::with_capacity(3 * N * N);
        for j in 0..N {
            for i in 0..N {
                out.extend(self.at(f.x + 2.6 * f.w * at(i), f.y + f.h * (0.5 + 2.4 * at(j))));
            }
        }
        // Each color for itself: the light may change.
        for c in 0..3 {
            let mean = out.iter().skip(c).step_by(3).sum::<f32>() / (N * N) as f32;
            out.iter_mut().skip(c).step_by(3).for_each(|v| *v -= mean);
        }
        unit(&mut out);
        out
    }
}

fn unit(v: &mut [f32]) {
    let long = v.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-3);
    v.iter_mut().for_each(|v| *v /= long);
}

fn alike(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

struct Lost {
    face: Face,
    bust: Vec<f32>,
    /// How much they moved at the last look.
    speed: [f32; 2],
    since: usize,
}

impl Lost {
    /// Goes to where they are in `m`; `false`: nowhere.
    fn follow(&mut self, m: &Mini) -> bool {
        self.since += 1;
        let f = self.face;
        let mut best = (ALIKE, f);
        for (dy, dx) in (-5i32..=5).flat_map(|y| (-9i32..=9).map(move |x| (y as f32, x as f32))) {
            let at = Face { x: f.x + self.speed[0] + dx * 0.5 / W as f32, y: f.y + self.speed[1] + dy * 0.5 / H as f32, ..f };
            // As far as they went the last time, rather than elsewhere.
            let likely = alike(&self.bust, &m.bust(&at)) - 0.0012 * (dx * dx + dy * dy).sqrt();
            if likely > best.0 {
                best = (likely, at);
            }
        }
        if best.0 <= ALIKE {
            return false;
        }
        // Closer, or further away.
        for k in [0.93, 1.075] {
            let at = Face { w: f.w * k, h: f.h * k, ..best.1 };
            let likely = alike(&self.bust, &m.bust(&at)) - 0.006;
            if likely > best.0 {
                best = (likely, at);
            }
        }
        let g = best.1;
        self.speed = [0.6 * self.speed[0] + 0.4 * (g.x - f.x), 0.6 * self.speed[1] + 0.4 * (g.y - f.y)];
        self.face = g;
        if best.0 > ALIKE + 0.05 {
            // They turn little by little.
            let now = m.bust(&g);
            self.bust.iter_mut().zip(now).for_each(|(b, n)| *b += 0.15 * (n - *b));
            unit(&mut self.bust);
        }
        self.since <= LONG && (0.0..1.0).contains(&g.x) && (0.0..1.0).contains(&g.y) && g.h > 0.5 * LEAST
    }
}

fn same(a: &Face, b: &Face) -> bool {
    (a.x - b.x).abs() < 0.9 * a.w.max(b.w) && (a.y - b.y).abs() < 0.8 * a.h.max(b.h)
}

/// Adds to the looks those who are there without being seen, as faces of the sureness [`GUESS`].
/// `minis`: the picture of each look (there may be fewer); `cuts`: the first pictures of the shots.
pub fn carry(looks: &mut [Look], minis: &[Mini], cuts: &[i64]) {
    let shot = |l: &Look| cuts.partition_point(|c| *c <= l.frame);
    let shots: Vec<usize> = looks.iter().map(shot).collect();
    let real: Vec<Vec<Face>> = looks.iter().map(|l| l.faces.clone()).collect();
    let count = looks.len().min(minis.len());
    for forward in [true, false] {
        let mut lost: Vec<Lost> = Vec::new();
        // The look before `i`, `k` times, in the same shot.
        let back = |i: usize, k: usize| if forward { i.checked_sub(k) } else { Some(i + k).filter(|j| *j < count) }.filter(|j| shots[*j] == shots[i]);
        for step in 0..count {
            let i = if forward { step } else { count - 1 - step };
            let Some(b) = back(i, 1) else {
                lost.clear();
                continue;
            };
            lost.retain(|l| !real[i].iter().any(|f| same(f, &l.face)));
            // Seen for a moment, and not any more.
            for f in real[b].iter().filter(|f| f.h >= LEAST && !real[i].iter().any(|g| same(f, g))) {
                let seen = (2..=4).filter_map(|k| back(i, k)).filter(|j| real[*j].iter().any(|g| same(f, g))).count();
                if seen >= 2 {
                    lost.push(Lost { face: *f, bust: minis[b].bust(f), speed: [0.0; 2], since: 0 });
                }
            }
            lost.retain_mut(|l| l.follow(&minis[i]));
            for l in &lost {
                if !looks[i].faces.iter().any(|f| same(f, &l.face)) {
                    looks[i].faces.push(Face { score: GUESS, ..l.face });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_video::Rgba;

    /// Someone who walks to the right, in front of something.
    fn picture(k: usize) -> Frame {
        let at = 0.3 + 0.012 * k as f32;
        Frame::from_fn(320, 180, |x, y| {
            let (x, y) = (x as f32 / 320.0, y as f32 / 180.0);
            let (dx, dy) = ((x - at) / 0.05, (y - 0.4) / 0.12);
            if dx * dx + dy * dy < 1.0 {
                Rgba::rgb(0.8, 0.55, 0.4)
            } else if (x - at).abs() < 0.09 && y > 0.5 {
                Rgba::rgb(0.1, 0.2, 0.6)
            } else {
                let v = 0.35 + 0.2 * (x * 31.0).sin() * (y * 23.0).cos();
                Rgba::rgb(v, v, v * 0.8)
            }
        })
    }

    #[test]
    fn someone_who_turns_away_is_still_followed() {
        let face = |k: usize| Face { x: 0.3 + 0.012 * k as f32, y: 0.4, w: 0.08, h: 0.2, score: 0.9 };
        let minis: Vec<Mini> = (0..40).map(|k| Mini::new(&picture(k))).collect();
        // Their face is seen from the 10th to the 20th look.
        let blank = |k: usize| Look { frame: 5 * k as i64, faces: if (10..20).contains(&k) { vec![face(k)] } else { vec![] }, action: [0.5, 0.5, 0.0] };
        let mut looks: Vec<Look> = (0..40).map(blank).collect();
        carry(&mut looks, &minis, &[175]);
        for (k, l) in looks.iter().enumerate().take(35) {
            assert!(l.faces.len() == 1 && (l.faces[0].x - face(k).x).abs() < 0.02, "{k}: {:?}", l.faces);
            assert_eq!(l.faces[0].score == GUESS, !(10..20).contains(&k));
        }
        assert!(looks[35..].iter().all(|l| l.faces.is_empty()), "another shot");
        // Gone: nobody is made up.
        let empty = Mini::new(&Frame::from_fn(320, 180, |x, _| Rgba::rgb((x as f32 * 0.05).sin().abs(), 0.2, 0.4)));
        let minis: Vec<Mini> = (0..40).map(|k| if k < 20 { Mini::new(&picture(k)) } else { Mini(empty.0.clone()) }).collect();
        let mut looks: Vec<Look> = (0..40).map(blank).collect();
        carry(&mut looks, &minis, &[]);
        assert!(looks[20..].iter().all(|l| l.faces.is_empty()));
    }
}
