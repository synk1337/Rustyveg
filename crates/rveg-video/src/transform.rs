//! Transform and duplicate: the picture turned in 3D, pinned by its corners, repeated on a wall
//! of screens or in tiles, rolled into a little planet, magnified under a loupe, flipped. What
//! Premiere Pro (Basic 3D, Corner Pin, Replicate, Horizontal Flip), After Effects (Motion Tile,
//! Polar Coordinates), DaVinci Resolve (Video Collage) and CapCut (split screens, magnifier)
//! offer.
//!
//! The 3D transform and the corner pin are one map, a [`Homography`] from the result to the
//! picture (`fx_homography`): the picture's edges are smoothed over a pixel of the result,
//! measured with the map's derivatives, so they stay clean however the picture is turned. The
//! video wall can show each screen a moment after the one before: an effect of time
//! ([`Temporal::Screens`]) for which the engine plans the clip at those instants, then paints them
//! screen by screen ([`Wall::paint`]).
//!
//! What is shrunk is first blurred in proportion (a 4 × 4 wall, a small card), so that it does
//! not shimmer; the borders between tiles and screens are drawn off the pixel grid (as the
//! halftone's screens), so that no pixel center lies on one and both engines give the same
//! picture.

use std::borrow::Cow;
use std::f64::consts::TAU;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::artistic::OFF_GRID;
use crate::distort::{CENTER_X, CENTER_Y};
use crate::fx::{FxContext, VideoFx, gaussian_blur, plugin};
use crate::gpu::FxKernel;
use crate::time::Temporal;
use crate::transition::par_frame;
use crate::{Frame, Rgba};

const TRANSFORM: &str = n_("Transform");

/// The blur that keeps a picture shrunk by `k` (result pixels per picture pixel) from
/// shimmering: none down to ¾, then growing as it shrinks (at most 6 pixels).
fn shrink_sigma(k: f32) -> f32 {
    if k >= 0.75 || k <= 0.0 { 0.0 } else { (0.45 * (1.0 / k - 1.0)).min(6.0) }
}

/// Below this, no blur.
pub const MIN_SIGMA: f32 = 0.2;

/// The picture blurred by `sigma` before it is shrunk.
pub(crate) fn softened(frame: &Frame, sigma: f32) -> Cow<'_, Frame> {
    if sigma >= MIN_SIGMA { Cow::Owned(gaussian_blur(frame, sigma)) } else { Cow::Borrowed(frame) }
}

/// The kernel `k` after a blur of `sigma` ([`softened`]).
pub(crate) fn with_blur(sigma: f32, k: FxKernel) -> FxKernel {
    if sigma >= MIN_SIGMA { FxKernel::Seq(vec![FxKernel::Blur { sigma }, k]) } else { k }
}

fn map_kernel(entry: &'static str, params: Vec<f32>) -> FxKernel {
    FxKernel::Map { entry, params, table: Vec::new() }
}

