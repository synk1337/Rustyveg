//! Many details of a film followed at once, each for as long as it is seen: what the movement of the camera is
//! worked out from ([`crate::camera`]).
//!
//! Each detail is found in the next picture from where it was, then set on what it was **where it was first
//! seen**, as it is now seen (larger, turned, from the side): it does not slip a little more at each picture.
//! When the camera turns all at once, as with a mouse in a game, how far it went is looked for on a tiny
//! picture first.

use std::collections::HashMap;

use crate::tracking::{self, Gray, Pyramid};

/// A detail, in the pictures it is seen in from `first` on: in heights of the picture, from its center.
#[derive(Clone, Debug, PartialEq)]
pub struct Trail {
    pub first: usize,
    pub places: Vec<[f32; 2]>,
}

impl Trail {
    /// The picture after the last one it is seen in.
    pub fn end(&self) -> usize {
        self.first + self.places.len()
    }

    pub fn at(&self, picture: usize) -> Option<[f32; 2]> {
        self.places.get(picture.checked_sub(self.first)?).copied()
    }
}

/// As many details as are followed at once.
const WANTED: usize = 520;
/// Of the best detail, what the faintest one is worth.
const FAINTEST: f32 = 0.0015;
/// Half the side of what is looked at around a detail, in pixels.
const HALF: i32 = 7;
const SIDE: usize = 2 * HALF as usize + 1;
/// A detail that does not come back where it was is lost (pixels).
const ROUND_TRIP: f32 = 0.7;
/// Alike enough to be the same detail as when it was first seen; below the second one, as in the picture before.
const SAME: f32 = 0.80;
const AGED: f32 = 0.90;
/// The same for one that is only where the rest of the picture says.
const JUMPED: f32 = 0.86;
/// Most a detail is moved when it is set on what it was first (pixels).
const SLIPPED: f32 = 1.2;

/// What a detail looked like, and how that is seen now.
struct Look {
    patch: Box<[f32; SIDE * SIDE]>,
    /// How fast it changes across and down, in its own pixels.
    slope: Box<[[f32; 2]; SIDE * SIDE]>,
    /// From what it was to what it is: (x, y) → (a·x + b·y, c·x + d·y).
    lean: [f32; 4],
}

fn about(i: usize) -> [f32; 2] {
    [(i % SIDE) as f32 - HALF as f32, (i / SIDE) as f32 - HALF as f32]
}

fn value(g: &Gray, x: f32, y: f32) -> f32 {
    tracking::sample(&g.data, g.width, g.height, x, y)
}

impl Look {
    fn of(picture: &Gray, at: [f32; 2]) -> Look {
        let see = |dx: f32, dy: f32| value(picture, at[0] + dx, at[1] + dy);
        let (mut patch, mut slope) = (Box::new([0.0; SIDE * SIDE]), Box::new([[0.0; 2]; SIDE * SIDE]));
        for i in 0..SIDE * SIDE {
            let [x, y] = about(i);
            patch[i] = see(x, y);
            slope[i] = [0.5 * (see(x + 1.0, y) - see(x - 1.0, y)), 0.5 * (see(x, y + 1.0) - see(x, y - 1.0))];
        }
        Look { patch, slope, lean: [1.0, 0.0, 0.0, 1.0] }
    }

