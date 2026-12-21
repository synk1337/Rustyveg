//! Artistic effects: the picture painted (oil paint, watercolor), printed (halftone), shown on an
//! old screen (retro screen) or drawn in a few colors (pixel art), with threshold and solarize.
//! What Premiere Pro, DaVinci Resolve and CapCut offer as stylize, artistic and comic effects.
//!
//! Every step is continuous where the GPU might round differently (the nearest palette color is
//! blended with the next one when both are almost as near), so that both engines give the same
//! picture.

use std::f32::consts::{FRAC_1_SQRT_2, PI, TAU};

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::{FxContext, VideoFx, gaussian_blur, pixelate, plugin};
use crate::gpu::FxKernel;
use crate::stylize::{hash3, sobel, soft_round, unit};
use crate::transition::{fbm_2d, par_frame};
use crate::{Frame, Rgba};

const ARTISTIC: &str = n_("Artistic");
const STYLIZE: &str = n_("Stylize");

fn smooth01(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// `x` − ⌊`x`⌋, in [0, 1) also below 0 (`fract` in WGSL).
fn fract(x: f32) -> f32 {
    x - x.floor()
}

/// Number of the rendered frame, counted from the start of the chain's owner.
fn frame_number(ctx: &FxContext) -> u32 {
    ctx.frame_rate.frame_at(ctx.time).max(0) as u32
}

/// The straight color of a premultiplied pixel and its alpha, processed by `f`.
fn on_straight(p: Rgba, f: impl FnOnce([f32; 3]) -> [f32; 3]) -> Rgba {
    if p.a <= 1e-6 { p } else { Rgba::from_straight(f(p.straight()), p.a) }
}

fn percent(p: &Params, id: &str, ctx: &FxContext) -> f32 {
    p.float(id, ctx.time) / 100.0
}

fn map_kernel(entry: &'static str, params: Vec<f32>, table: Vec<f32>) -> FxKernel {
    FxKernel::Map { entry, params, table }
}

// ---------------------------------------------------------------------------------------------
// Oil paint

/// The generalized Kuwahara filter: radius (pixels), step between samples (whole pixels),
/// samples on each side of the center, sharpness exponent.
#[derive(Debug, Clone, Copy)]
pub struct Kuwahara {
    pub radius: f32,
    pub step: f32,
    pub n: i32,
    pub q: f32,
}

impl Kuwahara {
    /// At most 17 × 17 samples whatever the radius: beyond 8 pixels they are spaced.
    pub fn new(radius: f32, q: f32) -> Kuwahara {
        let radius = radius.max(1.0);
        let step = (radius / 8.0).ceil().max(1.0);
        Kuwahara { radius, step, n: (radius / step).floor() as i32, q }
    }

    fn params(&self) -> [f32; 4] {
        [self.radius, self.step, self.n as f32, self.q]
    }
}

/// Where the sectors' weights cross zero (radians), and how hard the uniform sectors win.
const ZERO_CROSS: f32 = 0.58;
const HARDNESS: f32 = 8000.0;

/// Weights of the eight sectors for an offset `v` (in radii): polynomials that overlap a little,
/// cheaper than the Gaussian sectors of the original filter (`sector_weights`).
fn sector_weights(v: [f32; 2], zeta: f32, eta: f32) -> [f32; 8] {
    let sq = |z: f32| {
        let z = z.max(0.0);
        z * z
    };
    let mut w = [0.0; 8];
    let (x, y) = (v[0], v[1]);
    let (vxx, vyy) = (zeta - eta * x * x, zeta - eta * y * y);
    w[0] = sq(y + vxx);
    w[2] = sq(-x + vyy);
    w[4] = sq(-y + vxx);
    w[6] = sq(x + vyy);
    let (x, y) = (FRAC_1_SQRT_2 * (x - y), FRAC_1_SQRT_2 * (x + y));
    let (vxx, vyy) = (zeta - eta * x * x, zeta - eta * y * y);
    w[1] = sq(y + vxx);
    w[3] = sq(-x + vyy);
    w[5] = sq(-y + vxx);
    w[7] = sq(x + vyy);
    w
}

/// Generalized Kuwahara filter with polynomial weights (Kyprianidis, Kang and Döllner): around
/// each pixel, the means of eight overlapping sectors of a disc, mixed with the most uniform ones
/// weighted most, so that flat strokes form and the edges stay (`fx_oil`, without the canvas).
pub fn kuwahara(src: &Frame, k: Kuwahara) -> Frame {
    let zeta = 2.0 / k.radius;
    let (s, c) = ZERO_CROSS.sin_cos();
    let eta = (zeta + c) / (s * s);
    let step = k.step as i64;
    par_frame(src.width(), src.height(), |x, y| {
        let mut m = [[0f32; 5]; 8];
        let mut s2 = [[0f32; 3]; 8];
        for j in -k.n..=k.n {
            for i in -k.n..=k.n {
                let v = [i as f32 * k.step / k.radius, j as f32 * k.step / k.radius];
                let d2 = v[0] * v[0] + v[1] * v[1];
                if d2 > 1.0 {
                    continue;
                }
                let p = src.get_mirrored(x as i64 + i as i64 * step, y as i64 + j as i64 * step);
                let w = sector_weights(v, zeta, eta);
                let sum = w[0] + w[2] + w[4] + w[6] + w[1] + w[3] + w[5] + w[7];
                if sum <= 0.0 {
                    continue;
                }
                let g = (-3.125 * d2).exp() / sum;
                for (s, (m, s2)) in w.iter().zip(m.iter_mut().zip(s2.iter_mut())) {
                    let wk = s * g;
                    m[0] += p.r * wk;
                    m[1] += p.g * wk;
                    m[2] += p.b * wk;
                    m[3] += p.a * wk;
                    m[4] += wk;
                    s2[0] += p.r * p.r * wk;
                    s2[1] += p.g * p.g * wk;
                    s2[2] += p.b * p.b * wk;
                }
            }
        }
        let mut out = [0f32; 4];
        let mut total = 0.0;
        for (m, s2) in m.iter().zip(s2.iter()) {
            if m[4] <= 1e-12 {
                continue;
            }
            let mean = [m[0] / m[4], m[1] / m[4], m[2] / m[4], m[3] / m[4]];
            let var = |i: usize| (s2[i] / m[4] - mean[i] * mean[i]).abs();
            let sigma2 = var(0) + var(1) + var(2);
            let w = 1.0 / (1.0 + fpow(HARDNESS * sigma2, 0.5 * k.q));
            for (o, v) in out.iter_mut().zip(mean) {
                *o += v * w;
            }
            total += w;
        }
        if total <= 0.0 { src.get(x, y) } else { Rgba { r: out[0] / total, g: out[1] / total, b: out[2] / total, a: out[3] / total } }
    })
}

/// x^p for x > 0, 0 otherwise (`fpow` in WGSL).
fn fpow(x: f32, p: f32) -> f32 {
    if x > 0.0 { x.powf(p) } else { 0.0 }
}

/// A woven canvas under the paint: its light, about 1 (`canvas_weave`). `period` in pixels.
fn canvas_weave(px: f32, py: f32, period: f32, amount: f32) -> f32 {
    let f = TAU / period;
    1.0 + amount * 0.12 * (px * f).sin() * (py * f).sin()
}

plugin!(OilPaint, "rveg.oil_paint", n_("Oil paint"), ARTISTIC, [
    ParamSpec::float("size", n_("Brush size"), n_("px"), 1.0, 20.0, 5.0),
    ParamSpec::float("sharpness", n_("Sharpness"), "%", 0.0, 100.0, 45.0),
    ParamSpec::float("canvas", n_("Canvas texture"), "%", 0.0, 100.0, 20.0),
]);

/// The filter, then the canvas: amount (fainter when its weave is finer than a few pixels) and
/// period in pixels.
fn oil_settings(p: &Params, ctx: &FxContext) -> (Kuwahara, [f32; 2]) {
    let k = Kuwahara::new(p.float("size", ctx.time) * ctx.scale, 2.0 + 14.0 * percent(p, "sharpness", ctx));
    let period = 4.0 * ctx.scale;
    (k, [percent(p, "canvas", ctx) * (period / 3.0).min(1.0), period.max(0.25)])
}

/// The canvas laid under a painted frame (`fx_oil`, its end).
fn on_canvas(painted: &mut Frame, canvas: [f32; 2]) {
    if canvas[0] <= 0.0 {
        return;
    }
    let (w, h) = painted.size();
    for y in 0..h {
        for x in 0..w {
            let k = canvas_weave(x as f32 + 0.5, y as f32 + 0.5, canvas[1], canvas[0]);
            let p = painted.get(x, y);
            painted.set(x, y, on_straight(p, |c| c.map(|v| v * k)));
        }
    }
}

impl VideoFx for OilPaint {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn thumbnail_scale(&self) -> Option<f32> {
        Some(1.0)
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (k, canvas) = oil_settings(p, ctx);
        *frame = kuwahara(frame, k);
        on_canvas(frame, canvas);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (k, canvas) = oil_settings(p, ctx);
        let mut params = k.params().to_vec();
        params.extend(canvas);
        Some(map_kernel("fx_oil", params, Vec::new()))
    }
}

// ---------------------------------------------------------------------------------------------
// Watercolor

plugin!(Watercolor, "rveg.watercolor", n_("Watercolor"), ARTISTIC, [
    ParamSpec::float("size", n_("Brush size"), n_("px"), 1.0, 20.0, 4.0),
    ParamSpec::float("bleed", n_("Bleeding"), n_("px"), 0.0, 20.0, 4.0),
    ParamSpec::float("edges", n_("Edge darkening"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("paper", n_("Paper texture"), "%", 0.0, 100.0, 50.0),
    ParamSpec::float("wash", n_("Wash"), "%", 0.0, 100.0, 25.0),
]);

/// The soft painting under the washes, then: bleeding (pixels), edge darkening, paper, wash,
/// render scale.
fn watercolor_settings(p: &Params, ctx: &FxContext) -> (Kuwahara, [f32; 5]) {
    let k = Kuwahara::new(p.float("size", ctx.time) * ctx.scale, 3.0);
    let bleed = p.float("bleed", ctx.time) * ctx.scale;
    (k, [bleed, percent(p, "edges", ctx), percent(p, "paper", ctx), percent(p, "wash", ctx), ctx.scale.max(1e-3)])
}

/// Washes of color on paper, from a softly painted frame (`fx_watercolor`): the colors run a
/// little (the picture read through a slow noise), the pigment pools along the edges, settles
/// in the grain of the paper and unevenly over large areas, and the whole is lighter.
pub fn watercolor(soft: &Frame, k: [f32; 5]) -> Frame {
    let [bleed, edges, paper, wash, scale] = k;
    let width = (1.5 * scale).max(1.0);
    let grain = paper * (3.0 * scale).min(1.0);
    par_frame(soft.width(), soft.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (sx, sy) = (px / scale, py / scale);
        let ox = (fbm_2d(sx / 40.0, sy / 40.0, 0x77a1) - 0.5) * 3.0 * bleed;
        let oy = (fbm_2d(sx / 40.0 + 17.3, sy / 40.0 + 5.1, 0x77a2) - 0.5) * 3.0 * bleed;
        let (qx, qy) = (px + ox, py + oy);
        let p = soft.sample_mirror(qx, qy);
        if p.a <= 1e-6 {
            return p;
        }
        let (gx, gy) = sobel(soft, qx, qy, width);
        let e = ((gx * gx + gy * gy).sqrt() * 4.0).min(1.0);
        let fine = fbm_2d(sx / 3.0, sy / 3.0, 0x77a3) - 0.5;
        let blot = fbm_2d(sx / 90.0, sy / 90.0, 0x77a4) - 0.5;
        let density = (1.0 - 0.6 * wash) * (1.0 + 0.9 * edges * e) * (1.0 + 0.8 * grain * fine + 0.5 * paper * blot);
        let tone = [1.0, 1.0 - 0.015 * paper, 1.0 - 0.05 * paper];
        let c = p.straight();
        Rgba::from_straight(std::array::from_fn(|i| (1.0 - (1.0 - c[i]) * density).clamp(0.0, 1.0) * tone[i]), p.a)
    })
}

impl VideoFx for Watercolor {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (k, w) = watercolor_settings(p, ctx);
        *frame = watercolor(&kuwahara(frame, k), w);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (k, w) = watercolor_settings(p, ctx);
        let mut soft = k.params().to_vec();
        soft.extend([0.0, 1.0]);
        Some(FxKernel::Seq(vec![map_kernel("fx_oil", soft, Vec::new()), map_kernel("fx_watercolor", w.to_vec(), Vec::new())]))
    }
}

// ---------------------------------------------------------------------------------------------
// Halftone

const HALFTONE_INKS: &[&str] = &[n_("Black ink"), n_("Four colors (CMYK)"), n_("Color dots")];
const HALFTONE_SHAPES: &[&str] = &[n_("Dots"), n_("Lines"), n_("Diamonds")];

plugin!(Halftone, "rveg.halftone", n_("Halftone"), ARTISTIC, [
    ParamSpec::choice("inks", n_("Inks"), HALFTONE_INKS, 0),
    ParamSpec::choice("shape", n_("Shape"), HALFTONE_SHAPES, 0),
    ParamSpec::float("size", n_("Cell size"), n_("px"), 2.0, 60.0, 10.0),
    ParamSpec::float("angle", n_("Angle"), "°", -90.0, 90.0, 45.0),
    ParamSpec::float("softness", n_("Softness"), "%", 0.0, 100.0, 15.0),
    ParamSpec::color("ink", n_("Ink color"), [0.08, 0.08, 0.1, 1.0]),
    ParamSpec::color("paper", n_("Paper color"), [0.97, 0.95, 0.9, 1.0]),
]);

/// The softening of the picture first (pixels), then: inks, shape, cell (pixels, at least 3 so
/// that a dot stays a dot), angle (radians), softness (cells), ink, paper.
fn halftone_settings(p: &Params, ctx: &FxContext) -> (f32, [f32; 11]) {
    let cell = (p.float("size", ctx.time) * ctx.scale).max(3.0);
    let soft = (percent(p, "softness", ctx) * 0.25).max(0.75 / cell);
    let (ink, paper) = (p.color("ink"), p.color("paper"));
    (cell * 0.3, [
        p.choice("inks") as f32,
        p.choice("shape") as f32,
        cell,
        p.float("angle", ctx.time).to_radians(),
        soft,
        ink[0],
        ink[1],
        ink[2],
        paper[0],
        paper[1],
        paper[2],
    ])
}

/// Where the screens and the phosphor mask start, off the middle of the frame by a fraction of a
/// pixel: no pixel center lies exactly on the border of two stripes of the mask (it would go to
/// one or the other depending on the last bit of a division), nor of two cells of a screen.
pub(crate) const OFF_GRID: [f32; 2] = [0.3137, 0.2741];

/// A halftone screen: cell (pixels), angle (radians), shape, softness (cells).
#[derive(Debug, Clone, Copy)]
struct Screen {
    cell: f32,
    angle: f32,
    shape: u32,
    soft: f32,
}

/// The ink of one screen on the pixel (`halftone_ink`): how much of it the dots
/// cover, and their color weighted by their cover. Each cell gets the darkness that `ink` gives
/// the color of the picture at its center (and the color of its dot); the pixel takes the most
/// covering of the cells around it, whose dots may reach it, so that nothing jumps at the border
/// of two cells. Lines run along a row: their width follows the picture along it.
fn halftone_ink(src: &Frame, px: f32, py: f32, screen: Screen, ink: impl Fn([f32; 3]) -> f32) -> (f32, [f32; 3]) {
    let Screen { cell, angle, shape, soft } = screen;
    let (cx, cy) = (src.width() as f32 / 2.0 + OFF_GRID[0], src.height() as f32 / 2.0 + OFF_GRID[1]);
    let (s, c) = angle.sin_cos();
    let (dx, dy) = (px - cx, py - cy);
    let u = (dx * c + dy * s) / cell;
    let v = (dy * c - dx * s) / cell;
    let (iu, iv) = (u.floor(), v.floor());
    let lines = shape == 1;
    let (mut cover, mut weight, mut color) = (0f32, 0f32, [0f32; 3]);
    for j in -1..=1 {
        for i in -1..=1 {
            if lines && i != 0 {
                continue;
            }
            let cu = if lines { u } else { iu + i as f32 + 0.5 };
            let cv = iv + j as f32 + 0.5;
            let p = straight_of(src.sample_mirror(cx + (cu * c - cv * s) * cell, cy + (cu * s + cv * c) * cell));
            let k = halftone_cover(shape, ink(p), u - cu, v - cv, soft);
            cover = cover.max(k);
            weight += k;
            for (o, v) in color.iter_mut().zip(p) {
                *o += v * k;
            }
        }
    }
    (cover, if weight > 0.0 { color.map(|v| v / weight) } else { color })
}

/// How much of the pixel the ink covers, for a darkness `d` (the share of the cell that ink
/// should cover) (`halftone_cover`).
fn halftone_cover(shape: u32, d: f32, lx: f32, ly: f32, soft: f32) -> f32 {
    let d = d.clamp(0.0, 1.0);
    let (r, dist) = match shape {
        0 => {
            let r = if d <= PI / 4.0 { (d / PI).sqrt() } else { 0.5 + (d - PI / 4.0) / (1.0 - PI / 4.0) * (FRAC_1_SQRT_2 - 0.5) };
            (r, (lx * lx + ly * ly).sqrt())
        }
        1 => (d * 0.5, ly.abs()),
        _ => (if d <= 0.5 { (d * 0.5).sqrt() } else { 1.0 - ((1.0 - d) * 0.5).sqrt() }, lx.abs() + ly.abs()),
    };
    ((r - dist) / (2.0 * soft) + 0.5).clamp(0.0, 1.0) * (r / soft).min(1.0)
}

/// The picture printed in dots (`fx_halftone`) from a softened frame: in black ink, in the four
/// process inks (each on its own screen angle, as in print) or in dots of the picture's colors.
pub fn halftone(soft: &Frame, k: [f32; 11]) -> Frame {
    let [inks, shape, cell, angle, sf, ir, ig, ib, pr, pg, pb] = k;
    let (ink, paper) = ([ir, ig, ib], [pr, pg, pb]);
    let screen = Screen { cell, angle, shape: shape as u32, soft: sf };
    par_frame(soft.width(), soft.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let a = soft.get(x, y).a;
        let c = match inks as u32 {
            0 => {
                let (cover, _) = halftone_ink(soft, px, py, screen, |c| 1.0 - luma(c));
                std::array::from_fn(|i| paper[i] + (ink[i] - paper[i]) * cover)
            }
            1 => {
                let mut out = paper;
                let screens = [(-30f32, 0usize), (30.0, 1), (-45.0, 2), (0.0, 3)];
                for (offset, which) in screens {
                    let darkness = |c: [f32; 3]| {
                        let (cy, mg, yl) = (1.0 - c[0], 1.0 - c[1], 1.0 - c[2]);
                        let k = cy.min(mg).min(yl);
                        [cy - k, mg - k, yl - k, k][which]
                    };
                    let (cover, _) = halftone_ink(soft, px, py, Screen { angle: angle + offset.to_radians(), ..screen }, darkness);
                    if which < 3 {
                        out[which] *= 1.0 - cover;
                    } else {
                        for (o, k) in out.iter_mut().zip(ink) {
                            *o *= 1.0 - cover * (1.0 - k);
                        }
                    }
                }
                out
            }
            _ => {
                let (cover, dot) = halftone_ink(soft, px, py, screen, |c| 0.25 + 0.75 * (1.0 - luma(c)));
                std::array::from_fn(|i| paper[i] + (dot[i] - paper[i]) * cover)
            }
        };
        Rgba::from_straight(c, a)
    })
}

