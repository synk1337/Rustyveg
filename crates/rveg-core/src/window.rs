//! Windows: soft shapes (ellipse, rectangle, free shape, gradient) placed on a frame, animatable
//! and carried by a tracked [`Motion`]. They limit a correction layer of a color grade, and the
//! area of a video effect (its mask, [`crate::PluginRef::mask`]). Unit: the frame height, from its
//! center, y pointing down, so a reduced preview gives the same mask as the export. Several
//! windows are combined in order ([`Join`]).

use serde::{Deserialize, Serialize};

use std::sync::Arc;

use crate::i18n::{n_, tr};
use crate::outline::{Figure, SIDE};
use crate::path::{Path, PathPoint, ReadyShape};
use crate::plane::Warp;
use crate::{Attach, Envelope, Id, Keyframe, Lerp, Time};

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Motion of a window: a similarity `p' = scale · rotation · p + (x, y)`, in the windows' frame
/// of reference (image heights, from the center, y pointing down).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 4]", into = "[f32; 4]")]
pub struct Motion {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    /// Degrees, clockwise, like the windows' angle.
    pub angle: f32,
}

impl From<[f32; 4]> for Motion {
    fn from(a: [f32; 4]) -> Motion {
        Motion { x: a[0], y: a[1], scale: a[2], angle: a[3] }
    }
}

impl From<Motion> for [f32; 4] {
    fn from(m: Motion) -> [f32; 4] {
        [m.x, m.y, m.scale, m.angle]
    }
}

impl Default for Motion {
    fn default() -> Motion {
        Motion::IDENTITY
    }
}

impl Lerp for Motion {
    fn lerp(a: Motion, b: Motion, t: f64) -> Motion {
        let t = t as f32;
        let l = |x: f32, y: f32| x + (y - x) * t;
        Motion { x: l(a.x, b.x), y: l(a.y, b.y), scale: size(a.scale, b.scale, t), angle: l(a.angle, b.angle) }
    }
}

impl Motion {
    pub const IDENTITY: Motion = Motion { x: 0.0, y: 0.0, scale: 1.0, angle: 0.0 };

    fn linear(&self) -> (f32, f32) {
        let (sin, cos) = self.angle.to_radians().sin_cos();
        (self.scale * cos, self.scale * sin)
    }

    pub fn apply(&self, p: [f32; 2]) -> [f32; 2] {
        let (a, b) = self.linear();
        [a * p[0] - b * p[1] + self.x, b * p[0] + a * p[1] + self.y]
    }

    /// This motion, then `next`.
    pub fn then(&self, next: &Motion) -> Motion {
        let t = next.apply([self.x, self.y]);
        Motion { x: t[0], y: t[1], scale: self.scale * next.scale, angle: self.angle + next.angle }
    }

    pub fn inverse(&self) -> Motion {
        let linear = Motion { x: 0.0, y: 0.0, scale: 1.0 / self.scale.max(1e-6), angle: -self.angle };
        let t = linear.apply([self.x, self.y]);
        Motion { x: -t[0], y: -t[1], ..linear }
    }

    /// Placement of a window carried by this motion (its softness follows its size).
    pub fn shape(&self, s: &WindowShape) -> WindowShape {
        let c = self.apply([s.x, s.y]);
        WindowShape { x: c[0], y: c[1], width: s.width * self.scale, height: s.height * self.scale, angle: s.angle + self.angle, soft: s.soft * self.scale, grow: s.grow * self.scale }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Ellipse,
    Rectangle,
    /// A free shape: a closed path ([`Window::path`]).
    Polygon,
    Gradient,
    /// The outline of an object of a media, that goes with it ([`Window::object`]).
    Cutout,
}

impl WindowKind {
    /// Those that are drawn by hand.
    pub const ALL: [WindowKind; 4] = [WindowKind::Ellipse, WindowKind::Rectangle, WindowKind::Polygon, WindowKind::Gradient];

    pub fn label(self) -> &'static str {
        tr(match self {
            WindowKind::Ellipse => n_("Ellipse"),
            WindowKind::Rectangle => n_("Rectangle"),
            WindowKind::Polygon => n_("Free shape"),
            WindowKind::Gradient => n_("Gradient"),
            WindowKind::Cutout => n_("Cut-out object"),
        })
    }
}

/// Placement of a window (animatable). Unit: the image height; origin: its center, y pointing
/// down. For a gradient, `angle` is the direction toward which the correction fades out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowShape {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Degrees, clockwise.
    pub angle: f32,
    /// Width of the soft transition.
    pub soft: f32,
    /// How far the edge is pushed outward (inward when negative), the shape kept.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub grow: f32,
}

/// From a size to another, `t` of the way: past them, it gets small, never less than nothing.
fn size(a: f32, b: f32, t: f32) -> f32 {
    let v = a + (b - a) * t;
    if (0.0..=1.0).contains(&t) { v } else { v.max(a.min(b) * 0.01) }
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

impl Lerp for WindowShape {
    fn lerp(a: WindowShape, b: WindowShape, t: f64) -> WindowShape {
        let t = t as f32;
        let l = |x: f32, y: f32| x + (y - x) * t;
        let size = |x: f32, y: f32| size(x, y, t);
        WindowShape { x: l(a.x, b.x), y: l(a.y, b.y), width: size(a.width, b.width), height: size(a.height, b.height), angle: l(a.angle, b.angle), soft: size(a.soft, b.soft), grow: l(a.grow, b.grow) }
    }
}

/// How a window is combined with those before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    /// Its area is added to theirs.
    #[default]
    Add,
    /// Its area is taken away from theirs (from the whole frame, for the first one).
    Subtract,
    /// Only what it has in common with theirs is kept.
    Intersect,
}

impl Join {
    pub const ALL: [Join; 3] = [Join::Add, Join::Subtract, Join::Intersect];

    pub fn label(self) -> &'static str {
        tr(match self {
            Join::Add => n_("Add"),
            Join::Subtract => n_("Subtract"),
            Join::Intersect => n_("Intersect"),
        })
    }

    fn is_add(&self) -> bool {
        *self == Join::Add
    }

    /// The weight before the first window.
    fn start(self) -> f32 {
        if self == Join::Add { 0.0 } else { 1.0 }
    }

    /// The weight `w` of a window, after the weight `before` of the previous ones.
    fn with(self, before: f32, w: f32) -> f32 {
        match self {
            Join::Add => before.max(w),
            Join::Subtract => before.min(1.0 - w),
            Join::Intersect => before.min(w),
        }
    }
}