    /// Set on `picture` from `at`: where it is, how it leans there and how alike it is (-1 to 1).
    fn set(&self, picture: &Gray, at: [f32; 2], lean: [f32; 4]) -> Option<([f32; 2], [f32; 4], f32)> {
        const N: f32 = (SIDE * SIDE) as f32;
        let mean = self.patch.iter().sum::<f32>() / N;
        let (mut p, mut m) = (at, lean);
        // How what is seen changes with each of the six: seen from the patch, they are always the same.
        let steps: Vec<[f32; 6]> = (0..SIDE * SIDE).map(|i| {
            let ([x, y], [gx, gy]) = (about(i), self.slope[i]);
            [gx, gy, gx * x, gx * y, gy * x, gy * y]
        }).collect();
        let mut middle = [0.0f32; 6];
        steps.iter().for_each(|s| (0..6).for_each(|k| middle[k] += s[k] / N));
        let mut h = [[0.0f64; 6]; 6];
        for s in &steps {
            for (a, row) in h.iter_mut().enumerate() {
                for (b, v) in row.iter_mut().enumerate() {
                    *v += f64::from((s[a] - middle[a]) * (s[b] - middle[b]));
                }
            }
        }
        // What is the same along an edge is not made up.
        let trace = h[0][0] + h[1][1];
        (0..2).for_each(|k| h[k][k] += 1e-3 * trace);
        (2..6).for_each(|k| h[k][k] += 2e-2 * trace * f64::from(HALF * HALF));
        let solve = lower(h)?;
        let mut alike = -1.0;
        for turn in 0..10 {
            let seen: Vec<f32> = (0..SIDE * SIDE).map(|i| { let [x, y] = about(i); value(picture, p[0] + m[0] * x + m[1] * y, p[1] + m[2] * x + m[3] * y) }).collect();
            let now = seen.iter().sum::<f32>() / N;
            let (mut both, mut a2, mut b2) = (0.0f32, 1e-9f32, 1e-9f32);
            for (a, b) in self.patch.iter().zip(&seen) {
                let (a, b) = (a - mean, b - now);
                (both, a2, b2) = (both + a * b, a2 + a * a, b2 + b * b);
            }
            alike = both / (a2 * b2).sqrt();
            if turn == 9 {
                break;
            }
            // Brighter or darker than it was, it is the same.
            let gain = (both / b2).clamp(0.2, 5.0);
            let mut g = [0.0f64; 6];
            for (i, s) in steps.iter().enumerate() {
                let e = (self.patch[i] - mean) - gain * (seen[i] - now);
                (0..6).for_each(|k| g[k] += f64::from(e * (s[k] - middle[k])));
            }
            let d = solved(&solve, g).map(|v| v as f32);
            // By how much the patch would have to move to look like what is seen: the other way round, in the picture.
            p = [p[0] + m[0] * d[0] + m[1] * d[1], p[1] + m[2] * d[0] + m[3] * d[1]];
            let by = [1.0 + d[2], d[3], d[4], 1.0 + d[5]];
            m = [m[0] * by[0] + m[1] * by[2], m[0] * by[1] + m[1] * by[3], m[2] * by[0] + m[3] * by[2], m[2] * by[1] + m[3] * by[3]];
            let size = m[0] * m[3] - m[1] * m[2];
            if !(0.15..6.0).contains(&size) || (p[0] - at[0]).hypot(p[1] - at[1]) > 3.0 {
                return None;
            }
            if d[0].abs().max(d[1].abs()) < 0.003 && d[2..].iter().all(|v| v.abs() < 0.002) {
                break;
            }
        }
        Some((p, m, alike))
    }
}

/// The lower half of a table, so that what it multiplies is found again at once (Cholesky).
fn lower<const N: usize>(mut a: [[f64; N]; N]) -> Option<[[f64; N]; N]> {
    for i in 0..N {
        for j in 0..=i {
            let s = a[i][j] - (0..j).map(|k| a[i][k] * a[j][k]).sum::<f64>();
            a[i][j] = if i == j {
                if s <= 1e-12 {
                    return None;
                }
                s.sqrt()
            } else {
                s / a[j][j]
            };
        }
    }
    Some(a)
}

fn solved<const N: usize>(l: &[[f64; N]; N], mut b: [f64; N]) -> [f64; N] {
    for i in 0..N {
        b[i] = (b[i] - (0..i).map(|k| l[i][k] * b[k]).sum::<f64>()) / l[i][i];
    }
    for i in (0..N).rev() {
        b[i] = (b[i] - (i + 1..N).map(|k| l[k][i] * b[k]).sum::<f64>()) / l[i][i];
    }
    b
}

/// Where a detail is in the next picture, and how it looks there, when it is found.
type Found = Option<([f32; 2], Seen)>;

