//! Tracking crosses: details of a media followed in its picture.
//!
//! A cross belongs to the **media**, and its path to the pictures of the file, by their numbers:
//! cutting a clip, changing its speed or copying it breaks nothing, and several things can be
//! attached to the same cross ([`crate::attached`]). Correcting it corrects them all.
//!
//! It is put by hand on a picture, and followed from there both ways ([`follow`]). Where it
//! drifted, it is put back by hand: only the stretch up to the pictures where it was put before is
//! followed again ([`Cross::stretch`], [`Cross::learn`]).
//!
//! It can also go with a whole object cut out of the pictures: its path is then that of the object
//! ([`crate::object`]); or be the middle of a flat surface followed in perspective ([`crate::surface`]).

use std::ops::Range;
use std::sync::Arc;

use rveg_core::{FrameRate, Id};
use rveg_video::faces::{self, Face};
use rveg_video::matching::reduce;
use rveg_video::{Frame, VideoSource};
use rveg_video::pinpoint::{self, Pinpoint, Pose};
use rveg_video::tracking::{Gray, Motion};
use serde::{Deserialize, Serialize};

use crate::model::VideoEvent;
use crate::render_video::{size_within, source_span};
use crate::runtime::Runtime;

/// Longest side of the pictures a detail is followed in.
pub const FOLLOWED_AT: u32 = 1280;
/// Radius of what is looked at around a new cross, in heights of the picture, when it stands out.
pub const RADIUS: f32 = 0.03;
pub const MIN_RADIUS: f32 = 0.008;
pub const MAX_RADIUS: f32 = 0.25;
/// Largest it is made by itself, around a plain spot.
const WIDEST: f32 = 0.13;

/// Pictures read at once when following backwards: a backward seek restarts the decoder.
pub(crate) const BACKWARD_CHUNK: usize = 24;
/// Threads that look for faces.
const LOOKERS: usize = 4;

/// A detail of a media, followed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cross {
    pub id: Id,
    /// Given by hand; empty: it goes by its number.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// What is looked at to follow it.
    #[serde(flatten)]
    pub look: Look,
    /// How much is looked at was set by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sized: bool,
    /// The picture of the media its path starts at.
    pub first: i64,
    /// Where it is in each picture from there: in heights of the picture from its center; how many
    /// times larger, and how far turned, than where it was put first. Guessed where it is hidden.
    #[serde(with = "path_text")]
    pub path: Arc<Vec<Motion>>,
    /// The pictures where it is not seen: from the first to the last of each stretch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<(i64, i64)>,
    /// The pictures where it was put by hand, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixes: Vec<i64>,
    /// It goes with this whole object of its media, rather than with a detail ([`crate::object`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutout: Option<Id>,
    /// It is the middle of this flat surface, followed in perspective ([`crate::surface`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<crate::surface::Surface>,
    /// That surface was put in the place the media was filmed in, and is seen as its camera goes ([`crate::filming`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<crate::filming::Place>,
}

/// What is looked at to follow a cross: around a plain spot, the outline of the object rather than
/// the spot itself ([`pinpoint::surroundings`]). As it was where the cross was put: not turned, at
/// its first size.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Look {
    /// In heights of the picture.
    pub radius: f32,
    /// Where its middle is from the cross, in heights of the picture.
    #[serde(default, skip_serializing_if = "at_the_cross")]
    pub about: [f32; 2],
    /// It is a round outline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub round: bool,
    /// On a face, it goes with all of it rather than with a detail of it, which goes to the side when
    /// the head turns: for what covers the face, or frames it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
}

fn at_the_cross(about: &[f32; 2]) -> bool {
    *about == [0.0; 2]
}

impl Default for Look {
    fn default() -> Look {
        Look { radius: RADIUS, about: [0.0; 2], round: false, whole: false }
    }
}

impl Look {
    /// What to look at in `picture` to follow the spot `there`.
    pub fn around(picture: &Gray, there: &Motion) -> Look {
        let (w, h) = (picture.width, picture.height);
        let at = to_pixels(there, w, h);
        let ([x, y], radius, round) = pinpoint::surroundings(picture, at.x, at.y, RADIUS * h as f32, WIDEST * h as f32);
        let k = h as f32 * there.scale;
        // Turned back.
        let (s, c) = there.angle.to_radians().sin_cos();
        let [dx, dy] = [(x - at.x) / k, (y - at.y) / k];
        // A hundred-thousandth of the picture is enough, and is written short.
        let short = |v: f32| (v * 1e5).round() / 1e5;
        Look { radius: short(radius / k).clamp(MIN_RADIUS, MAX_RADIUS), about: [c * dx + s * dy, c * dy - s * dx].map(short), round, whole: false }
    }

    /// Where its middle is when the cross is at `at`.
    pub fn middle(&self, at: &Motion) -> [f32; 2] {
        let (s, c) = at.angle.to_radians().sin_cos();
        let [x, y] = self.about.map(|v| v * at.scale);
        [at.x + c * x - s * y, at.y + s * x + c * y]
    }
}

/// What was seen of a detail from the picture where it was put on, going away from it one picture
/// after the other.
pub type Sightings = Vec<Option<Motion>>;

impl Cross {
    /// Put at `at` in picture `picture` of a media, not followed yet.
    pub fn new(id: Id, at: [f32; 2], picture: i64) -> Cross {
        let there = Motion { x: at[0], y: at[1], ..Motion::IDENTITY };
        Cross { id, name: String::new(), look: Look::default(), sized: false, first: picture, path: Arc::new(vec![path_text::as_read(there)]), hidden: Vec::new(), fixes: vec![picture], cutout: None, surface: None, place: None }
    }

    /// The last picture of its path.
    pub fn last(&self) -> i64 {
        self.first + self.path.len() as i64 - 1
    }

    pub fn covers(&self, first: i64, last: i64) -> bool {
        self.first <= first && last <= self.last()
    }

    /// Whether the detail is seen in picture `i`.
    pub fn is_seen(&self, i: i64) -> bool {
        self.first <= i && i <= self.last() && !self.hidden.iter().any(|(a, b)| (*a..=*b).contains(&i))
    }

    fn sight(&self, i: i64) -> Option<Motion> {
        self.is_seen(i).then(|| self.path[(i - self.first) as usize])
    }

    /// Where it is at the fractional picture `pos` (at the end of its path before and after it).
    pub fn at(&self, pos: f64) -> Motion {
        let Some(last) = self.path.len().checked_sub(1) else { return Motion::IDENTITY };
        let k = (pos - self.first as f64).clamp(0.0, last as f64);
        let (i, part) = (k.floor() as usize, k.fract());
        if part < 1e-6 { self.path[i] } else { rveg_core::Lerp::lerp(self.path[i], self.path[i + 1], part) }
    }