/// The free shape of a window in a file: a plain list of points when it is still (as in the
/// first versions, whose polygons had only corners), otherwise its keyframes.
mod path_file {
    use super::*;
    use serde::{Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Still(Path),
        Keys(Vec<Keyframe<Path>>),
    }

    pub fn none(path: &Envelope<Path>) -> bool {
        path.keys().iter().all(|k| k.value.is_empty())
    }

    pub fn serialize<S: Serializer>(path: &Envelope<Path>, to: S) -> Result<S::Ok, S::Error> {
        if !path.is_animated() { path.keys()[0].value.serialize(to) } else { path.serialize(to) }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Envelope<Path>, D::Error> {
        Ok(match Stored::deserialize(from)? {
            Stored::Still(path) => Envelope::constant(path),
            Stored::Keys(keys) if keys.is_empty() => Envelope::constant(Path::default()),
            // A single keyframe is written twice.
            Stored::Keys(keys) => Envelope::try_from(keys).map_err(serde::de::Error::custom)?,
        })
    }
}

/// An object cut out of the pictures of a media.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Object {
    pub media: Id,
    pub cutout: Id,
}

/// Soft window: the correction applies only inside (or outside).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub kind: WindowKind,
    pub enabled: bool,
    pub invert: bool,
    #[serde(skip_serializing_if = "Join::is_add")]
    pub join: Join,
    pub shape: Envelope<WindowShape>,
    /// Free shape: its path, in the window's frame of reference (−0.5..0.5 across its width and
    /// height), so it follows its placement, size and rotation. Its keyframes move its points.
    #[serde(rename = "points", with = "path_file", skip_serializing_if = "path_file::none")]
    pub path: Envelope<Path>,
    /// Motion tracking ([`crate::tracking`] module): the movement of what the window surrounds, one
    /// key per tracked frame. It is added to its placement, which stays adjustable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<Envelope<Motion>>,
    /// A tracked detail of a clip it goes with, instead of [`track`](Self::track).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach: Option<Attach>,
    /// The object a [`WindowKind::Cutout`] is the outline of. Such a window has no place of its own:
    /// it is where the object is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<Object>,
    /// That outline at the instant of a render. Without one, there is no window.
    #[serde(skip)]
    pub figure: Option<Arc<Figure>>,
    /// What brings it from its own place onto the surface it is on, in perspective, at the instant of a render
    /// ([`Attach::corners`]); above 0 where it is seen ([`Warp::apply`]).
    #[serde(skip)]
    pub warp: Option<Warp>,
}

/// A path that does not move has no time, as it is written in the files.
fn resting(path: Envelope<Path>) -> Envelope<Path> {
    if path.is_animated() { path } else { Envelope::constant(path.value_at(Time::ZERO)) }
}

impl Default for Window {
    fn default() -> Window {
        Window::new(WindowKind::Ellipse)
    }
}

impl Window {
    pub fn new(kind: WindowKind) -> Window {
        let shape = |width, height, angle, soft| Envelope::constant(WindowShape { width, height, angle, soft, ..WindowShape::default() });
        let (shape, path) = match kind {
            WindowKind::Ellipse => (shape(0.55, 0.7, 0.0, 0.12), Path::default()),
            WindowKind::Rectangle => (shape(0.7, 0.5, 0.0, 0.05), Path::default()),
            WindowKind::Polygon => {
                let pts = (0..5).map(|k| (k as f32 / 5.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2).sin_cos()).map(|(s, c)| [c * 0.5, s * 0.5]);
                (shape(0.6, 0.6, 0.0, 0.04), Path::corners(pts))
            }
            // Correction at the top of the image, fading toward the bottom (a sky).
            WindowKind::Gradient => (shape(0.6, 0.6, 90.0, 0.5), Path::default()),
            WindowKind::Cutout => (shape(1.0, 1.0, 0.0, 0.0), Path::default()),
        };
        Window { kind, enabled: true, invert: false, join: Join::Add, shape, path: Envelope::constant(path), track: None, attach: None, object: None, figure: None, warp: None }
    }

    /// The outline of an object of a media.
    pub fn around(object: Object) -> Window {
        Window { object: Some(object), ..Window::new(WindowKind::Cutout) }
    }

    /// The outline of an object at an instant, `placed` where it is there: its width is that of its
    /// whole picture (below 0 when it is seen in a mirror), its height too.
    #[must_use]
    pub fn outlined(&self, figure: Arc<Figure>, placed: WindowShape) -> Window {
        let keys = self.shape.keys().iter().map(|k| Keyframe { value: WindowShape { soft: k.value.soft * placed.height, grow: k.value.grow * placed.height, ..placed }, ..k.clone() });
        Window { shape: Envelope::from_keys(keys.collect::<Vec<_>>()), track: None, attach: None, figure: Some(figure), ..self.clone() }
    }

    /// A window with a ready-made free shape, `height` tall, its edge sharp.
    pub fn ready(shape: &ReadyShape, height: f32) -> Window {
        let placed = WindowShape { width: height * shape.wide, height, ..WindowShape::default() };
        Window { shape: Envelope::constant(placed), path: Envelope::constant(shape.path()), ..Window::new(WindowKind::Polygon) }
    }