/// A detail being followed.
struct Live {
    first: usize,
    places: Vec<[f32; 2]>,
    /// In pixels.
    at: [f32; 2],
    speed: [f32; 2],
    look: Look,
    /// For how many pictures it stayed in its place while all the rest went by: on the glass, like the signs of a game.
    stuck: u32,
}

/// What moved less than this did not (pixels).
const STILL: f32 = 0.3;

/// Follows the details of a film, one picture after the other.
#[derive(Default)]
pub struct Trails {
    last: Option<Pyramid>,
    small: Option<Small>,
    live: Vec<Live>,
    done: Vec<Trail>,
    count: usize,
    /// How many were followed when details were last looked for.
    had: usize,
    /// How fast most of them went (pixels), those on the glass aside.
    pace: f32,
}

/// What a new picture is for what was followed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// The part of the details that are found again.
    pub kept: f32,
    /// Nothing of the picture before is in this one: another shot.
    pub cut: bool,
}

impl Trails {
    pub fn new() -> Trails {
        Trails::default()
    }

    /// The next picture.
    pub fn push(&mut self, picture: Gray) -> Step {
        let (n, next) = (self.count, Pyramid::new(picture));
        let small = Small::of(&next);
        let (w, h) = next.size();
        let mut step = Step { kept: 1.0, cut: false };
        if let Some(last) = self.last.take().filter(|l| l.size() == (w, h)) {
            let had = self.live.len();
            let found = self.follow(&last, &next, self.small.as_ref().map(|s| (s, &small)));
            let live = std::mem::take(&mut self.live);
            for (mut t, now) in live.into_iter().zip(found) {
                match now {
                    Some((at, look)) => {
                        t.speed = [at[0] - t.at[0], at[1] - t.at[1]];
                        t.at = at;
                        t.places.push(place(at, w, h));
                        match look {
                            Seen::Same(lean) => t.look.lean = lean,
                            Seen::Aged => t.look = Look::of(&next.levels[0].img, at),
                        }
                        self.live.push(t);
                    }
                    None => self.done.push(Trail { first: t.first, places: t.places }),
                }
            }
            // Those that stay when the others go.
            let mut went: Vec<f32> = self.live.iter().filter(|t| t.stuck < 3).map(|t| t.speed[0].hypot(t.speed[1])).collect();
            went.sort_by(f32::total_cmp);
            self.pace = went.get(went.len() * 6 / 10).copied().unwrap_or(0.0);
            if self.pace > 2.0 {
                self.live.iter_mut().for_each(|t| t.stuck = if t.speed[0].hypot(t.speed[1]) < STILL { t.stuck + 1 } else { 0 });
            }
            self.part();
            step.kept = self.live.len() as f32 / had.max(1) as f32;
            step.cut = had >= 20 && step.kept < 0.06;
        }
        // Looked for again once enough of them are gone, or for what came in.
        if self.live.len() < WANTED * 4 / 5 || self.live.len() * 10 < self.had * 9 || n % 6 == 0 {
            self.find(&next, n);
        }
        (self.last, self.small, self.count) = (Some(next), Some(small), n + 1);
        step
    }