/// The straight color of a pixel (black where it is transparent).
fn straight_of(p: Rgba) -> [f32; 3] {
    if p.a <= 1e-6 { [0.0; 3] } else { p.straight() }
}

impl VideoFx for Halftone {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (sigma, k) = halftone_settings(p, ctx);
        if sigma >= 0.2 {
            *frame = gaussian_blur(frame, sigma);
        }
        *frame = halftone(frame, k);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (sigma, k) = halftone_settings(p, ctx);
        let print = map_kernel("fx_halftone", k.to_vec(), Vec::new());
        Some(if sigma >= 0.2 { FxKernel::Seq(vec![FxKernel::Blur { sigma }, print]) } else { print })
    }
}

// ---------------------------------------------------------------------------------------------
// Retro screen

const PHOSPHOR_MASKS: &[&str] = &[n_("None"), n_("Aperture grille"), n_("Shadow mask"), n_("Slot mask")];

plugin!(RetroScreen, "rveg.retro_screen", n_("Retro screen"), ARTISTIC, [
    ParamSpec::float("lines", n_("Scanlines"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("spacing", n_("Line spacing"), n_("px"), 2.0, 12.0, 4.0),
    ParamSpec::choice("mask", n_("Phosphor mask"), PHOSPHOR_MASKS, 1),
    ParamSpec::float("mask_amount", n_("Mask strength"), "%", 0.0, 100.0, 40.0),
    ParamSpec::float("curvature", n_("Curvature"), "%", 0.0, 100.0, 30.0),
    ParamSpec::float("glow", n_("Glow"), "%", 0.0, 100.0, 40.0),
    ParamSpec::float("flicker", n_("Flicker"), "%", 0.0, 100.0, 10.0),
]);

/// The blur of the glow (pixels), then: scanlines, line spacing (pixels, at least 2), mask, its
/// strength (none below lines of 3 pixels, too fine for three stripes), curvature, glow, the
/// brightness of this frame, the place of the rolling bar and the flicker.
fn screen_settings(p: &Params, ctx: &FxContext, h: u32) -> (f32, [f32; 9]) {
    let t = ctx.time;
    let spacing = (p.float("spacing", t) * ctx.scale).max(2.0);
    let flicker = percent(p, "flicker", ctx);
    let frame = frame_number(ctx);
    let bright = 1.0 - flicker * 0.08 * unit(hash3(frame, 0x0c47, 1));
    let roll = fract(frame as f32 * 0.013);
    let sigma = spacing * 2.5 + 0.004 * h as f32;
    let mask_amount = percent(p, "mask_amount", ctx) * (spacing - 2.0).clamp(0.0, 1.0);
    (sigma, [percent(p, "lines", ctx), spacing, p.choice("mask") as f32, mask_amount, percent(p, "curvature", ctx), percent(p, "glow", ctx), bright, roll, flicker])
}

/// The picture on a tube (`fx_retro_screen`): bent by the glass, drawn in lines that widen where
/// it is bright, through the stripes or dots of the phosphors, with a glow (from `glow`, the
/// picture blurred), a slow bar rolling down and a frame-to-frame flicker.
pub fn retro_screen(src: &Frame, glow: &Frame, k: [f32; 9]) -> Frame {
    let [lines, spacing, mask, mask_amount, curvature, glow_k, bright, roll, flicker] = k;
    let (w, h) = src.size();
    let (fw, fh) = (w as f32, h as f32);
    let kc = curvature * 0.12;
    par_frame(w, h, |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (ux, uy) = (px / fw * 2.0 - 1.0, py / fh * 2.0 - 1.0);
        let (wx, wy) = (ux * (1.0 + kc * uy * uy), uy * (1.0 + kc * ux * ux));
        let (qx, qy) = ((wx + 1.0) * 0.5 * fw, (wy + 1.0) * 0.5 * fh);
        let border = (((1.0 - wx.abs()) * fw * 0.5).min((1.0 - wy.abs()) * fh * 0.5) / 1.5).clamp(0.0, 1.0);
        let vignette = 1.0 - 0.15 * curvature * (wx * wx + wy * wy);
        let c = straight_of(src.sample_mirror(qx, qy));
        let g = straight_of(glow.sample_mirror(qx, qy));
        let l = luma(c).clamp(0.0, 1.0);
        let t = fract(qy / spacing) - 0.5;
        let width = 0.16 + 0.2 * l;
        let profile = (-0.5 * (t / width) * (t / width)).exp();
        let line = 1.0 + lines * (profile * 1.6 - 1.0);
        let third = spacing / 3.0;
        let (dark, light) = (1.0 - 0.5 * mask_amount, 1.0 + mask_amount);
        let mut m = [1.0f32; 3];
        if mask >= 0.5 && mask_amount > 0.0 {
            let (px, py) = (px + OFF_GRID[0], py + OFF_GRID[1]);
            let shift = if mask as u32 == 2 { (py / spacing).floor() % 2.0 * 1.5 } else { 0.0 };
            let idx = ((px / third + shift).floor() % 3.0) as usize;
            m = [dark; 3];
            m[idx] = light;
            if mask as u32 == 3 {
                let col = (px / spacing).floor() % 2.0;
                if fract((py + col * spacing) / (2.0 * spacing)) < 0.12 {
                    m = m.map(|v| v * (1.0 - 0.7 * mask_amount));
                }
            }
        }
        let bar = 1.0 - flicker * 0.12 * (0.5 + 0.5 * ((qy / fh - roll) * TAU).sin());
        let k = line * bar * bright;
        let out: [f32; 3] = std::array::from_fn(|i| {
            let v = c[i] * k * m[i];
            (1.0 - (1.0 - v) * (1.0 - 0.7 * glow_k * g[i])) * vignette * border
        });
        Rgba::from_straight(out, src.get(x, y).a)
    })
}

impl VideoFx for RetroScreen {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (sigma, k) = screen_settings(p, ctx, frame.height());
        let glow = gaussian_blur(frame, sigma);
        *frame = retro_screen(frame, &glow, k);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, h: u32) -> Option<FxKernel> {
        let (sigma, k) = screen_settings(p, ctx, h);
        Some(FxKernel::Layered { make: ("fx_copy", Vec::new()), spread: 0.0, sigma, join: ("fx_retro_screen", k.to_vec()) })
    }
}

