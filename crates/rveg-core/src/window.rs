//! Windows: soft shapes (ellipse, rectangle, polygon, gradient) placed on a frame, animatable and
//! carried by a tracked [`Motion`]. They limit a correction layer of a color grade, and the area
//! of a video effect (its mask, [`crate::PluginRef::mask`]). Unit: the frame height, from its
//! center, y pointing down, so a reduced preview gives the same mask as the export.

use serde::{Deserialize, Serialize};

use crate::i18n::{n_, tr};
use crate::{Envelope, Lerp, Time};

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
        Motion { x: l(a.x, b.x), y: l(a.y, b.y), scale: l(a.scale, b.scale), angle: l(a.angle, b.angle) }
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
        WindowShape { x: c[0], y: c[1], width: s.width * self.scale, height: s.height * self.scale, angle: s.angle + self.angle, soft: s.soft * self.scale }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Ellipse,
    Rectangle,
    Polygon,
    Gradient,
}

impl WindowKind {
    pub const ALL: [WindowKind; 4] = [WindowKind::Ellipse, WindowKind::Rectangle, WindowKind::Polygon, WindowKind::Gradient];

    pub fn label(self) -> &'static str {
        tr(match self {
            WindowKind::Ellipse => n_("Ellipse"),
            WindowKind::Rectangle => n_("Rectangle"),
            WindowKind::Polygon => n_("Polygon"),
            WindowKind::Gradient => n_("Gradient"),
        })
    }
}

/// Placement of a window (animatable). Unit: the image height; origin: its center, y pointing
/// down. For a gradient, `angle` is the direction toward which the correction fades out.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowShape {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Degrees, clockwise.
    pub angle: f32,
    /// Width of the soft transition.
    pub soft: f32,
}

impl Lerp for WindowShape {
    fn lerp(a: WindowShape, b: WindowShape, t: f64) -> WindowShape {
        let t = t as f32;
        let l = |x: f32, y: f32| x + (y - x) * t;
        WindowShape { x: l(a.x, b.x), y: l(a.y, b.y), width: l(a.width, b.width), height: l(a.height, b.height), angle: l(a.angle, b.angle), soft: l(a.soft, b.soft) }
    }
}

/// Soft window: the correction applies only inside (or outside).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub kind: WindowKind,
    pub enabled: bool,
    pub invert: bool,
    pub shape: Envelope<WindowShape>,
    /// Polygon: vertices in the window's frame of reference (−0.5..0.5 across its width and
    /// height), so they follow its placement, size and rotation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f32; 2]>,
    /// Motion tracking ([`crate::tracking`] module): the movement of what the window surrounds, one
    /// key per tracked frame. It is added to its placement, which stays adjustable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<Envelope<Motion>>,
}

impl Default for Window {
    fn default() -> Window {
        Window::new(WindowKind::Ellipse)
    }
}

impl Window {
    pub fn new(kind: WindowKind) -> Window {
        let shape = |width, height, angle, soft| Envelope::constant(WindowShape { x: 0.0, y: 0.0, width, height, angle, soft });
        let (shape, points) = match kind {
            WindowKind::Ellipse => (shape(0.55, 0.7, 0.0, 0.12), Vec::new()),
            WindowKind::Rectangle => (shape(0.7, 0.5, 0.0, 0.05), Vec::new()),
            WindowKind::Polygon => {
                let pts = (0..5).map(|k| (k as f32 / 5.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2).sin_cos()).map(|(s, c)| [c * 0.5, s * 0.5]).collect();
                (shape(0.6, 0.6, 0.0, 0.04), pts)
            }
            // Correction at the top of the image, fading toward the bottom (a sky).
            WindowKind::Gradient => (shape(0.6, 0.6, 90.0, 0.5), Vec::new()),
        };
        Window { kind, enabled: true, invert: false, shape, points, track: None }
    }

    /// Tracked motion at time `t` (the identity without tracking).
    pub fn motion_at(&self, t: Time) -> Motion {
        self.track.as_ref().map_or(Motion::IDENTITY, |m| m.value_at(t))
    }

    /// Window placement at time `t`, tracking included.
    pub fn shape_at(&self, t: Time) -> WindowShape {
        self.motion_at(t).shape(&self.shape.value_at(t))
    }

    /// Signed distance to the edge of the window placed at `s` (negative inside), in image heights,
    /// ignoring inversion.
    pub fn distance(&self, s: &WindowShape, u: f32, v: f32) -> f32 {
        WindowOp::with_shape(self, *s).distance(u, v)
    }

    /// The envelopes shifted by `dt` (trimmed event start).
    pub fn shifted(&self, dt: Time) -> Window {
        Window { shape: self.shape.shifted(dt), track: self.track.as_ref().map(|m| m.shifted(dt)), ..self.clone() }
    }