    /// Two that came to the same place are one: the newer one goes.
    fn part(&mut self) {
        const NEAR: f32 = 4.0;
        // By squares as wide as that.
        let mut places: HashMap<(i32, i32), Vec<[f32; 2]>> = HashMap::new();
        let cell = |p: [f32; 2]| ((p[0] / NEAR) as i32, (p[1] / NEAR) as i32);
        let mut order: Vec<usize> = (0..self.live.len()).collect();
        order.sort_by_key(|i| self.live[*i].first);
        let mut gone = vec![false; self.live.len()];
        for i in order {
            let (p, (cx, cy)) = (self.live[i].at, cell(self.live[i].at));
            let taken = (-1..=1).any(|y| (-1..=1).any(|x| places.get(&(cx + x, cy + y)).is_some_and(|all| all.iter().any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) < NEAR))));
            if taken { gone[i] = true } else { places.entry((cx, cy)).or_default().push(p) }
        }
        let mut gone = gone.into_iter();
        let (stay, done) = (&mut Vec::new(), &mut self.done);
        for t in std::mem::take(&mut self.live) {
            if gone.next() == Some(true) { done.push(Trail { first: t.first, places: t.places }) } else { stay.push(t) }
        }
        self.live = std::mem::take(stay);
    }

    /// All of them, those that are over and those that are not.
    pub fn finish(mut self) -> Vec<Trail> {
        self.done.extend(self.live.into_iter().map(|t| Trail { first: t.first, places: t.places }));
        self.done
    }

    /// Takes details where there are none.
    fn find(&mut self, picture: &Pyramid, n: usize) {
        let (w, h) = picture.size();
        let apart = ((w * h) as f32 / (WANTED as f32 * 1.7)).sqrt().max(6.0);
        let (gw, gh) = (w.div_ceil(4), h.div_ceil(4));
        let mut taken = vec![false; gw * gh];
        let far = (apart / 4.0).ceil() as i32;
        for t in &self.live {
            let (cx, cy) = ((t.at[0] / 4.0) as i32, (t.at[1] / 4.0) as i32);
            for y in (cy - far).max(0)..=(cy + far).min(gh as i32 - 1) {
                for x in (cx - far).max(0)..=(cx + far).min(gw as i32 - 1) {
                    taken[y as usize * gw + x as usize] |= (x - cx).pow(2) + (y - cy).pow(2) <= far * far;
                }
            }
        }
        let free = |x: f32, y: f32| !taken[(y as usize / 4) * gw + x as usize / 4];
        let most = WANTED.saturating_sub(self.live.len());
        let level = &picture.levels[0];
        for at in tracking::corners(level, [0, 0, w as i32, h as i32], &free, most, apart, FAINTEST) {
            self.live.push(Live { first: n, places: vec![place(at, w, h)], at, speed: [0.0; 2], look: Look::of(&level.img, at), stuck: 0 });
        }
        self.had = self.live.len();
    }

    /// Where each of them is in `next`.
    fn follow(&self, last: &Pyramid, next: &Pyramid, small: Option<(&Small, &Small)>) -> Vec<Found> {
        let each = |f: &(dyn Fn(usize, &Live) -> Found + Sync)| -> Vec<Found> {
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
            let part = self.live.len().div_ceil(threads).max(1);
            std::thread::scope(|s| {
                let jobs: Vec<_> = self.live.chunks(part).enumerate().map(|(k, c)| s.spawn(move || c.iter().enumerate().map(|(i, t)| f(k * part + i, t)).collect::<Vec<_>>())).collect();
                jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
            })
        };
        let mut found = each(&|_, t| t.step(last, next, t.speed));
        let free = self.live.iter().filter(|t| t.stuck < 3).count();
        if self.live.iter().zip(&found).filter(|(t, f)| t.stuck < 3 && f.is_some()).count() * 10 >= free * 8 {
            return found;
        }
        // It did not go on as it was: how far most of the picture went is looked for, then the details again from there.
        let (w, h) = last.size();
        let k = w as f32 / SMALL as f32;
        for by in small.map(|(a, b)| a.shifts(b)).unwrap_or_default() {
            let by = by.map(|v| v * k);
            let more = each(&|i, t| if found[i].is_some() { None } else { t.step(last, next, by) });
            found.iter_mut().zip(more).for_each(|(f, m)| *f = f.take().or(m));
        }
        // Those that are still missing from how those around them went: in a picture that turns, each part goes its own way.
        // What stays in its place all at once, when all went fast, is on the glass too, unless it is most of the picture.
        let pairs = |found: &[Option<([f32; 2], Seen)>]| {
            let all: Vec<([f32; 2], [f32; 2])> = self.live.iter().zip(found).filter(|(t, _)| t.stuck < 3).filter_map(|(t, f)| Some((t.at, f.as_ref()?.0))).collect();
            let stays = |p: &([f32; 2], [f32; 2])| (p.1[0] - p.0[0]).hypot(p.1[1] - p.0[1]) < STILL;
            if self.pace > 4.0 && all.iter().filter(|p| stays(p)).count() * 10 < free * 4 { all.into_iter().filter(|p| !stays(p)).collect() } else { all }
        };
        let mut told = pairs(&found);
        for _ in 0..3 {
            let Some(flat) = Flat::of(&told, [w as f32, h as f32]) else { break };
            let more = each(&|i, t| match &found[i] {
                Some((q, _)) if flat.agrees(t.at, *q) => None,
                _ => {
                    let e = flat.at(t.at);
                    t.step(last, next, [e[0] - t.at[0], e[1] - t.at[1]]).or_else(|| t.jump(next, &flat))
                }
            });
            let was = told.len();
            for ((f, m), t) in found.iter_mut().zip(more).zip(&self.live) {
                if t.stuck < 3 && !f.as_ref().is_some_and(|(q, _)| flat.agrees(t.at, *q)) {
                    *f = m.filter(|(q, _)| flat.agrees(t.at, *q));
                }
            }
            told = pairs(&found);
            // With more of them, it is known better, and gives others.
            if told.len() * 10 < was * 12 {
                break;
            }
        }
        found
    }
}

