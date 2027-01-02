//! A small cross put on a detail of the picture, found again in every picture.
//!
//! What follows the camera ([`crate::tracking`]) needs a whole picture of corners, and chains the
//! motion from picture to picture: over a long clip, small errors add up. Here, a single detail is
//! enough, and it does not drift:
//! - it is looked for around where it should be, by its likeness with what it was a moment ago
//!   (normalized correlation: a change of light does not matter);
//! - it is then set exactly, to a fraction of a pixel, on what it was **where the cross was put**:
//!   position, size and rotation. That reference is only replaced when the detail has changed too
//!   much to be compared with it, while it is still well followed;
//! - in the middle of a plain object (a lens, a lamp, a ball), it is the outline around that is
//!   followed ([`surroundings`]), and measured in every picture;
//! - when it no longer looks like itself (hidden, or out of the picture), nothing is made up: it is
//!   looked for wider and wider, and found again by its references.

use crate::tracking::{Gray, sample};

/// Where a detail is: in pixels, how many times larger than where the cross was put, and how far
/// turned (degrees, clockwise).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub angle: f32,
    /// How much it is seen from the side, compared with where the cross was put: narrower one way,
    /// longer the other (across the picture, then along its diagonal). 0, 0: as it was.
    pub lean: [f32; 2],
}

/// Most a detail may lean: three times narrower one way than the other.
const LEAN: f32 = 0.5;

impl Pose {
    pub fn at(x: f32, y: f32) -> Pose {
        Pose { x, y, scale: 1.0, angle: 0.0, lean: [0.0; 2] }
    }

    /// From the detail where the cross was put to where it is, around its center (rows).
    fn matrix(&self) -> [[f32; 2]; 2] {
        let (s, c) = self.angle.to_radians().sin_cos();
        let [p, q] = self.lean;
        let k = self.scale / (1.0 - p * p - q * q).max(0.1).sqrt();
        let (a, b, d) = (k * (1.0 + p), k * q, k * (1.0 - p));
        [[c * a - s * b, c * b - s * d], [s * a + c * b, s * b + c * d]]
    }

    /// The pose at (x, y) whose [`matrix`](Self::matrix) is `m`, its turns counted from `was`.
    fn of(x: f32, y: f32, m: [[f32; 2]; 2], was: f32) -> Pose {
        let (s, c) = (m[1][0] - m[0][1], m[0][0] + m[1][1]);
        let turned = s.atan2(c);
        let angle = turned.to_degrees();
        let (s, c) = turned.sin_cos();
        let (a, b, d) = (c * m[0][0] + s * m[1][0], c * m[0][1] + s * m[1][1], c * m[1][1] - s * m[0][1]);
        let scale = (a * d - b * b).max(1e-6).sqrt().clamp(0.05, 20.0);
        let mut lean = [(a - d) / (a + d).max(1e-6), 2.0 * b / (a + d).max(1e-6)];
        let far = lean[0].hypot(lean[1]);
        if far > LEAN {
            lean = lean.map(|v| v * LEAN / far);
        }
        Pose { x, y, scale, angle: angle + 360.0 * ((was - angle) / 360.0).round(), lean }
    }

    /// The pose at (x, y) that gives to a circle the shape `m` gives it, turned as `was`: nothing
    /// tells how far a circle turned.
    fn of_circle(x: f32, y: f32, m: [[f32; 2]; 2], was: f32) -> Pose {
        let (s, c) = was.to_radians().sin_cos();
        let t = [[c * m[0][0] + s * m[1][0], c * m[0][1] + s * m[1][1]], [c * m[1][0] - s * m[0][0], c * m[1][1] - s * m[0][1]]];
        let (a, b, d) = (t[0][0].powi(2) + t[0][1].powi(2), t[0][0] * t[1][0] + t[0][1] * t[1][1], t[1][0].powi(2) + t[1][1].powi(2));
        let det = (a * d - b * b).max(1e-12).sqrt();
        let k = (a + d + 2.0 * det).max(1e-12).sqrt();
        let (a, b, d) = ((a + det) / k, b / k, (d + det) / k);
        Pose::of(x, y, [[c * a - s * b, c * b - s * d], [s * a + c * b, s * b + c * d]], was)
    }

    /// The pixel `p` is at, `p` in radii of the cross from its center.
    fn place(&self, radius: f32, p: [f32; 2]) -> [f32; 2] {
        let m = self.matrix();
        [self.x + radius * (m[0][0] * p[0] + m[0][1] * p[1]), self.y + radius * (m[1][0] * p[0] + m[1][1] * p[1])]
    }

    fn apart(&self, o: &Pose) -> f32 {
        (self.x - o.x).hypot(self.y - o.y)
    }
}

/// Samples across a patch.
const SIDE: usize = 25;
/// Likeness (−1..1) below which it is no longer the detail, and from which one that was hidden is
/// found again.
const LOST: f32 = 0.6;
const FOUND: f32 = 0.86;
/// The same after a cut to another shot: only the same picture again.
const FOUND_ELSEWHERE: f32 = 0.93;
/// Likeness of a whole picture with the one before it, below which it is another shot.
const SHOT: f32 = 0.45;
/// Likeness with a reference from which it is the detail, and the part of the reference that is
/// enough when something hides the rest.
const SAME: f32 = 0.75;
const THERE: f32 = 0.62;
/// Below this likeness with its reference, a detail that is still well followed ([`CLEAR`]) gets a
/// new one.
const AGED: f32 = 0.88;
const CLEAR: f32 = 0.93;
/// Likeness from a picture to the next from which it is still the detail, when it changes too much
/// for its references (a cloth that folds, a head that turns) and nothing covers it.
const GOES_ON: f32 = 0.85;
/// What hides a detail shows from one picture to the next, on one side; what is only seen after a
/// while is the detail itself that changes (a head that turns, a fold of a cloth). Likeness from a
/// picture to the next from which nothing passes in front.
const CALM: f32 = 0.95;
/// References kept: the first one, and the latest.
const REFERENCES: usize = 8;

/// Halvings of a picture.
pub(crate) struct Halvings(Vec<Gray>);

impl Halvings {
    pub(crate) fn new(base: Gray) -> Halvings {
        let mut all = vec![base];
        while all.len() < 5 && all[all.len() - 1].width.min(all[all.len() - 1].height) >= 48 {
            all.push(all[all.len() - 1].half());
        }
        Halvings(all)
    }

    /// The same, each one smoothed before it is halved: what is on it does not change when it moves by less
    /// than a pixel.
    pub(crate) fn smooth(base: Gray) -> Halvings {
        let mut all = vec![base];
        while all.len() < 5 && all[all.len() - 1].width.min(all[all.len() - 1].height) >= 48 {
            all.push(all[all.len() - 1].smoothly_halved());
        }
        Halvings(all)
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        (self.0[0].width, self.0[0].height)
    }

