//! Flat surfaces followed in the pictures of a media: a screen, a sign, a door, the side of a car. What is
//! laid on one ([`rveg_core::Lay`]) goes with it in perspective.
//!
//! A surface is a cross ([`Cross::surface`]) like the others: whatever can be attached to a detail goes with
//! its middle, its size and its rotation. Two things are kept apart: **what is followed**, a region of the
//! picture whose corners are known in each picture ([`Surface::region`]), and **the corners of what is laid
//! there** ([`Surface::corners`]), put by hand on that region. Moving a corner in any picture puts it right in
//! all of them, and nothing is followed again. Where the surface was badly seen for a moment, it is put right
//! around one picture only ([`Moment`]).
//!
//! What passes in front of it is known from what is seen of it, an object cut out of the pictures like the others
//! ([`crate::cutout::Cutout::surface`]).

use std::sync::Arc;

use rveg_core::Id;
use rveg_core::plane::{self, Quad, SQUARE, Solid, Warp};
use rveg_video::{Frame, VideoSource};
use rveg_video::plane::PlaneTracker;
use rveg_video::tracking::{Gray, Motion};
use serde::{Deserialize, Serialize};

use crate::cross::{self, Cross};

/// The corners of something in a picture, in heights of it from its center.
pub type Corners = [[f32; 2]; 4];

fn fine(c: &Corners) -> Quad {
    c.map(|p| p.map(f64::from))
}

fn plain(q: &Quad) -> Corners {
    q.map(|p| p.map(|v| v as f32))
}

/// A flat surface, followed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Surface {
    /// The corners of the region followed, in each picture from the first one of the path of its cross.
    #[serde(with = "region_text")]
    pub region: Arc<Vec<Corners>>,
    /// The corners of the surface on that region, whose own are (0, 0), (1, 0), (1, 1) and (0, 1).
    #[serde(default = "whole", skip_serializing_if = "is_whole")]
    pub corners: Corners,
    /// How many times wider than high it is, as its perspective tells.
    pub wide: f32,
    /// The same, said by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<f32>,
    /// How round its corners are: 0 for a sign, 1 when its shortest side is half a circle.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub round: f32,
    /// Where it was put right for a moment only, in the order of the pictures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moments: Vec<Moment>,
    /// Its colors where it is lit, and where it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tones: Option<Tones>,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// A surface put right around one picture: its corners there, and less and less so as it goes away.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    pub picture: i64,
    /// By how much its corners moved on the region followed.
    pub by: Corners,
    /// Over how many pictures on each side.
    pub reach: i64,
}

/// The colors of a surface (red, green, blue), as its file has them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tones {
    pub bright: [f32; 3],
    pub dark: [f32; 3],
}

impl Default for Tones {
    /// Those of a wall.
    fn default() -> Tones {
        Tones { bright: [0.8; 3], dark: [0.1; 3] }
    }
}

impl Tones {
    /// Those of the surface with its corners at `corners` in `picture` (heights of it, from its center).
    pub fn of(picture: &Frame, corners: &Corners) -> Option<Tones> {
        /// Places looked at on each side, its edges left aside.
        const SIDE: usize = 48;
        let (on, (w, h)) = (Warp::onto(&fine(corners))?, picture.size());
        let (w, h) = (f64::from(w), f64::from(h));
        let at = |k: usize| 0.04 + 0.92 * (k as f64 + 0.5) / SIDE as f64;
        let seen: Vec<[f32; 3]> = (0..SIDE * SIDE).filter_map(|i| {
            let [x, y] = on.apply([at(i % SIDE), at(i / SIDE)])?;
            let (x, y) = (x * h + w / 2.0, y * h + h / 2.0);
            let c = ((0.0..w).contains(&x) && (0.0..h).contains(&y)).then(|| picture.sample(x as f32, y as f32))?;
            Some([c.r, c.g, c.b])
        }).collect();
        if seen.len() < SIDE {
            return None;
        }
        let share = |part: f64| std::array::from_fn(|i| {
            let mut all: Vec<f32> = seen.iter().map(|c| c[i]).collect();
            let k = ((all.len() - 1) as f64 * part).round() as usize;
            (*all.select_nth_unstable_by(k, f32::total_cmp).1 * 1e4).round() / 1e4
        });
        Some(Tones { bright: share(0.85), dark: share(0.15) })
    }
}

fn whole() -> Corners {
    plain(&SQUARE)
}

fn is_whole(c: &Corners) -> bool {
    *c == whole()
}

/// The narrowest a surface may be, for its height, and the widest the other way round.
pub const MOST_WIDE: f32 = 20.0;

impl Surface {
    /// One whose proportions are known, with its corners in each picture.
    pub(crate) fn known(region: Vec<Corners>, wide: f32) -> Surface {
        Surface { region: Arc::new(region), corners: whole(), wide, shape: None, round: 0.0, moments: Vec::new(), tones: None }
    }

    /// Its corners are these in each picture: they are known, not followed.
    pub(crate) fn retrace(&mut self, region: impl Iterator<Item = Corners>, wide: f32) {
        (self.region, self.wide) = (Arc::new(region.map(region_text::as_read).collect()), wide);
    }

    /// How many times wider than high it is.
    pub fn proportions(&self) -> f64 {
        f64::from(self.shape.unwrap_or(self.wide)).clamp(1.0 / f64::from(MOST_WIDE), f64::from(MOST_WIDE))
    }

    /// Its corners on its region, at the fractional picture `pos`.
    fn corners_at(&self, pos: f64) -> Corners {
        let next = self.moments.partition_point(|m| m.picture as f64 <= pos);
        let (before, after) = (next.checked_sub(1).map(|k| &self.moments[k]), self.moments.get(next));
        let ease = |v: f64| { let v = v.clamp(0.0, 1.0); v * v * (3.0 - 2.0 * v) };
        let gone = |m: &Moment| ease(1.0 - (pos - m.picture as f64).abs() / m.reach.max(1) as f64);
        // Near each other, it goes straight from one to the next.
        let (a, b) = match (before, after) {
            (Some(a), Some(b)) if b.picture - a.picture <= a.reach + b.reach => {
                let part = ease((pos - a.picture as f64) / (b.picture - a.picture) as f64);
                (1.0 - part, part)
            }
            _ => (before.map_or(0.0, gone), after.map_or(0.0, gone)),
        };
        let by = |m: Option<&Moment>, k: usize, i: usize| m.map_or(0.0, |m| f64::from(m.by[k][i]));
        std::array::from_fn(|k| [0, 1].map(|i| (f64::from(self.corners[k][i]) + a * by(before, k, i) + b * by(after, k, i)) as f32))
    }

    /// Its corners at the fractional picture `pos`, when those of its region are at `region`.
    fn on(&self, region: &Quad, pos: f64) -> Option<Quad> {
        let corners = if self.moments.is_empty() { self.corners } else { self.corners_at(pos) };
        if is_whole(&corners) { Some(*region) } else { Warp::onto(region)?.quad(&fine(&corners)) }
    }

    /// Where its region is at the fractional place `k` of the path.
    fn region_at(&self, k: f64) -> Option<Quad> {
        let last = self.region.len().checked_sub(1)?;
        let k = k.clamp(0.0, last as f64);
        let (i, part) = (k.floor() as usize, k.fract());
        let a = fine(&self.region[i]);
        if part < 1e-6 {
            return Some(a);
        }
        Some(between(&a, &fine(&self.region[i + 1]), part))
    }

    /// The radius of its corners, for a height of 1.
    pub fn radius(&self) -> f64 {
        0.5 * f64::from(self.round.clamp(0.0, 1.0)) * self.proportions().min(1.0)
    }

    /// Its longest sides, across and down, in all of the pictures (heights of the picture).
    pub fn largest(&self) -> [f64; 2] {
        let step = (self.region.len() / 64).max(1);
        let long = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        self.region.iter().step_by(step).filter_map(|r| self.on(&fine(r), f64::NEG_INFINITY)).fold([0.0; 2], |[x, y], [a, b, c, d]| [x.max(long(a, b)).max(long(d, c)), y.max(long(a, d)).max(long(b, c))])
    }

    /// The corners of a picture at `corners`, on its region at the place `k` of the path. `None`: they are not those of a
    /// flat surface.
    fn on_region(&self, k: i64, corners: &Quad) -> Option<[[f64; 2]; 4]> {
        Warp::onto(&self.region_at(k as f64)?)?.inverse()?.quad(corners).filter(|_| plane::is_flat(corners))
    }

    /// Whether it can be used with a path of `pictures` pictures.
    pub fn is_sound(&self, pictures: usize) -> bool {
        let sane = |c: &Corners| c.iter().flatten().all(|v| v.abs() < 100.0);
        let moments = self.moments.iter().all(|m| sane(&m.by)) && self.moments.is_sorted_by(|a, b| a.picture < b.picture);
        self.region.len() == pictures && sane(&self.corners) && moments && plane::is_flat(&fine(&self.corners)) && self.wide.is_finite() && self.round.is_finite()
    }
}