/// How a detail is seen once it is found again.
enum Seen {
    /// As it was first, leaning this way.
    Same([f32; 4]),
    /// Only as it was in the picture before.
    Aged,
}

impl Live {
    fn step(&self, last: &Pyramid, next: &Pyramid, by: [f32; 2]) -> Option<([f32; 2], Seen)> {
        let (w, h) = next.size();
        let q = tracking::lucas_kanade(last, next, self.at, by)?;
        let edge = HALF as f32;
        if q[0] < edge || q[1] < edge || q[0] > w as f32 - 1.0 - edge || q[1] > h as f32 - 1.0 - edge {
            return None;
        }
        let back = tracking::lucas_kanade(next, last, q, [self.at[0] - q[0], self.at[1] - q[1]])?;
        if (back[0] - self.at[0]).hypot(back[1] - self.at[1]) > ROUND_TRIP {
            return None;
        }
        let picture = &next.levels[0].img;
        match self.look.set(picture, q, self.look.lean) {
            Some((p, lean, alike)) if alike > SAME && (p[0] - q[0]).hypot(p[1] - q[1]) < SLIPPED => {
                let size = lean[0] * lean[3] - lean[1] * lean[2];
                // Seen from much nearer, or no longer quite the same: it starts again from what it is now.
                Some((p, if alike < AGED || !(0.4..2.5).contains(&size) { Seen::Aged } else { Seen::Same(lean) }))
            }
            _ => {
                // It changed at once: it may still be the one of the picture before.
                let (p, _, alike) = Look::of(&last.levels[0].img, self.at).set(picture, q, [1.0, 0.0, 0.0, 1.0])?;
                (alike > SAME && (p[0] - q[0]).hypot(p[1] - q[1]) < SLIPPED).then_some((p, Seen::Aged))
            }
        }
    }
}

impl Live {
    /// Where the whole picture says it went, leaning as it says: when the camera turns fast, what was in the middle is on a
    /// side, and looks wider.
    fn jump(&self, next: &Pyramid, flat: &Flat) -> Option<([f32; 2], Seen)> {
        let (picture, e) = (&next.levels[0].img, flat.at(self.at));
        let edge = HALF as f32;
        if e[0] < edge || e[1] < edge || e[0] > picture.width as f32 - 1.0 - edge || e[1] > picture.height as f32 - 1.0 - edge {
            return None;
        }
        let (a, b) = (flat.at([self.at[0] + 1.0, self.at[1]]), flat.at([self.at[0], self.at[1] + 1.0]));
        let (by, m) = ([a[0] - e[0], b[0] - e[0], a[1] - e[1], b[1] - e[1]], self.look.lean);
        let lean = [by[0] * m[0] + by[1] * m[2], by[0] * m[1] + by[1] * m[3], by[2] * m[0] + by[3] * m[2], by[2] * m[1] + by[3] * m[3]];
        // From the places around, for what is near went a little further.
        (0..9).filter_map(|k| {
            const APART: f32 = 2.5;
            let from = [e[0] + APART * (k % 3) as f32 - APART, e[1] + APART * (k / 3) as f32 - APART];
            self.look.set(picture, from, lean)
        }).max_by(|a, b| a.2.total_cmp(&b.2)).filter(|f| f.2 > JUMPED).map(|(p, _, _)| (p, Seen::Aged))
    }
}