    /// A window around a path drawn on the frame (frame heights, from its center): the path is
    /// kept relative to the rectangle around it.
    pub fn drawn(path: &Path, soft: f32) -> Option<Window> {
        let (lo, hi) = path.bounds()?;
        let (width, height) = ((hi[0] - lo[0]).max(0.01), (hi[1] - lo[1]).max(0.01));
        let (x, y) = ((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5);
        let points = path.points.iter().map(|p| PathPoint { at: [p.at[0] - x, p.at[1] - y], ..*p }.scaled(1.0 / width, 1.0 / height)).collect();
        let shape = Envelope::constant(WindowShape { x, y, width, height, soft, ..WindowShape::default() });
        Some(Window { shape, path: Envelope::constant(Path::new(points)), ..Window::new(WindowKind::Polygon) })
    }

    /// The window as it is seen through `warp`, by itself. In perspective, one that has no points gets some: it is a
    /// free shape from then on (a gradient stays one, turned as it is in its middle).
    pub fn warped(&self, warp: &Warp) -> Window {
        let plain = |t: Time| self.shape_through(t, warp);
        let each = |w: &mut Window| {
            let keys: Vec<_> = w.shape.keys().iter().map(|k| Keyframe { value: plain(k.time), ..k.clone() }).collect();
            w.shape = Envelope::from_keys(keys);
        };
        let mut out = self.clone();
        if matches!(self.kind, WindowKind::Gradient | WindowKind::Cutout) {
            each(&mut out);
            return out;
        }
        // Its points where they really go, at every keyframe of its shape or of its points.
        let mut keys: Vec<(Time, crate::Curve)> = self.shape.keys().iter().map(|k| (k.time, k.curve)).chain(self.path.keys().iter().map(|k| (k.time, k.curve))).collect();
        keys.sort_by_key(|k| k.0);
        keys.dedup_by_key(|k| k.0);
        let ways: Vec<Keyframe<Path>> = keys.into_iter().map(|(t, curve)| Keyframe::new(t, self.way_at(t, warp), curve)).collect();
        // The same as before, only moved, turned or larger?
        let far = |k: &Keyframe<Path>| {
            let (s, own) = (plain(k.time), self.points_at(k.time));
            let (sin, cos) = s.angle.to_radians().sin_cos();
            let there = |p: [f32; 2]| [s.x + p[0] * s.width * cos - p[1] * s.height * sin, s.y + p[0] * s.width * sin + p[1] * s.height * cos];
            own.points.iter().zip(&k.value.points).map(|(p, q)| (there(p.at), q.at)).map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1])).fold(0.0, f32::max)
        };
        if ways.iter().all(|k| far(k) < SAME) {
            each(&mut out);
            return out;
        }
        out.take_ways(&Envelope::from_keys(ways), plain);
        out
    }

    /// Its placement at time `t` where `warp` brings its middle, turned and stretched as what is around it.
    pub fn shape_through(&self, t: Time, warp: &Warp) -> WindowShape {
        let s = self.shape.value_at(t);
        let c = [f64::from(s.x), f64::from(s.y)];
        let (Some(to), Some(k)) = (warp.apply(c), warp.slopes(c)) else { return s };
        let (sin, cos) = f64::from(s.angle).to_radians().sin_cos();
        let side = |x: f64, y: f64| [k[0][0] * x + k[0][1] * y, k[1][0] * x + k[1][1] * y];
        let (across, down) = (side(cos, sin), side(-sin, cos));
        let size = (k[0][0] * k[1][1] - k[0][1] * k[1][0]).abs().sqrt() as f32;
        let [width, height] = [(s.width, across), (s.height, down)].map(|(v, d)| v * d[0].hypot(d[1]) as f32);
        WindowShape { x: to[0] as f32, y: to[1] as f32, width, height, angle: across[1].atan2(across[0]).to_degrees() as f32, soft: s.soft * size, grow: s.grow * size }
    }

    /// Its edge as a path of its own frame of reference (−0.5..0.5 across its width and height).
    fn points_at(&self, t: Time) -> Path {
        match self.kind {
            // In perspective, a short curve is closer to one.
            WindowKind::Polygon => self.path.value_at(t).halved(),
            WindowKind::Ellipse => {
                // A circle, within 1/200,000 of it.
                const PIECES: usize = 8;
                let step = std::f32::consts::TAU / PIECES as f32;
                let out = 4.0 / 3.0 * (step / 4.0).tan() * 0.5;
                Path::new((0..PIECES).map(|i| (i as f32 * step).sin_cos()).map(|(s, c)| PathPoint::smooth([c * 0.5, s * 0.5], [-s * out, c * out])).collect())
            }
            _ => Path::corners([[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]]),
        }
    }

    /// Its edge at time `t`, where `warp` brings it.
    pub fn way_at(&self, t: Time, warp: &Warp) -> Path {
        let s = self.shape.value_at(t);
        let turned = Motion { x: s.x, y: s.y, scale: 1.0, angle: s.angle };
        let turn = Motion { x: 0.0, y: 0.0, ..turned };
        let own = self.points_at(t).points.into_iter().map(|p| {
            let p = p.scaled(s.width, s.height);
            PathPoint { at: turned.apply(p.at), before: turn.apply(p.before), after: turn.apply(p.after) }
        });
        Path::new(own.collect()).warped(warp)
    }

    /// Its edge is now `ways`, drawn on the frame, `shape` telling how soft it is there.
    pub fn take_ways(&mut self, ways: &Envelope<Path>, shape: impl Fn(Time) -> WindowShape) {
        // The one rectangle they are all kept relative to.
        let Some(first) = ways.keys().first().and_then(|w| Window::drawn(&w.value, 0.0)) else { return };
        let own = first.shape.value_at(Time::ZERO);
        let (x, y) = (1.0 / own.width, 1.0 / own.height);
        let kept = |w: &Path| Path::new(w.points.iter().map(|p| PathPoint { at: [p.at[0] - own.x, p.at[1] - own.y], ..*p }.scaled(x, y)).collect());
        let edge = |t: Time| {
            let s = shape(t);
            WindowShape { soft: s.soft, grow: s.grow, ..own }
        };
        let (shapes, paths): (Vec<_>, Vec<_>) = ways.keys().iter().map(|k| (Keyframe::new(k.time, edge(k.time), k.curve), Keyframe::new(k.time, kept(&k.value), k.curve))).unzip();
        (self.kind, self.path) = (WindowKind::Polygon, resting(Envelope::from_keys(paths)));
        self.shape = if shapes.windows(2).all(|k| k[0].value == k[1].value) { Envelope::constant(shapes[0].value) } else { Envelope::from_keys(shapes) };
    }

    /// Changes the path at every keyframe the same way (a point added or removed: it must be so
    /// at all of them).
    pub fn edit_path(&mut self, mut change: impl FnMut(&mut Path)) {
        let keys: Vec<Keyframe<Path>> = self
            .path
            .keys()
            .iter()
            .map(|k| {
                let mut k = k.clone();
                change(&mut k.value);
                k
            })
            .collect();
        self.path = Envelope::from_keys(keys);
    }

    /// Tracked motion at time `t` (the identity without tracking).
    pub fn motion_at(&self, t: Time) -> Motion {
        self.track.as_ref().map_or(Motion::IDENTITY, |m| m.value_at(t))
    }

    /// Window placement at time `t`, tracking included.
    pub fn shape_at(&self, t: Time) -> WindowShape {
        self.motion_at(t).shape(&self.shape.value_at(t))
    }

    /// The envelopes shifted by `dt` (trimmed event start).
    pub fn shifted(&self, dt: Time) -> Window {
        Window { shape: self.shape.shifted(dt), path: resting(self.path.shifted(dt)), track: self.track.as_ref().map(|m| m.shifted(dt)), ..self.clone() }
    }

    /// The envelopes stretched in time by `factor`, around 0 (a clip stretched: its windows stay on
    /// what they surround).
    pub fn stretched(&self, factor: f64) -> Window {
        Window { shape: self.shape.stretched(factor), path: self.path.stretched(factor), track: self.track.as_ref().map(|m| m.stretched(factor)), ..self.clone() }
    }

    /// Its keys at other instants, in the same order ([`Envelope::retimed`]).
    pub fn retimed(&self, at: impl Fn(Time) -> Time) -> Window {
        Window { shape: self.shape.retimed(&at), path: self.path.retimed(&at), track: self.track.as_ref().map(|m| m.retimed(&at)), ..self.clone() }
    }

    /// Cuts at local time `at`.
    pub fn split_at(&self, at: Time) -> (Window, Window) {
        let (sa, sb) = self.shape.split_at(at);
        let (pa, pb) = self.path.split_at(at);
        let (pa, pb) = (resting(pa), resting(pb));
        let (ta, tb) = match &self.track {
            Some(m) => {
                let (a, b) = m.split_at(at);
                (Some(a), Some(b))
            }
            None => (None, None),
        };
        (Window { shape: sa, path: pa, track: ta, ..self.clone() }, Window { shape: sb, path: pb, track: tb, ..self.clone() })
    }

    /// Moves over time (keyframes or tracking).
    pub fn is_animated(&self) -> bool {
        !self.shape.is_constant() || !self.path.is_constant() || self.track.is_some() || self.attach.is_some() || self.object.is_some()
    }
}