    /// Cuts at local time `at`.
    pub fn split_at(&self, at: Time) -> (Window, Window) {
        let (sa, sb) = self.shape.split_at(at);
        let (ta, tb) = match &self.track {
            Some(m) => {
                let (a, b) = m.split_at(at);
                (Some(a), Some(b))
            }
            None => (None, None),
        };
        (Window { shape: sa, track: ta, ..self.clone() }, Window { shape: sb, track: tb, ..self.clone() })
    }

    /// Moves over time (keyframes or tracking).
    pub fn is_animated(&self) -> bool {
        !self.shape.is_constant() || self.track.is_some()
    }

    /// Polygon vertices in the image's frame of reference (unit: height), for a given placement.
    pub fn polygon(&self, s: &WindowShape) -> Vec<[f32; 2]> {
        let (sin, cos) = s.angle.to_radians().sin_cos();
        self.points
            .iter()
            .map(|p| {
                let (lx, ly) = (p[0] * s.width, p[1] * s.height);
                [s.x + lx * cos - ly * sin, s.y + lx * sin + ly * cos]
            })
            .collect()
    }
}

/// Window evaluated at an instant.
#[derive(Clone, Debug)]
pub struct WindowOp {
    kind: WindowKind,
    invert: bool,
    shape: WindowShape,
    sin: f32,
    cos: f32,
    /// Polygon, in the local frame (centered, not rotated).
    local: Vec<[f32; 2]>,
}

impl WindowOp {
    pub fn new(w: &Window, t: Time) -> WindowOp {
        WindowOp::with_shape(w, w.shape_at(t))
    }

    pub fn with_shape(w: &Window, shape: WindowShape) -> WindowOp {
        let (sin, cos) = shape.angle.to_radians().sin_cos();
        let local = w.points.iter().map(|p| [p[0] * shape.width, p[1] * shape.height]).collect();
        WindowOp { kind: w.kind, invert: w.invert, shape, sin, cos, local }
    }

    /// Signed distance to the edge (negative inside), in image heights.
    pub fn distance(&self, u: f32, v: f32) -> f32 {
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
        }
    }

    /// Weight (0..1) at point (u, v); `pixel`: size of a pixel (minimum softness).
    pub fn weight(&self, u: f32, v: f32, pixel: f32) -> f32 {
        let soft = self.shape.soft.max(pixel);
        let m = 1.0 - smoothstep(-soft * 0.5, soft * 0.5, self.distance(u, v));
        if self.invert { 1.0 - m } else { m }
    }
}

/// Floats per window in [`MaskOp::pack`], before its polygon's vertices.
pub const WINDOW_HEADER: usize = 10;

/// The area of a video effect at an instant: the enabled windows of its mask, which add up. The
/// effect's result shows inside, the picture it received outside.
#[derive(Clone, Debug)]
pub struct MaskOp {
    windows: Vec<WindowOp>,
}

impl MaskOp {
    /// `None` without any enabled window: the effect covers the whole frame.
    pub fn new(windows: &[Window], t: Time) -> Option<MaskOp> {
        let windows: Vec<WindowOp> = windows.iter().filter(|w| w.enabled).map(|w| WindowOp::new(w, t)).collect();
        (!windows.is_empty()).then_some(MaskOp { windows })
    }

    /// Weight (0..1) at point (u, v) of the frame (unit: its height, from its center);
    /// `pixel`: size of a pixel.
    pub fn weight(&self, u: f32, v: f32, pixel: f32) -> f32 {
        self.windows.iter().fold(0.0f32, |acc, w| acc.max(w.weight(u, v, pixel)))
    }

    /// The windows as floats, for the graphics card: per window `kind, invert, x, y, half width,
    /// half height, sin, cos, soft, vertices`, then the polygon's vertices (local frame).
    pub fn pack(&self) -> Vec<f32> {
        let mut out = Vec::new();
        for w in &self.windows {
            let kind = match w.kind {
                WindowKind::Ellipse => 0.0,
                WindowKind::Rectangle => 1.0,
                WindowKind::Polygon => 2.0,
                WindowKind::Gradient => 3.0,
            };
            let s = &w.shape;
            let n = if w.kind == WindowKind::Polygon { w.local.len() } else { 0 };
            out.extend([kind, if w.invert { 1.0 } else { 0.0 }, s.x, s.y, (s.width * 0.5).max(1e-4), (s.height * 0.5).max(1e-4), w.sin, w.cos, s.soft, n as f32]);
            if n > 0 {
                out.extend(w.local.iter().flatten());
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
}