    /// [`at`](Self::at), averaged over `around` pictures on each side.
    pub fn steady(&self, pos: f64, around: f64) -> Motion {
        // Nearer to an end, over less: it would lag there.
        let around = around.min(pos - self.first as f64).min(self.last() as f64 - pos);
        if around < 0.5 {
            return self.at(pos);
        }
        let n = around.ceil() as i64;
        let (mut sum, mut total) = ([0.0f64; 4], 0.0);
        for k in -n..=n {
            let u = k as f64 / n as f64;
            let w = 0.5 + 0.5 * (std::f64::consts::PI * u * n as f64 / (n as f64 + 1.0)).cos();
            let m: [f32; 4] = self.at(pos + u * around).into();
            (0..4).for_each(|i| sum[i] += w * f64::from(m[i]));
            total += w;
        }
        Motion::from(sum.map(|v| (v / total) as f32))
    }

    /// How much of it is seen at `pos`: 1, or down to 0 over `fade` pictures where it is hidden.
    pub fn presence(&self, pos: f64, fade: f64) -> f32 {
        // What is in a place is there with it, all at once: even behind the camera, it is where it is.
        if self.place.is_some() {
            return if self.is_filmed(pos) { 1.0 } else { 0.0 };
        }
        let inside = self.hidden.iter().map(|(a, b)| (pos - (*a as f64 - 1.0)).min(*b as f64 + 1.0 - pos)).fold(0.0, f64::max);
        (1.0 - inside / fade.max(1e-6)).clamp(0.0, 1.0) as f32
    }

    /// The pictures to follow it over again once it is put by hand on `at`, among those from
    /// `first` to `last`: up to the pictures where it was already.
    pub fn stretch(&self, at: i64, first: i64, last: i64) -> (i64, i64) {
        let before = self.fixes.iter().rev().find(|f| **f < at);
        let after = self.fixes.iter().find(|f| **f > at);
        (before.copied().unwrap_or(first.min(at)), after.copied().unwrap_or(last.max(at)))
    }

    /// Takes in what was seen of it further than its path, from picture `at`, one of its ends or
    /// near it, going on `ahead` or `back`.
    pub fn extend(&mut self, at: i64, back: &[Option<Motion>], ahead: &[Option<Motion>]) {
        let known = self.fixes.contains(&at);
        self.learn(at, back, ahead);
        // It was not put there by hand.
        if !known {
            self.fixes.retain(|f| *f != at);
        }
    }

    /// The last picture where it is seen, or the first one: where to follow it from, further than
    /// its path.
    pub fn end(&self, ahead: bool) -> Option<i64> {
        let mut all = self.first..=self.last();
        if ahead { all.rfind(|i| self.is_seen(*i)) } else { all.find(|i| self.is_seen(*i)) }
    }

    /// Takes in what was seen of it from picture `at`, where it was put by hand: `back`, going back
    /// from there, and `ahead` (both start with `at` itself). Followed as a detail, it is no longer a surface.
    pub fn learn(&mut self, at: i64, back: &[Option<Motion>], ahead: &[Option<Motion>]) {
        (self.surface, self.place) = (None, None);
        let before = self.fixes.iter().rev().find(|f| **f < at).copied();
        let after = self.fixes.iter().find(|f| **f > at).copied();
        let (from, to) = (at - back.len().max(1) as i64 + 1, at + ahead.len().max(1) as i64 - 1);
        let (lo, hi) = if self.path.is_empty() { (from, to) } else { (from.min(self.first), to.max(self.last())) };
        let mut all: Vec<Option<Motion>> = (lo..=hi).map(|i| self.sight(i)).collect();
        let k = |i: i64| (i - lo) as usize;
        let new_back: Vec<Option<Motion>> = back.iter().rev().copied().collect();
        match before {
            // The path that comes from there, until it parts from the new one.
            Some(b) if b >= from => {
                let joined = seam(&all[k(b)..=k(at)], &new_back[(b - from) as usize..]);
                all.splice(k(b)..=k(at), joined);
            }
            _ => all[k(from)..=k(at)].copy_from_slice(&new_back),
        }
        match after {
            Some(a) if a <= to => {
                let joined = seam(&ahead[..=(a - at) as usize], &all[k(at)..=k(a)]);
                all.splice(k(at)..=k(a), joined);
            }
            _ => all[k(at)..=k(to)].copy_from_slice(ahead),
        }
        if let Err(i) = self.fixes.binary_search(&at) {
            self.fixes.insert(i, at);
        }
        self.set(lo, &all);
    }

    /// The path is this one, from picture `first`.
    pub(crate) fn follows(&mut self, first: i64, path: impl IntoIterator<Item = Motion>, hidden: Vec<(i64, i64)>) {
        (self.first, self.hidden) = (first, hidden);
        self.path = Arc::new(path.into_iter().map(path_text::as_read).collect());
    }

    /// The path made of these sightings, the first one in picture `first`.
    fn set(&mut self, first: i64, seen: &[Option<Motion>]) {
        // Nothing known before the first sighting, or after the last one, is kept only while it
        // was looked for.
        self.first = first;
        self.hidden.clear();
        let mut i = 0;
        while i < seen.len() {
            if seen[i].is_some() {
                i += 1;
                continue;
            }
            let end = seen[i..].iter().position(Option::is_some).map_or(seen.len(), |n| i + n);
            self.hidden.push((first + i as i64, first + end as i64 - 1));
            i = end;
        }
        // As it will be read back: a project opened again is the same.
        self.path = Arc::new(mended(seen).into_iter().map(path_text::as_read).collect());
    }
}

/// A single path from two over the same pictures: `a` is right at the first one, `b` at the last.
/// From one to the other where they are the closest, what is between them there spread around.
fn seam(a: &[Option<Motion>], b: &[Option<Motion>]) -> Vec<Option<Motion>> {
    /// Pictures the difference is spread over, on each side.
    const SPREAD: i64 = 8;
    let n = a.len().min(b.len());
    let closest = (0..n).filter_map(|i| Some((i, a[i]?, b[i]?))).map(|(i, a, b)| (i, (a.x - b.x).hypot(a.y - b.y))).min_by(|x, y| x.1.total_cmp(&y.1));
    let Some((k, _)) = closest else {
        // Never seen by both.
        return (0..n).map(|i| a[i].or(b[i])).collect();
    };
    let (Some(ak), Some(bk)) = (a[k], b[k]) else { return a.to_vec() };
    let gap: [f32; 4] = [bk.x - ak.x, bk.y - ak.y, bk.scale - ak.scale, bk.angle - ak.angle];
    (0..n)
        .map(|i| {
            let far = (i as i64 - k as i64) as f32 / SPREAD as f32;
            let (m, part) = if i < k { (a[i], 0.5 * (1.0 + far).max(0.0)) } else { (b[i], -0.5 * (1.0 - far).max(0.0)) };
            m.map(|m| Motion { x: m.x + part * gap[0], y: m.y + part * gap[1], scale: m.scale + part * gap[2], angle: m.angle + part * gap[3] })
        })
        .collect()
}