    /// The picture itself.
    pub(crate) fn base(&self) -> &Gray {
        &self.0[0]
    }

    pub(crate) fn into_base(mut self) -> Gray {
        self.0.swap_remove(0)
    }

    /// The value at the pixel (x, y) of the picture, read in its halving `l`.
    pub(crate) fn read(&self, l: usize, x: f32, y: f32) -> f32 {
        let g = &self.0[l];
        let k = (1 << l) as f32;
        sample(&g.data, g.width, g.height, (x + 0.5) / k - 0.5, (y + 0.5) / k - 0.5)
    }

    /// The same between two halvings: how fine it is changes without a jump when what is looked at comes closer.
    pub(crate) fn read_between(&self, depth: f32, x: f32, y: f32) -> f32 {
        let l = depth as usize;
        let part = depth - l as f32;
        if part < 0.01 { self.read(l, x, y) } else { (1.0 - part) * self.read(l, x, y) + part * self.read(l + 1, x, y) }
    }

    /// How deep in the halvings the pixels are `step` pixels of the picture wide.
    pub(crate) fn depth(&self, step: f32) -> f32 {
        step.max(1.0).log2().min((self.0.len() - 1) as f32)
    }

    /// The halving whose pixels are about `step` pixels of the picture wide.
    pub(crate) fn level(&self, step: f32) -> usize {
        (step.max(1.0).log2().round() as usize).min(self.0.len() - 1)
    }
}

/// Where the sample `i` of a patch is, in radii from its center.
fn spot(i: usize) -> [f32; 2] {
    let at = |k: usize| 2.0 * k as f32 / (SIDE - 1) as f32 - 1.0;
    [at(i % SIDE), at(i / SIDE)]
}

/// How much the sample `i` counts: the middle more than the edges, which may show the background.
fn weight(i: usize) -> f32 {
    let [u, v] = spot(i);
    (-1.2 * (u * u + v * v)).exp()
}

/// How much larger than a round outline what is looked at around it is.
const WIDER: f32 = 1.2;

/// A round outline: how the light changes when going through it, the same all around. What is
/// followed is set on it in every picture: it cannot slide little by little, whatever moves behind.
struct Rim {
    profile: [f32; Rim::ACROSS],
}

impl Rim {
    /// Directions looked at, samples across the outline, and further on each side to find it.
    const AROUND: usize = 64;
    const ACROSS: usize = 9;
    const FURTHER: usize = 5;
    /// Between two samples, in radii of the outline.
    const STEP: f32 = 0.03;

    /// The light across the outline of `pose`, in direction `k`, from the inside out.
    fn across(picture: &Halvings, radius: f32, pose: &Pose, k: usize) -> [f32; Rim::ACROSS + 2 * Rim::FURTHER] {
        let r = radius / WIDER;
        let l = picture.level(Rim::STEP * r * pose.scale);
        let (s, c) = (k as f32 / Rim::AROUND as f32 * std::f32::consts::TAU).sin_cos();
        let [ax, ay] = pose.place(r, [c, s]);
        let (dx, dy) = (ax - pose.x, ay - pose.y);
        std::array::from_fn(|i| {
            let u = 1.0 + Rim::STEP * (i as f32 - (Rim::ACROSS / 2 + Rim::FURTHER) as f32);
            picture.read(l, pose.x + u * dx, pose.y + u * dy)
        })
    }

    fn new(picture: &Halvings, radius: f32, pose: &Pose) -> Rim {
        let all: Vec<_> = (0..Rim::AROUND).map(|k| Rim::across(picture, radius, pose, k)).collect();
        // What most of the directions show.
        let profile = std::array::from_fn(|i| {
            let mut v: Vec<f32> = all.iter().map(|a| a[i + Rim::FURTHER] - a[Rim::FURTHER..Rim::FURTHER + 3].iter().sum::<f32>() / 3.0).collect();
            v.sort_by(f32::total_cmp);
            v[Rim::AROUND / 2]
        });
        Rim { profile }
    }

    /// The outline that is about at `pose`, and where it is exactly.
    fn found(picture: &Halvings, radius: f32, mut pose: Pose) -> Option<(Rim, Pose)> {
        for _ in 0..4 {
            pose = Rim::new(picture, radius, &pose).settle(picture, radius, pose)?;
        }
        Some((Rim::new(picture, radius, &pose), pose))
    }

    /// Set on the outline near `from`, when most of it is there.
    fn settle(&self, picture: &Halvings, radius: f32, from: Pose) -> Option<Pose> {
        /// Unknowns: x, y, the size, and how it leans (two).
        const M: usize = 5;
        // What each of them does to the outline, in each direction.
        let rows: Vec<[f32; M]> = (0..Rim::AROUND)
            .map(|k| {
                let (s, c) = (k as f32 / Rim::AROUND as f32 * std::f32::consts::TAU).sin_cos();
                [c, s, 1.0, c * c - s * s, 2.0 * c * s]
            })
            .collect();
        let mut pose = from;
        let mut held = 0.0;
        for _ in 0..6 {
            // How far the outline is, and how clearly it is seen.
            let seen: Vec<(f32, f32)> = (0..Rim::AROUND).map(|k| self.beside(&Rim::across(picture, radius, &pose, k))).collect();
            let mut x = [0.0f32; M];
            let off = |x: &[f32; M], row: &[f32; M], d: f32| d - (0..M).map(|k| row[k] * x[k]).sum::<f32>();
            for pass in 0..6 {
                let mut h = [[0.0f64; M]; M];
                let mut pull = [0.0f64; M];
                for (row, (d, w)) in rows.iter().zip(&seen) {
                    // What hides it in some places is left out.
                    let w = if pass == 0 { *w } else { w / (1.0 + (off(&x, row, *d) / 0.025).powi(2)) };
                    for a in 0..M {
                        pull[a] += f64::from(w * row[a] * d);
                        (0..M).for_each(|b| h[a][b] += f64::from(w * row[a] * row[b]));
                    }
                }
                (0..M).for_each(|k| h[k][k] += 0.5);
                x = solved(h, pull);
            }
            held = rows.iter().zip(&seen).filter(|(row, (d, _))| off(&x, row, *d).abs() < 0.04).map(|(_, (_, w))| w).sum::<f32>() / Rim::AROUND as f32;
            let (a, b, c) = (1.0 + x[2] + x[3], x[4], 1.0 + x[2] - x[3]);
            let m = pose.matrix();
            let turned = std::array::from_fn(|i| [m[i][0] * a + m[i][1] * b, m[i][0] * b + m[i][1] * c]);
            let [px, py] = pose.place(radius / WIDER, [x[0], x[1]]);
            pose = Pose::of_circle(px, py, turned, pose.angle);
            if x.iter().all(|v| v.abs() < 1e-3) {
                break;
            }
        }
        let near = pose.apart(&from) < 0.3 * radius * from.scale && (0.8..1.25).contains(&(pose.scale / from.scale));
        (held > 0.5 && near).then_some(pose)
    }