/// A hundred-thousandth of a surface is enough, and is written short.
fn short(c: Quad) -> Corners {
    plain(&c).map(|p| p.map(|v| (v * 1e5).round() / 1e5))
}

fn between(a: &Quad, b: &Quad, part: f64) -> Quad {
    std::array::from_fn(|k| [0, 1].map(|i| a[k][i] + part * (b[k][i] - a[k][i])))
}

/// What was seen of a surface from the picture where it was put on, going away from it one picture after the
/// other.
pub type Sightings = Vec<Option<Corners>>;

impl Cross {
    /// On a flat surface whose corners are at `corners` in picture `picture` of a media (clockwise from its
    /// top left), not followed yet. `None`: it is no flat surface.
    pub fn on_surface(id: Id, corners: &Corners, picture: i64) -> Option<Cross> {
        let corners = region_text::as_read(*corners);
        if !plane::is_flat(&fine(&corners)) {
            return None;
        }
        let mut c = Cross::new(id, [0.0; 2], picture);
        c.surface = Some(Surface { region: Arc::new(vec![corners]), corners: whole(), wide: 1.0, shape: None, round: 0.0, moments: Vec::new(), tones: None });
        c.resurfaced();
        Some(c)
    }

    /// Takes in what `picture` says of its surface, whose corners are at `corners` there: its colors, and, for one that was
    /// just put, how round its corners are.
    pub fn look_at_surface(&mut self, picture: &Frame, corners: &Corners, new: bool) {
        let Some(s) = &mut self.surface else { return };
        s.tones = Tones::of(picture, corners).or(s.tones);
        if new {
            s.round = rounded(&Gray::from_frame(picture), corners, s.proportions());
        }
    }

    /// Takes in what was seen of its surface from picture `at`, going back from there and going on (both start
    /// with `at` itself): where it is put by hand, or an end of what is known of it. What was known elsewhere
    /// stays.
    pub fn learn_surface(&mut self, at: i64, back: &[Option<Corners>], ahead: &[Option<Corners>]) {
        let (first, last) = (self.first, self.last());
        let Some(s) = &self.surface else { return };
        let (lo, hi) = (first.min(at - back.len().max(1) as i64 + 1), last.max(at + ahead.len().max(1) as i64 - 1));
        let known = |i: i64| (first <= i && i <= last && self.is_seen(i)).then(|| s.region[(i - first) as usize]);
        // What was followed again takes the place of what was known there.
        let seen: Sightings = (lo..=hi)
            .map(|i| {
                let side = if i < at { back } else { ahead };
                match side.get(i.abs_diff(at) as usize) {
                    Some(new) if i != at => *new,
                    Some(new) => known(i).or(*new),
                    None => known(i),
                }
            })
            .collect();
        self.hidden.clear();
        let mut i = 0;
        while i < seen.len() {
            let end = i + seen[i..].iter().position(|s| s.is_some() != seen[i].is_some()).unwrap_or(seen.len() - i);
            if seen[i].is_none() {
                self.hidden.push((lo + i as i64, lo + end as i64 - 1));
            }
            i = end;
        }
        let region = mended(&seen).into_iter().map(region_text::as_read).collect();
        self.first = lo;
        if let Some(s) = &mut self.surface {
            s.region = Arc::new(region);
        }
        self.resurfaced();
    }

    /// The corners of its surface at the fractional picture `pos`, averaged over `around` pictures on each
    /// side.
    pub fn surface_at(&self, pos: f64, around: f64) -> Option<Quad> {
        if self.place.is_some() {
            return self.placed_corners(pos);
        }
        let s = self.surface.as_ref()?;
        let at = |pos: f64| s.region_at(pos - self.first as f64);
        // Nearer to an end, over less: it would lag there.
        let around = around.min(pos - self.first as f64).min(self.last() as f64 - pos);
        if around < 0.5 {
            return s.on(&at(pos)?, pos);
        }
        let n = around.ceil() as i64;
        let (mut sum, mut total) = ([[0.0; 2]; 4], 0.0);
        for k in -n..=n {
            let u = k as f64 / n as f64;
            let w = 0.5 + 0.5 * (std::f64::consts::PI * u * n as f64 / (n as f64 + 1.0)).cos();
            let q = at(pos + u * around)?;
            (0..4).for_each(|k| (0..2).for_each(|i| sum[k][i] += w * q[k][i]));
            total += w;
        }
        s.on(&sum.map(|p| p.map(|v| v / total)), pos)
    }

    /// Puts the corners of its surface at `corners` in picture `i`: they are right in all the others. Whether they
    /// are those of a flat surface.
    pub fn put_corners(&mut self, i: i64, corners: &Quad) -> bool {
        let first = self.first;
        let Some(s) = &mut self.surface else { return false };
        let Some(on) = s.on_region(i - first, corners) else { return false };
        // What was put right around there stays so.
        let (now, was) = (s.corners_at(i as f64), s.corners);
        let short = short(std::array::from_fn(|k| [0, 1].map(|j| on[k][j] - f64::from(now[k][j] - was[k][j]))));
        if !plane::is_flat(&fine(&short)) {
            return false;
        }
        s.corners = short;
        self.resurfaced();
        true
    }

    /// Puts the corners of its surface at `corners` around picture `i` only: over `reach` pictures on each side, they
    /// go back to where they were. Whether they are those of a flat surface.
    pub fn put_moment(&mut self, i: i64, corners: &Quad, reach: i64) -> bool {
        let first = self.first;
        let Some(s) = &mut self.surface else { return false };
        let Some(on) = s.on_region(i - first, corners) else { return false };
        let by = short(std::array::from_fn(|k| [0, 1].map(|j| on[k][j] - f64::from(s.corners[k][j]))));
        let k = s.moments.partition_point(|m| m.picture < i);
        let moment = Moment { picture: i, by, reach: reach.max(1) };
        match s.moments.get_mut(k).filter(|m| m.picture == i) {
            Some(m) => *m = Moment { reach: m.reach, ..moment },
            None => s.moments.insert(k, moment),
        }
        self.resurfaced();
        true
    }

    /// The moments its surface was put right at are as they say after `f`.
    pub fn edit_moments(&mut self, f: impl FnOnce(&mut Vec<Moment>)) {
        let Some(s) = &mut self.surface else { return };
        f(&mut s.moments);
        s.moments.sort_by_key(|m| m.picture);
        s.moments.dedup_by_key(|m| m.picture);
        self.resurfaced();
    }

    /// The picture its surface was put on first.
    pub fn home(&self) -> i64 {
        self.fixes.first().copied().unwrap_or(self.first).clamp(self.first, self.last().max(self.first))
    }

    /// Whether its surface still has its corners at `on` in the picture it was put on first, or about.
    pub fn is_still_on(&self, on: &Corners) -> bool {
        /// In heights of the picture: what is seen of it is known to a little more than that.
        const FAR: f64 = 0.012;
        let now = self.surface_at(self.home() as f64, 0.0);
        now.is_some_and(|now| now.iter().zip(&fine(on)).all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) <= FAR))
    }

    /// What is followed is now the surface itself, as it is in each picture: it can be followed again from any of
    /// them.
    pub fn anchor_surface(&mut self) {
        let Some(s) = &mut self.surface else { return };
        let first = self.first;
        let region: Option<Vec<Corners>> = s.region.iter().zip(first..).map(|(r, i)| Some(region_text::as_read(plain(&s.on(&fine(r), i as f64)?)))).collect();
        if let Some(region) = region {
            (s.region, s.corners) = (Arc::new(region), whole());
            s.moments.clear();
            self.resurfaced();
        }
    }

    /// Where what is followed of its surface is in picture `i`, in the pictures it is known in.
    pub fn region_in(&self, i: i64) -> Option<Corners> {
        self.surface.as_ref()?.region.get(usize::try_from(i - self.first).ok()?).copied()
    }

    /// Its top is now the side on its right (`right`), or the one on its left.
    pub fn turn_surface(&mut self, right: bool) {
        let Some(s) = &mut self.surface else { return };
        for c in std::iter::once(&mut s.corners).chain(s.moments.iter_mut().map(|m| &mut m.by)) {
            if right { c.rotate_left(1) } else { c.rotate_right(1) }
        }
        s.shape = s.shape.map(|v| 1.0 / v);
        self.resurfaced();
    }

    /// Its path and its proportions, after its surface: the middle of it, and how large and how far turned it is
    /// compared with where it was put first.
    fn resurfaced(&mut self) {
        let put = self.home();
        let Some(s) = &self.surface else { return };
        let seen: Vec<Option<Quad>> = s.region.iter().zip(self.first..).map(|(r, i)| s.on(&fine(r), i as f64)).collect();
        let Some(first) = seen.get((put - self.first) as usize).copied().flatten() else { return };
        let path = path_of(&seen, &first);
        // Its proportions as most of its pictures tell, among those where it is seen.
        let sights: Vec<usize> = (0..seen.len()).filter(|k| self.is_seen(self.first + *k as i64)).collect();
        let step = (sights.len() / 60).max(1);
        let solid = Solid::of(sights.iter().step_by(step).filter_map(|k| seen[*k]));
        let (at, hidden) = (self.first, std::mem::take(&mut self.hidden));
        self.follows(at, path, hidden);
        if let (Some(s), Some(solid)) = (&mut self.surface, solid) {
            s.wide = (solid.wide * 1e4).round() as f32 / 1e4;
        }
    }

    /// Its path after its surface, whose corners are known from picture `first` on and which was put in picture `put`.
    pub(crate) fn retraced(&mut self, first: i64, put: i64, hidden: Vec<(i64, i64)>) {
        let Some(s) = &self.surface else { return };
        let seen: Vec<Option<Quad>> = s.region.iter().map(|r| Some(fine(r))).collect();
        let Some(from) = seen.get(usize::try_from(put - first).unwrap_or(0)).or(seen.first()).copied().flatten() else { return };
        let path = path_of(&seen, &from);
        self.follows(first, path, hidden);
    }
}