// ---------------------------------------------------------------------------------------------
// Pixel art

const PIXEL_PALETTES: &[&str] = &[
    n_("Original colors"),
    n_("Black and white"),
    n_("Gray (4)"),
    n_("Green handheld (4)"),
    n_("Cyan and magenta (4)"),
    n_("Retro (16)"),
    n_("Sunset (8)"),
];

/// The colors of each palette but the first (which keeps the picture's colors, fewer levels).
const PALETTE_COLORS: &[&[[f32; 3]]] = &[
    &[[0.05, 0.05, 0.07], [0.96, 0.96, 0.94]],
    &[[0.08, 0.08, 0.08], [0.36, 0.36, 0.36], [0.66, 0.66, 0.66], [0.94, 0.94, 0.94]],
    &[[0.06, 0.22, 0.06], [0.19, 0.38, 0.19], [0.55, 0.67, 0.06], [0.61, 0.74, 0.06]],
    &[[0.0, 0.0, 0.0], [0.33, 1.0, 1.0], [1.0, 0.33, 1.0], [1.0, 1.0, 1.0]],
    &[
        [0.06, 0.06, 0.09],
        [0.16, 0.18, 0.33],
        [0.45, 0.15, 0.33],
        [0.1, 0.45, 0.32],
        [0.62, 0.33, 0.21],
        [0.36, 0.34, 0.32],
        [0.72, 0.71, 0.7],
        [0.98, 0.96, 0.9],
        [0.95, 0.2, 0.3],
        [1.0, 0.6, 0.15],
        [1.0, 0.9, 0.25],
        [0.35, 0.85, 0.3],
        [0.25, 0.65, 1.0],
        [0.5, 0.45, 0.7],
        [1.0, 0.5, 0.65],
        [1.0, 0.8, 0.65],
    ],
    &[[0.1, 0.05, 0.12], [0.3, 0.08, 0.25], [0.58, 0.14, 0.3], [0.85, 0.3, 0.3], [0.97, 0.52, 0.32], [1.0, 0.74, 0.4], [1.0, 0.9, 0.62], [0.99, 0.97, 0.88]],
];