    /// How far from its place the outline is in what is seen across it, in radii, and how much it
    /// looks like it (0..1).
    fn beside(&self, seen: &[f32; Rim::ACROSS + 2 * Rim::FURTHER]) -> (f32, f32) {
        let n = Rim::ACROSS as f32;
        let mean = self.profile.iter().sum::<f32>() / n;
        let like = |shift: usize| {
            let part = &seen[shift..shift + Rim::ACROSS];
            let m = part.iter().sum::<f32>() / n;
            let (mut aa, mut bb, mut ab) = (1e-6, 1e-6, 0.0);
            for (a, b) in part.iter().zip(&self.profile) {
                (aa, bb, ab) = (aa + (a - m).powi(2), bb + (b - mean).powi(2), ab + (a - m) * (b - mean));
            }
            ab / (aa * bb).sqrt()
        };
        let all: [f32; 2 * Rim::FURTHER + 1] = std::array::from_fn(like);
        // The nearest one, of two that look alike.
        let worth = |i: usize| all[i] - 0.01 * (i as f32 - Rim::FURTHER as f32).powi(2);
        let best = (0..all.len()).max_by(|a, b| worth(*a).total_cmp(&worth(*b))).unwrap_or(Rim::FURTHER);
        let between = if best == 0 || best + 1 == all.len() {
            0.0
        } else {
            let (a, b, c) = (all[best - 1], all[best], all[best + 1]);
            (0.5 * (a - c) / (a - 2.0 * b + c).min(-1e-4)).clamp(-0.5, 0.5)
        };
        (Rim::STEP * (best as f32 + between - Rim::FURTHER as f32), ((all[best] - 0.5) / 0.4).clamp(0.0, 1.0))
    }
}

/// What a detail looks like: its samples, their (weighted) average taken out and their contrast
/// brought to 1.
#[derive(Clone)]
struct Patch {
    values: Vec<f32>,
    contrast: f32,
}

impl Patch {
    fn read(picture: &Halvings, radius: f32, pose: &Pose) -> Patch {
        let l = picture.level(2.0 * radius * pose.scale / (SIDE - 1) as f32);
        let m = pose.matrix().map(|r| r.map(|v| v * radius));
        Patch::of((0..SIDE * SIDE).map(|i| {
            let [u, v] = spot(i);
            picture.read(l, pose.x + m[0][0] * u + m[0][1] * v, pose.y + m[1][0] * u + m[1][1] * v)
        }))
    }

    fn of(values: impl Iterator<Item = f32>) -> Patch {
        let mut values: Vec<f32> = values.collect();
        let (mut sum, mut total) = (0.0, 0.0);
        for (i, v) in values.iter().enumerate() {
            sum += weight(i) * v;
            total += weight(i);
        }
        let mean = sum / total;
        let contrast = (values.iter().enumerate().map(|(i, v)| weight(i) * (v - mean).powi(2)).sum::<f32>() / total).sqrt();
        values.iter_mut().for_each(|v| *v = (*v - mean) / contrast.max(1e-4));
        Patch { values, contrast }
    }

    /// How much they look like each other: 1, the same; 0, nothing in common.
    fn likeness(&self, o: &Patch) -> f32 {
        let (mut sum, mut total) = (0.0, 0.0);
        for (i, (a, b)) in self.values.iter().zip(&o.values).enumerate() {
            sum += weight(i) * a * b;
            total += weight(i);
        }
        sum / total
    }
}

/// A patch the detail is set on.
#[derive(Clone)]
struct Reference {
    patch: Patch,
    /// The slope of the patch along x, y, the size and the rotation.
    slopes: Vec<[f32; 4]>,
}

/// Where a reference was found.
#[derive(Clone, Copy, Debug)]
struct Match {
    pose: Pose,
    /// How much it looks like it there, as a whole (−1..1).
    like: f32,
    /// The part of it that is there, whatever hides the rest (0..1).
    share: f32,
    /// What does not look like it is all on one side: something is in front.
    covered: bool,
}

impl Match {
    /// It is the detail, whole or with less than half of it hidden.
    fn holds(&self, like: f32) -> bool {
        self.like >= like || self.share >= THERE
    }

    fn worth(&self) -> f32 {
        self.like.max(self.share)
    }
}

impl Reference {
    /// `turns`: it can be told how far it turned; not by a round outline.
    fn new(patch: Patch, turns: bool) -> Reference {
        let at = |x: usize, y: usize| patch.values[y * SIDE + x];
        let per_radius = (SIDE - 1) as f32 / 2.0;
        let slopes = (0..SIDE * SIDE)
            .map(|i| {
                let (x, y) = (i % SIDE, i / SIDE);
                let between = |a: usize, b: usize, d: f32| per_radius * d / (b - a) as f32;
                let (x0, x1, y0, y1) = (x.saturating_sub(1), (x + 1).min(SIDE - 1), y.saturating_sub(1), (y + 1).min(SIDE - 1));
                let gx = between(x0, x1, at(x1, y) - at(x0, y));
                let gy = between(y0, y1, at(x, y1) - at(x, y0));
                let [u, v] = spot(i);
                [gx, gy, gx * u + gy * v, if turns { gy * u - gx * v } else { 0.0 }]
            })
            .collect();
        Reference { patch, slopes }
    }

    /// How far each sample of the picture is from the reference, and how much it is believed: what
    /// hides a part of the detail is left out, of the light too.
    fn compare(&self, now: &Patch) -> (Vec<f32>, Vec<f32>) {
        let n = now.values.len();
        let mut trust: Vec<f32> = (0..n).map(weight).collect();
        let mut off = vec![0.0f32; n];
        for _ in 0..3 {
            let [mut s, mut a, mut b, mut aa, mut ab] = [0.0f32; 5];
            for ((w, x), y) in trust.iter().zip(&now.values).zip(&self.patch.values) {
                (s, a, b, aa, ab) = (s + w, a + w * x, b + w * y, aa + w * x * x, ab + w * x * y);
            }
            let (ma, mb) = (a / s, b / s);
            let gain = ((ab / s - ma * mb) / (aa / s - ma * ma).max(1e-4)).clamp(0.4, 2.5);
            for (i, (x, y)) in now.values.iter().zip(&self.patch.values).enumerate() {
                off[i] = gain * (x - ma) + mb - y;
                trust[i] = weight(i) / (1.0 + (off[i] / 0.5).powi(2));
            }
        }
        (off, trust)
    }