/// The middle of a surface whose corners are these, and how large and how far turned it is compared with `first`.
fn path_of(seen: &[Option<Quad>], first: &Quad) -> Vec<Motion> {
    let mut angle = 0.0;
    seen.iter()
        .map(|q| {
            let q = q.unwrap_or(*first);
            let [x, y] = Warp::onto(&q).and_then(|w| w.apply([0.5; 2])).unwrap_or([0, 1].map(|i| q.iter().map(|c| c[i]).sum::<f64>() / 4.0));
            let turned = turn(first, &q);
            angle = turned + 360.0 * ((angle - turned) / 360.0_f64).round();
            Motion { x: x as f32, y: y as f32, scale: (plane::area(&q) / plane::area(first)).abs().sqrt() as f32, angle: angle as f32 }
        })
        .collect()
}

/// How far `b` is turned from `a`, on the whole (degrees).
fn turn(a: &Quad, b: &Quad) -> f64 {
    let middle = |q: &Quad| [0, 1].map(|i| q.iter().map(|c| c[i]).sum::<f64>() / 4.0);
    let (ma, mb) = (middle(a), middle(b));
    let (c, s) = a.iter().zip(b).map(|(p, q)| ([p[0] - ma[0], p[1] - ma[1]], [q[0] - mb[0], q[1] - mb[1]])).fold((0.0, 0.0), |(c, s), (p, q)| (c + p[0] * q[0] + p[1] * q[1], s + p[0] * q[1] - p[1] * q[0]));
    s.atan2(c).to_degrees()
}

/// Where a surface is in each picture, guessed where it was not seen: straight between two sightings. Before the
/// first and after the last it goes on for a moment as it went, then stays.
fn mended(seen: &[Option<Corners>]) -> Vec<Corners> {
    let known: Vec<usize> = (0..seen.len()).filter(|i| seen[*i].is_some()).collect();
    let at = |i: usize| fine(&seen[i].unwrap_or_default());
    let beyond = |end: usize, other: Option<usize>, n: usize| {
        /// Pictures it goes on for, slower and slower.
        const ON: f64 = 12.0;
        let (q, n) = (at(end), n as f64);
        let Some(was) = other else { return q };
        let pace = end.abs_diff(was) as f64;
        // As a whole: in perspective, a small mistake would fold it.
        let far = ON * (1.0 - (-n / ON).exp()) / pace;
        let by = [0, 1].map(|i| (0..4).map(|k| q[k][i] - at(was)[k][i]).sum::<f64>() / 4.0 * far);
        q.map(|p| [p[0] + by[0], p[1] + by[1]])
    };
    (0..seen.len())
        .map(|i| {
            let next = known.partition_point(|k| *k < i);
            let q = match (next.checked_sub(1).map(|n| known[n]), known.get(next).copied()) {
                (_, Some(b)) if b == i => at(i),
                (Some(a), Some(b)) => between(&at(a), &at(b), (i - a) as f64 / (b - a) as f64),
                (None, Some(b)) => beyond(b, known.iter().copied().find(|k| *k >= b + 3), b - i),
                (Some(a), None) => beyond(a, known.iter().rev().copied().find(|k| *k + 3 <= a), i - a),
                (None, None) => SQUARE,
            };
            plain(&q)
        })
        .collect()
}

/// The corners in each picture as a short text, as the path of a cross: differences from a picture to the next,
/// in hundred-thousandths of the height of the picture.
mod region_text {
    use super::*;
    use serde::{Deserializer, Serializer};

    const STEPS: f64 = 100_000.0;
    /// Forty heights of the picture.
    const MOST: i64 = 4_000_000;

    fn steps(c: &Corners) -> [i64; 8] {
        std::array::from_fn(|k| ((f64::from(c[k / 2][k % 2]) * STEPS).round() as i64).clamp(-MOST, MOST))
    }

    fn corners(steps: &[i64; 8]) -> Corners {
        std::array::from_fn(|k| [0, 1].map(|i| (steps[2 * k + i] as f64 / STEPS) as f32))
    }

    /// What is read of `c` once written.
    pub fn as_read(c: Corners) -> Corners {
        corners(&steps(&c))
    }

    pub fn serialize<S: Serializer>(region: &Arc<Vec<Corners>>, s: S) -> Result<S::Ok, S::Error> {
        let mut text = String::with_capacity(region.len() * 24);
        let mut was = [0; 8];
        for c in region.iter() {
            let now = steps(c);
            if !text.is_empty() {
                text.push(' ');
            }
            // What stays at the end of the eight is left out.
            let kept = (0..8).rev().find(|k| now[*k] != was[*k]).map_or(1, |k| k + 1);
            for k in 0..kept {
                if k > 0 {
                    text.push(',');
                }
                text.push_str(&(now[k] - was[k]).to_string());
            }
            was = now;
        }
        s.serialize_str(&text)
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Arc<Vec<Corners>>, D::Error> {
        let text = String::deserialize(d)?;
        let mut was = [0i64; 8];
        let read = |part: &str| {
            for (k, n) in part.split(',').take(8).enumerate() {
                // Damaged, it does not move; far away, it is not further.
                was[k] = was[k].saturating_add(n.parse::<i64>().unwrap_or(0)).clamp(-MOST, MOST);
            }
            corners(&was)
        };
        Ok(Arc::new(text.split_ascii_whitespace().map(read).collect()))
    }
}

// ---------------------------------------------------------------------------------------------
// Following

/// Corners in a picture of `w` × `h` pixels, from heights of it → in pixels, whose centers are whole.
fn to_pixels(c: &Corners, w: usize, h: usize) -> Quad {
    let (w, h) = (w as f64, h as f64);
    fine(c).map(|[x, y]| [x * h + w / 2.0 - 0.5, y * h + h / 2.0 - 0.5])
}

fn from_pixels(q: &Quad, w: usize, h: usize) -> Corners {
    let (w, h) = (w as f64, h as f64);
    plain(&q.map(|[x, y]| [(x + 0.5 - w / 2.0) / h, (y + 0.5 - h / 2.0) / h]))
}

/// As many pixels high as the corners of a surface are looked for, in the outline of an object.
const FINE: f64 = 720.0;

/// The corners of the flat surface whose outline is `line` (heights of the picture), and how well it is one, from
/// 0 to 1.
pub fn flat(line: &[[f32; 2]]) -> Option<(Corners, f64)> {
    let line: Vec<[f64; 2]> = line.iter().map(|p| p.map(|v| f64::from(v) * FINE)).collect();
    let (q, sure) = rveg_video::plane::corners_of(&line)?;
    Some((plain(&q.map(|p| p.map(|v| v / FINE))), sure))
}

/// Whether `at` is on the surface with these corners, or right beside its edges.
pub fn holds(corners: &Corners, at: [f32; 2]) -> bool {
    /// In parts of the surface.
    const BESIDE: f64 = 0.03;
    let on = Warp::onto(&fine(corners)).and_then(|w| w.inverse()?.apply(at.map(f64::from)));
    on.is_some_and(|p| p.iter().all(|v| (-BESIDE..=1.0 + BESIDE).contains(v)))
}

/// Four corners put one after the other, in whatever order, clockwise from the top left. `None`: they are not
/// those of a flat surface.
pub fn in_order(corners: &Corners) -> Option<Corners> {
    let mut q = fine(corners);
    let middle = [0, 1].map(|i| q.iter().map(|c| c[i]).sum::<f64>() / 4.0);
    let around = |c: &[f64; 2]| (c[1] - middle[1]).atan2(c[0] - middle[0]);
    q.sort_by(|a, b| around(a).total_cmp(&around(b)));
    rveg_video::plane::in_order(q).map(|q| plain(&q))
}

/// The edges of a surface brought on those right beside them in `picture`.
pub fn sharpened(picture: &Gray, corners: &Corners) -> Corners {
    let (w, h) = (picture.width, picture.height);
    from_pixels(&rveg_video::plane::sharpened(picture, &to_pixels(corners, w, h)), w, h)
}

/// The surface framed by `corners` in `picture`: a screen in its frame, if there is one.
pub fn framed(picture: &Gray, corners: &Corners) -> Option<Corners> {
    let (w, h) = (picture.width, picture.height);
    rveg_video::plane::framed(picture, &to_pixels(corners, w, h)).map(|q| from_pixels(&q, w, h))
}

/// How round the corners of the surface at `corners` in `picture` are, `wide` times wider than high ([`Surface::round`]).
pub fn rounded(picture: &Gray, corners: &Corners, wide: f64) -> f32 {
    ((rveg_video::plane::rounded(picture, &to_pixels(corners, picture.width, picture.height), wide) * 100.0).round() / 100.0) as f32
}

/// Over a square grid laid on a whole picture, above 0 where a surface is seen. `None`: that is not known.
type Mask = Option<Vec<f32>>;
type Seeing<'a> = dyn FnMut(Option<&Corners>) -> Mask + Send + 'a;

/// Says what is seen of a surface while it is followed, and not what passes in front of it.
pub struct Sight<'a> {
    /// Receives each picture, in order, some time before it is looked at.
    pub read: Box<dyn FnMut(Frame) + Send + 'a>,
    /// What is seen in the next picture. It is told where the surface was in the picture before, if it was seen; for the
    /// first one, where it is there.
    pub seen: Box<Seeing<'a>>,
}