const DITHERS: &[&str] = &[n_("None"), n_("Ordered"), n_("Noise")];

plugin!(PixelArt, "rveg.pixel_art", n_("Pixel art"), ARTISTIC, [
    ParamSpec::float("size", n_("Pixel size"), n_("px"), 1.0, 64.0, 6.0),
    ParamSpec::choice("palette", n_("Palette"), PIXEL_PALETTES, 0),
    ParamSpec::count("levels", n_("Levels per color"), 2.0, 16.0, 4.0),
    ParamSpec::choice("dither", n_("Dithering"), DITHERS, 1),
    ParamSpec::float("dither_amount", n_("Dithering amount"), "%", 0.0, 100.0, 60.0),
]);

/// Threshold of the 8 × 8 Bayer matrix at (`x`, `y`), in (0, 1) (`bayer8`).
pub fn bayer8(x: u32, y: u32) -> f32 {
    let mut v = 0u32;
    for k in 0..3 {
        let (xk, yk) = ((x >> k) & 1, (y >> k) & 1);
        v |= (((xk ^ yk) << 1) | yk) << (2 * (2 - k));
    }
    (v as f32 + 0.5) / 64.0
}

/// Block size (pixels), then: block size, palette, levels, dithering, its amount; and the
/// palette's colors.
fn pixel_settings(p: &Params, ctx: &FxContext) -> (u32, [f32; 5], Vec<f32>) {
    let size = (p.float("size", ctx.time) * ctx.scale).round().max(1.0) as u32;
    let palette = p.choice("palette") as usize;
    let table = match palette {
        0 => Vec::new(),
        i => PALETTE_COLORS[(i - 1).min(PALETTE_COLORS.len() - 1)].iter().flatten().copied().collect(),
    };
    let k = [size as f32, palette as f32, p.float("levels", ctx.time).round().max(2.0), p.choice("dither") as f32, percent(p, "dither_amount", ctx)];
    (size, k, table)
}