    fn judge(&self, now: &Patch, pose: Pose, (off, trust): (&[f32], &[f32])) -> Match {
        let total: f32 = (0..off.len()).map(weight).sum();
        // The error around, in eight directions.
        let mut around = [[0.0f32; 2]; 8];
        for (i, e) in off.iter().enumerate() {
            let [u, v] = spot(i);
            if u.hypot(v) > 0.4 {
                let k = ((v.atan2(u) / std::f32::consts::TAU + 1.0) * 8.0) as usize % 8;
                around[k][0] += e.powi(2).min(4.0);
                around[k][1] += 1.0;
            }
        }
        let mut errors = around.map(|[e, n]| e / n);
        errors.sort_by(f32::total_cmp);
        let covered = errors[7] > 0.35 && errors[7] > 5.0 * errors[2].max(0.01);
        Match { pose, like: self.patch.likeness(now), share: trust.iter().sum::<f32>() / total, covered }
    }

    /// Set exactly near `from`, where the picture looks most like the reference.
    fn settle(&self, picture: &Halvings, radius: f32, from: Pose) -> Match {
        let mut pose = from;
        let mut best: Option<Match> = None;
        for _ in 0..24 {
            let now = Patch::read(picture, radius, &pose);
            let (off, trust) = self.compare(&now);
            let m = self.judge(&now, pose, (&off, &trust));
            match best {
                Some(b) if m.share < b.share - 0.05 => break,
                Some(b) if m.share <= b.share => {}
                _ => best = Some(m),
            }
            let mut h = [[0.0f64; 4]; 4];
            let mut pull = [0.0f64; 4];
            // What a change of light would explain is no motion.
            let total: f32 = trust.iter().sum();
            let mut mean = [0.0f32; 4];
            for (s, w) in self.slopes.iter().zip(&trust) {
                (0..4).for_each(|k| mean[k] += w * s[k] / total);
            }
            for ((s, w), e) in self.slopes.iter().zip(&trust).zip(&off) {
                let s = [0, 1, 2, 3].map(|k| s[k] - mean[k]);
                for a in 0..4 {
                    pull[a] += f64::from(w * s[a] * e);
                    for b in 0..4 {
                        h[a][b] += f64::from(w * s[a] * s[b]);
                    }
                }
            }
            // Along an edge, or around a dot, nothing tells where it went: it stays where it is.
            let most = h[0][0].max(h[1][1]);
            for (k, row) in h.iter_mut().enumerate() {
                row[k] += most * if k < 2 { 0.01 } else { 0.03 } + 1e-6;
            }
            let [du, dv, ds, da] = solved(h, pull);
            let (ds, da) = (ds.clamp(-0.1, 0.1), da.clamp(-0.15, 0.15));
            let next = Pose { scale: (pose.scale / (1.0 + ds)).clamp(0.05, 20.0), angle: pose.angle - da.to_degrees(), ..pose };
            let [x, y] = next.place(radius, [-du.clamp(-0.6, 0.6), -dv.clamp(-0.6, 0.6)]);
            pose = Pose { x, y, ..next };
            if du.hypot(dv) * radius * pose.scale < 0.01 && ds.abs() < 2e-4 && da.abs() < 2e-4 {
                break;
            }
        }
        best.unwrap_or(Match { pose: from, like: -1.0, share: 0.0, covered: false })
    }
}

/// The `x` for which `m` `x` = `y`, `m` positive (Gauss-Jordan).
pub(crate) fn solved<const N: usize>(mut m: [[f64; N]; N], mut y: [f64; N]) -> [f32; N] {
    for i in 0..N {
        let p = m[i][i].max(1e-12);
        (0..N).for_each(|k| m[i][k] /= p);
        y[i] /= p;
        for j in (0..N).filter(|j| *j != i) {
            let f = m[j][i];
            (0..N).for_each(|k| m[j][k] -= f * m[i][k]);
            y[j] -= f * y[i];
        }
    }
    y.map(|v| v as f32)
}

/// Follows one detail, picture after picture (forwards or backwards in time).
pub struct Pinpoint {
    /// Of the cross, in pixels, at its first size.
    radius: f32,
    references: Vec<Reference>,
    /// What is looked at is a round outline, on which it is set.
    round: bool,
    rim: Option<Rim>,
    /// Where the cross is in what is looked at, in radii from its middle.
    on: [f32; 2],
    /// As it was [`pace`](Self::paced) pictures ago at most, and how many ago that is.
    recent: Option<Reference>,
    since: usize,
    pace: usize,
    pose: Pose,
    /// How it moved from the last picture to this one (pixels).
    speed: [f32; 2],
    /// Pictures since it was last seen.
    hidden: usize,
    /// The picture as a whole, very small, to know a cut when there is one.
    whole: Vec<f32>,
    /// There was a cut since it was last seen.
    elsewhere: bool,
    /// The last picture given.
    last: Option<Halvings>,
}

impl Pinpoint {
    /// `at`: where the cross is in the first picture that will be given. What is looked at to follow
    /// it: `radius`, in pixels when its size is 1; `about`, where its middle is from the cross, in
    /// radii; `round`, whether it is an outline ([`surroundings`]).
    pub fn new(at: Pose, radius: f32, about: [f32; 2], round: bool) -> Pinpoint {
        let [x, y] = at.place(radius, about);
        Pinpoint { radius: radius.max(3.0), references: Vec::new(), rim: None, round, on: about.map(|v| -v), recent: None, since: 0, pace: 1, pose: Pose { x, y, ..at }, speed: [0.0; 2], hidden: 0, whole: Vec::new(), elsewhere: false, last: None }
    }

    /// Where the cross was last.
    pub fn pose(&self) -> Pose {
        self.cross(self.pose)
    }

    /// Where the cross is when what is looked at is at `pose`.
    fn cross(&self, pose: Pose) -> Pose {
        let [x, y] = pose.place(self.radius, self.on);
        Pose { x, y, ..pose }
    }

    /// Pictures in a row in which it was not seen.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// What it looks like is compared from `pace` pictures to the next, rather than from each one: a
    /// recording of 600 pictures a second changes so little from one to the next that what comes in
    /// front of the detail would pass for the detail itself.
    pub fn paced(self, pace: usize) -> Pinpoint {
        Pinpoint { pace: pace.max(1), ..self }
    }

    /// Where the detail is in the next picture, and how much it looks like itself (0..1); `None`:
    /// it is not seen.
    pub fn push(&mut self, picture: Gray) -> Option<(Pose, f32)> {
        let picture = Halvings::new(picture);
        let seen = self.look(&picture);
        self.last = Some(picture);
        seen.map(|(pose, like)| (self.cross(pose), like))
    }

    /// In the last picture given, the detail is at `pose`, whatever it looks like there.
    pub fn resume(&mut self, pose: Pose) {
        let Some(picture) = &self.last else { return };
        let [x, y] = pose.place(self.radius, self.on.map(|v| -v));
        let pose = Pose { x, y, ..pose };
        let now = Reference::new(Patch::read(picture, self.radius, &pose), !self.round);
        self.learn(now.clone());
        (self.recent, self.pose, self.speed, self.hidden, self.elsewhere) = (Some(now), pose, [0.0; 2], 0, false);
        self.since = 0;
    }