/// The path of a detail, guessed where it was not seen: straight between two sightings. Before the
/// first and after the last, it stays there; unless it was leaving the picture: it goes on its way
/// out of it.
fn mended(seen: &[Option<Motion>]) -> Vec<Motion> {
    let known: Vec<usize> = (0..seen.len()).filter(|i| seen[*i].is_some()).collect();
    let at = |i: usize| seen[i].unwrap_or_default();
    let (Some(first), Some(last)) = (known.first().copied(), known.last().copied()) else { return vec![Motion::IDENTITY; seen.len()] };
    let mut out: Vec<Motion> = Vec::with_capacity(seen.len());
    let mut next = 0;
    for i in 0..seen.len() {
        while known.get(next).is_some_and(|k| *k < i) {
            next += 1;
        }
        out.push(match (next.checked_sub(1).map(|n| known[n]), known.get(next).copied()) {
            (_, Some(b)) if b == i => at(i),
            (Some(a), Some(b)) => rveg_core::Lerp::lerp(at(a), at(b), (i - a) as f64 / (b - a) as f64),
            (None, Some(b)) => leaving(at(b), known.iter().copied().find(|k| *k >= b + 4).map(|k| (at(k), (k - b) as f32)), (b - i) as f32),
            (Some(a), None) => leaving(at(a), known.iter().rev().copied().find(|k| *k + 4 <= a).map(|k| (at(k), (a - k) as f32)), (i - a) as f32),
            (None, None) => Motion::IDENTITY,
        });
    }
    debug_assert!(first <= last);
    out
}

/// Where a detail last seen at `m` is, `n` pictures after: `before`, where it was some pictures
/// sooner. It goes on if it was going out of the picture, until it is well out of it.
fn leaving(m: Motion, before: Option<(Motion, f32)>, n: f32) -> Motion {
    /// How near an edge, and how far out, in heights of the picture.
    const NEAR: f32 = 0.12;
    const OUT: f32 = 0.6;
    let Some((was, steps)) = before else { return m };
    let v = [(m.x - was.x) / steps, (m.y - was.y) / steps];
    // The width of the picture is not known here: from the sides, whatever goes fast enough.
    let (up, side) = (m.y.abs() + v[1].abs() * 4.0 > 0.5 - NEAR && m.y * v[1] > 0.0, m.x.abs() > 0.3 && m.x * v[0] > 0.0);
    let speed = v[0].hypot(v[1]);
    if speed < 0.002 || !(up || (side && v[0].abs() >= v[1].abs())) {
        return m;
    }
    let far = (n * speed).min(OUT) / speed;
    Motion { x: m.x + v[0] * far, y: m.y + v[1] * far, ..m }
}

/// The path as a short text: differences from a picture to the next, in whole numbers.
mod path_text {
    use super::*;
    use serde::{Deserializer, Serializer};

    /// Of each number: a hundredth of a pixel in Full HD, a ten-thousandth of its size, a hundredth
    /// of a degree.
    const STEPS: [f32; 4] = [100_000.0, 100_000.0, 10_000.0, 100.0];
    const START: [i64; 4] = [0, 0, 10_000, 0];
    /// Forty heights of the picture, a hundred turns: further, the steps would no longer be exact.
    const MOST: i64 = 4_000_000;

    fn steps(m: Motion) -> [i64; 4] {
        let m: [f32; 4] = m.into();
        std::array::from_fn(|k| ((f64::from(m[k]) * f64::from(STEPS[k])).round() as i64).clamp(-MOST, MOST))
    }

    fn motion(steps: [i64; 4]) -> Motion {
        let m = Motion::from(std::array::from_fn(|k| steps[k] as f32 / STEPS[k]));
        Motion { scale: m.scale.clamp(0.01, 100.0), ..m }
    }

    /// What is read of `m` once written.
    pub fn as_read(m: Motion) -> Motion {
        motion(steps(m))
    }