/// Window evaluated at an instant.
#[derive(Clone, Debug)]
pub struct WindowOp {
    kind: WindowKind,
    invert: bool,
    join: Join,
    shape: WindowShape,
    sin: f32,
    cos: f32,
    /// The free shape as a polygon, in the local frame (centered, not rotated).
    local: Vec<[f32; 2]>,
    /// The outline of an object.
    figure: Option<Arc<Figure>>,
    /// From the frame to its own place, when it is on a surface.
    back: Option<Back>,
}

/// The way back of a perspective: the numbers of the [`Warp`], and how much larger what it makes is where its depth is 1.
#[derive(Clone, Copy, Debug)]
struct Back {
    by: [f32; 9],
    size: f32,
}

impl Back {
    const NONE: Back = Back { by: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0], size: 1.0 };

    /// `None`: nothing is seen of it.
    fn of(warp: &Warp) -> Back {
        // What is behind the eye everywhere.
        const NOWHERE: Back = Back { by: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0], size: 0.0 };
        let Some(Warp(m)) = warp.inverse() else { return NOWHERE };
        let [a, b, c, d, e, f, g, h, i] = m;
        let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
        Back { by: m.map(|v| v as f32), size: det.abs().sqrt() as f32 }
    }

    /// The place it is at in the window's own picture, and how large a length of the frame is there. `None`: behind
    /// the eye.
    fn apply(&self, u: f32, v: f32) -> Option<([f32; 2], f32)> {
        let m = &self.by;
        let w = m[6] * u + m[7] * v + m[8];
        (w > NEAREST).then(|| ([(m[0] * u + m[1] * v + m[2]) / w, (m[3] * u + m[4] * v + m[5]) / w], self.size / (w * w.sqrt())))
    }
}

/// Closer to the eye than this, a place of a surface is not seen any more (1: its middle).
const NEAREST: f32 = 1e-4;

/// How far from its edge what is behind the eye is.
const BEHIND: f32 = 1e3;

/// Two places closer than this are the same (frame heights).
const SAME: f32 = 0.0005;

/// How close a free shape's polygon stays to its curves (frame heights: half a pixel in 4K).
const CURVE_TOLERANCE: f32 = 1.0 / 4320.0;

impl WindowOp {
    pub fn new(w: &Window, t: Time) -> WindowOp {
        WindowOp::placed(w, w.shape_at(t), t)
    }

    /// The window placed at `shape`, its path as it is at time `t`.
    pub fn placed(w: &Window, shape: WindowShape, t: Time) -> WindowOp {
        let (sin, cos) = shape.angle.to_radians().sin_cos();
        let back = w.warp.as_ref().map(Back::of);
        let local = if w.kind == WindowKind::Polygon {
            // Half a pixel of the frame, not of the surface.
            let near = back.as_ref().map_or(1.0, |b| b.size.clamp(0.05, 1.0));
            Path::new(w.path.value_at(t).points.iter().map(|p| p.scaled(shape.width, shape.height)).collect()).flatten(CURVE_TOLERANCE * near)
        } else {
            Vec::new()
        };
        WindowOp { kind: w.kind, invert: w.invert, join: w.join, shape, sin, cos, local, figure: w.figure.clone(), back }
    }

    pub fn kind(&self) -> WindowKind {
        self.kind
    }

    pub fn shape(&self) -> &WindowShape {
        &self.shape
    }

    /// How far the window reaches from its center, its growth and softness left out.
    pub fn reach(&self) -> f32 {
        self.local.iter().map(|p| p[0].hypot(p[1])).fold(0.5 * self.shape.width.hypot(self.shape.height), f32::max)
    }

    /// Signed distance to the edge, its growth included (negative inside), in image heights: on a surface, in
    /// those of its own picture.
    pub fn distance(&self, u: f32, v: f32) -> f32 {
        self.measure(u, v).0
    }

    /// The same, and how large a length of the frame is there.
    fn measure(&self, u: f32, v: f32) -> (f32, f32) {
        let ([u, v], k) = match &self.back {
            None => ([u, v], 1.0),
            Some(back) => match back.apply(u, v) {
                Some(there) => there,
                None => return (BEHIND, 1.0),
            },
        };
        (self.to_shape(u, v) - self.shape.grow, k)
    }