    /// What it looks like now, kept with what it looked like.
    fn learn(&mut self, now: Reference) {
        if self.references.len() == REFERENCES {
            self.references.remove(1);
        }
        self.references.push(now);
    }

    fn look(&mut self, picture: &Halvings) -> Option<(Pose, f32)> {
        let (w, h) = (picture.0[0].width as f32, picture.0[0].height as f32);
        let whole = thumbnail(picture);
        if !self.whole.is_empty() && alike(&self.whole, &whole) < SHOT {
            (self.elsewhere, self.speed) = (true, [0.0; 2]);
        }
        self.whole = whole;
        let Some(recent) = &self.recent else {
            if self.round
                && let Some((rim, mut pose)) = Rim::found(picture, self.radius, self.pose)
            {
                // The cross stays where it was put, and its size is what it was.
                let at = self.cross(self.pose);
                self.radius *= pose.scale / at.scale;
                pose.scale = at.scale;
                let (m, d) = (pose.matrix(), [(at.x - pose.x) / self.radius, (at.y - pose.y) / self.radius]);
                let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];
                self.on = [(m[1][1] * d[0] - m[0][1] * d[1]) / det, (m[0][0] * d[1] - m[1][0] * d[0]) / det];
                (self.rim, self.pose) = (Some(rim), pose);
            }
            let first = Reference::new(Patch::read(picture, self.radius, &self.pose), !self.round);
            self.references.push(first.clone());
            self.recent = Some(first);
            return Some((self.pose, 1.0));
        };
        let size = self.radius * self.pose.scale;
        let ahead = (self.hidden as f32 + 1.0).min(6.0);
        let expected = Pose { x: self.pose.x + self.speed[0] * ahead, y: self.pose.y + self.speed[1] * ahead, ..self.pose };
        // Wider while it is hidden.
        let reach = (1.5 * size + 0.02 * h + self.speed[0].hypot(self.speed[1])) * (1.0 + 0.25 * self.hidden as f32 / self.pace as f32);
        let reach = reach.min(0.35 * w.max(h));
        let seen = self.hidden == 0 && !self.elsewhere;
        let mut starts = vec![expected, self.pose];
        // The latest looks, and the first one.
        let known: Vec<&Reference> = self.references.iter().rev().take(2).chain((self.references.len() > 2).then(|| &self.references[0])).collect();
        let looked: Vec<&Reference> = if seen { vec![recent] } else { known };
        for r in &looked {
            starts.extend(search(picture, &r.patch, self.radius, expected, reach));
        }
        let mut best: Option<(Match, f32)> = None;
        for from in starts {
            for r in &looked {
                let m = r.settle(picture, self.radius, from);
                // Of two that look the same, the one that is where it was expected.
                let worth = m.worth() - 0.12 * (m.pose.apart(&expected) / reach.max(1.0)).min(2.0).powi(2);
                let grown = m.pose.scale / self.pose.scale;
                let sane = (0.7..1.4).contains(&grown) && (m.pose.angle - self.pose.angle).abs() < 30.0;
                let inside = m.pose.x >= 0.0 && m.pose.y >= 0.0 && m.pose.x <= w - 1.0 && m.pose.y <= h - 1.0;
                if sane && inside && best.is_none_or(|b| worth > b.1) {
                    best = Some((m, worth));
                }
            }
        }
        // A plain area looks like anything, once its contrast is brought to that of the detail.
        let strong = |m: &Match| {
            let there = Patch::read(picture, self.radius, &m.pose).contrast;
            looked.iter().any(|r| (0.4..2.5).contains(&(there / r.patch.contrast.max(1e-4))))
        };
        let found = if self.elsewhere { FOUND_ELSEWHERE } else { FOUND };
        let best = best.map(|b| b.0).filter(|m| if seen { m.holds(LOST) } else { m.like >= found && strong(m) });
        // Set on its reference: the one it looks most like.
        let set = best.and_then(|b| {
            let near = self.references.iter().map(|r| r.settle(picture, self.radius, b.pose)).filter(|m| m.pose.apart(&b.pose) < 0.5 * size);
            near.max_by(|a, b| a.worth().total_cmp(&b.worth()))
        });
        let calm = best.is_some_and(|b| !b.covered && b.like >= CALM);
        let (set, changed) = match (best, set) {
            (Some(_), Some(set)) if set.holds(SAME) => (set, false),
            (Some(best), Some(set)) if seen && !best.covered && (calm || (!set.covered && best.like >= GOES_ON)) => (best, true),
            _ => {
                self.hidden += 1;
                return None;
            }
        };
        let (mut pose, sure) = (set.pose, set.like.max(0.0));
        // From where it was in the last picture, then as it was where the cross was put.
        if let Some(rim) = &self.rim
            && let Some(on) = best.and_then(|b| rim.settle(picture, self.radius, b.pose)).or_else(|| rim.settle(picture, self.radius, pose))
        {
            pose = on;
        }
        self.since += 1;
        let renewed = self.since >= self.pace || self.hidden > 0;
        if renewed && (changed || (set.like < AGED && (calm || !set.covered) && best.is_some_and(|b| b.like >= CLEAR))) {
            self.learn(Reference::new(Patch::read(picture, self.radius, &pose), !self.round));
        }
        let steps = self.hidden as f32 + 1.0;
        self.speed = [(pose.x - self.pose.x) / steps, (pose.y - self.pose.y) / steps];
        self.pose = pose;
        (self.hidden, self.elsewhere) = (0, false);
        if renewed {
            (self.recent, self.since) = (Some(Reference::new(Patch::read(picture, self.radius, &pose), !self.round)), 0);
        }
        Some((pose, sure.clamp(0.0, 1.0)))
    }
}