/// Pixels → heights of the picture from its center.
fn place(p: [f32; 2], w: usize, h: usize) -> [f32; 2] {
    let k = h as f32;
    [(p[0] + 0.5 - 0.5 * w as f32) / k, (p[1] + 0.5 - 0.5 * h as f32) / k]
}

// ---------------------------------------------------------------------------------------------
// When the camera turns all at once

/// Pixels across the tiny picture.
const SMALL: usize = 80;

/// A tiny picture, without what is plain in it.
struct Small {
    w: usize,
    h: usize,
    data: Vec<f32>,
}

impl Small {
    fn of(p: &Pyramid) -> Small {
        let from = &p.levels[p.levels.len() - 1].img;
        let (w, h) = (SMALL, (SMALL * from.height).div_ceil(from.width.max(1)).max(8));
        let (kx, ky) = (from.width as f32 / w as f32, from.height as f32 / h as f32);
        let all: Vec<f32> = (0..w * h).map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            (0..4).map(|k| value(from, (x + 0.25 + 0.5 * (k % 2) as f32) * kx - 0.5, (y + 0.25 + 0.5 * (k / 2) as f32) * ky - 0.5)).sum::<f32>() * 0.25
        }).collect();
        let around = |i: usize| {
            const R: i32 = 4;
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            let (mut sum, mut n) = (0.0, 0.0);
            for dy in (-R..=R).step_by(2) {
                for dx in (-R..=R).step_by(2) {
                    let (x, y) = (x + dx, y + dy);
                    if x >= 0 && y >= 0 && x < w as i32 && y < h as i32 {
                        (sum, n) = (sum + all[y as usize * w + x as usize], n + 1.0);
                    }
                }
            }
            sum / n
        };
        Small { w, h, data: (0..w * h).map(|i| all[i] - around(i)).collect() }
    }

    /// How far it may have gone to become `next`, in its pixels: the likeliest first.
    fn shifts(&self, next: &Small) -> Vec<[f32; 2]> {
        const KEPT: usize = 4;
        if (self.w, self.h) != (next.w, next.h) {
            return Vec::new();
        }
        let (w, h) = (self.w as i32, self.h as i32);
        let (mx, my) = (w * 3 / 4, h * 2 / 3);
        let score = |dx: i32, dy: i32| {
            let (mut ab, mut aa, mut bb) = (0.0f32, 1e-6f32, 1e-6f32);
            for y in 0.max(-dy)..h.min(h - dy) {
                let (x0, x1) = (0.max(-dx), w.min(w - dx));
                let a = &self.data[(y * w + x0) as usize..(y * w + x1) as usize];
                let b = &next.data[((y + dy) * w + x0 + dx) as usize..((y + dy) * w + x1 + dx) as usize];
                for (p, q) in a.iter().zip(b) {
                    (ab, aa, bb) = (ab + p * q, aa + p * p, bb + q * q);
                }
            }
            // The less of the picture is left, the more it must be alike.
            let left = ((w - dx.abs()) * (h - dy.abs())) as f32 / (w * h) as f32;
            ab / (aa * bb).sqrt() * left.powf(0.25)
        };
        let across = (2 * mx + 1) as usize;
        let all: Vec<f32> = (-my..=my).flat_map(|dy| (-mx..=mx).map(move |dx| (dx, dy))).map(|(dx, dy)| score(dx, dy)).collect();
        let peak = |i: usize| {
            let (x, y) = ((i % across) as i32, (i / across) as i32);
            (-2..=2).all(|dy| (-2..=2).all(|dx| {
                let (x, y) = (x + dx, y + dy);
                x < 0 || y < 0 || x > 2 * mx || y > 2 * my || all[y as usize * across + x as usize] <= all[i]
            }))
        };
        let mut best: Vec<usize> = (0..all.len()).filter(|i| all[*i] > 0.1).filter(|i| peak(*i)).collect();
        best.sort_by(|a, b| all[*b].total_cmp(&all[*a]));
        best.into_iter().take(KEPT).map(|i| [(i % across) as f32 - mx as f32, (i / across) as f32 - my as f32]).collect()
    }
}