/// The nearest color of `table` to `c` (weighted by how the eye sees each channel), blended with
/// the next nearest when both are almost as near (`nearest_color`).
fn nearest_color(c: [f32; 3], table: &[f32]) -> [f32; 3] {
    let dist = |j: usize| {
        let d = [c[0] - table[3 * j], c[1] - table[3 * j + 1], c[2] - table[3 * j + 2]];
        0.299 * d[0] * d[0] + 0.587 * d[1] * d[1] + 0.114 * d[2] * d[2]
    };
    let (mut best, mut d1, mut next, mut d2) = (0, f32::MAX, 0, f32::MAX);
    for j in 0..table.len() / 3 {
        let d = dist(j);
        if d < d1 {
            (next, d2) = (best, d1);
            (best, d1) = (j, d);
        } else if d < d2 {
            (next, d2) = (j, d);
        }
    }
    let t = if d2 == f32::MAX { 1.0 } else { 0.5 + 0.5 * smooth01(((d2 - d1) / 1e-4).min(1.0)) };
    std::array::from_fn(|i| table[3 * next + i] + (table[3 * best + i] - table[3 * next + i]) * t)
}

/// The colors of a pixelated frame brought to a palette, or to so many levels per channel, with
/// a dithering pattern laid per block (`fx_pixel_art`): it spreads the colors over about the
/// distance between those of the palette.
pub fn pixel_art(src: &Frame, k: [f32; 5], table: &[f32]) -> Frame {
    let [size, palette, levels, dither, amount] = k;
    let size = size as u32;
    let spread = 1.0 / (((table.len() / 3).max(2) as f32).sqrt() - 0.5);
    par_frame(src.width(), src.height(), |x, y| {
        let (bx, by) = (x / size, y / size);
        let t = match dither as u32 {
            0 => 0.5,
            1 => bayer8(bx & 7, by & 7),
            _ => unit(hash3(bx, by, 0xd17e)),
        };
        let off = (t - 0.5) * amount;
        on_straight(src.get(x, y), |c| {
            if palette < 0.5 {
                let n = levels - 1.0;
                c.map(|v| (soft_round((v + off / n) * n) / n).clamp(0.0, 1.0))
            } else {
                nearest_color(c.map(|v| v + off * spread), table)
            }
        })
    })
}