/// What to look at to follow the spot (x, y): its middle, its radius in pixels (`radius` at least,
/// `most` at most), and whether it is a round outline. A detail that stands out is enough by itself. In the middle of a lens, of
/// a ball or of a plain wall, nothing tells where it goes, but its edges do: the outline that closes
/// around the spot, or as much of what is around as it takes.
pub fn surroundings(picture: &Gray, x: f32, y: f32, radius: f32, most: f32) -> ([f32; 2], f32, bool) {
    /// How firm a detail must be, whichever way it changes the least.
    const FIRM: f32 = 0.1;
    let picture = Halvings::new(picture.clone());
    let grip = |radius: f32| {
        let r = Reference::new(Patch::read(&picture, radius, &Pose::at(x, y)), true);
        let total: f32 = (0..SIDE * SIDE).map(weight).sum();
        let mean = [0, 1].map(|k| (0..SIDE * SIDE).map(|i| weight(i) * r.slopes[i][k]).sum::<f32>() / total);
        let sum = |a: usize, b: usize| (0..SIDE * SIDE).map(|i| weight(i) * (r.slopes[i][a] - mean[a]) * (r.slopes[i][b] - mean[b])).sum::<f32>() / total;
        let (a, b, c) = (sum(0, 0), sum(0, 1), sum(1, 1));
        r.patch.contrast * (0.5 * (a + c - ((a - c).powi(2) + 4.0 * b * b).sqrt())).max(0.0).sqrt()
    };
    if grip(radius) >= FIRM {
        return ([x, y], radius, false);
    }
    if let Some((middle, r)) = outline(&picture, x, y, 0.5 * radius, 0.8 * most) {
        return (middle, WIDER * r, true);
    }
    let sizes: Vec<(f32, f32)> = (1..).map(|k| radius * 1.08f32.powi(k)).take_while(|r| *r <= most).map(|r| (r, grip(r))).collect();
    let best = sizes.iter().map(|s| s.1).fold(0.0, f32::max);
    // Where nothing holds at all, the least bad is taken.
    ([x, y], sizes.iter().find(|(_, g)| *g >= FIRM.min(0.9 * best)).map_or(radius, |(r, _)| *r), false)
}

/// The smallest round outline around (x, y): its middle, and its radius, from `least` to `most`
/// pixels. All around, the light must change the same way when going through it.
fn outline(picture: &Halvings, x: f32, y: f32, least: f32, most: f32) -> Option<([f32; 2], f32)> {
    const AROUND: usize = 32;
    /// How much the light must change through it, nearly everywhere.
    const CLEAR: f32 = 0.02;
    let ways: Vec<[f32; 2]> = (0..AROUND).map(|k| (k as f32 / AROUND as f32 * std::f32::consts::TAU).sin_cos().into()).collect();
    let score = |cx: f32, cy: f32, r: f32| {
        let l = picture.level(0.06 * r);
        let mut steps: Vec<f32> = ways.iter().map(|[s, c]| picture.read(l, cx + 1.08 * r * c, cy + 1.08 * r * s) - picture.read(l, cx + 0.95 * r * c, cy + 0.95 * r * s)).collect();
        steps.sort_by(f32::total_cmp);
        // One way or the other, but for a few places.
        let (up, down) = (steps[AROUND / 6], -steps[AROUND - 1 - AROUND / 6]);
        let sign = if up > down { 1.0 } else { -1.0 };
        // Everywhere rather than strongly in some places, where what is behind is bright.
        (up.max(down) >= CLEAR).then(|| steps.iter().map(|s| (sign * s).clamp(-2.0 * CLEAR, 2.0 * CLEAR)).sum::<f32>() / AROUND as f32)
    };
    let mut found: Option<([f32; 2], f32, f32)> = None;
    let mut first: Option<f32> = None;
    for r in (0..).map(|k| least * 1.05f32.powi(k)).take_while(|r| *r <= most) {
        // The spot is well inside.
        let (reach, step) = (0.6 * r, (0.06 * r).max(1.0));
        let n = (reach / step) as i32;
        let near = (-n..=n).flat_map(|j| (-n..=n).map(move |i| [i as f32 * step, j as f32 * step])).filter(|d| d[0].hypot(d[1]) <= reach);
        let best = near.filter_map(|d| Some(([x + d[0], y + d[1]], score(x + d[0], y + d[1], r)?))).max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((at, s)) = best.filter(|b| found.is_none_or(|f| b.1 > f.2)) {
            found = Some((at, r, s));
        }
        // Where the first one is the clearest, not on those further around.
        if found.is_some() && r > 1.1 * *first.get_or_insert(r) {
            break;
        }
    }
    found.map(|(at, r, _)| (at, r))
}

/// The picture as a whole, 16 × 9 samples or so.
fn thumbnail(picture: &Halvings) -> Vec<f32> {
    let small = &picture.0[picture.0.len() - 1];
    let mean = |x: usize, y: usize| {
        let of = |k: usize, n: usize, size: usize| (k * size / n)..((k + 1) * size / n).max(k * size / n + 1);
        let (xs, ys) = (of(x, 16, small.width), of(y, 9, small.height));
        let n = (xs.len() * ys.len()) as f32;
        ys.flat_map(|y| xs.clone().map(move |x| small.at(x as i32, y as i32))).sum::<f32>() / n
    };
    (0..9 * 16).map(|i| mean(i % 16, i / 16)).collect()
}

/// How much two pictures look like each other as a whole (−1..1).
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
    let (ma, mb) = (mean(a), mean(b));
    let sum = |f: &dyn Fn(f32, f32) -> f32| a.iter().zip(b).map(|(x, y)| f(x - ma, y - mb)).sum::<f32>();
    let (aa, bb, ab) = (sum(&|x, _| x * x), sum(&|_, y| y * y), sum(&|x, y| x * y));
    // Two plain pictures: the same shot.
    if aa.max(bb) < 1e-4 * a.len() as f32 { 1.0 } else { ab / (aa * bb).sqrt().max(1e-6) }
}

/// The places within `reach` pixels of `around` that look most like `patch`, at its size and
/// rotation.
fn search(picture: &Halvings, patch: &Patch, radius: f32, around: Pose, reach: f32) -> Vec<Pose> {
    /// Samples on each side of the middle.
    const M: i32 = 4;
    /// Places kept.
    const KEPT: usize = 4;
    // A sample of the patch for a pixel of the halving, or so.
    let l = picture.level(radius * around.scale / M as f32);
    let step = (1 << l) as f32;
    let g = &picture.0[l];
    let m = around.matrix();
    let k = step / (radius * (m[0][0] * m[1][1] - m[0][1] * m[1][0]));
    let model: Vec<(i32, i32, f32)> = (-M..=M)
        .flat_map(|dy| (-M..=M).map(move |dx| (dx, dy)))
        .filter_map(|(dx, dy)| {
            // From a pixel of the picture to the patch: turned back.
            let (x, y) = (k * dx as f32, k * dy as f32);
            let (u, v) = (m[1][1] * x - m[0][1] * y, m[0][0] * y - m[1][0] * x);
            let at = |c: f32| (c + 1.0) / 2.0 * (SIDE - 1) as f32;
            (u.abs() <= 1.05 && v.abs() <= 1.05).then(|| (dx, dy, sample(&patch.values, SIDE, SIDE, at(u), at(v))))
        })
        .collect();
    let n = model.len() as f32;
    let mean = model.iter().map(|m| m.2).sum::<f32>() / n;
    let norm = model.iter().map(|m| (m.2 - mean).powi(2)).sum::<f32>().sqrt().max(1e-4);
    let (cx, cy) = ((around.x + 0.5) / step - 0.5, (around.y + 0.5) / step - 0.5);
    let r = (reach / step).ceil() as i32;
    let side = (2 * r + 1) as usize;
    let mut like = vec![-1.0f32; side * side];
    for (i, v) in like.iter_mut().enumerate() {
        let (ox, oy) = ((i % side) as i32 - r, (i / side) as i32 - r);
        let (x, y) = ((cx + ox as f32).round() as i32, (cy + oy as f32).round() as i32);
        if ox * ox + oy * oy > r * r || x < 0 || y < 0 || x >= g.width as i32 || y >= g.height as i32 {
            continue;
        }
        let (mut sum, mut squares, mut both) = (0.0, 0.0, 0.0);
        for (dx, dy, m) in &model {
            let p = g.at(x + dx, y + dy);
            (sum, squares, both) = (sum + p, squares + p * p, both + p * (m - mean));
        }
        let spread = (squares - sum * sum / n).max(0.0).sqrt();
        *v = if spread < 1e-3 { -1.0 } else { both / (spread * norm) };
    }
    let mut out = Vec::new();
    while out.len() < KEPT {
        let Some((i, v)) = like.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1)) else { break };
        if v < 0.35 {
            break;
        }
        let (ox, oy) = ((i % side) as i32 - r, (i / side) as i32 - r);
        let back = |c: f32, o: i32| ((c + o as f32).round() + 0.5) * step - 0.5;
        out.push(Pose { x: back(cx, ox), y: back(cy, oy), ..around });
        for (j, v) in like.iter_mut().enumerate() {
            let (jx, jy) = ((j % side) as i32 - r, (j / side) as i32 - r);
            if (jx - ox).abs() <= 2 && (jy - oy).abs() <= 2 {
                *v = -1.0;
            }
        }
    }
    out
}