    fn to_shape(&self, u: f32, v: f32) -> f32 {
        let (dx, dy) = (u - self.shape.x, v - self.shape.y);
        // Inverse rotation: the window's frame of reference.
        let lx = dx * self.cos + dy * self.sin;
        let ly = -dx * self.sin + dy * self.cos;
        let (a, b) = ((self.shape.width * 0.5).max(1e-4), (self.shape.height * 0.5).max(1e-4));
        match self.kind {
            WindowKind::Gradient => lx,
            WindowKind::Rectangle => {
                let (qx, qy) = (lx.abs() - a, ly.abs() - b);
                (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0)
            }
            WindowKind::Ellipse => {
                let r = ((lx / a).powi(2) + (ly / b).powi(2)).sqrt();
                if r < 1e-6 {
                    return -a.min(b);
                }
                let grad = ((lx / (a * a)).powi(2) + (ly / (b * b)).powi(2)).sqrt() / r;
                (r - 1.0) / grad.max(1e-6)
            }
            WindowKind::Polygon => polygon_distance(&self.local, [lx, ly]),
            WindowKind::Cutout => {
                let Some(f) = &self.figure else { return 1.0 };
                let (width, height) = self.whole();
                let d = f.distance(lx / width * f.aspect(), ly / height) * height;
                // Nothing of it out of its picture.
                let out = (lx.abs() - width.abs() * 0.5).max(0.0).hypot((ly.abs() - height * 0.5).max(0.0));
                if out > 0.0 { d.max(out) } else { d }
            }
        }
    }

    /// The width of the picture an outline is in, below 0 when it is mirrored, and its height.
    fn whole(&self) -> (f32, f32) {
        (self.shape.width.abs().max(1e-4).copysign(self.shape.width), self.shape.height.max(1e-4))
    }

    /// Weight (0..1) at point (u, v); `pixel`: size of a pixel (minimum softness).
    pub fn weight(&self, u: f32, v: f32, pixel: f32) -> f32 {
        let (distance, k) = self.measure(u, v);
        self.weight_at(distance, pixel * k)
    }

    /// Weight at a `distance` from the edge.
    fn weight_at(&self, distance: f32, pixel: f32) -> f32 {
        let soft = self.shape.soft.max(pixel);
        let m = 1.0 - smoothstep(-soft * 0.5, soft * 0.5, distance);
        if self.invert { 1.0 - m } else { m }
    }

    /// The weights of rows `y0` and following of a `w` × `h` frame, joined to those in `out`. The
    /// distance to a shape is measured once per block, then per pixel only in the blocks its
    /// edge crosses.
    fn join_rows(&self, w: usize, h: usize, y0: usize, out: &mut [f32]) {
        let pixel = 1.0 / h as f32;
        let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
        let rows = out.len() / w;
        // That of an ellipse is an estimate, good near its edge only.
        let sure = self.kind != WindowKind::Ellipse;
        for by in (0..rows).step_by(BLOCK) {
            let bh = BLOCK.min(rows - by);
            for bx in (0..w).step_by(BLOCK) {
                let bw = BLOCK.min(w - bx);
                // That to an outline is a little less, or more, than it should be.
                let loose = if self.kind == WindowKind::Cutout { 1.2 } else { 1.0 };
                let flat = sure.then(|| {
                    let at = |x: f32, y: f32| [(bx as f32 + bw as f32 * x - hw) * pixel, ((y0 + by) as f32 + bh as f32 * y - hh) * pixel];
                    let [cx, cy] = at(0.5, 0.5);
                    let (r, pixel) = match &self.back {
                        None => ((bw as f32).hypot(bh as f32) * 0.5 * pixel, pixel),
                        // In its own picture, the block is that of its four corners.
                        Some(back) => {
                            let (c, _) = back.apply(cx, cy)?;
                            let corners = [at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)].map(|[x, y]| back.apply(x, y));
                            let (mut r, mut k) = (0f32, 0f32);
                            for corner in corners {
                                let (p, size) = corner?;
                                (r, k) = (r.max((p[0] - c[0]).hypot(p[1] - c[1])), k.max(size));
                            }
                            (r * 1.001, pixel * k)
                        }
                    };
                    let d = self.distance(cx, cy);
                    (d.abs() > self.shape.soft.max(pixel) * 0.5 + r * loose).then(|| self.weight_at(d, pixel))
                });
                for y in by..by + bh {
                    let v = ((y0 + y) as f32 + 0.5 - hh) * pixel;
                    for x in bx..bx + bw {
                        let m = flat.flatten().unwrap_or_else(|| self.weight((x as f32 + 0.5 - hw) * pixel, v, pixel));
                        let o = &mut out[y * w + x];
                        *o = self.join.with(*o, m);
                    }
                }
            }
        }
    }
}

/// Side of the blocks of [`WindowOp::join_rows`], in pixels.
const BLOCK: usize = 16;

/// Floats per window in [`MaskOp::pack`], before its polygon's vertices.
pub const WINDOW_HEADER: usize = 22;

/// The area of a video effect (or of a correction layer) at an instant: the enabled windows of its
/// mask, joined in order. The effect's result shows inside, the picture it received outside.
#[derive(Clone, Debug)]
pub struct MaskOp {
    windows: Vec<WindowOp>,
}

impl MaskOp {
    /// `None` without any enabled window: the effect covers the whole frame.
    pub fn new(windows: &[Window], t: Time) -> Option<MaskOp> {
        let windows: Vec<WindowOp> = windows.iter().filter(|w| w.enabled && (w.kind != WindowKind::Cutout || w.figure.is_some())).map(|w| WindowOp::new(w, t)).collect();
        (!windows.is_empty()).then_some(MaskOp { windows })
    }

    fn start(&self) -> f32 {
        self.windows.first().map_or(1.0, |w| w.join.start())
    }

    /// Weight (0..1) at point (u, v) of the frame (unit: its height, from its center);
    /// `pixel`: size of a pixel.
    pub fn weight(&self, u: f32, v: f32, pixel: f32) -> f32 {
        self.windows.iter().fold(self.start(), |acc, w| w.join.with(acc, w.weight(u, v, pixel)))
    }

    /// The weights of a `w` × `h` frame's rows, from row `y0` on, as many as `out` holds: the same
    /// as [`weight`](Self::weight) at each pixel, faster.
    pub fn fill_rows(&self, w: usize, h: usize, y0: usize, out: &mut [f32]) {
        out.fill(self.start());
        for win in &self.windows {
            win.join_rows(w, h, y0, out);
        }
    }