impl VideoFx for PixelArt {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn thumbnail_scale(&self) -> Option<f32> {
        Some(0.5)
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (size, k, table) = pixel_settings(p, ctx);
        pixelate(frame, size);
        *frame = pixel_art(frame, k, &table);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (size, k, table) = pixel_settings(p, ctx);
        let colors = map_kernel("fx_pixel_art", vec![k[0], k[1], k[2], k[3], k[4], (table.len() / 3) as f32], table);
        Some(if size > 1 { FxKernel::Seq(vec![FxKernel::Pixelate { size }, colors]) } else { colors })
    }
}

// ---------------------------------------------------------------------------------------------
// Threshold and solarize

plugin!(Threshold, "rveg.threshold", n_("Threshold"), STYLIZE, [
    ParamSpec::float("level", n_("Threshold level"), "%", 0.0, 100.0, 50.0),
    ParamSpec::float("softness", n_("Softness"), "%", 0.0, 100.0, 5.0),
    ParamSpec::color("dark", n_("Dark color"), [0.0, 0.0, 0.0, 1.0]),
    ParamSpec::color("light", n_("Light color"), [1.0, 1.0, 1.0, 1.0]),
]);

fn threshold_settings(p: &Params, ctx: &FxContext) -> [f32; 8] {
    let (d, l) = (p.color("dark"), p.color("light"));
    [percent(p, "level", ctx), (percent(p, "softness", ctx) * 0.5).max(0.01), d[0], d[1], d[2], l[0], l[1], l[2]]
}