/// Whether `mask` ([`Sight::seen`]) is above 0 at a place of a picture (pixels).
fn shows(mask: &[f32], size: [usize; 2]) -> impl Fn([f64; 2]) -> bool {
    let side = mask.len().isqrt();
    move |p| {
        let [x, y] = [0, 1].map(|k| (((p[k] + 0.5) / size[k] as f64 * side as f64).max(0.0) as usize).min(side - 1));
        mask[y * side + x] > 0.0
    }
}

/// Follows the surface whose corners are at `corners` in picture `at`, one picture after the other up to `to`
/// (before or after `at`). `sight`: says what is seen of it, when someone can. `each` receives each picture, `at` first;
/// returning `false` stops it. Some are given again: what is known of them changed.
pub fn follow(src: &dyn VideoSource, corners: &Corners, (at, to): (i64, i64), sight: Option<Sight>, mut each: impl FnMut(i64, Option<Corners>) -> bool) -> bool {
    let (forward, count) = (to >= at, at.abs_diff(to) as usize + 1);
    let nth = |k: usize| if forward { at + k as i64 } else { at - k as i64 };
    let fps = src.frame_rate().fps();
    std::thread::scope(|scope| {
        // Read ahead, while the pictures before are looked at.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Gray>(6);
        let (mut shown, mut sight) = sight.map(|s| (s.read, s.seen)).unzip();
        scope.spawn(move || {
            let mut done = 0;
            while done < count {
                let n = if forward || done == 0 { 1 } else { cross::BACKWARD_CHUNK }.min(count - done);
                // Read in the order of the file, given in ours.
                let mut batch: Vec<Frame> = (done..done + n).map(|k| if forward { k } else { 2 * done + n - 1 - k }).map(|k| cross::read(src, nth(k))).collect();
                if !forward {
                    batch.reverse();
                }
                for picture in batch {
                    let gray = Gray::from_frame(&picture);
                    if let Some(shown) = &mut shown {
                        shown(picture);
                    }
                    if tx.send(gray).is_err() {
                        return;
                    }
                }
                done += n;
            }
        });
        let mut on: Option<PlaneTracker> = None;
        let mut steady = Steady::new(fps);
        let mut given = 0;
        for picture in rx {
            let (w, h) = (picture.width, picture.height);
            let was = steady.seen.last().map_or(Some(corners), Option::as_ref);
            // Nothing of it: it is looked for as if nobody could say.
            let mask = sight.as_mut().and_then(|seen| seen(was)).filter(|m| m.iter().any(|v| *v > 0.0));
            let clear = mask.as_ref().map(|m| shows(m, [w, h]));
            let clear = clear.as_ref().map(|c| c as &dyn Fn([f64; 2]) -> bool);
            let seen = match &mut on {
                Some(tracker) => tracker.push(picture, clear).and_then(|_| tracker.corners()),
                None => {
                    let first = to_pixels(corners, w, h);
                    let Some(tracker) = PlaneTracker::new(picture, first, clear) else { return false };
                    on = Some(tracker);
                    Some(first)
                }
            };
            steady.seen.push(seen.map(|q| from_pixels(&q, w, h)));
            let again = on.as_ref().map(PlaneTracker::amended).unwrap_or_default();
            if !again.is_empty() {
                let from = steady.seen.len().saturating_sub(again.len()).max(1);
                let skipped = again.len() - (steady.seen.len() - from);
                steady.seen.splice(from.., again.into_iter().skip(skipped).map(|q| q.map(|q| from_pixels(&q, w, h))));
                given = given.min(from.saturating_sub(steady.around));
            }
            while given < steady.seen.len() && (given + steady.around < steady.seen.len() || steady.seen.len() == count) {
                if !each(nth(given), steady.at(given)) {
                    return false;
                }
                given += 1;
            }
        }
        given == count
    })
}

/// What was seen of a surface, without what its corners tremble by.
struct Steady {
    seen: Sightings,
    /// Pictures looked at on each side.
    around: usize,
}

impl Steady {
    /// How far a corner may be corrected, in heights of the picture: what the tracking trembles by, not what the
    /// surface does.
    const MOST: f64 = 0.0008;

    fn new(fps: f64) -> Steady {
        Steady { seen: Vec::new(), around: ((0.08 * fps).round() as usize).clamp(3, 24) }
    }