fn smooth01(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// `x` − ⌊`x`⌋, as a fraction of a turn: precise however long the clip.
fn turns(x: f64) -> f64 {
    x.rem_euclid(1.0)
}

/// Signed distance to a rectangle of half sizes `hw` × `hh` with corners of radius `r`
/// (negative inside), from (`dx`, `dy`) relative to its center.
fn rounded_box(dx: f32, dy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let (qx, qy) = (dx.abs() - hw + r, dy.abs() - hh + r);
    (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt() + qx.max(qy).min(0.0) - r
}

// ---------------------------------------------------------------------------------------------
// Projective map

/// A projective map from the pixels of the result to the picture (0 to 1 across it):
/// u = (h₀x + h₁y + h₂) / w, v = (h₃x + h₄y + h₅) / w, w = h₆x + h₇y + h₈. Where w ≤ 0, the
/// point is behind the eye: nothing shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography {
    pub h: [f32; 9],
    /// Whether the back of the picture shows (seen through it, mirrored).
    pub back: bool,
}

impl Homography {
    /// Nothing anywhere (a picture seen edge on, a corner pin folded flat).
    const NONE: Homography = Homography { h: [0.0; 9], back: true };

    /// The inverse of `m`, the map of the picture's points (0 to 1 across it) to the result's
    /// pixels.
    pub(crate) fn inverse_of(m: [f64; 9], back: bool) -> Homography {
        match invert(m) {
            Some(h) => Homography { h: h.map(|v| v as f32), back },
            None => Homography::NONE,
        }
    }

    /// The pixel centered at (`x`, `y`) (`fx_homography`).
    pub fn pixel(&self, src: &Frame, x: f32, y: f32) -> Rgba {
        let h = &self.h;
        let w = h[6] * x + h[7] * y + h[8];
        if w <= 1e-8 {
            return Rgba::TRANSPARENT;
        }
        let (u, v) = ((h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w);
        // How fast u and v change from one pixel of the result to the next: the distance to the
        // picture's edges in those pixels.
        let (ux, uy) = ((h[0] - h[6] * u) / w, (h[1] - h[7] * u) / w);
        let (vx, vy) = ((h[3] - h[6] * v) / w, (h[4] - h[7] * v) / w);
        if !self.back && ux * vy - uy * vx < 0.0 {
            return Rgba::TRANSPARENT;
        }
        let du = u.min(1.0 - u) / (ux * ux + uy * uy).sqrt().max(1e-12);
        let dv = v.min(1.0 - v) / (vx * vx + vy * vy).sqrt().max(1e-12);
        let cover = (0.5 + du.min(dv)).clamp(0.0, 1.0);
        if cover <= 0.0 {
            return Rgba::TRANSPARENT;
        }
        src.sample_mirror(u * src.width() as f32, v * src.height() as f32).scale(cover)
    }

    pub fn apply(&self, src: &Frame) -> Frame {
        par_frame(src.width(), src.height(), |x, y| self.pixel(src, x as f32 + 0.5, y as f32 + 0.5))
    }

    fn params(&self) -> Vec<f32> {
        self.h.iter().copied().chain([if self.back { 1.0 } else { 0.0 }]).collect()
    }
}

/// The inverse of a 3 × 3 matrix (rows), if it has one.
fn invert(m: [f64; 9]) -> Option<[f64; 9]> {
    let [a, b, c, d, e, f, g, h, i] = m;
    let (ca, cb, cc) = (e * i - f * h, f * g - d * i, d * h - e * g);
    let det = a * ca + b * cb + c * cc;
    let size = m.iter().fold(0f64, |s, v| s.max(v.abs()));
    if !det.is_finite() || det.abs() <= 1e-12 * size.powi(3) {
        return None;
    }
    let k = 1.0 / det;
    Some([
        ca * k,
        (c * h - b * i) * k,
        (b * f - c * e) * k,
        cb * k,
        (a * i - c * g) * k,
        (c * d - a * f) * k,
        cc * k,
        (b * g - a * h) * k,
        (a * e - b * d) * k,
    ])
}

/// The map of the unit square onto the quadrilateral `q` (the images of its corners (0, 0),
/// (1, 0), (1, 1), (0, 1)), as a projective map (Heckbert).
fn square_to_quad(q: [[f64; 2]; 4]) -> [f64; 9] {
    let [[x0, y0], [x1, y1], [x2, y2], [x3, y3]] = q;
    let (sx, sy) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
    let (dx1, dx2, dy1, dy2) = (x1 - x2, x3 - x2, y1 - y2, y3 - y2);
    let den = dx1 * dy2 - dx2 * dy1;
    let (g, h) = if den.abs() < 1e-12 { (0.0, 0.0) } else { ((sx * dy2 - dx2 * sy) / den, (dx1 * sy - sx * dy1) / den) };
    [x1 - x0 + g * x1, x3 - x0 + h * x3, x0, y1 - y0 + g * y1, y3 - y0 + h * y3, y0, g, h, 1.0]
}

// ---------------------------------------------------------------------------------------------
// 3D transform

const MOTIONS: &[&str] = &[n_("None"), n_("Swing"), n_("Spin"), n_("Float")];

plugin!(Transform3d, "rveg.transform_3d", n_("3D transform"), TRANSFORM, [
    ParamSpec::float("position_x", n_("Position X"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("position_y", n_("Position Y"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("scale", n_("Scale"), "%", 1.0, 400.0, 100.0),
    ParamSpec::float("tilt", n_("Tilt"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("swivel", n_("Swivel"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
    ParamSpec::float("perspective", n_("Perspective"), "%", 0.0, 100.0, 50.0),
    ParamSpec::toggle("back", n_("Show the back"), true),
    ParamSpec::choice("motion", n_("Animation"), MOTIONS, 0),
    ParamSpec::float("motion_amount", n_("Animation amount"), "°", 0.0, 90.0, 15.0),
    ParamSpec::float("motion_speed", n_("Animation speed"), n_("Hz"), -5.0, 5.0, 0.5),
]);

/// The picture as a card in front of the eye: scaled, turned (tilt about the horizontal axis:
/// the top goes away; swivel about the vertical one: the right side goes away; rotation in its
/// plane), moved by (`x`, `y`) pixels and seen from 1 / `inv_d` pixels away (0: without
/// perspective).
#[derive(Clone, Copy, Debug)]
struct Card {
    scale: f64,
    tilt: f64,
    swivel: f64,
    roll: f64,
    x: f64,
    y: f64,
    inv_d: f64,
}

impl Card {
    /// The map of the picture (0 to 1 across it) to the pixels of a `w` × `h` result.
    fn forward(&self, w: f64, h: f64) -> [f64; 9] {
        let (sr, cr) = self.roll.sin_cos();
        let (st, ct) = self.tilt.sin_cos();
        let (ss, cs) = self.swivel.sin_cos();
        // A point of the card's plane (pixels from its center) in front of the eye; z goes away.
        let turned = |x: f64, y: f64| {
            let (x1, y1) = (x * cr - y * sr, x * sr + y * cr);
            let (y2, z2) = (y1 * ct, -y1 * st);
            (x1 * cs - z2 * ss, y2, x1 * ss + z2 * cs)
        };
        let s = self.scale;
        let (eu, ev) = (turned(s * w, 0.0), turned(0.0, s * h));
        let o = turned(-s * w / 2.0, -s * h / 2.0);
        let o = (o.0 + self.x, o.1 + self.y, o.2);
        let (cx, cy, k) = (w / 2.0, h / 2.0, self.inv_d);
        // Seen from the eye: x·d / (d + z) from the center; homogeneous: w = 1 + z / d.
        [
            eu.0 + cx * k * eu.2,
            ev.0 + cx * k * ev.2,
            o.0 + cx * (1.0 + k * o.2),
            eu.1 + cy * k * eu.2,
            ev.1 + cy * k * ev.2,
            o.1 + cy * (1.0 + k * o.2),
            k * eu.2,
            k * ev.2,
            1.0 + k * o.2,
        ]
    }
}

impl Transform3d {
    /// The map at `ctx` on a `w` × `h` frame and the blur before it; `None` when the picture
    /// stays as it is.
    fn map(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<(Homography, f32)> {
        let t = ctx.time;
        let (wf, hf) = (w as f64, h as f64);
        let read = |id: &str| p.float(id, t) as f64;
        let (mut tilt, mut swivel, roll, scale) = (read("tilt"), read("swivel"), read("rotation"), read("scale") / 100.0);
        let (x, mut y) = (read("position_x") / 100.0 * wf, read("position_y") / 100.0 * hf);
        let (amount, speed, now) = (read("motion_amount"), read("motion_speed"), t.seconds());
        let wave = |rate: f64, phase: f64| (TAU * turns(speed * rate * now) + phase).sin();
        match p.choice("motion") {
            1 => swivel += amount * wave(1.0, 0.0),
            2 => swivel += 360.0 * turns(speed * now),
            3 => {
                swivel += amount * wave(1.0, 0.0);
                tilt += 0.6 * amount * wave(0.71, 1.1);
                y += 0.015 * hf * (amount / 15.0).min(2.0) * wave(0.5, 0.4);
            }
            _ => {}
        }
        let still = [tilt, swivel, roll, x, y].iter().all(|v| v.abs() < 1e-6) && (scale - 1.0).abs() < 1e-6;
        if still {
            return None;
        }
        let fov = (read("perspective") / 100.0 * 90.0).to_radians();
        let inv_d = if fov > 1e-4 { (fov / 2.0).tan() / (hf / 2.0) } else { 0.0 };
        let card = Card { scale, tilt: tilt.to_radians(), swivel: swivel.to_radians(), roll: roll.to_radians(), x, y, inv_d };
        Some((Homography::inverse_of(card.forward(wf, hf), p.toggle("back")), shrink_sigma(scale as f32)))
    }
}

impl VideoFx for Transform3d {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some((map, sigma)) = Self::map(p, ctx, frame.width(), frame.height()) {
            *frame = map.apply(&softened(frame, sigma));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(Self::map(p, ctx, w, h).map_or(FxKernel::Identity, |(map, sigma)| with_blur(sigma, map_kernel("fx_homography", map.params()))))
    }
}

// ---------------------------------------------------------------------------------------------
// Corner pin

plugin!(CornerPin, "rveg.corner_pin", n_("Corner pin"), TRANSFORM, [
    ParamSpec::float("top_left_x", n_("Top left X"), "%", -150.0, 150.0, -50.0),
    ParamSpec::float("top_left_y", n_("Top left Y"), "%", -150.0, 150.0, -50.0),
    ParamSpec::float("top_right_x", n_("Top right X"), "%", -150.0, 150.0, 50.0),
    ParamSpec::float("top_right_y", n_("Top right Y"), "%", -150.0, 150.0, -50.0),
    ParamSpec::float("bottom_left_x", n_("Bottom left X"), "%", -150.0, 150.0, -50.0),
    ParamSpec::float("bottom_left_y", n_("Bottom left Y"), "%", -150.0, 150.0, 50.0),
    ParamSpec::float("bottom_right_x", n_("Bottom right X"), "%", -150.0, 150.0, 50.0),
    ParamSpec::float("bottom_right_y", n_("Bottom right Y"), "%", -150.0, 150.0, 50.0),
]);

/// The corners of a corner pin around the picture, clockwise from the top left: their settings
/// (in % of the frame from its middle, as the effects' centers).
pub const CORNERS: [(&str, &str); 4] = [("top_left_x", "top_left_y"), ("top_right_x", "top_right_y"), ("bottom_right_x", "bottom_right_y"), ("bottom_left_x", "bottom_left_y")];

impl CornerPin {
    fn map(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<(Homography, f32)> {
        let (wf, hf) = (w as f64, h as f64);
        let (mut q, mut moved) = ([[0f64; 2]; 4], false);
        for (i, ((x, y), at)) in CORNERS.iter().zip([[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]]).enumerate() {
            let (x, y) = (p.float(x, ctx.time) as f64 / 100.0, p.float(y, ctx.time) as f64 / 100.0);
            moved |= (x - at[0]).abs() > 1e-6 || (y - at[1]).abs() > 1e-6;
            q[i] = [(0.5 + x) * wf, (0.5 + y) * hf];
        }
        if !moved {
            return None;
        }
        // Shoelace: how much the picture is shrunk on the whole.
        let area: f64 = (0..4).map(|i| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1]).sum::<f64>() / 2.0;
        let k = (area.abs() / (wf * hf)).sqrt() as f32;
        Some((Homography::inverse_of(square_to_quad(q), true), shrink_sigma(k)))
    }
}

impl VideoFx for CornerPin {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some((map, sigma)) = Self::map(p, ctx, frame.width(), frame.height()) {
            *frame = map.apply(&softened(frame, sigma));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(Self::map(p, ctx, w, h).map_or(FxKernel::Identity, |(map, sigma)| with_blur(sigma, map_kernel("fx_homography", map.params()))))
    }
}

// ---------------------------------------------------------------------------------------------
// Video wall

const FITS: &[&str] = &[n_("Fill the screen"), n_("Whole picture")];
const WALL_MIRRORS: &[&str] = &[n_("None"), n_("Every other column"), n_("Every other row"), n_("Both")];

plugin!(VideoWall, "rveg.video_wall", n_("Video wall"), TRANSFORM, [
    ParamSpec::count("columns", n_("Columns"), 1.0, 8.0, 2.0),
    ParamSpec::count("rows", n_("Rows"), 1.0, 8.0, 2.0),
    ParamSpec::choice("fit", n_("Fit"), FITS, 0),
    ParamSpec::float("gap", n_("Gap"), n_("px"), 0.0, 100.0, 6.0),
    ParamSpec::color("gap_color", n_("Gap color"), [0.05, 0.05, 0.06, 1.0]),
    ParamSpec::float("radius", n_("Corner radius"), "%", 0.0, 50.0, 0.0),
    ParamSpec::choice("mirror", n_("Mirror"), WALL_MIRRORS, 0),
    ParamSpec::float("delay", n_("Delay between screens"), "s", 0.0, 2.0, 0.0),
]);

/// A wall of screens, whatever the frame's size (`fx_wall`).
#[derive(Clone, Debug, PartialEq)]
pub struct Wall {
    pub columns: u32,
    pub rows: u32,
    /// Between the screens and around them, in render pixels.
    pub gap: f32,
    /// Each screen filled with the picture (cropped), or the whole picture in it.
    pub fill: bool,
    /// The corners' radius, a fraction of a screen's shorter side.
    pub radius: f32,
    /// Straight color between the screens.
    pub color: [f32; 4],
    /// Every other column flipped (bit 1), every other row (bit 2).
    pub mirror: u32,
}

/// A wall on a frame: a cell's size and the screen's in it, the picture's scale there, the
/// corners' radius (pixels), and how far the screens' edges are pushed out (where screens
/// touch, so that they meet without a seam).
#[derive(Clone, Copy, Debug)]
struct WallLayout {
    cw: f32,
    ch: f32,
    sw: f32,
    sh: f32,
    k: f32,
    r: f32,
    bias: f32,
}

impl Wall {
    fn layout(&self, w: f32, h: f32) -> WallLayout {
        let (n, m, g) = (self.columns.max(1) as f32, self.rows.max(1) as f32, self.gap);
        let cw = ((w - (n + 1.0) * g) / n).max(1.0);
        let ch = ((h - (m + 1.0) * g) / m).max(1.0);
        let k = if self.fill { (cw / w).max(ch / h) } else { (cw / w).min(ch / h) };
        let (sw, sh) = if self.fill { (cw, ch) } else { (w * k, h * k) };
        let bias = if self.fill { 0.5 * (1.0 - g.min(1.0)) } else { 0.0 };
        WallLayout { cw, ch, sw, sh, k, r: self.radius.clamp(0.0, 0.5) * sw.min(sh), bias }
    }

    /// The blur of the picture before it goes on the screens of a `w` × `h` frame.
    pub fn sigma(&self, w: u32, h: u32) -> f32 {
        shrink_sigma(self.layout(w as f32, h as f32).k)
    }

    fn gap_color(&self) -> Rgba {
        let [r, g, b, a] = self.color;
        Rgba::with_alpha(r, g, b, a)
    }

    /// Parameters of `fx_wall` on a `w` × `h` frame: every screen, or only `screen` (the others
    /// from the picture `b` if there is one `below`, the gap color otherwise).
    pub fn params(&self, w: u32, h: u32, screen: Option<usize>, below: bool) -> Vec<f32> {
        let l = self.layout(w as f32, h as f32);
        let c = self.gap_color();
        vec![
            self.columns.max(1) as f32,
            self.rows.max(1) as f32,
            self.gap,
            l.cw,
            l.ch,
            l.sw,
            l.sh,
            l.k,
            l.r,
            self.mirror as f32,
            l.bias,
            c.r,
            c.g,
            c.b,
            c.a,
            screen.map_or(-1.0, |s| s as f32),
            if below { 1.0 } else { 0.0 },
        ]
    }

    /// The screen (in reading order) of the pixel centered at (`x`, `y`) and what it shows there.
    fn pixel(&self, l: &WallLayout, src: &Frame, x: f32, y: f32) -> (usize, Rgba) {
        let (n, m, g) = (self.columns.max(1), self.rows.max(1), self.gap);
        let (w, h) = (src.width() as f32, src.height() as f32);
        let i = ((x - OFF_GRID[0] - g / 2.0) / (l.cw + g)).floor().clamp(0.0, (n - 1) as f32);
        let j = ((y - OFF_GRID[1] - g / 2.0) / (l.ch + g)).floor().clamp(0.0, (m - 1) as f32);
        let mut dx = x - (g + i * (l.cw + g) + l.cw / 2.0);
        let mut dy = y - (g + j * (l.ch + g) + l.ch / 2.0);
        let d = rounded_box(dx, dy, l.sw / 2.0, l.sh / 2.0, l.r) - l.bias;
        let cover = (0.5 - d).clamp(0.0, 1.0);
        if self.mirror & 1 != 0 && i - 2.0 * (i * 0.5).floor() > 0.5 {
            dx = -dx;
        }
        if self.mirror & 2 != 0 && j - 2.0 * (j * 0.5).floor() > 0.5 {
            dy = -dy;
        }
        let c = if cover > 0.0 { src.sample_mirror(w / 2.0 + dx / l.k, h / 2.0 + dy / l.k) } else { Rgba::TRANSPARENT };
        ((j as u32 * n + i as u32) as usize, self.gap_color().lerp(c, cover))
    }

    /// The wall with `picture` on every screen, or only on `screen`: the other screens from
    /// `below` (the same size), or the gap color.
    pub fn paint(&self, below: Option<&Frame>, picture: &Frame, screen: Option<usize>) -> Frame {
        let (w, h) = picture.size();
        let src = softened(picture, self.sigma(w, h));
        let l = self.layout(w as f32, h as f32);
        let below = below.filter(|b| b.size() == (w, h));
        let gap = self.gap_color();
        par_frame(w, h, |x, y| {
            let (s, c) = self.pixel(&l, &src, x as f32 + 0.5, y as f32 + 0.5);
            match (screen, below) {
                (Some(k), Some(b)) if s != k => b.get(x, y),
                (Some(k), None) if s != k => gap,
                _ => c,
            }
        })
    }
}

impl VideoWall {
    fn wall(p: &Params, ctx: &FxContext) -> Wall {
        let t = ctx.time;
        let count = |id: &str| p.float(id, t).round().clamp(1.0, 8.0) as u32;
        Wall {
            columns: count("columns"),
            rows: count("rows"),
            gap: p.float("gap", t) * ctx.scale,
            fill: p.choice("fit") == 0,
            radius: p.float("radius", t) / 100.0,
            color: p.color("gap_color"),
            mirror: p.choice("mirror").min(3),
        }
    }
}

impl VideoFx for VideoWall {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Its gaps and borders, a few pixels, still show on the library's thumbnail.
    fn thumbnail_scale(&self) -> Option<f32> {
        Some(0.35)
    }
    /// Alone (a still, deeper than the engine plans effects of time), every screen shows the
    /// picture it receives.
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = Self::wall(p, ctx).paint(None, frame, None);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        let wall = Self::wall(p, ctx);
        Some(with_blur(wall.sigma(w, h), map_kernel("fx_wall", wall.params(w, h, None, false))))
    }
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        let delay = p.float("delay", ctx.time) as f64;
        if delay < 1e-4 {
            return None;
        }
        let wall = Self::wall(p, ctx);
        let n = (wall.columns * wall.rows) as usize;
        Some(Temporal::Screens { offsets: (1..n).map(|k| -(k as f64) * delay).collect(), wall })
    }
}

// ---------------------------------------------------------------------------------------------
// Tile

plugin!(Tile, "rveg.tile", n_("Tile"), TRANSFORM, [
    ParamSpec::float("size", n_("Tile size"), "%", 5.0, 100.0, 50.0),
    ParamSpec::float("offset_x", n_("Offset X"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("offset_y", n_("Offset Y"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("scroll_x", n_("Scroll X"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::float("scroll_y", n_("Scroll Y"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::toggle("mirror", n_("Mirror the tiles"), false),
]);

/// Where along one axis the pixel at `p` takes its color from (`tile_coord`): tiles of `size`
/// pixels on a `frame` pixels long axis, one centered when `offset` (in tiles) is 0, every other
/// one flipped if `mirror`; `off` moves the borders between tiles off the pixel grid.
fn tile_coord(p: f32, size: f32, frame: f32, offset: f32, off: f32, mirror: bool) -> f32 {
    let u = (p - frame / 2.0) / size + 0.5 - offset;
    let i = (u - off / size).floor();
    let mut f = u - i;
    if mirror && i - 2.0 * (i * 0.5).floor() > 0.5 {
        f = 1.0 - f;
    }
    f * frame
}

impl Tile {
    /// Tile width and height (pixels), offsets (in tiles), mirror; the blur before.
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<([f32; 5], f32)> {
        let t = ctx.time;
        let s = p.float("size", t) / 100.0;
        let now = t.seconds();
        let offset = |o: &str, v: &str| turns((p.float(o, t) / 100.0) as f64 + (p.float(v, t) / 100.0) as f64 * now) as f32;
        let (ox, oy) = (offset("offset_x", "scroll_x"), offset("offset_y", "scroll_y"));
        let mirror = p.toggle("mirror");
        if (s - 1.0).abs() < 1e-6 && ox.min(1.0 - ox) < 1e-6 && oy.min(1.0 - oy) < 1e-6 && !mirror {
            return None;
        }
        Some(([w as f32 * s, h as f32 * s, ox, oy, if mirror { 1.0 } else { 0.0 }], shrink_sigma(s)))
    }
}

/// Tiles of the picture (`fx_tile`): see [`tile_coord`].
pub fn tile(src: &Frame, [tw, th, ox, oy, mirror]: [f32; 5]) -> Frame {
    let (w, h) = (src.width() as f32, src.height() as f32);
    let mirror = mirror > 0.5;
    par_frame(src.width(), src.height(), |x, y| {
        let sx = tile_coord(x as f32 + 0.5, tw, w, ox, OFF_GRID[0], mirror);
        let sy = tile_coord(y as f32 + 0.5, th, h, oy, OFF_GRID[1], mirror);
        src.sample_mirror(sx, sy)
    })
}

impl VideoFx for Tile {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some((k, sigma)) = Self::settings(p, ctx, frame.width(), frame.height()) {
            *frame = tile(&softened(frame, sigma), k);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(Self::settings(p, ctx, w, h).map_or(FxKernel::Identity, |(k, sigma)| with_blur(sigma, map_kernel("fx_tile", k.to_vec()))))
    }
}

// ---------------------------------------------------------------------------------------------
// Little planet

const PLANETS: &[&str] = &[n_("Little planet"), n_("Tunnel")];

plugin!(LittlePlanet, "rveg.little_planet", n_("Little planet"), TRANSFORM, [
    ParamSpec::choice("mode", n_("Mode"), PLANETS, 0),
    ParamSpec::float("zoom", n_("Zoom"), "%", 10.0, 400.0, 100.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
    ParamSpec::float("spin", n_("Spin speed"), "°/s", -360.0, 360.0, 0.0),
    ParamSpec::toggle("seamless", n_("Seamless"), true),
    CENTER_X,
    CENTER_Y,
]);

/// Four points within a pixel, on a turned grid: what a little planet averages.
const SUBPIXELS: [[f32; 2]; 4] = [[-0.125, -0.375], [0.375, -0.125], [0.125, 0.375], [-0.375, 0.125]];

/// One point of a little planet (`planet_at`): mode, center x and y, radius, turn, seamless.
fn planet_at(src: &Frame, [mode, cx, cy, radius, turn, seamless]: [f32; 6], x: f32, y: f32) -> Rgba {
    let (dx, dy) = (x - cx, y - cy);
    let r = (dx * dx + dy * dy).sqrt();
    // Around the center from straight down, a turn: across the picture (twice, mirrored, if
    // seamless).
    let mut a = dx.atan2(-dy) / std::f32::consts::TAU + 0.5 + turn;
    a -= a.floor();
    if seamless > 0.5 {
        a = 1.0 - (2.0 * a - 1.0).abs();
    }
    // Out from the center: the picture from its bottom to its top (the other way for a tunnel).
    let mut v = r / radius;
    if mode < 0.5 {
        v = 1.0 - v;
    }
    let h = src.height() as f32;
    src.sample_mirror(a * src.width() as f32, (v.clamp(0.0, 1.0) * h).clamp(0.5, h - 0.5))
}

impl LittlePlanet {
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; 6] {
        let t = ctx.time;
        let (wf, hf) = (w as f32, h as f32);
        let cx = (0.5 + p.float("center_x", t) / 100.0) * wf;
        let cy = (0.5 + p.float("center_y", t) / 100.0) * hf;
        let radius = (0.5 * wf.min(hf) * p.float("zoom", t) / 100.0).max(1.0);
        let turn = turns(p.float("rotation", t) as f64 / 360.0 + p.float("spin", t) as f64 / 360.0 * t.seconds()) as f32;
        [p.choice("mode") as f32, cx, cy, radius, turn, if p.toggle("seamless") { 1.0 } else { 0.0 }]
    }
}

/// A little planet (`fx_little_planet`): [`planet_at`] averaged over [`SUBPIXELS`].
pub fn little_planet(src: &Frame, k: [f32; 6]) -> Frame {
    par_frame(src.width(), src.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        SUBPIXELS.iter().fold(Rgba::TRANSPARENT, |acc, [ox, oy]| acc + planet_at(src, k, px + ox, py + oy).scale(0.25))
    })
}

impl VideoFx for LittlePlanet {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = little_planet(frame, Self::settings(p, ctx, frame.width(), frame.height()));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_little_planet", Self::settings(p, ctx, w, h).to_vec()))
    }
}

// ---------------------------------------------------------------------------------------------
// Magnifier

const LOUPE_SHAPES: &[&str] = &[n_("Circle"), n_("Rounded square")];

plugin!(Magnifier, "rveg.magnifier", n_("Magnifier"), TRANSFORM, [
    CENTER_X,
    CENTER_Y,
    ParamSpec::float("size", n_("Size"), "%", 2.0, 100.0, 22.0),
    ParamSpec::float("zoom", n_("Magnification"), "%", 100.0, 1000.0, 200.0),
    ParamSpec::choice("shape", n_("Shape"), LOUPE_SHAPES, 0),
    ParamSpec::float("border", n_("Border"), n_("px"), 0.0, 40.0, 4.0),
    ParamSpec::color("border_color", n_("Border color"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::float("shadow", n_("Shadow"), "%", 0.0, 100.0, 40.0),
]);

/// Signed distance to the loupe's edge, `r` from its center: a circle or a square with rounded
/// corners.
fn loupe_edge(shape: f32, dx: f32, dy: f32, r: f32) -> f32 {
    if shape < 0.5 { (dx * dx + dy * dy).sqrt() - r } else { rounded_box(dx, dy, r, r, 0.25 * r) }
}

/// A loupe over the picture (`fx_magnifier`): center x and y, radius, magnification, shape,
/// border width, border color (premultiplied), shadow.
pub fn magnifier(src: &Frame, [cx, cy, r, zoom, shape, border, br, bg, bb, ba, shadow]: [f32; 11]) -> Frame {
    let rim = Rgba { r: br, g: bg, b: bb, a: ba };
    par_frame(src.width(), src.height(), |x, y| {
        let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        let d = loupe_edge(shape, dx, dy, r);
        // A soft shadow a little below the loupe.
        let ds = loupe_edge(shape, dx, dy - 0.08 * r, r) - border;
        let sa = shadow * 0.55 * (1.0 - smooth01((ds / (0.35 * r + 1.0)).clamp(0.0, 1.0)));
        let p = src.get(x, y);
        let base = Rgba { r: p.r * (1.0 - sa), g: p.g * (1.0 - sa), b: p.b * (1.0 - sa), a: p.a * (1.0 - sa) + sa };
        // The border: none at all when it is 0 (not even along the edge).
        let base = base.lerp(rim, (0.5 - (d - border)).clamp(0.0, 1.0) * border.min(1.0));
        let inside = (0.5 - d).clamp(0.0, 1.0);
        if inside <= 0.0 {
            return base;
        }
        base.lerp(src.sample_mirror(cx + dx / zoom, cy + dy / zoom), inside)
    })
}

impl Magnifier {
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; 11] {
        let t = ctx.time;
        let (wf, hf) = (w as f32, h as f32);
        let [r, g, b, a] = p.color("border_color");
        [
            (0.5 + p.float("center_x", t) / 100.0) * wf,
            (0.5 + p.float("center_y", t) / 100.0) * hf,
            (p.float("size", t) / 100.0 * hf).max(1.0),
            (p.float("zoom", t) / 100.0).max(1.0),
            p.choice("shape") as f32,
            p.float("border", t) * ctx.scale,
            r * a,
            g * a,
            b * a,
            a,
            p.float("shadow", t) / 100.0,
        ]
    }
}

impl VideoFx for Magnifier {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Its gaps and borders, a few pixels, still show on the library's thumbnail.
    fn thumbnail_scale(&self) -> Option<f32> {
        Some(0.35)
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = magnifier(frame, Self::settings(p, ctx, frame.width(), frame.height()));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_magnifier", Self::settings(p, ctx, w, h).to_vec()))
    }
}

// ---------------------------------------------------------------------------------------------
// Flip

plugin!(Flip, "rveg.flip_picture", n_("Flip"), TRANSFORM, [
    ParamSpec::toggle("horizontal", n_("Horizontally"), true),
    ParamSpec::toggle("vertical", n_("Vertically"), false),
]);

impl VideoFx for Flip {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, _ctx: &FxContext) {
        let (hor, ver) = (p.toggle("horizontal"), p.toggle("vertical"));
        if !hor && !ver {
            return;
        }
        let (w, h) = frame.size();
        let src = &*frame;
        *frame = par_frame(w, h, |x, y| src.get(if hor { w - 1 - x } else { x }, if ver { h - 1 - y } else { y }));
    }
    fn kernel(&self, p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (hor, ver) = (p.toggle("horizontal"), p.toggle("vertical"));
        Some(if hor || ver { map_kernel("fx_flip", vec![if hor { 1.0 } else { 0.0 }, if ver { 1.0 } else { 0.0 }]) } else { FxKernel::Identity })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn params<'a>(fx: &dyn VideoFx, v: &'a ParamValues) -> Params<'a> {
        Params::new(fx.info().params, v)
    }

    fn run(fx: &dyn VideoFx, src: &Frame, v: &ParamValues) -> Frame {
        let mut f = src.clone();
        fx.apply(&mut f, &params(fx, v), &FxContext::at(Time::ZERO));
        f
    }

    /// A gradient: red across, green down.
    fn ramp() -> Frame {
        Frame::from_fn(64, 36, |x, y| Rgba::rgb(x as f32 / 63.0, y as f32 / 35.0, 0.3))
    }

    fn near(a: Rgba, b: Rgba, tol: f32) -> bool {
        (a.r - b.r).abs() < tol && (a.g - b.g).abs() < tol && (a.b - b.b).abs() < tol && (a.a - b.a).abs() < tol
    }

    #[test]
    fn neutral_settings_leave_the_picture_alone() {
        let src = ramp();
        for (fx, v) in [
            (&Transform3d as &dyn VideoFx, ParamValues::new()),
            (&CornerPin, ParamValues::new()),
            (&Tile, values([("size", 100.0.into())])),
            (&Flip, values([("horizontal", false.into())])),
        ] {
            assert_eq!(run(fx, &src, &v), src, "{}", fx.info().id);
        }
        // A turn that ends where it started: the same picture, up to the sampling.
        let f = run(&Transform3d, &src, &values([("rotation", 360.0.into())]));
        assert!(f.pixels().iter().zip(src.pixels()).all(|(a, b)| near(*a, *b, 2e-3)), "a whole turn");
    }

    #[test]
    fn the_3d_transform_shrinks_turns_and_hides_the_back() {
        let src = ramp();
        let small = run(&Transform3d, &src, &values([("scale", 50.0.into())]));
        assert_eq!(small.get(2, 2).a, 0.0, "the corners are empty");
        assert!(near(small.get(32, 18), src.get(32, 18), 0.03), "the middle stays");
        // Half a turn about the vertical axis: the picture seen from behind, mirrored…
        let back = run(&Transform3d, &src, &values([("swivel", 180.0.into())]));
        assert!(near(back.get(10, 18), src.get(53, 18), 0.03), "{:?} {:?}", back.get(10, 18), src.get(53, 18));
        // …or nothing.
        let hidden = run(&Transform3d, &src, &values([("swivel", 180.0.into()), ("back", false.into())]));
        assert!(hidden.pixels().iter().all(|p| p.a == 0.0));
        // Tilted back with perspective: the top edge is narrower than the bottom one.
        let tilted = run(&Transform3d, &src, &values([("tilt", 50.0.into()), ("perspective", 80.0.into()), ("scale", 80.0.into())]));
        let width = |y: u32| (0..64).filter(|&x| tilted.get(x, y).a > 0.5).count();
        let rows: Vec<u32> = (0..36).filter(|&y| width(y) > 0).collect();
        let (top, bottom) = (rows[0], *rows.last().unwrap());
        assert!(width(top + 1) + 6 < width(bottom - 1), "{} {}", width(top + 1), width(bottom - 1));
        // Its animations move with time.
        let swing = values([("motion", ParamValue::Choice(1)), ("motion_amount", 30.0.into())]);
        let at = |s: f64| {
            let mut f = src.clone();
            Transform3d.apply(&mut f, &params(&Transform3d, &swing), &FxContext::at(Time::from_seconds(s)));
            f
        };
        assert_ne!(at(0.5), at(1.0));
    }

    #[test]
    fn the_corner_pin_puts_the_corners_where_asked() {
        let src = Frame::filled(64, 36, Rgba::WHITE);
        let v = values([("top_left_x", (-30.0).into()), ("top_right_x", 30.0.into()), ("top_left_y", (-40.0).into()), ("top_right_y", (-40.0).into())]);
        let f = run(&CornerPin, &src, &v);
        assert_eq!(f.get(1, 1).a, 0.0, "the top left corner moved in");
        assert!(f.get(14, 5).a > 0.99, "the new corner");
        assert!(f.get(1, 35).a > 0.99 && f.get(62, 35).a > 0.99, "the bottom corners stay");
        assert!(f.get(5, 5).a < 0.01, "outside the slanted edge");
    }

    fn wall(columns: u32, rows: u32, gap: f32) -> Wall {
        Wall { columns, rows, gap, fill: true, radius: 0.0, color: [0.0, 0.0, 0.0, 1.0], mirror: 0 }
    }

    #[test]
    fn the_video_wall_repeats_the_picture_on_its_screens() {
        let src = ramp();
        let f = wall(2, 2, 0.0).paint(None, &src, None);
        // Each quarter shows the whole picture: its middle at the middle of each quarter.
        for (x, y) in [(16, 9), (48, 9), (16, 27), (48, 27)] {
            assert!(near(f.get(x, y), src.get(32, 18), 0.04), "{x} {y}: {:?}", f.get(x, y));
        }
        // Without a gap, no seam between the screens.
        assert!(f.pixels().iter().all(|p| p.a > 0.999));
        // With one, its color between them and around.
        let f = wall(2, 1, 4.0).paint(None, &src, None);
        assert!(near(f.get(32, 18), Rgba::BLACK, 1e-3) && near(f.get(1, 18), Rgba::BLACK, 1e-3));
        // The whole picture in each screen: its corners show.
        let whole = Wall { fill: false, ..wall(2, 1, 0.0) };
        let f = whole.paint(None, &src, None);
        assert!(near(f.get(5, 2), Rgba::BLACK, 1e-3) && near(f.get(5, 18), src.get(10, 18), 0.05), "bars above and below");
        // Every other column mirrored: the two halves meet as reflections.
        let mirrored = Wall { mirror: 1, ..wall(2, 1, 0.0) };
        let f = mirrored.paint(None, &src, None);
        assert!(near(f.get(31, 18), f.get(32, 18), 0.03), "{:?} {:?}", f.get(31, 18), f.get(32, 18));
    }

    #[test]
    fn the_video_wall_paints_one_screen_at_a_time_for_its_delays() {
        let (red, blue) = (Frame::filled(64, 36, Rgba::rgb(1.0, 0.0, 0.0)), Frame::filled(64, 36, Rgba::rgb(0.0, 0.0, 1.0)));
        let w = wall(2, 1, 0.0);
        let first = w.paint(None, &red, Some(0));
        assert!(near(first.get(10, 18), Rgba::rgb(1.0, 0.0, 0.0), 1e-3) && near(first.get(50, 18), Rgba::BLACK, 1e-3));
        let both = w.paint(Some(&first), &blue, Some(1));
        assert!(near(both.get(10, 18), Rgba::rgb(1.0, 0.0, 0.0), 1e-3) && near(both.get(50, 18), Rgba::rgb(0.0, 0.0, 1.0), 1e-3));
        // With a delay, the effect asks for the clip at one instant per screen.
        let v = values([("columns", 3.0.into()), ("rows", 2.0.into()), ("delay", 0.1.into())]);
        let Some(Temporal::Screens { offsets, wall }) = VideoWall.temporal(&params(&VideoWall, &v), &FxContext::at(Time::from_seconds(2.0))) else { panic!() };
        assert_eq!(offsets.len(), 5);
        assert!((offsets[4] + 0.5).abs() < 1e-6 && wall.columns == 3);
        assert!(VideoWall.temporal(&params(&VideoWall, &ParamValues::new()), &FxContext::at(Time::ZERO)).is_none());
    }

    #[test]
    fn tiles_repeat_scroll_and_mirror() {
        let src = ramp();
        let v = values([("size", 50.0.into())]);
        let f = run(&Tile, &src, &v);
        for (x, y) in [(5, 3), (20, 10), (40, 30)] {
            assert!(near(f.get(x, y), f.get((x + 32) % 64, y), 1e-4), "{x} {y}");
            assert!(near(f.get(x, y), f.get(x, (y + 18) % 36), 1e-4), "{x} {y}");
        }
        // Mirrored: the tile next to one is its reflection, without a seam.
        let f = run(&Tile, &src, &values([("size", 50.0.into()), ("mirror", true.into())]));
        assert!(near(f.get(15, 18), f.get(16, 18), 0.05) && near(f.get(47, 18), f.get(48, 18), 0.05));
        // Scrolling: a tile per second at 100 %/s.
        let scroll = values([("size", 50.0.into()), ("scroll_x", 100.0.into())]);
        let at = |s: f64| {
            let mut f = src.clone();
            Tile.apply(&mut f, &params(&Tile, &scroll), &FxContext::at(Time::from_seconds(s)));
            f
        };
        assert_ne!(at(0.0), at(0.25));
        assert_eq!(at(0.0), at(1.0));
    }

    #[test]
    fn the_little_planet_puts_the_ground_in_the_middle() {
        // Sky (blue) above, ground (green) below.
        let src = Frame::from_fn(64, 36, |_, y| if y < 18 { Rgba::rgb(0.2, 0.4, 1.0) } else { Rgba::rgb(0.1, 0.8, 0.2) });
        let planet = run(&LittlePlanet, &src, &ParamValues::new());
        assert!(planet.get(32, 18).g > 0.7, "the ground in the middle");
        assert!(planet.get(1, 1).b > 0.9, "the sky in the corners");
        let tunnel = run(&LittlePlanet, &src, &values([("mode", ParamValue::Choice(1))]));
        assert!(tunnel.get(32, 18).b > 0.9 && tunnel.get(1, 1).g > 0.7, "the other way round");
        // Seamless: the picture comes back around without a cut, even across its edges.
        let edges = Frame::from_fn(64, 36, |x, _| Rgba::rgb(x as f32 / 63.0, 0.0, 0.0));
        let f = run(&LittlePlanet, &edges, &ParamValues::new());
        assert!((f.get(31, 30).r - f.get(32, 30).r).abs() < 0.2, "below the middle: {} {}", f.get(31, 30).r, f.get(32, 30).r);
    }

    #[test]
    fn the_magnifier_magnifies_inside_and_leaves_the_rest() {
        let src = ramp();
        let v = values([("size", 30.0.into()), ("zoom", 300.0.into()), ("border", 0.0.into()), ("shadow", 0.0.into())]);
        let f = run(&Magnifier, &src, &v);
        // 6 pixels right of the middle shows what is 2 pixels right of it.
        assert!(near(f.get(38, 18), src.sample(32.0 + 6.5 / 3.0, 18.0 + 0.5 / 3.0), 1e-3), "{:?}", f.get(38, 18));
        assert_eq!(f.get(2, 2), src.get(2, 2), "outside");
        // A border and a shadow.
        let f = run(&Magnifier, &src, &values([("size", 30.0.into()), ("border", 3.0.into())]));
        assert!(near(f.get(32 + 12, 18), Rgba::WHITE, 1e-3), "{:?}", f.get(44, 18));
        assert!(f.get(32, 33).r < src.get(32, 33).r - 0.02, "shadow below");
    }

    #[test]
    fn flip_mirrors_exactly() {
        let src = ramp();
        let f = run(&Flip, &src, &ParamValues::new());
        assert_eq!(f.get(0, 5), src.get(63, 5));
        let f = run(&Flip, &src, &values([("horizontal", false.into()), ("vertical", true.into())]));
        assert_eq!(f.get(7, 0), src.get(7, 35));
    }
}