    /// The windows as floats, for the graphics card: per window `kind, invert, x, y, half width,
    /// half height, sin, cos, soft, vertices, join, grow`, the way back from the surface it is on (nine numbers and a
    /// size), then the polygon's vertices (local frame), or how far each point of a grid is from the outline (as many
    /// as two per vertex).
    pub fn pack(&self) -> Vec<f32> {
        let mut out = Vec::new();
        for w in &self.windows {
            let kind = match w.kind {
                WindowKind::Ellipse => 0.0,
                WindowKind::Rectangle => 1.0,
                WindowKind::Polygon => 2.0,
                WindowKind::Gradient => 3.0,
                WindowKind::Cutout => 4.0,
            };
            let s = &w.shape;
            let figure = w.figure.as_ref().filter(|_| w.kind == WindowKind::Cutout);
            let n = if figure.is_some() { SIDE * SIDE / 2 } else { w.local.len() };
            let (a, b) = if figure.is_some() { let (w, h) = w.whole(); (w * 0.5, h * 0.5) } else { ((s.width * 0.5).max(1e-4), (s.height * 0.5).max(1e-4)) };
            out.extend([kind, if w.invert { 1.0 } else { 0.0 }, s.x, s.y, a, b, w.sin, w.cos, s.soft, n as f32, w.join as u32 as f32, s.grow]);
            let back = w.back.unwrap_or(Back::NONE);
            out.extend(back.by);
            out.push(back.size);
            match figure {
                Some(f) => out.extend(f.grid()),
                None => out.extend(w.local.iter().flatten()),
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }
}

/// Signed distance from a point to a polygon (negative inside).
pub fn polygon_distance(poly: &[[f32; 2]], p: [f32; 2]) -> f32 {
    let n = poly.len();
    if n < 3 {
        return 1.0;
    }
    let sub = |a: [f32; 2], b: [f32; 2]| [a[0] - b[0], a[1] - b[1]];
    let dot = |a: [f32; 2], b: [f32; 2]| a[0] * b[0] + a[1] * b[1];
    let mut d = dot(sub(p, poly[0]), sub(p, poly[0]));
    let mut sign = 1.0;
    let mut j = n - 1;
    for i in 0..n {
        let (vi, vj) = (poly[i], poly[j]);
        let e = sub(vj, vi);
        let w = sub(p, vi);
        let k = (dot(w, e) / dot(e, e).max(1e-12)).clamp(0.0, 1.0);
        let b = [w[0] - e[0] * k, w[1] - e[1] * k];
        d = d.min(dot(b, b));
        let c = [p[1] >= vi[1], p[1] < vj[1], e[0] * w[1] > e[1] * w[0]];
        if c.iter().all(|x| *x) || c.iter().all(|x| !*x) {
            sign = -sign;
        }
        j = i;
    }
    sign * d.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polygon_distance_is_signed() {
        let square = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        assert!((polygon_distance(&square, [0.0, 0.0]) + 1.0).abs() < 1e-6);
        assert!((polygon_distance(&square, [3.0, 0.0]) - 2.0).abs() < 1e-6);
    }

    fn window(kind: WindowKind, shape: [f32; 6]) -> Window {
        let [x, y, width, height, angle, soft] = shape;
        Window { shape: Envelope::constant(WindowShape { x, y, width, height, angle, soft, grow: 0.0 }), ..Window::new(kind) }
    }

    /// An object of a picture 1.5 times as wide as it is tall: a disc low on its left. The picture is
    /// `width` wide at `at`.
    fn outlined(at: [f32; 2], width: f32, angle: f32) -> Window {
        let values: Vec<f32> = (0..SIDE * SIDE).map(|i| {
            let place = |k: usize| (k as f32 + 0.5) / SIDE as f32 - 0.5;
            0.2 - (place(i % SIDE) * 1.5 + 0.4).hypot(place(i / SIDE) - 0.2)
        }).collect();
        let figure = Figure::of(&crate::outline::Outline::of(&values), 1.5);
        let mut w = Window::around(Object::default());
        w.shape = Envelope::constant(WindowShape { soft: 0.02, ..w.shape.value_at(Time::ZERO) });
        w.outlined(Arc::new(figure), WindowShape { x: at[0], y: at[1], width, height: width.abs() / 1.5, angle, ..WindowShape::default() })
    }

    #[test]
    fn an_object_is_where_its_picture_is() {
        let at = |w: &Window, u: f32, v: f32| MaskOp::new(std::slice::from_ref(w), Time::ZERO).unwrap().weight(u, v, 0.001);
        let plain = outlined([0.0, 0.0], 1.5, 0.0);
        assert_eq!([at(&plain, -0.4, 0.2), at(&plain, 0.4, 0.2), at(&plain, -0.4, -0.2)], [1.0, 0.0, 0.0]);
        assert!((at(&plain, -0.4, 0.0) - 0.5).abs() < 0.1, "its edge");
        // In a mirror, half as large and elsewhere.
        let other = outlined([0.1, -0.1], -0.75, 0.0);
        assert_eq!([at(&other, 0.3, 0.0), at(&other, -0.1, 0.0)], [1.0, 0.0]);
        assert_eq!(at(&outlined([0.0, 0.0], 1.5, 90.0), -0.2, -0.4), 1.0, "turned");
        // Its softness and its growth go with its size; nothing of it leaves its picture.
        let soft = |w: &Window| w.shape_at(Time::ZERO).soft;
        assert!((soft(&other) - 0.5 * soft(&plain)).abs() < 1e-6);
        let mut grown = plain.clone();
        grown.shape = Envelope::constant(WindowShape { grow: 0.3, ..plain.shape_at(Time::ZERO) });
        assert_eq!([at(&grown, 0.0, 0.2), at(&grown, -0.74, 0.45), at(&grown, -0.4, 0.99)], [1.0, 1.0, 0.0]);
        // Without its outline, it is not there.
        assert!(MaskOp::new(&[Window { figure: None, ..plain.clone() }], Time::ZERO).is_none());
        let (file, op) = (serde_json::to_value(&plain).unwrap(), MaskOp::new(&[plain], Time::ZERO).unwrap());
        assert_eq!((op.pack().len(), file.get("figure"), &file["object"]["cutout"]), (WINDOW_HEADER + SIDE * SIDE, None, &serde_json::json!(0)));
    }

    #[test]
    fn a_frame_of_weights_is_that_of_each_pixel() {
        let star = &crate::path::READY_SHAPES[3];
        let placed = window(WindowKind::Polygon, [0.2, -0.1, 0.8, 0.7, 20.0, 0.05]).shape;
        let mut grown = Window { shape: placed.clone(), ..Window::ready(star, 0.7) };
        grown.shape = Envelope::constant(WindowShape { grow: 0.04, ..placed.value_at(Time::ZERO) });
        let cases = [
            vec![window(WindowKind::Ellipse, [0.1, 0.0, 0.5, 0.6, 10.0, 0.1])],
            vec![Window { shape: placed, ..Window::ready(star, 0.7) }],
            vec![grown, Window { join: Join::Subtract, ..window(WindowKind::Rectangle, [0.0, 0.0, 0.4, 0.3, 15.0, 0.02]) }],
            vec![Window { join: Join::Subtract, ..Window::ready(star, 0.5) }, Window { join: Join::Intersect, ..Window::new(WindowKind::Gradient) }],
            vec![Window { invert: true, ..Window::ready(star, 0.9) }],
            vec![outlined([0.0, 0.0], 1.5, 0.0)],
            vec![Window { join: Join::Subtract, ..outlined([0.1, 0.05], -1.2, 25.0) }, Window { join: Join::Intersect, ..Window::new(WindowKind::Gradient) }],
        ];
        // On a surface, seen from the side; and the same so close that some of it is behind the eye.
        let side = Warp([0.9, 0.1, 0.05, -0.1, 1.1, -0.02, 0.5, 0.15, 1.0]);
        let close = Warp([0.9, 0.0, 0.2, -0.1, 1.1, 0.0, 1.9, 0.3, 1.0]);
        let laid = [side, close].into_iter().flat_map(|warp| cases.iter().map(move |all| all.iter().map(|w| Window { warp: Some(warp), ..w.clone() }).collect::<Vec<_>>())).collect::<Vec<_>>();
        let cases: Vec<Vec<Window>> = cases.iter().cloned().chain(laid).collect();
        let (w, h) = (150usize, 83usize);
        let pixel = 1.0 / h as f32;
        for (k, windows) in cases.iter().enumerate() {
            let op = MaskOp::new(windows, Time::ZERO).unwrap();
            let mut all = vec![0.0; w * h];
            // In two pieces, as threads share a frame.
            let (top, rest) = all.split_at_mut(w * 32);
            op.fill_rows(w, h, 0, top);
            op.fill_rows(w, h, 32, rest);
            for (i, got) in all.iter().enumerate() {
                let (u, v) = (((i % w) as f32 + 0.5 - w as f32 * 0.5) * pixel, ((i / w) as f32 + 0.5 - h as f32 * 0.5) * pixel);
                assert_eq!(*got, op.weight(u, v, pixel), "case {k}, pixel {i}");
            }
            assert!(all.iter().any(|m| *m > 0.99) && all.iter().any(|m| *m < 0.01), "case {k}");
        }
    }

    #[test]
    fn a_window_on_a_surface_is_seen_in_perspective() {
        let warp = Warp([0.8, 0.1, 0.1, -0.05, 1.2, -0.03, 0.6, -0.2, 1.0]);
        let star = Window { shape: window(WindowKind::Polygon, [0.1, 0.05, 0.6, 0.6, 15.0, 0.0]).shape, ..Window::ready(&crate::path::READY_SHAPES[3], 0.7) };
        let round = Window { path: Envelope::constant(Path::new(vec![PathPoint::smooth([0.0, -0.5], [0.3, 0.0]), PathPoint::corner([0.5, 0.4]), PathPoint::smooth([-0.3, 0.3], [-0.2, -0.3])])), ..star.clone() };
        let flat = [window(WindowKind::Rectangle, [0.1, 0.0, 0.5, 0.6, 20.0, 0.0]), window(WindowKind::Ellipse, [-0.1, 0.1, 0.7, 0.4, -30.0, 0.0]), star, round];
        let fill = |w: &Window| {
            let mut out = vec![0f32; 320 * 240];
            MaskOp::new(std::slice::from_ref(w), Time::ZERO).unwrap().fill_rows(320, 240, 0, &mut out);
            out
        };
        for (k, own) in flat.iter().enumerate() {
            let on = Window { warp: Some(warp), ..own.clone() };
            // What is at a place of the window is where the surface brings it.
            for p in [[0.1, 0.05], [0.2, 0.0], [-0.1, 0.1], [0.35, 0.3], [-0.5, 0.4]] {
                let q = warp.apply(p).unwrap();
                let at = |w: &Window, p: [f64; 2]| WindowOp::new(w, Time::ZERO).distance(p[0] as f32, p[1] as f32);
                assert!((at(&on, q) - at(own, p)).abs() < 1e-5, "{k}");
            }
            // By itself, it is the same, with points of its own.
            let (seen, by_itself) = (fill(&on), fill(&own.warped(&warp)));
            let apart = seen.iter().zip(&by_itself).map(|(a, b)| (a - b).abs()).sum::<f32>();
            let edge = seen.iter().filter(|m| (0.01..0.99).contains(*m)).count() as f32;
            assert!(own.warped(&warp).kind == WindowKind::Polygon && apart < 0.12 * edge && edge > 100.0, "{k}: {apart} of {edge}");
        }
        // Its edge stays a pixel wide where the surface is far, and its softness is that of the surface.
        let soft = |w: &Window| fill(w).iter().filter(|m| (0.01..0.99).contains(*m)).count();
        let small = Warp([0.1013, 0.0, 0.001, 0.0, 0.1013, 0.001, 0.0, 0.0, 1.0]);
        let wide = window(WindowKind::Rectangle, [0.0, 0.0, 1.0, 1.0, 0.0, 0.0]);
        assert!((60..240).contains(&soft(&Window { warp: Some(small), ..wide.clone() })), "{}", soft(&Window { warp: Some(small), ..wide }));
        // Only moved, turned and larger, it keeps its settings, and its keyframes.
        let turn = Warp([0.0, -2.0, 0.1, 2.0, 0.0, 0.2, 0.0, 0.0, 1.0]);
        let mut moving = flat[0].clone();
        moving.shape = Envelope::from_keys([0.0, 1.0].map(|t| Keyframe::at(t, WindowShape { x: t as f32, ..flat[0].shape_at(Time::ZERO) }, crate::Curve::Smooth)));
        let moved = moving.warped(&turn);
        let s = moved.shape_at(Time::from_seconds(1.0));
        assert!(moved.kind == WindowKind::Rectangle && moved.shape.keys()[0].curve == crate::Curve::Smooth, "{moved:?}");
        assert!([(s.x, 0.1), (s.y, 2.2), (s.width, 1.0), (s.height, 1.2), (s.angle, 110.0)].iter().all(|(a, b)| (a - b).abs() < 1e-4), "{s:?}");
        let keyed = moving.warped(&warp);
        assert!(keyed.kind == WindowKind::Polygon && keyed.path.keys().len() == 2 && keyed.path.keys()[0].curve == crate::Curve::Smooth);
        // Nothing of a surface seen from its edge.
        let edge = Warp([0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        assert!(fill(&Window { warp: Some(edge), ..flat[0].clone() }).iter().all(|m| *m == 0.0));
    }

    #[test]
    fn windows_are_added_subtracted_and_intersected() {
        let left = window(WindowKind::Rectangle, [-0.2, 0.0, 0.6, 0.6, 0.0, 0.0]);
        let right = |join| Window { join, ..window(WindowKind::Rectangle, [0.2, 0.0, 0.6, 0.6, 0.0, 0.0]) };
        let at = |windows: &[Window], u: f32| MaskOp::new(windows, Time::ZERO).unwrap().weight(u, 0.0, 0.001);
        // Only the left one, both, only the right one, none.
        for (join, want) in [(Join::Add, [1.0, 1.0, 1.0, 0.0]), (Join::Subtract, [1.0, 0.0, 0.0, 0.0]), (Join::Intersect, [0.0, 1.0, 0.0, 0.0])] {
            let windows = [left.clone(), right(join)];
            assert_eq!([-0.4, 0.0, 0.4, 0.7].map(|u| at(&windows, u)), want, "{join:?}");
        }
        // Alone, a subtracted window leaves the rest of the frame.
        assert_eq!([at(&[right(Join::Subtract)], 0.2), at(&[right(Join::Subtract)], 0.8)], [0.0, 1.0]);
    }

    #[test]
    fn a_growing_edge_keeps_the_shape() {
        let base = window(WindowKind::Rectangle, [0.0, 0.0, 0.4, 0.4, 0.0, 0.0]);
        let grown = |grow| Window { shape: Envelope::constant(WindowShape { grow, ..base.shape.value_at(Time::ZERO) }), ..base.clone() };
        let at = |w: &Window, u: f32| WindowOp::new(w, Time::ZERO).weight(u, 0.0, 0.001);
        assert_eq!([at(&base, 0.25), at(&grown(0.1), 0.25), at(&grown(0.1), 0.35)], [0.0, 1.0, 0.0]);
        assert_eq!([at(&base, 0.15), at(&grown(-0.1), 0.15), at(&grown(-0.1), 0.05)], [1.0, 0.0, 1.0]);
    }

    #[test]
    fn a_drawn_path_is_kept_and_animated() {
        let path = Path::corners([[0.1, -0.2], [0.5, -0.2], [0.5, 0.2], [0.1, 0.2]]);
        let mut w = Window::drawn(&path, 0.0).unwrap();
        let s = w.shape.value_at(Time::ZERO);
        assert!((s.x - 0.3).abs() < 1e-6 && (s.width - 0.4).abs() < 1e-6);
        let at = |w: &Window, t: f64, u: f32| WindowOp::new(w, Time::from_seconds(t)).weight(u, 0.0, 0.001);
        assert_eq!([at(&w, 0.0, 0.3), at(&w, 0.0, 0.05), at(&w, 0.0, 0.55)], [1.0, 0.0, 0.0]);
        // Written as before: a list of corners.
        let still = serde_json::to_value(&w).unwrap();
        assert!(still["points"][0].as_array().is_some_and(|p| p.len() == 2 && p[0].is_number()), "{still}");
        // Its right side moves over two seconds.
        let mut end = w.path.value_at(Time::ZERO);
        end.points[1].at[0] = 1.5;
        end.points[2].at[0] = 1.5;
        end.smooth_out(0);
        w.path = Envelope::from_keys([Keyframe::at(0.0, w.path.value_at(Time::ZERO), crate::Curve::Linear), Keyframe::at(2.0, end, crate::Curve::Linear)]);
        assert!(w.is_animated());
        assert_eq!([at(&w, 0.0, 0.6), at(&w, 2.0, 0.6)], [0.0, 1.0]);
        let back: Window = serde_json::from_value(serde_json::to_value(&w).unwrap()).unwrap();
        assert_eq!(back, w);
        // A point added is added at every keyframe.
        w.edit_path(|p| {
            p.insert_on(1, 0.5);
        });
        assert!(w.path.keys().iter().all(|k| k.value.len() == 5));
        assert_eq!([at(&w, 0.0, 0.3), at(&w, 0.0, 0.6), at(&w, 2.0, 0.6)], [1.0, 0.0, 1.0]);
        // Cut in two, the second half goes on from the middle.
        let (a, b) = w.split_at(Time::from_seconds(1.0));
        assert_eq!(a.path.value_at(Time::from_seconds(0.5)), w.path.value_at(Time::from_seconds(0.5)));
        assert_eq!(b.path.value_at(Time::ZERO), w.path.value_at(Time::from_seconds(1.0)));
        // A path with a single keyframe keeps it, one that does not move has none: in a file too.
        let read = |w: &Window| -> Window { serde_json::from_value(serde_json::to_value(w).unwrap()).unwrap() };
        let still = Window { path: Envelope::constant(w.path.value_at(Time::ZERO)), ..w.clone() };
        let keyed = Window { path: still.path.clone().animated(), ..w.clone() };
        for w in [&still, &keyed] {
            let (a, b) = w.split_at(Time::from_seconds(0.7));
            for part in [w.shifted(Time::from_seconds(-3.0)), a, b] {
                assert!(read(&part) == part && part.path.is_animated() == w.path.is_animated());
            }
        }
        // A window of an old file.
        let old: Window = serde_json::from_str(r#"{"kind":"polygon","enabled":true,"invert":false,"shape":[{"time":0,"value":{"x":0,"y":0,"width":1,"height":1,"angle":0,"soft":0},"curve":"linear"}],"points":[[-0.5,-0.5],[0.5,-0.5],[0.5,0.5]]}"#).unwrap();
        assert_eq!((old.path.value_at(Time::ZERO).len(), old.join), (3, Join::Add));
    }
}