    /// Where it is in picture `n`: on the curve that goes the nearest to where it is seen around. The first one,
    /// put by hand, stays there.
    fn at(&self, n: usize) -> Option<Corners> {
        let here = self.seen[n]?;
        if n == 0 {
            return Some(here);
        }
        let far = self.around as f64 + 1.0;
        let near = (n.saturating_sub(self.around)..(n + self.around + 1).min(self.seen.len())).filter_map(|i| {
            let t = i as f64 - n as f64;
            Some((t, (1.0 - (t / far).abs().powi(3)).powi(3), self.seen[i]?))
        });
        let (mut s, mut v, mut count) = ([0.0f64; 5], [[0.0f64; 8]; 3], 0);
        for (t, w, c) in near {
            (0..5).for_each(|k| s[k] += w * t.powi(k as i32));
            (0..3).for_each(|k| (0..8).for_each(|i| v[k][i] += w * t.powi(k as i32) * f64::from(c[i / 2][i % 2] - here[i / 2][i % 2])));
            count += 1;
        }
        // Its value in the middle (Cramer).
        let (a, b, c) = (s[2] * s[4] - s[3] * s[3], s[2] * s[3] - s[1] * s[4], s[1] * s[3] - s[2] * s[2]);
        let det = s[0] * a + s[1] * b + s[2] * c;
        if count < 5 || det < 1e-6 {
            return Some(here);
        }
        Some(std::array::from_fn(|k| {
            let by = [0, 1].map(|i| (a * v[0][2 * k + i] + b * v[1][2 * k + i] + c * v[2][2 * k + i]) / det);
            let part = (Steady::MOST / by[0].hypot(by[1]).max(1e-12)).min(1.0);
            [0, 1].map(|i| here[k][i] + (part * by[i]) as f32)
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use rveg_core::params::values;
    use rveg_core::{Attach, Envelope, Fill, FrameRate, Lay, Params, PluginInfo, PluginRef, Time};
    use rveg_video::{CropRect, Frame, PanCrop, Rgba};

    use rveg_core::outline::{Outline, SIDE};

    use super::*;
    use crate::cutout::{Cutout, Seen, Shown};
    use crate::attached::Scene;
    use crate::attaching::Thing;
    use crate::model::{MediaSource, MotionBlur, Project, ProjectSettings, VideoEvent, VideoTrack};
    use crate::render_video::{Quality, render_at};
    use crate::runtime::Runtime;

    pub const W: u32 = 480;
    pub const H: u32 = 270;

    /// A sign on a wall, filmed by someone who walks: 480 × 270, 25 frames per second, 2 seconds.
    #[derive(Debug)]
    pub struct Sign {
        /// Someone goes past it.
        pub passed: bool,
    }

    impl Sign {
        /// Where the one who goes past is in picture `i`: a disk, its middle and its radius.
        pub fn passer(i: f64) -> ([f32; 2], f32) {
            ([-0.6 + 0.05 * i as f32, 0.05], 0.16)
        }

        /// Where its corners are in picture `i`: a board 1.5 times wider than high, turned in space.
        pub fn corners(i: f64) -> Corners {
            let t = i / 25.0;
            let ((st, ct), (ss, cs)) = ((8.0 + 6.0 * (1.1 * t).sin()).to_radians().sin_cos(), (28.0 - 20.0 * t).to_radians().sin_cos());
            let (x0, y0, far) = (0.15 * (1.7 * t).sin(), 0.08 * (2.3 * t).cos(), 2.6 - 0.35 * t);
            SQUARE.map(|[u, v]| {
                let (x, y) = ((u - 0.5) * 1.5, v - 0.5);
                let (y, z) = (y * ct, y * st);
                let (x, z) = (x * cs + z * ss, z * cs - x * ss);
                [1.4 * (x + x0) / (z + far), 1.4 * (y + y0) / (z + far)].map(|v| v as f32)
            })
        }
    }

    fn wave(u: f64, v: f64) -> f64 {
        (9.0 * u + 4.0 * v).sin() * (11.0 * v - 3.0 * u).cos() + 0.5 * (23.0 * u - 17.0 * v).sin()
    }

    impl VideoSource for Sign {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(Time::from_seconds(2.0))
        }
        fn frame(&self, i: i64) -> Frame {
            let back = Warp::onto(&fine(&Sign::corners(i as f64))).unwrap().inverse().unwrap();
            let (w, h) = (f64::from(W), f64::from(H));
            Frame::from_fn(W, H, |x, y| {
                let mut sum = 0.0;
                for k in 0..4 {
                    let p = [(f64::from(x) + 0.25 + 0.5 * f64::from(k % 2) - w / 2.0) / h, (f64::from(y) + 0.25 + 0.5 * f64::from(k / 2) - h / 2.0) / h];
                    let on = back.apply(p).filter(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
                    sum += on.map_or(0.15, |[u, v]| 0.55 + 0.2 * wave(u, v));
                }
                let l = (sum / 4.0) as f32;
                let (at, radius) = Sign::passer(i as f64);
                let p = [(f64::from(x) + 0.5 - w / 2.0) / h, (f64::from(y) + 0.5 - h / 2.0) / h].map(|v| v as f32);
                let here = if self.passed { ((radius - (p[0] - at[0]).hypot(p[1] - at[1])) * H as f32 + 0.5).clamp(0.0, 1.0) } else { 0.0 };
                Rgba::rgb(l + (0.05 - l) * here, l + (0.25 - l) * here, l + (0.9 - l) * here)
            })
        }
    }

    pub fn apart(a: &Corners, b: &Corners) -> f32 {
        a.iter().zip(b).map(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1])).fold(0.0, f32::max)
    }

    fn sightings(at: i64, to: i64) -> Sightings {
        let mut all = Vec::new();
        assert!(follow(&Sign { passed: false }, &Sign::corners(at as f64), (at, to), None, |_, c| {
            all.push(c);
            true
        }));
        all
    }

    pub fn followed(id: Id) -> Cross {
        let mut c = Cross::on_surface(id, &Sign::corners(20.0), 20).unwrap();
        let (ahead, back) = std::thread::scope(|s| {
            let back = s.spawn(|| sightings(20, 0));
            (sightings(20, 49), back.join().unwrap())
        });
        c.learn_surface(20, &back, &ahead);
        c
    }

    #[test]
    fn a_surface_is_followed_both_ways_in_perspective() {
        let c = followed(Id(1));
        assert_eq!((c.first, c.last(), c.hidden.len()), (0, 49, 0));
        for i in 0..50 {
            let off = apart(&plain(&c.surface_at(f64::from(i), 0.0).unwrap()), &Sign::corners(f64::from(i)));
            assert!(off < 0.003, "picture {i}: {off}");
        }
        let wide = c.surface.as_ref().unwrap().proportions();
        assert!((wide / 1.5 - 1.0).abs() < 0.05, "{wide}");
        // Between two pictures, half way.
        let half = plain(&c.surface_at(10.5, 0.0).unwrap());
        assert!(apart(&half, &Sign::corners(10.5)) < 0.004);
    }

    #[test]
    fn a_corner_put_right_in_a_picture_is_right_in_all_of_them() {
        let mut c = Cross::on_surface(Id(1), &Sign::corners(0.0), 0).unwrap();
        let all: Sightings = (0..50).map(|i| Some(Sign::corners(f64::from(i)))).collect();
        c.learn_surface(0, &all[..1], &all);
        // A part of the sign: from the first tenth to the last one.
        let inside = |i: f64| Warp::onto(&fine(&Sign::corners(i))).unwrap().quad(&[[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]).unwrap();
        assert!(c.put_corners(30, &inside(30.0)));
        for i in [0.0, 12.0, 49.0] {
            assert!(apart(&plain(&c.surface_at(i, 0.0).unwrap()), &plain(&inside(i))) < 2e-4, "{i}");
        }
        // No surface: nothing changes.
        let was = c.clone();
        let q = inside(30.0);
        assert!(!c.put_corners(30, &[q[0], q[2], q[1], q[3]]) && c == was);
        // Taken as what is followed, it is where it was.
        let mut again = c.clone();
        again.anchor_surface();
        for i in [0.0, 12.0, 49.0] {
            assert!(apart(&plain(&again.surface_at(i, 0.0).unwrap()), &plain(&c.surface_at(i, 0.0).unwrap())) < 1e-4, "{i}");
        }
        assert!(is_whole(&again.surface.as_ref().unwrap().corners) && again.region_in(30).is_some() && again.region_in(50).is_none());
        // Its corners said in any order.
        let [a, b, e, d] = Sign::corners(5.0);
        assert_eq!((in_order(&[e, a, d, b]), in_order(&[a, a, b, e])), (Some([a, b, e, d]), None));
        // Turned a quarter four times, it is the same.
        c.turn_surface(true);
        assert!(c.surface.as_ref().unwrap().proportions() < 0.8 && c.surface_at(3.0, 0.0).unwrap()[0] == was.surface_at(3.0, 0.0).unwrap()[1]);
        (0..3).for_each(|_| c.turn_surface(true));
        assert_eq!(c, was);
    }

    #[test]
    fn a_hidden_surface_is_guessed_and_a_longer_path_is_learnt() {
        let mut c = Cross::on_surface(Id(1), &Sign::corners(5.0), 5).unwrap();
        let ahead: Sightings = (5..30).map(|i| (!(12..16).contains(&i)).then(|| Sign::corners(f64::from(i)))).collect();
        c.learn_surface(5, &ahead[..1], &ahead);
        assert_eq!((c.first, c.last(), c.hidden.as_slice()), (5, 29, &[(12, 15)][..]));
        assert!(apart(&plain(&c.surface_at(13.0, 0.0).unwrap()), &Sign::corners(13.0)) < 0.03);
        let more: Sightings = (29..50).map(|i| Some(Sign::corners(f64::from(i)))).collect();
        c.learn_surface(29, &more[..1], &more);
        assert_eq!((c.first, c.last(), c.hidden.as_slice()), (5, 49, &[(12, 15)][..]));
        assert!(apart(&plain(&c.surface_at(45.0, 0.0).unwrap()), &Sign::corners(45.0)) < 1e-4);
    }

    #[test]
    fn a_surface_is_written_short_and_read_back_the_same() {
        let c = followed(Id(7));
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Cross>(&text).unwrap(), c);
        assert!(text.len() < 50 * 70, "{}", text.len());
        // Damaged, it is told.
        let mut cut = c.clone();
        cut.surface.as_mut().unwrap().region = Arc::new(vec![Sign::corners(0.0)]);
        assert!(c.surface.as_ref().unwrap().is_sound(c.path.len()) && !cut.surface.as_ref().unwrap().is_sound(cut.path.len()));
        assert_eq!(Cross::on_surface(Id(1), &[[0.0; 2]; 4], 0), None);
    }

    #[derive(Debug)]
    struct SignGenerator;

    static SIGN: PluginInfo = PluginInfo { id: "test.sign", name: "Sign", category: "Test", params: &[rveg_core::ParamSpec::toggle("passed", "Passed", false)] };

    impl rveg_video::VideoGenerator for SignGenerator {
        fn info(&self) -> &'static PluginInfo {
            &SIGN
        }
        fn create(&self, p: &Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn VideoSource> {
            Arc::new(Sign { passed: p.toggle("passed") })
        }
    }

    /// The sign on the second track from 1 s to 3 s, known from end to end; above it, a red picture of the
    /// proportions of the sign, laid on it.
    pub struct Case {
        pub p: Project,
        pub rt: Runtime,
        pub film: Id,
        pub red: Id,
        pub media: Id,
        pub cross: Id,
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    impl Case {
        pub fn new() -> Case {
            let mut p = Project::new(ProjectSettings { width: W, height: H, frame_rate: FrameRate::FPS_25, ..Default::default() });
            let generator = |id: &str, values, width, height| MediaSource::VideoGenerator { generator: PluginRef::new(id, values), width, height };
            let media = p.add_media("Sign", generator("test.sign", Default::default(), W, H));
            let color = p.add_media("Red", generator("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 1.0].into())]), 300, 200));
            let (film, red, cross) = (p.new_id(), p.new_id(), p.new_id());
            let mut c = Cross::on_surface(cross, &Sign::corners(0.0), 0).unwrap();
            let all: Sightings = (0..50).map(|i| Some(Sign::corners(f64::from(i)))).collect();
            c.learn_surface(0, &all[..1], &all);
            p.media[0].crosses.push(c);
            for e in [VideoEvent::new(red, color, s(1.0), s(2.0)), VideoEvent::new(film, media, s(1.0), s(2.0))] {
                let id = p.new_id();
                let mut track = VideoTrack::new(id, "V");
                track.add(e);
                p.video_tracks.push(track);
            }
            let mut registry = crate::Registry::builtin();
            registry.video_generators.push(Arc::new(SignGenerator));
            let mut rt = Runtime::new(Arc::new(registry));
            rt.sync(&p);
            let mut c = Case { p, rt, film, red, media, cross };
            assert!(Thing::Clip(red).lay_on(&mut c.p, &c.rt, media, cross, s(1.5)));
            c
        }

        pub fn event(&mut self, id: Id) -> &mut VideoEvent {
            crate::edit::video_event_mut(&mut self.p, id).unwrap()
        }

        fn surface_gone(&mut self) {
            crate::attaching::remove(&mut self.p, &self.rt, self.media, self.cross, s(1.4));
        }

        /// How much of the picture is red at time `t` (pixels), and how much of it is where it should not be, or
        /// misses where it should be: the corners of the sign in the frame, in heights of it.
        pub fn amiss(&self, t: f64, corners: &Corners) -> (f32, f32) {
            let f = render_at(&self.p, &self.rt, s(t), Quality::FULL);
            let back = Warp::onto(&fine(corners)).unwrap().inverse().unwrap();
            let (mut red, mut wrong) = (0.0, 0.0);
            for (i, px) in f.pixels().iter().enumerate() {
                let p = [f64::from(i as u32 % W) + 0.5 - f64::from(W) / 2.0, f64::from(i as u32 / W) + 0.5 - f64::from(H) / 2.0].map(|v| v / f64::from(H));
                let there = (px.r - px.g).clamp(0.0, 1.0);
                let wanted = back.apply(p).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
                red += there;
                wrong += (there - if wanted { 1.0 } else { 0.0 }).abs();
            }
            (red, wrong)
        }

        /// It is on the sign, but for the pixels its edges go through.
        fn is_on(&self, t: f64, corners: &Corners, what: &str) {
            self.is_near(t, corners, 0.45, what);
        }

        /// The same, `most` of the pixels its edges go through left out.
        fn is_near(&self, t: f64, corners: &Corners, most: f32, what: &str) {
            let (red, wrong) = self.amiss(t, corners);
            let around: f32 = (0..4).map(|k| (corners[k][0] - corners[(k + 1) % 4][0]).hypot(corners[k][1] - corners[(k + 1) % 4][1])).sum::<f32>() * H as f32;
            assert!(red > 1000.0 && wrong < most * around, "{what}, {t} s: {wrong} of {red} wrong, {around} around");
        }
    }

    #[test]
    fn a_picture_laid_on_a_sign_covers_it_in_perspective() {
        let mut c = Case::new();
        for t in [1.0, 1.4, 2.0, 2.92] {
            c.is_on(t, &Sign::corners(((t - 1.0) * 25.0).round()), "as it is");
        }
        // Stretched, whole or covering, it has the proportions of the sign: the same.
        for fill in [Fill::Whole, Fill::Stretch] {
            c.event(c.red).attach.as_mut().unwrap().lay = Some(Lay { fill, cut: false, ..Lay::default() });
            c.is_on(1.4, &Sign::corners(10.0), "another way");
        }
        // With an effect of its own frame, made there first.
        c.event(c.red).fx.push(PluginRef::new("rveg.stroke", Default::default()));
        let (_, wrong) = c.amiss(1.4, &Sign::corners(10.0));
        assert!(wrong < 4000.0, "{wrong}");
    }

    #[test]
    fn it_stays_on_it_whatever_becomes_of_the_film() {
        let mut c = Case::new();
        // Half as fast, from half a second in.
        let red = c.red;
        {
            let e = c.event(c.film);
            (e.playback_rate, e.take_offset) = (0.5, s(0.5));
        }
        c.rt.sync(&c.p);
        c.is_on(2.0, &Sign::corners(25.0), "slower");
        // Framed closer, and turned.
        let (x, y, k) = (200.0, 120.0, 0.7);
        c.event(c.film).pan_crop = Some(PanCrop::new(Envelope::constant(CropRect { center_x: x, center_y: y, width: f64::from(W) * k, height: f64::from(H) * k, rotation: 12.0 })));
        let seen = |i: f64| {
            let (sin, cos) = 12f64.to_radians().sin_cos();
            Sign::corners(i).map(|p| {
                let d = [f64::from(p[0]) * f64::from(H) + f64::from(W) / 2.0 - x, f64::from(p[1]) * f64::from(H) + f64::from(H) / 2.0 - y];
                [(d[0] * cos + d[1] * sin) / k / f64::from(H), (d[1] * cos - d[0] * sin) / k / f64::from(H)].map(|v| v as f32)
            })
        };
        c.is_on(2.0, &seen(25.0), "framed closer");
        // The places of its picture are where they are seen, both ways.
        let scene = Scene::new(&c.p, &c.rt);
        let e = crate::edit::video_event(&c.p, red).unwrap();
        let middle = scene.in_frame(e, s(2.0), [0.0; 2]);
        let wanted = Warp::onto(&fine(&seen(25.0))).unwrap().apply([0.5; 2]).unwrap();
        assert!((f64::from(middle[0]) - wanted[0]).hypot(f64::from(middle[1]) - wanted[1]) < 1e-3, "{middle:?} {wanted:?}");
        let (_, back) = scene.in_picture(e, s(2.0), middle);
        assert!(back[0].hypot(back[1]) < 1e-3, "{back:?}");
    }

    #[test]
    fn a_mask_drawn_on_a_sign_goes_with_it_in_perspective() {
        use rveg_core::window::{Window, WindowKind};
        // The picture of the red clip has fewer pixels than the frame, and so has its mask.
        const SOFT: f32 = 0.7;
        let mut c = Case::new();
        let (media, cross, red, film) = (c.media, c.cross, c.red, c.film);
        Thing::Clip(red).leave(&mut c.p, &c.rt, s(1.0));
        let drawn = |c: &Case, i: f64| {
            let scene = Scene::new(&c.p, &c.rt);
            let e = crate::edit::video_event(&c.p, red).unwrap();
            Window::drawn(&rveg_core::path::Path::corners(Sign::corners(i).map(|p| scene.to_own(e, s(1.0 + i / 25.0), p))), 0.0).unwrap()
        };
        let mask = Thing::Mask { host: crate::attaching::Host::Clip(red), fx: 0, window: 0 };
        let times = [1.0, 1.4, 1.8, 2.4, 2.92];
        let along = |c: &Case, what: &str| times.iter().for_each(|t| c.is_near(*t, &Sign::corners(((t - 1.0) * 25.0).round()), SOFT, what));
        // In a clip that covers the film, whatever its own frame.
        for turned in [false, true] {
            c.event(red).pan_crop = turned.then(|| PanCrop::new(Envelope::constant(CropRect { center_x: 160.0, center_y: 90.0, width: 260.0, height: 150.0, rotation: 9.0 })));
            let w = drawn(&c, 20.0);
            c.event(red).fx = vec![PluginRef { mask: vec![w.clone()], ..PluginRef::new("rveg.mask", Default::default()) }];
            assert!(mask.lay_on(&mut c.p, &c.rt, media, cross, s(1.8)) && mask.attach(&c.p).unwrap().is_on());
            along(&c, "on it");
            // Nothing jumps, and nothing is lost: put there again at the same time, it is the same window.
            assert!(mask.lay_on(&mut c.p, &c.rt, media, cross, s(1.8)));
            let (now, was) = (mask.window(&c.p).unwrap(), w.shape_at(Time::ZERO));
            let s = now.shape_at(Time::ZERO);
            assert!(now.path == w.path && [s.x - was.x, s.y - was.y, s.width - was.width, s.height - was.height, s.angle].iter().all(|v| v.abs() < 1e-5), "{s:?} {was:?}");
            // The same way, in keyframes.
            let was = c.p.clone();
            mask.to_keys(&mut c.p, &c.rt);
            let keyed = mask.window(&c.p).unwrap();
            assert!(keyed.attach.is_none() && (3..30).contains(&keyed.path.keys().len()), "{}", keyed.path.keys().len());
            along(&c, "in keyframes");
            c.p = was;
        }
        // Left at an instant, it stays where it was then.
        mask.leave(&mut c.p, &c.rt, s(2.4));
        times.iter().for_each(|t| c.is_near(*t, &Sign::corners(35.0), SOFT, "left"));
        // A rectangle of any size takes the shape of the sign, and its round corners.
        let mut plain = Window::new(WindowKind::Rectangle);
        plain.shape.each_value(|s| s.soft = 0.0);
        c.event(red).fx[0].mask = vec![plain];
        assert!(!mask.take_surface(&mut c.p));
        assert!(mask.lay_on(&mut c.p, &c.rt, media, cross, s(1.2)) && mask.take_surface(&mut c.p));
        along(&c, "with its shape");
        let surface = |c: &mut Case, f: &dyn Fn(&mut Cross)| f(&mut c.p.media.iter_mut().find(|m| m.id == media).unwrap().crosses[0]);
        let (whole, _) = c.amiss(1.4, &Sign::corners(10.0));
        surface(&mut c, &|x| x.surface.as_mut().unwrap().round = 1.0);
        assert!(mask.take_surface(&mut c.p));
        // A rectangle 1.5 wide for 1 high less what is around the half circles of its ends.
        let (round, _) = c.amiss(1.4, &Sign::corners(10.0));
        assert!((round / whole - (1.0 - (1.0 - std::f32::consts::FRAC_PI_4) / 1.5)).abs() < 0.02, "{round} {whole}");
        surface(&mut c, &|x| x.surface.as_mut().unwrap().round = 0.0);
        assert!(mask.take_surface(&mut c.p));
        // The surface put right, the mask is too.
        let right = Sign::corners(10.0).map(|p| [p[0] + 0.05, p[1] - 0.02]);
        surface(&mut c, &|x| assert!(x.put_corners(10, &fine(&right))));
        c.is_near(1.4, &right, SOFT, "put right");
        // In an effect of the film itself, and of its track: where the sign is.
        for (k, host) in [crate::attaching::Host::Clip(film), crate::attaching::Host::Output].into_iter().enumerate() {
            let fx = PluginRef { mask: vec![Window::new(WindowKind::Ellipse)], ..PluginRef::new("rveg.gaussian_blur", Default::default()) };
            if k == 0 { c.event(film).fx.push(fx) } else { c.p.video_output_fx.push(fx) }
            let own = Thing::Mask { host, fx: 0, window: 0 };
            assert!(own.lay_on(&mut c.p, &c.rt, media, cross, s(1.4)));
            let a = own.attach(&c.p).unwrap();
            let at = |t: f64| Scene::new(&c.p, &c.rt).corners_for(a, own.space(&c.p, &c.rt).unwrap(), s(t)).unwrap().map(|p| p.map(|v| v as f32));
            assert!(apart(&at(1.4), &right) < 1e-3, "{:?}", at(1.4));
            let warp = Scene::new(&c.p, &c.rt).warp(a, own.space(&c.p, &c.rt).unwrap(), s(2.0)).unwrap();
            assert!(apart(&warp.quad(&a.corners.unwrap()).unwrap().map(|p| p.map(|v| v as f32)), &at(2.0)) < 1e-5);
        }
        // The surface taken away, everything stays in its place.
        c.surface_gone();
        assert!(crate::attaching::all(&c.p).is_empty());
        c.p.video_output_fx.clear();
        times.iter().for_each(|t| c.is_near(*t, &right, SOFT, "without it"));
    }

    #[test]
    fn its_own_frame_is_on_the_sign_too() {
        let mut c = Case::new();
        // Twice closer: it still covers the sign, cut at its edges; further, it is smaller on it.
        let frame = |k: f64| PanCrop::new(Envelope::constant(CropRect { width: f64::from(W) / f64::from(H) * 200.0 * k, height: 200.0 * k, ..CropRect::full(300, 200) }));
        c.event(c.red).pan_crop = Some(frame(0.5));
        c.is_on(1.4, &Sign::corners(10.0), "closer");
        let (whole, _) = c.amiss(1.4, &Sign::corners(10.0));
        c.event(c.red).pan_crop = Some(frame(2.0));
        let (small, _) = c.amiss(1.4, &Sign::corners(10.0));
        assert!((small / whole - 0.25).abs() < 0.03, "{small} {whole}");
        // Laid again, it takes the whole of it.
        let (media, cross) = (c.media, c.cross);
        assert!(Thing::Clip(c.red).lay_on(&mut c.p, &c.rt, media, cross, s(1.4)) && c.event(c.red).pan_crop.is_none());
        // Let go, it is in its own frame.
        Thing::Clip(c.red).leave(&mut c.p, &c.rt, s(1.4));
        let (red, _) = c.amiss(1.4, &Sign::corners(10.0));
        assert!((red / (405.0 * 270.0) - 1.0).abs() < 0.01, "{red}");
    }

    #[test]
    fn it_leaves_a_trail_and_hides_with_the_sign() {
        let mut c = Case::new();
        let sharp = render_at(&c.p, &c.rt, s(1.4), Quality::FULL);
        c.p.settings.motion_blur = Some(MotionBlur::new(1.0));
        let soft = crate::render_video::render_frame(&c.p, &c.rt, 35, Quality::FULL);
        let between = |f: &Frame| f.pixels().iter().map(|p| p.r - p.g).filter(|v| (0.1..0.9).contains(v)).count();
        assert!(between(&soft) > between(&sharp) + 100, "{} {}", between(&soft), between(&sharp));
        c.p.settings.motion_blur = None;
        // Hidden for a while, it goes, and comes back.
        let all: Sightings = (0..50).map(|i| (!(20..35).contains(&i)).then(|| Sign::corners(f64::from(i)))).collect();
        let media = c.media;
        c.p.media.iter_mut().find(|m| m.id == media).unwrap().crosses[0].learn_surface(0, &all[..1], &all);
        let red = |t: f64| c.amiss(t, &Sign::corners(0.0)).0;
        assert!(red(2.1) < 1.0 && red(1.4) > 1000.0 && red(2.8) > 1000.0);
    }

    /// What is seen of the sign in each of its pictures while someone goes past it.
    fn seen_past(i: i64) -> Outline {
        let on = Warp::onto(&fine(&Sign::corners(i as f64))).unwrap().inverse().unwrap();
        let ((at, radius), aspect) = (Sign::passer(i as f64), W as f32 / H as f32);
        let place = |k: usize| (k as f32 + 0.5) / SIDE as f32 - 0.5;
        Outline::of(&(0..SIDE * SIDE).map(|k| [place(k % SIDE) * aspect, place(k / SIDE)]).map(|p| {
            let board = on.apply(p.map(f64::from)).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
            if board && (p[0] - at[0]).hypot(p[1] - at[1]) > radius { 1.0 } else { -1.0 }
        }).collect::<Vec<_>>())
    }

    impl Case {
        /// Someone goes past the sign, and what is seen of it is known.
        fn passed() -> Case {
            let mut c = Case::new();
            let (id, cross) = (c.p.new_id(), c.cross);
            let MediaSource::VideoGenerator { generator, .. } = &mut c.p.media[0].source else { unreachable!() };
            generator.params = values([("passed", rveg_core::ParamValue::Toggle(true))]);
            let mut seen = Cutout::new(id, Shown::default(), 1, seen_past(0));
            seen.extend(true, (1..50).map(seen_past));
            seen.surface = Some(Seen { cross, on: Sign::corners(0.0) });
            c.p.media[0].cutouts.push(seen);
            c.rt.sync(&c.p);
            c
        }

        fn lay(&mut self, f: impl FnOnce(&mut Lay)) {
            let red = self.red;
            f(self.event(red).attach.as_mut().unwrap().lay.as_mut().unwrap());
        }

        /// Of the one who goes past at time `t`, in front of the sign: how much is hidden by what is laid on it, and how far
        /// the colors of the rest of the sign are from red, on average.
        fn past(&self, t: f64, i: f64) -> (f32, f32) {
            let f = render_at(&self.p, &self.rt, s(t), Quality::FULL);
            let back = Warp::onto(&fine(&Sign::corners(i))).unwrap().inverse().unwrap();
            let (at, radius) = Sign::passer(i);
            let (mut hidden, mut off) = ((0.0, 0.0), (0.0, 0.0));
            for (i, px) in f.pixels().iter().enumerate() {
                let p = [(i as u32 % W) as f32 + 0.5 - W as f32 / 2.0, (i as u32 / W) as f32 + 0.5 - H as f32 / 2.0].map(|v| v / H as f32);
                if !back.apply(p.map(f64::from)).is_some_and(|q| q.iter().all(|v| (0.01..=0.99).contains(v))) {
                    continue;
                }
                let far = ((p[0] - at[0]).hypot(p[1] - at[1]) - radius) * H as f32;
                let gap = |c: [f32; 3]| ((px.r - c[0]).abs() + (px.g - c[1]).abs() + (px.b - c[2]).abs()) / 3.0;
                if far < -1.0 { hidden = (hidden.0 + gap([0.05, 0.25, 0.9]), hidden.1 + 1.0) } else if far > 1.0 { off = (off.0 + gap([1.0, 0.0, 0.0]), off.1 + 1.0) }
            }
            (hidden.0 / f32::max(hidden.1, 1.0), off.0 / f32::max(off.1, 1.0))
        }
    }

    #[test]
    fn who_goes_past_a_sign_stays_in_front_of_what_is_laid_on_it() {
        let mut c = Case::passed();
        // Hidden, as long as it is not asked for.
        assert!(c.past(1.4, 10.0).0 > 0.3, "{:?}", c.past(1.4, 10.0));
        c.lay(|l| l.front = true);
        let good = |c: &Case, t: f64, i: f64, what: &str| {
            let (hidden, off) = c.past(t, i);
            assert!(hidden < 0.02 && off < 0.02, "{what}, {t} s: {hidden} hidden, {off} off");
        };
        for (t, i) in [(1.2, 5.0), (1.4, 10.0), (1.6, 15.0)] {
            good(&c, t, i, "beneath it");
        }
        // Something else between them, in a corner, or the film hidden: the clip that shows the sign says what is in front.
        let (track, event, red) = (c.p.new_id(), c.p.new_id(), c.p.media[1].id);
        let mut between = VideoTrack::new(track, "V");
        between.add(VideoEvent::new(event, red, s(1.0), s(2.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(300, 200).zoom(0.1).centered_at(-1200.0, 900.0)))));
        c.p.video_tracks.insert(1, between);
        good(&c, 1.4, 10.0, "something between");
        c.p.video_tracks.remove(1);
        c.p.video_tracks[1].muted = true;
        let clear = Quality { clear: true, ..Quality::FULL };
        let f = render_at(&c.p, &c.rt, s(1.4), clear);
        let at = |p: [f32; 2]| f.get((p[0] * H as f32 + W as f32 / 2.0) as u32, (p[1] * H as f32 + H as f32 / 2.0) as u32);
        assert!(at(Sign::passer(10.0).0).a < 0.01 && at([0.25, 0.0]).a > 0.99, "{:?}", at([0.25, 0.0]));
        // By itself, it is the same.
        let e = crate::edit::video_event(&c.p, c.red).unwrap();
        let alone = crate::render_video::render_event(&c.p, &c.rt, e, s(1.4), Quality::FULL);
        assert!(alone.pixels().iter().zip(f.pixels()).all(|(a, b)| (a.a - b.a).abs() < 1e-4));
    }

    #[test]
    fn what_was_laid_is_in_the_light_of_the_sign() {
        let mut c = Case::new();
        let tones = Tones::of(&Sign { passed: false }.frame(0), &Sign::corners(0.0)).unwrap();
        assert!((0.6..0.9).contains(&tones.bright[0]) && (0.25..0.5).contains(&tones.dark[0]), "{tones:?}");
        let media = c.media;
        c.p.media.iter_mut().find(|m| m.id == media).unwrap().crosses[0].surface.as_mut().unwrap().tones = Some(tones);
        let spread = |c: &Case| {
            let f = render_at(&c.p, &c.rt, s(1.4), Quality::FULL);
            let seen: Vec<f32> = f.pixels().iter().filter(|p| p.r > 1.5 * p.g + 0.1).map(|p| p.r).collect();
            seen.iter().fold(f32::MIN, |a, b| a.max(*b)) - seen.iter().fold(f32::MAX, |a, b| a.min(*b))
        };
        assert!(spread(&c) < 0.9, "only its edges: {}", spread(&c));
        let plain = render_at(&c.p, &c.rt, s(1.4), Quality::FULL);
        c.lay(|l| l.light = 1.0);
        let lit = render_at(&c.p, &c.rt, s(1.4), Quality::FULL);
        // As dark and as bright as the sign is there.
        let sign = Sign { passed: false }.frame(10);
        let (mut off, mut n) = (0.0, 0.0);
        for ((a, b), l) in plain.pixels().iter().zip(lit.pixels()).zip(sign.pixels()).filter(|((a, _), _)| a.r > 0.999 && a.g < 1e-4) {
            (off, n) = (off + (b.r - a.r * l.r / tones.bright[0]).abs(), n + 1.0);
        }
        assert!(n > 5000.0 && off / n < 0.005, "{off} {n}");
        // A darker film, and the same picture on it: its tones go with it.
        c.event(c.film).grade = Some(rveg_video::color::Grade { exposure: Envelope::constant(-1.0), ..Default::default() });
        let dark = render_at(&c.p, &c.rt, s(1.4), Quality::FULL);
        let off: f32 = dark.pixels().iter().zip(lit.pixels()).zip(plain.pixels()).filter(|(_, p)| p.r > 0.999 && p.g < 1e-4).map(|((a, b), _)| (a.r - b.r).abs()).sum::<f32>() / n;
        assert!(off < 0.03, "{off}");
    }

    #[test]
    fn a_surface_is_put_right_at_a_moment_only() {
        let mut c = Cross::on_surface(Id(1), &Sign::corners(0.0), 0).unwrap();
        let all: Sightings = (0..50).map(|i| Some(Sign::corners(f64::from(i)))).collect();
        c.learn_surface(0, &all[..1], &all);
        let was = c.clone();
        let moved = |i: f64, by: f32| fine(&Sign::corners(i).map(|p| [p[0] + by, p[1]]));
        assert!(c.put_moment(20, &moved(20.0, 0.02), 8));
        let off = |c: &Cross, i: f64| apart(&plain(&c.surface_at(i, 0.0).unwrap()), &Sign::corners(i));
        assert!((off(&c, 20.0) - 0.02).abs() < 3e-4 && off(&c, 12.0) < 3e-4 && off(&c, 28.0) < 3e-4 && (0.005..0.015).contains(&off(&c, 16.0)));
        // Another one not far: it goes from one to the other without going back.
        assert!(c.put_moment(30, &moved(30.0, 0.02), 8));
        assert!((20..=30).all(|i| (0.017..0.023).contains(&off(&c, f64::from(i)))), "{:?}", (20..=30).map(|i| off(&c, f64::from(i))).collect::<Vec<_>>());
        // Put right again there, it is the same one; everywhere, they stay where they were put.
        assert!(c.put_moment(20, &moved(20.0, 0.03), 8) && c.surface.as_ref().unwrap().moments.len() == 2);
        assert!(c.put_corners(20, &moved(20.0, 0.04)));
        assert!((off(&c, 20.0) - 0.04).abs() < 5e-4 && (off(&c, 5.0) - 0.01).abs() < 2e-3, "{} {}", off(&c, 20.0), off(&c, 5.0));
        assert!(c.surface.as_ref().unwrap().is_sound(50));
        // Turned, or followed again from there, the same; taken away, it is as it was.
        let text = serde_json::to_string(&c).unwrap();
        assert!(text.contains("moments") && serde_json::from_str::<Cross>(&text).unwrap() == c);
        c.put_corners(20, &moved(20.0, 0.03));
        c.edit_moments(Vec::clear);
        assert!([0.0, 20.0, 30.0, 49.0].iter().all(|i| off(&c, *i) < 5e-4) && !serde_json::to_string(&was).unwrap().contains("moments"));
    }

    #[test]
    fn what_was_seen_of_a_surface_goes_with_it() {
        let c = Case::passed();
        let text = crate::document::to_json(&c.p);
        let back = crate::document::from_json(&text).unwrap();
        assert!(back.media == c.p.media && back.media[0].cutouts[0].surface.is_some());
        let mut doc = crate::document::Document::new(c.p);
        let (media, cross) = (c.media, c.cross);
        doc.edit("x", |p| p.markers.clear());
        assert_eq!(doc.project.media[0].cutouts.len(), 1);
        doc.edit("x", |p| crate::attaching::remove(p, &c.rt, media, cross, s(1.5)));
        assert_eq!(doc.project.media[0].cutouts.len(), 0);
    }

    #[test]
    fn a_project_with_a_surface_is_for_the_versions_that_know_them() {
        let mut c = Case::new();
        let text = crate::document::to_json(&c.p);
        assert!(text.contains("\"version\": 15") && text.contains("\"lay\""), "{}", &text[..200]);
        let a = Attach { lay: None, ..c.event(c.red).attach.clone().unwrap() };
        c.event(c.red).attach = Some(a);
        // Not laid, it goes beside it as with any detail.
        let red = c.event(c.red).clone();
        assert!(Scene::new(&c.p, &c.rt).laid(&red, s(1.4)).is_none());
    }
}