/// Two colors, the dark one below the level of luminance and the light one above, with a soft
/// step between them (`fx_threshold`).
pub fn threshold(frame: &mut Frame, k: [f32; 8]) {
    let [level, soft, dr, dg, db, lr, lg, lb] = k;
    let (dark, light) = ([dr, dg, db], [lr, lg, lb]);
    frame.map_straight(|c| {
        let t = smooth01(((luma(c) - level) / soft * 0.5 + 0.5).clamp(0.0, 1.0));
        std::array::from_fn(|i| dark[i] + (light[i] - dark[i]) * t)
    });
}

impl VideoFx for Threshold {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        threshold(frame, threshold_settings(p, ctx));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_threshold", threshold_settings(p, ctx).to_vec(), Vec::new()))
    }
}

plugin!(Solarize, "rveg.solarize", n_("Solarize"), STYLIZE, [ParamSpec::float("threshold", n_("Threshold"), "%", 0.0, 100.0, 50.0)]);

/// Each channel rises to the threshold, then is inverted above it, both halves stretched to the
/// whole range: the Sabattier effect of the darkroom (`fx_solarize`).
pub fn solarize(frame: &mut Frame, threshold: f32) {
    let t = threshold.clamp(0.02, 0.98);
    frame.map_straight(|c| c.map(|v| if v < t { v / t } else { (1.0 - v) / (1.0 - t) }));
}