/// How a picture goes as a whole, when it mostly turns: as one flat surface.
struct Flat {
    h: [f64; 9],
    size: [f32; 2],
}

impl Flat {
    /// How far from it a detail may be, for what is near to go faster (in heights of the picture).
    const FAR: f32 = 0.045;

    fn of(pairs: &[([f32; 2], [f32; 2])], size: [f32; 2]) -> Option<Flat> {
        if pairs.len() < 8 {
            return None;
        }
        let k = f64::from(size[1]);
        let norm = |p: [f32; 2]| [f64::from(p[0] - 0.5 * size[0]) / k, f64::from(p[1] - 0.5 * size[1]) / k];
        let all: Vec<([f64; 2], [f64; 2])> = pairs.iter().map(|(a, b)| (norm(*a), norm(*b))).collect();
        let off = |h: &[f64; 9], (a, b): &([f64; 2], [f64; 2])| {
            let w = h[6] * a[0] + h[7] * a[1] + h[8];
            if w <= 1e-6 { f64::MAX } else { ((h[0] * a[0] + h[1] * a[1] + h[2]) / w - b[0]).hypot((h[3] * a[0] + h[4] * a[1] + h[5]) / w - b[1]) }
        };
        let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ all.len() as u64;
        let mut draw = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed % all.len() as u64) as usize };
        let (most, mut best) = (f64::from(Flat::FAR), (0.0, None));
        for _ in 0..400 {
            let four = [draw(), draw(), draw(), draw()];
            let Some(h) = fitted(&four.map(|i| (all[i], 1.0))) else { continue };
            // Nearer counts more.
            let score: f64 = all.iter().map(|p| (1.0 - (off(&h, p) / most).powi(2)).max(0.0)).sum();
            if score > best.0 {
                best = (score, Some(h));
            }
        }
        let mut h = best.1?;
        for _ in 0..4 {
            let near: Vec<_> = all.iter().map(|p| (*p, (1.0 - (off(&h, p) / most).powi(2)).max(0.0))).filter(|p| p.1 > 0.0).collect();
            h = fitted(&near)?;
        }
        (best.0 >= 6.0).then_some(Flat { h, size })
    }

    fn at(&self, p: [f32; 2]) -> [f32; 2] {
        let k = f64::from(self.size[1]);
        let [x, y] = [0, 1].map(|i| f64::from(p[i] - 0.5 * self.size[i]) / k);
        let h = &self.h;
        let w = (h[6] * x + h[7] * y + h[8]).max(1e-6);
        [((h[0] * x + h[1] * y + h[2]) / w * k) as f32 + 0.5 * self.size[0], ((h[3] * x + h[4] * y + h[5]) / w * k) as f32 + 0.5 * self.size[1]]
    }

    fn agrees(&self, a: [f32; 2], b: [f32; 2]) -> bool {
        let e = self.at(a);
        (e[0] - b[0]).hypot(e[1] - b[1]) < Flat::FAR * self.size[1]
    }
}

/// Where something is in a picture, where it is in another, and how much that counts.
type Pair = (([f64; 2], [f64; 2]), f64);