    pub fn serialize<S: Serializer>(path: &Arc<Vec<Motion>>, s: S) -> Result<S::Ok, S::Error> {
        let mut text = String::with_capacity(path.len() * 10);
        let mut was = START;
        for m in path.iter() {
            let now = steps(*m);
            if !text.is_empty() {
                text.push(' ');
            }
            // What stays at the end of the four is left out.
            let kept = (0..4).rev().find(|k| now[*k] != was[*k]).map_or(1, |k| k + 1);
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

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Arc<Vec<Motion>>, D::Error> {
        let text = String::deserialize(d)?;
        let mut was = START;
        let read = |part: &str| {
            for (k, n) in part.split(',').take(4).enumerate() {
                // Damaged, it does not move; far away, it is not further.
                was[k] = was[k].saturating_add(n.parse::<i64>().unwrap_or(0)).clamp(-MOST, MOST);
            }
            motion(was)
        };
        Ok(Arc::new(text.split_ascii_whitespace().map(read).collect()))
    }
}

/// The pictures of its media that event `e` shows, a second more on each side when they are there:
/// a clip made a little longer still finds its crosses.
pub fn span(rt: &Runtime, e: &VideoEvent, rate: FrameRate) -> Option<(i64, i64)> {
    let src = rt.shown(e);
    if src.is_still() {
        return Some((0, 0));
    }
    let (first, last) = source_span(src.as_ref(), e, rate)?;
    let more = src.frame_rate().fps().ceil() as i64;
    let end = src.duration().map_or(last + more, |d| src.frame_rate().frame_at(d).max(1) - 1);
    Some(((first - more).max(0), (last + more).min(end).max(last)))
}

/// Picture `i` of a media in gray, as details are followed in it.
pub fn gray(src: &dyn VideoSource, i: i64) -> Gray {
    Gray::from_frame(&read(src, i))
}

/// The same, in color.
pub fn read(src: &dyn VideoSource, i: i64) -> Frame {
    reduce(&src.frame_for(i, size_within(src.size(), FOLLOWED_AT), false), FOLLOWED_AT)
}

/// A place in a picture of `w` × `h` pixels, in heights from its center → in pixels.
pub fn to_pixels(m: &Motion, w: usize, h: usize) -> Pose {
    let k = h as f32;
    Pose { x: m.x * k + w as f32 * 0.5 - 0.5, y: m.y * k + h as f32 * 0.5 - 0.5, scale: m.scale, angle: m.angle, lean: [0.0; 2] }
}

pub fn from_pixels(p: &Pose, w: usize, h: usize) -> Motion {
    let k = h as f32;
    Motion { x: (p.x + 0.5 - w as f32 * 0.5) / k, y: (p.y + 0.5 - h as f32 * 0.5) / k, scale: p.scale, angle: p.angle }
}

/// How sure a face must be for a cross to hold on to it: with less, it may be anything.
const FACE: f32 = 0.8;

/// The face a cross was put on (pixels). When the head turns, the detail changes all at once and is
/// lost, or something like it is found elsewhere: the face says where it is.
struct Head {
    middle: [f32; 2],
    width: f32,
    /// How far it goes from a picture to the next.
    speed: [f32; 2],
    /// Pictures since it was last found.
    gone: u32,
    /// Where the cross is on it, in its widths from its middle, and how far at most.
    on: [f32; 2],
    most: [f32; 2],
    /// How large it is (the logarithm of its size in pixels), and how far it leans (degrees).
    looks: [f32; 2],
    /// It was put within the face, not just beside it: what is seen there may be behind.
    within: bool,
    /// From the middle of the face to that of the head, whose side shows when it turns (pixels).
    behind: [f32; 2],
    /// Where it was put, for a face upright of size 1: from the middle of the face or from that of the
    /// head, as much of each as `head` says (0 to 1).
    put: [f32; 2],
    head: f32,
}

impl Head {
    /// The face among `faces` that is under `pose`, in a picture of `w` × `h` pixels.
    fn under(faces: &[Face], pose: &Pose, w: usize, h: usize) -> Option<Head> {
        let of = |f: &Face| {
            let (width, height) = (f.w * w as f32, f.h * h as f32);
            let middle = [f.x * w as f32 - 0.5, f.y * h as f32 - 0.5];
            let on = [(pose.x - middle[0]) / width.max(1.0), (pose.y - middle[1]) / width.max(1.0)];
            let tall = height / width.max(1.0);
            // The chin, the ears and the hair with it.
            (on[0].abs() < 0.7 && on[1].abs() < 0.7 * tall).then(|| {
                let looks = Head::looks(f, w, h, 0.0);
                let behind = Head::behind(f, looks[1], w, h);
                let from = [pose.x - middle[0], pose.y - middle[1]];
                // Around the face of someone seen from the side, or around the whole head.
                let far = behind[0].hypot(behind[1]);
                let head = if far > 0.15 * width { ((from[0] * behind[0] + from[1] * behind[1]) / (far * far)).clamp(0.0, 1.0) } else { 0.0 };
                let put = turned([0, 1].map(|k| (from[k] - head * behind[k]) / looks[0].exp()), -looks[1]);
                Head { middle, width, speed: [0.0; 2], gone: 0, on, most: [0.8, 0.8 * tall], looks, within: on[0].abs() < 0.5 && on[1].abs() < 0.5 * tall, behind, put, head }
            })
        };
        faces.iter().filter(|f| f.score >= FACE).filter_map(of).min_by(|a, b| a.on[0].hypot(a.on[1]).total_cmp(&b.on[0].hypot(b.on[1])))
    }

    /// How large a face is, from the front as from the side, and how far it leans, the nearest to
    /// `was`.
    fn looks(f: &Face, w: usize, h: usize, was: f32) -> [f32; 2] {
        let (w, h) = (w as f32, h as f32);
        let leans = f.leans(w / h);
        [0.5 * (f.w * w * f.h * h).max(1.0).ln(), leans + 360.0 * ((was - leans) / 360.0).round()]
    }

    /// From the middle of a face that leans by `leans` to that of the head: when it turns, the eyes and
    /// the mouth go to one side of the face, and the back of the head shows on the other.
    fn behind(f: &Face, leans: f32, w: usize, h: usize) -> [f32; 2] {
        let marks = [0, 1].map(|k| f.marks.iter().map(|m| m[k]).sum::<f32>() / f.marks.len() as f32 * [w, h][k] as f32);
        let (s, c) = leans.to_radians().sin_cos();
        let aside = (marks[0] - f.x * w as f32) * c + (marks[1] - f.y * h as f32) * s;
        let far = (-2.0 * aside).clamp(-0.8 * f.w * w as f32, 0.8 * f.w * w as f32);
        [far * c, far * s]
    }

    /// Whether it is among the faces of the next picture.
    fn find(&mut self, faces: &[Face], w: usize, h: usize) -> bool {
        let steps = self.gone as f32 + 1.0;
        let expected = [0, 1].map(|k| self.middle[k] + self.speed[k] * steps.min(5.0));
        let far = |f: &Face| (f.x * w as f32 - 0.5 - expected[0]).hypot(f.y * h as f32 - 0.5 - expected[1]) / self.width;
        let same = |f: &&Face| far(f) < 0.7 + 0.1 * steps.min(10.0) && (0.6..1.6).contains(&(f.w * w as f32 / self.width));
        let Some(f) = faces.iter().filter(same).min_by(|a, b| far(a).total_cmp(&far(b))) else {
            self.gone += 1;
            return false;
        };
        let middle = [f.x * w as f32 - 0.5, f.y * h as f32 - 0.5];
        let k = if self.gone > 0 { 1.0 } else { 0.5 };
        self.speed = [0, 1].map(|i| (1.0 - k) * self.speed[i] + k * (middle[i] - self.middle[i]) / steps);
        // Its size as it is found is not steady.
        self.width += (f.w * w as f32 - self.width) * if self.gone > 0 { 1.0 } else { 0.3 };
        (self.middle, self.gone, self.looks) = (middle, 0, Head::looks(f, w, h, self.looks[1]));
        self.behind = Head::behind(f, self.looks[1], w, h);
        true
    }

    /// Whether the detail, found at `pose`, is still on it, about where it was.
    fn holds(&mut self, pose: &Pose) -> bool {
        let on = [0, 1].map(|k| ([pose.x, pose.y][k] - self.middle[k]) / self.width);
        if (on[0] - self.on[0]).hypot(on[1] - self.on[1]) > 0.35 || on[0].abs() > self.most[0] || on[1].abs() > self.most[1] {
            return false;
        }
        self.on = on;
        true
    }

    /// Where it goes with all of the face, whatever became of the detail.
    fn whole(&self) -> [f32; 2] {
        let put = turned(self.put.map(|v| v * self.looks[0].exp()), self.looks[1]);
        [0, 1].map(|k| self.middle[k] + self.head * self.behind[k] + put[k])
    }

    /// Where the detail should be.
    fn place(&self) -> [f32; 2] {
        [0, 1].map(|k| self.middle[k] + self.on[k] * self.width)
    }
}

/// `v` turned by an angle in degrees.
fn turned([x, y]: [f32; 2], angle: f32) -> [f32; 2] {
    let (s, c) = angle.to_radians().sin_cos();
    [c * x - s * y, s * x + c * y]
}

/// Times a second what is followed is compared with what it was.
const PACE: f64 = 60.0;

/// What was seen, one picture after the other, given back steadier a little later.
struct Steady {
    there: Motion,
    seen: Vec<Glance>,
    /// Pictures given back.
    given: usize,
    /// Pictures looked at on each side: for the place, and for the size and the rotation.
    around: [usize; 2],
    /// Of the face where the cross was put, and where it was last known.
    looks: Option<[[f32; 2]; 2]>,
    /// On a whole face: from where it is found to where the cross was put, which was measured on one
    /// picture only.
    aside: [f32; 2],
}

struct Glance {
    at: Option<Motion>,
    /// On a face, its size and how far it leans are those of the face, when it is found
    /// ([`Head::looks`]): a detail of it changes too much when the head turns.
    on_face: bool,
    looks: Option<[f32; 2]>,
    /// It goes with all of the face ([`Look::whole`]), which is not found as finely as a detail.
    whole: bool,
}

impl Steady {
    /// How far a place may be corrected, in heights of the picture, then a size (its logarithm) and
    /// a rotation (degrees): what the tracking trembles by, not what the object does.
    const MOST: [f32; 3] = [0.0012, 0.03, 2.0];
    /// The same for the place of a whole face.
    const MOST_WHOLE: f32 = 0.02;

    fn new(there: Motion, fps: f64) -> Steady {
        let pictures = |secs: f64, most: usize| ((secs * fps).round() as usize).clamp(3, most);
        Steady { there, seen: Vec::new(), given: 0, around: [pictures(0.08, 24), pictures(0.2, 64)], looks: None, aside: [0.0; 2] }
    }

    /// The next picture to give back, when enough is known around it, or at the `end`.
    fn next(&mut self, end: bool) -> Option<Option<Motion>> {
        let n = self.given;
        let g = self.seen.get(n)?;
        let first = n == 0 && g.whole;
        if !end && n + if first { 2 * self.around[1] } else { self.around[0].max(self.around[1]) } >= self.seen.len() {
            return None;
        }
        self.given += 1;
        let Some(m) = g.at else { return Some(None) };
        if first {
            // Where the next ones say it was.
            let [x, y] = self.curve(1..2 * self.around[1] + 1, 0, |at| [m.x - at.x, m.y - at.y]);
            let k = (Steady::MOST_WHOLE / x.hypot(y).max(1e-9)).min(1.0);
            self.aside = [k * x, k * y];
            self.seen[0].at = Some(Motion { x: m.x - k * x, y: m.y - k * y, ..m });
        }
        let g = &self.seen[n];
        let s = self.steadier(n, m, (g.on_face, g.whole));
        // Where it was put by hand, it stays.
        let mut m = if n == 0 { m } else { Motion { x: s.x + self.aside[0], y: s.y + self.aside[1], ..s } };
        if g.on_face {
            let now = self.face(n).or(self.looks.map(|l| l[1]));
            let first = self.looks.map(|l| l[0]).or(now);
            if let (Some(now), Some(first)) = (now, first) {
                self.looks = Some([first, now]);
                (m.scale, m.angle) = (self.there.scale * (now[0] - first[0]).exp(), self.there.angle + now[1] - first[1]);
            }
        }
        Some(Some(m))
    }

    /// What is seen in some pictures, the less it counts the further from picture `n`.
    fn near(&self, pictures: Range<usize>, n: usize) -> impl Iterator<Item = (f32, f32, &Glance)> {
        let (from, to) = (pictures.start, pictures.end.min(self.seen.len()));
        let far = (n.abs_diff(from)).max(pictures.end.abs_diff(n + 1)) as f32 + 1.0;
        self.seen[from.min(to)..to].iter().enumerate().map(move |(k, g)| {
            let t = (from + k) as f32 - n as f32;
            (t, (1.0 - (t / far).abs().powi(3)).powi(3), g)
        })
    }

    fn around(n: usize, by: usize) -> Range<usize> {
        n.saturating_sub(by)..n + by + 1
    }

    /// `m`, seen in picture `n`, without what the tracking trembles by.
    fn steadier(&self, n: usize, m: Motion, (on_face, whole): (bool, bool)) -> Motion {
        let within = |v: f32, most: f32| v.clamp(-most, most);
        let (around, most) = if whole { (self.around[1], Steady::MOST_WHOLE) } else { (self.around[0], Steady::MOST[0]) };
        let [x, y] = self.curve(Steady::around(n, around), n, |at| [at.x - m.x, at.y - m.y]);
        let k = (most / x.hypot(y).max(1e-9)).min(1.0);
        let m = Motion { x: m.x + k * x, y: m.y + k * y, ..m };
        if on_face {
            return m;
        }
        let [size, turn] = self.curve(Steady::around(n, self.around[1]), n, |at| [(at.scale / m.scale).ln(), at.angle - m.angle]);
        Motion { scale: m.scale * within(size, Steady::MOST[1]).exp(), angle: m.angle + within(turn, Steady::MOST[2]), ..m }
    }

    /// Where the curve that goes the nearest to what is seen in some `pictures` passes in picture `n`:
    /// neither late, nor cut short where it turns. 0: too little is known.
    fn curve(&self, pictures: Range<usize>, n: usize, of: impl Fn(Motion) -> [f32; 2]) -> [f32; 2] {
        let mut s = [0.0f64; 5];
        let mut v = [[0.0f64; 2]; 3];
        let mut count = 0;
        for (t, w, at) in self.near(pictures, n).filter_map(|(t, w, g)| Some((f64::from(t), f64::from(w), of(g.at?)))) {
            (0..5).for_each(|k| s[k] += w * t.powi(k as i32));
            (0..3).for_each(|k| (0..2).for_each(|c| v[k][c] += w * t.powi(k as i32) * f64::from(at[c])));
            count += 1;
        }
        // Its value in the middle (Cramer).
        let (a, b, c) = (s[2] * s[4] - s[3] * s[3], s[2] * s[3] - s[1] * s[4], s[1] * s[3] - s[2] * s[2]);
        let det = s[0] * a + s[1] * b + s[2] * c;
        if count < 5 || det < 1e-6 {
            return [0.0; 2];
        }
        [0, 1].map(|k| ((a * v[0][k] + b * v[1][k] + c * v[2][k]) / det) as f32)
    }

    /// The looks of the face around picture `n`, without those that are far from the others.
    fn face(&self, n: usize) -> Option<[f32; 2]> {
        let all: Vec<(f32, [f32; 2])> = self.near(Steady::around(n, self.around[1]), n).filter_map(|(_, w, g)| Some((w, g.looks?))).collect();
        if all.is_empty() {
            return None;
        }
        Some([(0, 0.08), (1, 5.0)].map(|(k, far): (usize, f32)| {
            let mut v: Vec<f32> = all.iter().map(|a| a.1[k]).collect();
            v.sort_by(f32::total_cmp);
            let middle = v[v.len() / 2];
            let (sum, total) = all.iter().fold((0.0, 0.0), |(s, t), (w, l)| {
                let w = w / (1.0 + ((l[k] - middle) / far).powi(2));
                (s + w * l[k], t + w)
            });
            sum / total
        }))
    }
}

/// Pictures over which the detail may be lost on a face, before the face says where it is.
const WITHOUT: u32 = 3;
/// Likeness from which what is under the cross is the detail for sure, wherever the face goes.
const SURE: f32 = 0.9;

/// Follows what is at `there` in picture `at` by looking at `look`, one picture after the other up to `to`
/// (before or after `at`). `each` receives each picture, `at` first; returning `false` stops it.
pub fn follow(src: &dyn VideoSource, look: Look, there: Motion, at: i64, to: i64, mut each: impl FnMut(i64, Option<Motion>) -> bool) -> bool {
    let forward = to >= at;
    let count = at.abs_diff(to) as usize + 1;
    let nth = |k: usize| if forward { at + k as i64 } else { at - k as i64 };
    std::thread::scope(|scope| {
        // Read ahead, while the pictures before are looked at.
        let (tx, rx) = std::sync::mpsc::sync_channel::<(i64, Gray, Vec<Face>)>(6);
        scope.spawn(move || {
            let (mut done, mut on_face) = (0, false);
            while done < count {
                let most = if done == 0 { 1 } else if !forward { BACKWARD_CHUNK } else if on_face { LOOKERS } else { 1 };
                let n = most.min(count - done);
                // Read in the order of the file, given in ours.
                let mut batch: Vec<(i64, Gray, Option<Frame>, Vec<Face>)> = (done..done + n)
                    .map(|k| if forward { k } else { 2 * done + n - 1 - k })
                    .map(|k| {
                        let picture = read(src, nth(k));
                        (nth(k), Gray::from_frame(&picture), (on_face || done == 0).then(|| reduce(&picture, faces::WORK)), Vec::new())
                    })
                    .collect();
                std::thread::scope(|scope| {
                    for part in batch.chunks_mut(n.div_ceil(LOOKERS)).filter(|part| part[0].2.is_some()) {
                        scope.spawn(|| part.iter_mut().for_each(|p| p.3 = p.2.take().map(|f| faces::faces(&f)).unwrap_or_default()));
                    }
                });
                if !forward {
                    batch.reverse();
                }
                for (i, picture, _, faces) in batch {
                    if done == 0 {
                        let (w, h) = (picture.width, picture.height);
                        on_face = Head::under(&faces, &to_pixels(&there, w, h), w, h).is_some();
                    }
                    if tx.send((i, picture, faces)).is_err() {
                        return;
                    }
                }
                done += n;
            }
        });
        let mut on: Option<(Pinpoint, Option<Head>)> = None;
        let mut without = 0;
        let fps = src.frame_rate().fps();
        let pace = (fps / PACE).round().max(1.0) as usize;
        let mut steady = Steady::new(there, fps);
        let mut given = 0;
        // How far all of the face is from the detail, for when it is not found.
        let mut aside = [0.0f32; 2];
        let mut elsewhere = 0;
        for (_, picture, faces) in rx {
            let (w, h) = (picture.width, picture.height);
            let first = to_pixels(&there, w, h);
            let (pin, head) = on.get_or_insert_with(|| (Pinpoint::new(first, look.radius * h as f32, look.about.map(|v| v / look.radius), look.round).paced(pace), Head::under(&faces, &first, w, h)));
            let was = pin.pose();
            let found = pin.push(picture);
            let mut seen = found.map(|(pose, _)| pose);
            let mut looks = None;
            if let Some(on) = head
                && on.find(&faces, w, h)
            {
                looks = Some(on.looks);
                if seen.is_some_and(|pose| on.holds(&pose)) {
                    without = 0;
                } else if !on.within && !look.whole && found.is_some_and(|(pose, like)| like >= SURE && (pose.x - was.x).hypot(pose.y - was.y) < 0.15 * on.width) {
                    // It was behind the face, just beside it, and goes its own way.
                    *head = None;
                } else {
                    let head = on;
                    without += 1;
                    seen = None;
                    if without == WITHOUT {
                        let [x, y] = head.place();
                        // As large as the face is now, compared with where the cross was put.
                        let [first, now] = steady.looks.unwrap_or([head.looks; 2]);
                        let pose = Pose { x, y, scale: there.scale * (now[0] - first[0]).exp(), angle: there.angle + now[1] - first[1], lean: [0.0; 2] };
                        pin.resume(pose);
                        (seen, without) = (Some(pose), 0);
                    }
                }
            }
            let whole = head.as_ref().filter(|_| look.whole);
            if let Some(on) = whole {
                let [x, y] = on.whole();
                let beside = seen.map(|pose| Pose { x: pose.x + aside[0], y: pose.y + aside[1], ..pose });
                // A face that leaves the detail all at once is another thing, for a while at least.
                let near = beside.is_none_or(|p| (p.x - x).hypot(p.y - y) < (0.35 + 0.03 * elsewhere as f32) * on.width);
                if looks.is_some() && near {
                    aside = seen.map_or(aside, |pose| [x - pose.x, y - pose.y]);
                    (seen, elsewhere) = (Some(Pose { x, y, ..seen.unwrap_or(was) }), 0);
                } else {
                    (seen, elsewhere) = (beside, elsewhere + 1);
                }
            }
            let whole = whole.is_some();
            steady.seen.push(Glance { at: seen.map(|pose| from_pixels(&pose, w, h)), on_face: head.is_some(), looks, whole });
            while let Some(at) = steady.next(steady.seen.len() == count) {
                if !each(nth(given), at) {
                    return false;
                }
                given += 1;
            }
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(x: f32, y: f32) -> Motion {
        Motion { x, y, ..Motion::IDENTITY }
    }

    fn walk(n: usize, x: impl Fn(f32) -> f32) -> Sightings {
        (0..n).map(|i| Some(m(x(i as f32), 0.0))).collect()
    }

    #[test]
    fn a_path_is_written_short_and_read_back() {
        let mut c = Cross::new(Id(3), [0.1, -0.2], 40);
        let ahead: Sightings = (0..50).map(|i| (i != 20 && i != 21).then(|| Motion { x: 0.1 + 0.003 * i as f32, y: -0.2, scale: 1.0 + 0.002 * i as f32, angle: -0.5 * i as f32 })).collect();
        c.learn(40, &ahead[..1], &ahead);
        assert_eq!((c.first, c.last(), &c.hidden, &c.fixes), (40, 89, &vec![(60, 61)], &vec![40]));
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.len() < 50 * 14 + 120, "{} characters: {json}", json.len());
        let back: Cross = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
        for (a, b) in ahead.iter().zip(c.path.iter()).filter_map(|(a, b)| Some(((*a)?, b))) {
            assert!((a.x - b.x).abs() < 1e-5 && (a.scale - b.scale).abs() < 1e-4 && (a.angle - b.angle).abs() < 0.01, "{a:?} {b:?}");
        }
        // Damaged, it can still be read.
        let odd: Cross = serde_json::from_str(r#"{"id":1,"radius":0.03,"first":0,"path":"1,2 x,,9999999999999999999 5,6,-99999999999"}"#).unwrap();
        assert!(odd.path.len() == 3 && odd.path.iter().all(|m| m.x.is_finite() && m.scale >= 0.01));
    }

    #[test]
    fn it_is_known_where_the_detail_is_hidden() {
        let mut c = Cross::new(Id(3), [0.0, 0.0], 0);
        let ahead: Sightings = (0..30).map(|i| (!(10..20).contains(&i)).then(|| m(0.01 * i as f32, 0.0))).collect();
        c.learn(0, &ahead[..1], &ahead);
        assert!(c.is_seen(9) && !c.is_seen(10) && !c.is_seen(19) && c.is_seen(20) && !c.is_seen(30));
        // Straight from where it went to where it came back.
        assert!((c.at(15.0).x - 0.15).abs() < 1e-5 && (c.at(15.5).x - 0.155).abs() < 1e-5);
        assert_eq!((c.presence(9.0, 2.0), c.presence(10.0, 2.0), c.presence(15.0, 2.0), c.presence(20.0, 2.0)), (1.0, 0.5, 0.0, 1.0));
        assert_eq!((c.at(-5.0).x, c.at(500.0).x), (0.0, c.at(29.0).x));
        // Steadier, it does not lag.
        assert!((c.steady(14.0, 6.0).x - 0.14).abs() < 1e-5 && c.steady(0.0, 6.0).x == 0.0);
    }

    /// A face in a picture of 1000 × 500 pixels.
    fn face(x: f32, y: f32, width: f32) -> Face {
        Face::upright((x + 0.5) / 1000.0, (y + 0.5) / 500.0, width / 1000.0, 1.3 * width / 500.0, 0.9)
    }

    #[test]
    fn a_face_keeps_the_cross_put_on_it() {
        let find = |head: &mut Head, faces: &[Face]| head.find(faces, 1000, 500);
        let two = |x: f32| [face(x + 150.0, 210.0, 60.0), face(x, 200.0, 60.0)];
        // Beside them, it is on none; on the chin of the second one, it is on this one.
        assert!(Head::under(&two(300.0), &Pose::at(375.0, 200.0), 1000, 500).is_none());
        let mut head = Head::under(&two(300.0), &Pose::at(306.0, 236.0), 1000, 500).expect("on a face");
        // The detail followed: it slides a little on the face as the head turns.
        for i in 0..20 {
            let x = 300.0 + 6.0 * i as f32;
            assert!(find(&mut head, &two(x)));
            assert!(head.holds(&Pose::at(x + 6.0 + 0.5 * i as f32, 236.0)), "{i}");
        }
        assert!(head.within && Head::under(&two(300.0), &Pose::at(334.0, 200.0), 1000, 500).is_some_and(|h| !h.within));
        // Found on the other face, or beside, it is not the detail.
        assert!(find(&mut head, &two(420.0)) && !head.holds(&Pose::at(576.0, 246.0)) && !head.holds(&Pose::at(436.0, 300.0)));
        let at = head.place();
        assert!((at[0] - 435.5).abs() < 0.1 && (at[1] - 236.0).abs() < 0.1, "{at:?}");
        // Hidden for a while, it is the same one further, closer to the camera.
        for _ in 0..8 {
            assert!(!find(&mut head, &[face(700.0, 200.0, 60.0)]));
        }
        assert!(find(&mut head, &[face(466.0, 200.0, 75.0), face(800.0, 200.0, 60.0)]));
        let at = head.place();
        assert!((at[0] - (466.0 + 15.5 * 1.25)).abs() < 0.2, "{at:?}");
    }

    /// What comes out of `seen`, one picture after the other, as while following.
    fn steadied(there: Motion, seen: impl IntoIterator<Item = Glance>) -> Sightings {
        let seen: Vec<Glance> = seen.into_iter().collect();
        let n = seen.len();
        let mut steady = Steady::new(there, 50.0);
        let mut out = Vec::new();
        for g in seen {
            steady.seen.push(g);
            while let Some(at) = steady.next(steady.seen.len() == n) {
                out.push(at);
            }
        }
        out
    }

    #[test]
    fn the_trembling_goes_and_the_moves_stay() {
        // A pan that starts at once and stops at once, a zoom, and what the tracking trembles by.
        let truth = |i: usize| Motion { x: 0.012 * (i.clamp(40, 80) - 40) as f32, y: 0.1, scale: 1.0 + 0.004 * i as f32, angle: 0.0 };
        let noise = |i: usize, k: usize| 2.0 * ((i as f32 * 12.9898 + k as f32 * 78.233).sin() * 43_758.547).rem_euclid(1.0) - 1.0;
        let trembles = |i: usize| {
            let m = truth(i);
            Motion { x: m.x + 0.0006 * noise(i, 1), y: m.y + 0.0006 * noise(i, 2), scale: m.scale * (1.0 + 0.004 * noise(i, 3)), angle: 0.3 * noise(i, 4) }
        };
        let hidden = 100..110;
        let glance = |at| Glance { at, on_face: false, looks: None, whole: false };
        let out = steadied(trembles(0), (0..150).map(|i| glance((!hidden.contains(&i)).then(|| trembles(i)))));
        // As many pictures, hidden where they were, the first one where it was put.
        assert_eq!(out.len(), 150);
        assert!((0..150).all(|i| out[i].is_none() == hidden.contains(&i)) && out[0] == Some(trembles(0)));
        // How much it trembles: the changes of speed, where it goes straight.
        let calm = |of: &dyn Fn(usize) -> Motion, k: fn(&Motion) -> f32| {
            let all: Vec<f32> = (10..30).chain(50..70).chain(120..140).map(|i| (k(&of(i + 1)) - 2.0 * k(&of(i)) + k(&of(i - 1))).abs()).collect();
            all.iter().sum::<f32>() / all.len() as f32
        };
        for (what, k) in [("x", (|m| m.x) as fn(&Motion) -> f32), ("y", |m| m.y), ("scale", |m| m.scale), ("angle", |m| m.angle)] {
            let (was, now) = (calm(&trembles, k), calm(&|i| out[i].unwrap(), k));
            assert!(now < 0.3 * was, "{what}: {now} for {was}");
        }
        // Never late nor cut short: it starts and stops with the detail.
        for i in (1..150).filter(|i| !hidden.contains(i)) {
            let (m, t) = (out[i].unwrap(), truth(i));
            assert!((m.x - t.x).hypot(m.y - t.y) < 0.0022 && (m.scale / t.scale - 1.0).abs() < 0.008 && m.angle.abs() < 0.4, "{i}: {m:?} for {t:?}");
        }
    }

    #[test]
    fn on_a_face_the_size_and_the_tilt_are_those_of_the_face() {
        // The detail followed seems to shrink as the head turns; the face grows and leans.
        let there = Motion { x: 0.1, y: 0.0, scale: 1.0, angle: 0.0 };
        let detail = |i: usize| Motion { scale: 1.0 - 0.004 * i as f32, angle: -0.3 * i as f32, ..there };
        let looks = |i: usize| [4.0 + 0.002 * i as f32, 3.0 + 0.1 * i as f32];
        // One picture in four, it is not found; once, it is another one.
        let seen = (0..100).map(|i| Glance { at: Some(detail(i)), on_face: true, looks: if i == 50 { Some([5.0, 60.0]) } else { (i % 4 != 3).then(|| looks(i)) }, whole: false });
        let out = steadied(there, seen);
        for (i, m) in out.iter().map(|m| m.unwrap()).enumerate().skip(1) {
            let (scale, angle) = ((0.002 * i as f32).exp(), 0.1 * i as f32);
            assert!((m.scale / scale - 1.0).abs() < 0.02 && (m.angle - angle).abs() < 1.0, "{i}: {m:?} for {scale} {angle}");
        }
        assert_eq!((out[0].unwrap().scale, out[0].unwrap().angle), (1.0, 0.0));
    }

    /// The same face as [`face`], turned: the eyes and the mouth are `aside` of its middle, in its
    /// widths.
    fn turned_face(x: f32, width: f32, aside: f32) -> Face {
        let f = face(x, 200.0, width);
        Face { marks: f.marks.map(|[u, v]| [f.x + 0.4 * (u - f.x) + aside * f.w, v]), ..f }
    }

    #[test]
    fn a_window_goes_with_the_face_or_with_the_head_it_was_put_around() {
        let whole = |head: &mut Head, f: Face| {
            assert!(head.find(&[f], 1000, 500));
            head.whole()
        };
        let near = |a: [f32; 2], b: [f32; 2], what: &str| assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 0.6, "{what}: {a:?} for {b:?}");
        // Seen from the side, the head goes on behind the face: a window around all of it is around
        // the face when it looks here, and behind it when it looks the other way.
        let mut head = Head::under(&[turned_face(300.0, 60.0, 0.3)], &Pose::at(264.0, 200.0), 1000, 500).unwrap();
        near(head.whole(), [264.0, 200.0], "where it was put");
        near(whole(&mut head, turned_face(290.0, 60.0, 0.0)), [290.0, 200.0], "from the front");
        near(whole(&mut head, turned_face(280.0, 60.0, -0.3)), [316.0, 200.0], "the other way");
        // Around the face only, it stays on the face.
        let mut head = Head::under(&[turned_face(300.0, 60.0, 0.3)], &Pose::at(302.0, 203.0), 1000, 500).unwrap();
        near(whole(&mut head, turned_face(290.0, 60.0, 0.0)), [292.0, 203.0], "the face from the front");
        // Put around a face that looks here, it covers what is seen of it when it turns; twice as
        // near, it is as far from its middle for its size.
        let mut head = Head::under(&[face(300.0, 200.0, 60.0)], &Pose::at(306.0, 200.0), 1000, 500).unwrap();
        near(whole(&mut head, turned_face(310.0, 60.0, 0.35)), [316.0, 200.0], "turned");
        near(whole(&mut head, face(310.0, 200.0, 84.0)), [318.4, 200.0], "nearer");
        // What may not be a face is not one.
        let unsure = Face { score: 0.75, ..face(300.0, 200.0, 60.0) };
        assert!(Head::under(&[unsure], &Pose::at(300.0, 200.0), 1000, 500).is_none());
    }

    #[test]
    fn a_whole_face_starts_where_the_window_was_put() {
        // The first measure is ten pixels of a Full HD picture away from the next ones.
        let there = m(0.2, 0.0);
        let truth = |i: usize| if i == 0 { 0.2 } else { 0.2 - 0.0093 + 0.001 * i as f32 };
        let out = steadied(there, (0..60).map(|i| Glance { at: Some(m(truth(i), 0.0)), on_face: true, looks: None, whole: true }));
        assert_eq!((out.len(), out[0]), (60, Some(there)));
        for (i, at) in out.iter().enumerate() {
            assert!((at.unwrap().x - 0.2 - 0.001 * i as f32).abs() < 0.002, "{i}: {at:?}");
        }
    }

    #[test]
    fn it_leaves_the_picture_and_stays_out() {
        let mut c = Cross::new(Id(3), [0.0, 0.0], 0);
        let ahead: Sightings = (0..60).map(|i| (i < 40).then(|| m(0.0, 0.012 * i as f32))).collect();
        c.learn(0, &ahead[..1], &ahead);
        assert!((c.at(45.0).y - 0.012 * 45.0).abs() < 1e-4 && c.at(59.0).y > 0.6, "{:?}", c.at(59.0));
        // Hidden in the middle of the picture, it stays there.
        let ahead: Sightings = (0..60).map(|i| (i < 10).then(|| m(0.0, 0.012 * i as f32))).collect();
        let mut c = Cross::new(Id(3), [0.0, 0.0], 0);
        c.learn(0, &ahead[..1], &ahead);
        assert_eq!(c.at(59.0), c.at(9.0));
    }

    #[test]
    fn put_back_by_hand_only_the_stretch_that_drifted_changes() {
        // Followed from 0 to 100, it slips after 40.
        let truth = |i: f32| 0.004 * i;
        let mut c = Cross::new(Id(3), [0.0, 0.0], 0);
        let slipped = walk(101, |i| if i < 40.0 { truth(i) } else { truth(40.0) - 0.003 * (i - 40.0) });
        c.learn(0, &slipped[..1], &slipped);
        assert_eq!(c.stretch(70, 0, 100), (0, 100));
        // Put back at 70: followed both ways from there, the way back slips under 20.
        let ahead = walk(31, |i| truth(70.0 + i));
        let back = walk(71, |i| if i < 50.0 { truth(70.0 - i) } else { 0.3 });
        c.learn(70, &back, &ahead);
        assert_eq!(c.fixes, [0, 70]);
        let worst = |c: &Cross| (0..=100).map(|i| (c.at(i as f64).x - truth(i as f32)).abs()).fold(0.0, f32::max);
        assert!(worst(&c) < 1e-4, "{}", worst(&c));
        // At 90: nothing before 70 is touched.
        assert_eq!(c.stretch(90, 0, 100), (70, 100));
        let was = c.path[..70].to_vec();
        c.learn(90, &walk(21, |i| truth(90.0 - i) + 0.01), &walk(11, |i| truth(90.0 + i) + 0.01));
        assert_eq!(c.path[..62], was[..62]);
        assert!((c.at(90.0).x - truth(90.0) - 0.01).abs() < 1e-4 && (c.at(100.0).x - truth(100.0) - 0.01).abs() < 1e-4);
        // No jump on the way.
        assert!((71..=100).all(|i| (c.at(i as f64).x - c.at(i as f64 - 1.0).x - 0.004).abs() < 0.003));
        assert_eq!((c.stretch(80, 0, 100), c.stretch(10, -5, 100)), ((70, 90), (0, 70)));
    }
}