impl VideoFx for Solarize {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        solarize(frame, percent(p, "threshold", ctx));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_solarize", vec![percent(p, "threshold", ctx).clamp(0.02, 0.98)], Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn run(fx: &dyn VideoFx, src: &Frame, v: &ParamValues) -> Frame {
        let mut f = src.clone();
        fx.apply(&mut f, &Params::new(fx.info().params, v), &FxContext::at(Time::from_seconds(1.0)));
        f
    }

    /// Dark on the left, light on the right, both noisy.
    fn noisy_halves() -> Frame {
        Frame::from_fn(64, 36, |x, y| {
            let n = (unit(hash3(x, y, 7)) - 0.5) * 0.2;
            let v = if x < 32 { 0.25 } else { 0.75 } + n;
            Rgba::rgb(v, v, v)
        })
    }

    fn mean_and_spread(f: &Frame, xs: std::ops::Range<u32>) -> (f32, f32) {
        let values: Vec<f32> = (4..32).flat_map(|y| xs.clone().map(move |x| (x, y))).map(|(x, y)| f.get(x, y).r).collect();
        let mean = values.iter().sum::<f32>() / values.len() as f32;
        let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / values.len() as f32;
        (mean, var.sqrt())
    }

    #[test]
    fn oil_paint_flattens_the_noise_and_keeps_the_edge() {
        let src = noisy_halves();
        let out = run(&OilPaint, &src, &values([("canvas", 0.0.into())]));
        let (before_dark, before_spread) = mean_and_spread(&src, 4..26);
        let (after_dark, after_spread) = mean_and_spread(&out, 4..26);
        assert!(after_spread < before_spread * 0.5, "the strokes are flat: {before_spread} → {after_spread}");
        assert!((after_dark - before_dark).abs() < 0.03);
        // The edge stays sharp: two pixels from it, each side keeps its own tone.
        let (left, right) = (out.get(30, 18).r, out.get(33, 18).r);
        assert!(left < 0.4 && right > 0.6, "edge: {left} | {right}");
    }

    #[test]
    fn watercolor_lightens_and_darkens_its_edges() {
        let src = Frame::from_fn(64, 36, |x, _| if x < 32 { Rgba::rgb(0.2, 0.3, 0.6) } else { Rgba::rgb(0.8, 0.7, 0.4) });
        let out = run(&Watercolor, &src, &values([("bleed", 0.0.into()), ("paper", 0.0.into()), ("wash", 50.0.into())]));
        assert!(out.get(8, 18).r > 0.2 && out.get(8, 18).b > 0.6, "the wash lightens: {:?}", out.get(8, 18));
        let flat = out.get(40, 18).luma();
        let edge = out.get(32, 18).luma();
        assert!(edge < flat - 0.03, "the pigment pools along the edge: {edge} vs {flat}");
    }

    #[test]
    fn halftone_inks_follow_the_darkness() {
        let ink_share = |gray: f32, inks: u32| {
            let src = Frame::from_fn(80, 80, |_, _| Rgba::rgb(gray, gray, gray));
            let out = run(&Halftone, &src, &values([("inks", ParamValue::Choice(inks)), ("size", 20.0.into()), ("softness", 0.0.into()), ("ink", ParamValue::Color([0.0, 0.0, 0.0, 1.0])), ("paper", ParamValue::Color([1.0, 1.0, 1.0, 1.0]))]));
            let inner = (10..70).flat_map(|y| (10..70).map(move |x| (x, y)));
            let n = 3600.0;
            (inner.map(|(x, y)| 1.0 - out.get(x, y).luma()).sum::<f32>() / n, out)
        };
        for inks in [0, 1] {
            let (light, _) = ink_share(0.85, inks);
            let (dark, out) = ink_share(0.3, inks);
            assert!((light - 0.15).abs() < 0.06, "inks {inks}: light gray covered {light}");
            assert!((dark - 0.7).abs() < 0.08, "inks {inks}: dark gray covered {dark}");
            // Dots: most pixels are ink or paper.
            let solid = (0..80).flat_map(|y| (0..80).map(move |x| (x, y))).filter(|&(x, y)| {
                let l = out.get(x, y).luma();
                !(0.1..=0.9).contains(&l)
            });
            assert!(solid.count() > 4000, "inks {inks}: printed in dots");
        }
    }

    #[test]
    fn the_retro_screen_draws_lines() {
        let src = Frame::from_fn(64, 48, |_, _| Rgba::rgb(0.5, 0.5, 0.5));
        let out = run(&RetroScreen, &src, &values([("curvature", 0.0.into()), ("glow", 0.0.into()), ("flicker", 0.0.into()), ("mask", ParamValue::Choice(0)), ("lines", 100.0.into())]));
        let row = |y: u32| out.get(32, y).r;
        // Lines 4 pixels apart: bright in their middle, dark between them.
        assert!(row(13) > 0.6 && row(14) > 0.6, "line: {} {}", row(13), row(14));
        assert!(row(16) < 0.35 && row(12) < 0.35, "gap: {} {}", row(16), row(12));
        // The aperture grille: stripes of red, green and blue.
        let out = run(&RetroScreen, &src, &values([("curvature", 0.0.into()), ("glow", 0.0.into()), ("flicker", 0.0.into()), ("lines", 0.0.into()), ("mask_amount", 100.0.into())]));
        let p = out.get(30, 20);
        assert!(p.r.max(p.g).max(p.b) > 0.7 && p.r.min(p.g).min(p.b) < 0.3, "{p:?}");
    }

    #[test]
    fn pixel_art_uses_the_palette_in_blocks() {
        let src = Frame::from_fn(64, 36, |x, y| Rgba::rgb(x as f32 / 63.0, y as f32 / 35.0, 0.5));
        let out = run(&PixelArt, &src, &values([("palette", ParamValue::Choice(3)), ("size", 4.0.into()), ("dither", ParamValue::Choice(0))]));
        let greens = PALETTE_COLORS[2];
        for y in 0..36 {
            for x in 0..64 {
                let p = out.get(x, y);
                let near = greens.iter().map(|g| (p.r - g[0]).abs() + (p.g - g[1]).abs() + (p.b - g[2]).abs()).fold(f32::MAX, f32::min);
                assert!(near < 0.02, "({x}, {y}) is not a palette color: {p:?}");
                assert_eq!(p, out.get(x / 4 * 4, y / 4 * 4), "({x}, {y}) differs from its block");
            }
        }
        // Ordered dithering mixes two colors in a flat area between them.
        let flat = Frame::from_fn(32, 32, |_, _| Rgba::rgb(0.5, 0.5, 0.5));
        let out = run(&PixelArt, &flat, &values([("palette", ParamValue::Choice(1)), ("size", 1.0.into()), ("dither_amount", 100.0.into())]));
        let white = (0..32).flat_map(|y| (0..32).map(move |x| (x, y))).filter(|&(x, y)| out.get(x, y).r > 0.5).count();
        assert!((400..=620).contains(&white), "about half white: {white}");
        assert_eq!(bayer8(0, 0), 0.5 / 64.0);
        assert_eq!(bayer8(1, 1), 16.5 / 64.0);
    }

    #[test]
    fn threshold_and_solarize() {
        let src = Frame::from_fn(10, 1, |x, _| Rgba::rgb(x as f32 / 9.0, x as f32 / 9.0, x as f32 / 9.0));
        let out = run(&Threshold, &src, &values([("softness", 0.0.into())]));
        assert!(out.get(2, 0).r < 0.01 && out.get(7, 0).r > 0.99);
        let out = run(&Solarize, &src, &values([]));
        assert!((out.get(0, 0).r).abs() < 1e-6 && (out.get(9, 0).r).abs() < 1e-6, "both ends dark");
        assert!(out.get(4, 0).r > 0.85 && out.get(5, 0).r > 0.85, "the middle bright");
    }
}