/// The flat motion that does best for these pairs.
fn fitted(pairs: &[Pair]) -> Option<[f64; 9]> {
    let (mut m, mut r) = ([[0.0f64; 8]; 8], [0.0f64; 8]);
    for ((a, b), w) in pairs {
        for (row, to) in [([a[0], a[1], 1.0, 0.0, 0.0, 0.0, -a[0] * b[0], -a[1] * b[0]], b[0]), ([0.0, 0.0, 0.0, a[0], a[1], 1.0, -a[0] * b[1], -a[1] * b[1]], b[1])] {
            for i in 0..8 {
                r[i] += w * row[i] * to;
                (0..8).for_each(|j| m[i][j] += w * row[i] * row[j]);
            }
        }
    }
    (0..8).for_each(|i| m[i][i] += 1e-9);
    let h = solved(&lower(m)?, r);
    h.iter().all(|v| v.is_finite()).then(|| [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 480;
    const H: usize = 270;

    fn texture(x: f32, y: f32) -> f32 {
        let wave = |a: f32, b: f32, c: f32| (a * x + b * y + c).sin();
        0.5 + 0.12 * wave(0.11, 0.03, 0.3) * wave(0.02, 0.13, 0.0) + 0.1 * wave(0.23, -0.05, 1.0) * wave(0.04, 0.19, 2.0) + 0.1 * wave(0.031, 0.017, 0.5) + 0.06 * wave(0.31, -0.17, 2.0)
    }

    /// What is at `back(x, y)` of the texture, for each pixel.
    fn picture(back: impl Fn(f32, f32) -> [f32; 2]) -> Gray {
        Gray { width: W, height: H, data: (0..W * H).map(|i| { let [x, y] = back((i % W) as f32, (i / W) as f32); texture(x, y) }).collect() }
    }

    #[test]
    fn details_are_followed_without_slipping_while_the_picture_grows_and_turns() {
        let way = |n: usize| { let t = n as f32; (1.0 + 0.012 * t, (0.4 * t).to_radians(), [1.3 * t, -0.7 * t]) };
        let mut all = Trails::new();
        for n in 0..30 {
            let (k, a, by) = way(n);
            let (s, c) = a.sin_cos();
            all.push(picture(|x, y| { let (x, y) = ((x - 240.0 - by[0]) / k, (y - 135.0 - by[1]) / k); [c * x + s * y + 240.0, c * y - s * x + 135.0] }));
        }
        let trails = all.finish();
        let whole: Vec<&Trail> = trails.iter().filter(|t| t.first == 0 && t.end() == 30).collect();
        assert!(whole.len() > 100, "{}", whole.len());
        let mut off: Vec<f32> = whole.iter().map(|t| {
            let at = |n: usize| { let p = t.at(n).unwrap(); [p[0] * H as f32 + 240.0 - 0.5, p[1] * H as f32 + 135.0 - 0.5] };
            let (k, a, by) = way(29);
            let (s, c) = a.sin_cos();
            let (x, y) = (at(0)[0] - 240.0, at(0)[1] - 135.0);
            (at(29)[0] - (k * (c * x - s * y) + 240.0 + by[0])).hypot(at(29)[1] - (k * (s * x + c * y) + 135.0 + by[1]))
        }).collect();
        off.sort_by(f32::total_cmp);
        assert!(off[off.len() / 2] < 0.06 && off[off.len() * 9 / 10] < 0.2, "{} {}", off[off.len() / 2], off[off.len() * 9 / 10]);
    }

    #[test]
    fn a_camera_that_turns_all_at_once_does_not_lose_them() {
        let mut all = Trails::new();
        for by in [0.0, 1.0, 150.0, 151.0] {
            all.push(picture(|x, y| [x + by, y - 0.2 * by]));
        }
        let trails = all.finish();
        let whole = trails.iter().filter(|t| t.first == 0 && t.end() == 4).count();
        assert!(whole > 60, "{whole}");
        // None of them went elsewhere.
        for t in trails.iter().filter(|t| t.first == 0 && t.end() == 4) {
            let (a, b) = (t.at(1).unwrap(), t.at(2).unwrap());
            assert!(((a[0] - b[0]) * H as f32 - 149.0).abs() < 0.5, "{a:?} {b:?}");
        }
    }

    #[test]
    fn another_shot_is_told() {
        let mut all = Trails::new();
        let steps: Vec<bool> = (0..6).map(|n| all.push(picture(|x, y| if n < 3 { [x, y] } else { [900.0 + 0.7 * y, 3000.0 - 1.3 * x] })).cut).collect();
        assert_eq!(steps, [false, false, false, true, false, false]);
    }
}