/// The best detail to follow within `reach` pixels of (x, y): a corner rather than an edge or a
/// plain area, and close to where it was asked for. With how much it stands out: how strongly the
/// picture changes there from a pixel to the next, whichever way it changes the least.
pub fn best_detail(picture: &Gray, x: f32, y: f32, radius: f32, reach: f32) -> ([f32; 2], f32) {
    let r = (radius * 0.5).max(2.0) as i32;
    let reach_px = reach.max(0.0) as i32;
    let corner = |cx: i32, cy: i32| {
        let (mut a, mut b, mut c) = (0.0f32, 0.0f32, 0.0f32);
        for dy in -r..=r {
            for dx in -r..=r {
                let (px, py) = (cx + dx, cy + dy);
                let gx = picture.at(px + 1, py) - picture.at(px - 1, py);
                let gy = picture.at(px, py + 1) - picture.at(px, py - 1);
                (a, b, c) = (a + gx * gx, b + gx * gy, c + gy * gy);
            }
        }
        0.5 * (a + c - ((a - c).powi(2) + 4.0 * b * b).sqrt())
    };
    let (ax, ay) = (x.round() as i32, y.round() as i32);
    let mut best = ([x, y], corner(ax, ay) * 3.0);
    let step = (reach_px / 12).max(1);
    for dy in (-reach_px..=reach_px).step_by(step as usize) {
        for dx in (-reach_px..=reach_px).step_by(step as usize) {
            let far = (dx * dx + dy * dy) as f32 / (reach_px * reach_px).max(1) as f32;
            let (px, py) = (ax + dx, ay + dy);
            if far > 1.0 || px < r || py < r || px >= picture.width as i32 - r || py >= picture.height as i32 - r {
                continue;
            }
            let worth = corner(px, py) * (1.0 - 0.6 * far);
            if worth > best.1 {
                best = ([px as f32, py as f32], worth);
            }
        }
    }
    let [x, y] = best.0;
    let count = (2 * r + 1).pow(2) as f32;
    (best.0, (corner(x.round() as i32, y.round() as i32).max(0.0) / count).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 480;
    const H: usize = 270;

    /// A pattern that is nowhere the same (values 0..1).
    fn noise(x: f32, y: f32) -> f32 {
        let cell = |i: i32, j: i32| {
            let mut n = (i.wrapping_mul(374_761_393) ^ j.wrapping_mul(668_265_263)) as u32;
            n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
            ((n ^ (n >> 16)) & 0xffff) as f32 / 65535.0
        };
        let (i, j) = (x.floor(), y.floor());
        let s = |t: f32| t * t * (3.0 - 2.0 * t);
        let (fx, fy) = (s(x - i), s(y - j));
        let (i, j) = (i as i32, j as i32);
        let row = |j: i32| cell(i, j) * (1.0 - fx) + cell(i + 1, j) * fx;
        row(j) * (1.0 - fy) + row(j + 1) * fy
    }

    /// An object (a disc of 60 pixels, with its own pattern) at `pose`, over a background that
    /// moves on its own (`pan`); `light`: gain and offset; `cover`: a plain bar over these columns.
    fn scene(pose: &Pose, pan: f32, light: (f32, f32), cover: Option<(f32, f32)>) -> Gray {
        let (s, c) = pose.angle.to_radians().sin_cos();
        let data = (0..W * H)
            .map(|i| {
                let (x, y) = ((i % W) as f32, (i / W) as f32);
                if cover.is_some_and(|(a, b)| x >= a && x < b) {
                    return 0.3 + 0.1 * noise(x / 30.0, y / 30.0);
                }
                let (dx, dy) = ((x - pose.x) / pose.scale, (y - pose.y) / pose.scale);
                let (u, v) = (c * dx + s * dy, c * dy - s * dx);
                let back = 0.35 * noise((x + pan) / 14.0 + 50.0, y / 14.0) + 0.1;
                let own = 0.2 + 0.7 * noise(u / 6.0 + 200.0, v / 6.0 + 200.0);
                let edge = (60.0 - u.hypot(v)).clamp(0.0, 1.0);
                (back + (own - back) * edge) * light.0 + light.1
            })
            .collect();
        Gray { width: W, height: H, data }
    }

    /// Follows the object from its middle along `path`; the largest error, in pixels.
    fn worst(path: &[Pose], light: impl Fn(usize) -> (f32, f32)) -> (f32, f32, f32) {
        let mut pin = Pinpoint::new(path[0], 14.0, [0.0; 2], false);
        let (mut far, mut size, mut turn) = (0.0f32, 0.0f32, 0.0f32);
        for (i, p) in path.iter().enumerate() {
            let (found, _) = pin.push(scene(p, 1.7 * i as f32, light(i), None)).unwrap_or_else(|| panic!("lost at {i}"));
            far = far.max(found.apart(p));
            size = size.max((found.scale / p.scale - 1.0).abs());
            turn = turn.max((found.angle - p.angle).abs());
        }
        (far, size, turn)
    }

    #[test]
    fn a_detail_is_followed_without_drifting() {
        // It wanders for 200 pictures over a background that slides.
        let path: Vec<Pose> = (0..200).map(|i| i as f32 * 0.05).map(|t| Pose::at(240.0 + 130.0 * (0.9 * t).sin(), 135.0 + 60.0 * (1.7 * t).sin())).collect();
        let (far, size, turn) = worst(&path, |i| (1.0 + 0.3 * (i as f32 * 0.1).sin(), 0.05 * (i as f32 * 0.07).cos()));
        assert!(far < 0.25 && size < 0.02 && turn < 1.0, "{far} px, {size}, {turn}°");
    }

    #[test]
    fn it_grows_and_turns_with_its_object() {
        let path: Vec<Pose> = (0..150).map(|i| i as f32).map(|t| Pose { x: 150.0 + 1.1 * t, y: 120.0 + 0.2 * t, scale: 1.0 + 0.008 * t, angle: 0.9 * t, lean: [0.0; 2] }).collect();
        let (far, size, turn) = worst(&path, |_| (1.0, 0.0));
        assert!(far < 1.0 && size < 0.04 && turn < 2.0, "{far} px, {size}, {turn}°");
    }

    #[test]
    fn hidden_a_moment_it_is_found_again() {
        // It goes behind a post, and comes out on the other side.
        let path: Vec<Pose> = (0..90).map(|i| Pose::at(120.0 + 2.6 * i as f32, 130.0)).collect();
        let mut pin = Pinpoint::new(path[0], 14.0, [0.0; 2], false);
        let (mut unseen, mut last) = (0, 0.0);
        for (i, p) in path.iter().enumerate() {
            match pin.push(scene(p, 0.0, (1.0, 0.0), Some((215.0, 262.0)))) {
                Some((found, _)) => {
                    last = found.apart(p);
                    assert!(last < 1.0, "{last} px at {i}");
                }
                None => unseen += 1,
            }
        }
        assert!((8..40).contains(&unseen) && last < 0.3, "{unseen} unseen, {last} px at the end");
        // Nothing left to look at: it is not made up.
        for _ in 0..20 {
            assert!(pin.push(scene(&Pose::at(-300.0, 0.0), 40.0, (1.0, 0.0), None)).is_none());
        }
        assert_eq!(pin.hidden(), 20);
    }

    #[test]
    fn what_passes_slowly_in_front_is_not_followed() {
        // Ten times more pictures a second: the post hides it a quarter of a pixel at a time.
        let mut pin = Pinpoint::new(Pose::at(190.0, 130.0), 14.0, [0.0; 2], false).paced(10);
        let mut unseen = 0;
        for i in 0..420 {
            let p = Pose::at(190.0 + 0.26 * i as f32, 130.0);
            match pin.push(scene(&p, 0.0, (1.0, 0.0), Some((215.0, 262.0)))) {
                Some((found, _)) => assert!(found.apart(&p) < 1.0, "{} px at {i}", found.apart(&p)),
                None => unseen += 1,
            }
        }
        assert!((80..320).contains(&unseen), "{unseen} unseen");
    }

    /// The end of a tube, seen from the front: a dark and plain lens (26 pixels), its edge hardly
    /// lighter, and the tube on its left; the ground slides behind.
    fn lens(pose: &Pose, pan: f32) -> Gray {
        let m = pose.matrix();
        let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        let data = (0..W * H)
            .map(|i| {
                let (dx, dy) = ((i % W) as f32 - pose.x, (i / W) as f32 - pose.y);
                let r = ((m[1][1] * dx - m[0][1] * dy) / det).hypot((m[0][0] * dy - m[1][0] * dx) / det);
                let ground = 0.35 + 0.4 * noise((dx + pan) / 9.0 + 70.0, (dy + 0.6 * pan) / 9.0);
                let tube = if dx < 0.0 && dy.abs() < 36.0 { 0.3 + 0.04 * (dx / 12.0).sin() } else { ground };
                let mix = |a: f32, b: f32, k: f32| a + (b - a) * k.clamp(0.0, 1.0);
                mix(mix(0.11, 0.17, r - 25.5), tube, r - 34.5)
            })
            .collect();
        Gray { width: W, height: H, data }
    }

    #[test]
    fn a_plain_lens_is_followed_by_its_edge() {
        let path: Vec<Pose> = (0..160).map(|i| i as f32).map(|t| Pose { x: 160.0 + 1.0 * t, y: 130.0 + 25.0 * (0.05 * t).sin(), scale: 1.0 + 0.3 * (0.02 * t).sin(), angle: 0.0, lean: [-0.12 * (0.03 * t).sin(), 0.05 * (0.04 * t).sin()] }).collect();
        // Put in the middle, or beside.
        for on in [[0.0, 0.0], [7.0, -6.0], [-9.0, 4.0]] {
            let first = lens(&path[0], 0.0);
            let at = path[0].place(1.0, on);
            let (middle, r, round) = surroundings(&first, at[0], at[1], 10.0, 60.0);
            assert!(round && (middle[0] - 160.0).hypot(middle[1] - 130.0) < 3.0 && (26.0..40.0).contains(&r), "{middle:?} {r} {round}");
            let mut pin = Pinpoint::new(Pose::at(at[0], at[1]), r, [(middle[0] - at[0]) / r, (middle[1] - at[1]) / r], true);
            for (i, p) in path.iter().enumerate() {
                let (found, _) = pin.push(lens(p, 2.3 * i as f32)).unwrap_or_else(|| panic!("lost at {i}"));
                let there = p.place(1.0, on);
                let far = (found.x - there[0]).hypot(found.y - there[1]);
                assert!(far < 0.8 && (found.scale / p.scale - 1.0).abs() < 0.03 && found.angle.abs() < 1e-3, "{far} px at {i}, {found:?} for {p:?}");
            }
        }
        // A detail that stands out is enough: nothing else is looked at.
        let object = scene(&Pose::at(240.0, 135.0), 0.0, (1.0, 0.0), None);
        assert_eq!(surroundings(&object, 240.0, 135.0, 14.0, 60.0), ([240.0, 135.0], 14.0, false));
    }

    #[test]
    fn the_cross_goes_to_the_nearest_corner() {
        // A square of which only a side is near: its corner is taken, not the side.
        let data = (0..W * H).map(|i| if (i % W) > 200 && (i / W) > 100 { 0.9 } else { 0.1 }).collect();
        let g = Gray { width: W, height: H, data };
        let ([x, y], clear) = best_detail(&g, 201.0, 108.0, 10.0, 14.0);
        assert!((x - 200.5).abs() < 5.0 && (y - 100.5).abs() < 5.0, "{x} {y}");
        // Nothing better around: it stays where it was put.
        let (at, plain) = best_detail(&g, 60.0, 50.0, 10.0, 14.0);
        assert!(at == [60.0, 50.0] && plain < 0.001 && clear > 0.05, "{at:?} {plain} {clear}");
    }
}
