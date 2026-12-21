//! Generate: effects that draw a picture of their own (gradients, fractal noise, grids, cells,
//! sunbursts, a fill), as After Effects' Generate category, DaVinci Resolve's generators and
//! CapCut's backgrounds. Each one draws it **in place of the picture, over it, under it (behind
//! a cut-out subject or a title), inside it (a title filled with a gradient) or mixed with it**
//! (added light, screen, multiply, overlay, soft light): see [`drawn`]. Dropped on an empty spot of
//! a track, the library makes a clip of its own from it (`VideoFx::generates`).
//!
//! The colors of a gradient are mixed in **OKLab** (Björn Ottosson's perceptual space): from blue
//! to orange, the middle is a clean pink and not a muddy grey, as Photoshop's "perceptual"
//! gradients; transparent stops take the color of their neighbor (the mix is weighted by
//! alpha). A gradient is dithered by a fraction of a level so that it does not band in 8 bits.
//!
//! The noise is **gradient noise in three dimensions** (Perlin's improved noise, its gradients
//! drawn from an integer hash identical on both engines): two for the picture, the third for its
//! evolution in time, so that it changes in place instead of sliding. Its octaves are turned
//! from one another, so that the lattice never shows. The same noise moves the picture in
//! **turbulent displace**.
//!
//! Every edge is smoothed over a pixel, measured from the shape's own geometry (a gradient's
//! seam, a ray, a grid line, the border between two cells), so that the picture never steps
//! and both engines agree.

use std::f32::consts::{SQRT_2, TAU};

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::artistic::OFF_GRID;
use crate::blend::{BlendMode, layer_pixel};
use crate::color::{display_decode, display_encode};
use crate::distort::{CENTER_X, CENTER_Y};
use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;
use crate::stylize::unit;
use crate::transition::{hash_u32, par_frame};
use crate::{Frame, Rgba};

const GENERATE: &str = n_("Generate");
const DISTORT: &str = n_("Distort");

fn map_kernel(entry: &'static str, params: Vec<f32>) -> FxKernel {
    FxKernel::Map { entry, params, table: Vec::new() }
}

fn smooth01(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// `x` − ⌊`x`⌋: a fraction of a turn or of a period, precise however long the clip.
fn turns(x: f64) -> f32 {
    x.rem_euclid(1.0) as f32
}

/// A position setting (% of the frame from its middle) in pixels along an axis `size` long.
fn at(p: &Params, id: &str, ctx: &FxContext, size: u32) -> f32 {
    (0.5 + p.float(id, ctx.time) / 100.0) * size as f32
}

// ---------------------------------------------------------------------------------------------
// Drawing the generated picture

const DRAWS: &[&str] = &[
    n_("Replace the picture"),
    n_("Over the picture"),
    n_("Under the picture"),
    n_("Inside the picture"),
    n_("Add light"),
    n_("Screen"),
    n_("Multiply"),
    n_("Overlay"),
    n_("Soft light"),
];

/// The blend modes of the last choices of [`DRAWS`].
const BLENDS: [BlendMode; 5] = [BlendMode::Add, BlendMode::Screen, BlendMode::Multiply, BlendMode::Overlay, BlendMode::SoftLight];

pub(crate) const fn draw_spec(default: u32) -> ParamSpec {
    ParamSpec::choice("draw", n_("Draw"), DRAWS, default)
}

/// How the picture is drawn (`gen_draw` reads them at K): its choice in [`DRAWS`], and the
/// graphics card's code of its blend mode.
pub(crate) fn draw_of(p: &Params) -> [f32; 2] {
    let d = p.choice("draw").min(DRAWS.len() as u32 - 1);
    let code = if d >= 4 { BLENDS[d as usize - 4].gpu() } else { 0.0 };
    [d as f32, code]
}

/// The generated pixel `g` drawn with the picture's pixel `d` (`gen_draw`): in its place, over
/// it, under it, inside it (through its alpha) or mixed with it by a blend mode.
pub fn drawn(draw: [f32; 2], d: Rgba, g: Rgba) -> Rgba {
    match draw[0] as u32 {
        0 => g,
        1 => g.over(d),
        2 => d.over(g),
        3 => g.scale(d.a),
        m => layer_pixel(BLENDS[(m as usize - 4).min(BLENDS.len() - 1)], d, g).over(d),
    }
}

/// The frame with `pixel` (at a pixel's center) drawn on it.
fn draw_frame(frame: &mut Frame, draw: [f32; 2], pixel: impl Fn(u32, u32) -> Rgba + Sync) {
    let src = &*frame;
    let out = par_frame(src.width(), src.height(), |x, y| drawn(draw, src.get(x, y), pixel(x, y)));
    *frame = out;
}

// ---------------------------------------------------------------------------------------------
// Colors in OKLab

/// Linear sRGB → LMS, then the cube roots → OKLab, and back (Björn Ottosson).
const TO_LMS: [f64; 9] = [0.412_221_470_8, 0.536_332_536_3, 0.051_445_992_9, 0.211_903_498_2, 0.680_699_545_1, 0.107_396_956_6, 0.088_302_461_9, 0.281_718_837_6, 0.629_978_700_5];
const TO_LAB: [f64; 9] = [0.210_454_255_3, 0.793_617_785, -0.004_072_046_8, 1.977_998_495_1, -2.428_592_205, 0.450_593_709_9, 0.025_904_037_1, 0.782_771_766_2, -0.808_675_766];
const FROM_LAB: [f64; 9] = [1.0, 0.396_337_777_4, 0.215_803_757_3, 1.0, -0.105_561_345_8, -0.063_854_172_8, 1.0, -0.089_484_177_5, -1.291_485_548];
const FROM_LMS: [f64; 9] = [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2, -1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5, -0.004_196_086_3, -0.703_418_614_7, 1.707_614_701];

fn mat(m: &[f64; 9], v: [f32; 3]) -> [f32; 3] {
    let r = |i: usize| m[3 * i] as f32 * v[0] + m[3 * i + 1] as f32 * v[1] + m[3 * i + 2] as f32 * v[2];
    [r(0), r(1), r(2)]
}

/// A color setting (straight, display values) as a stop to mix: OKLab times alpha, and alpha.
pub fn stop(c: [f32; 4]) -> [f32; 4] {
    let lms = mat(&TO_LMS, [display_decode(c[0]), display_decode(c[1]), display_decode(c[2])]);
    let lab = mat(&TO_LAB, lms.map(f32::cbrt));
    let a = c[3].clamp(0.0, 1.0);
    [lab[0] * a, lab[1] * a, lab[2] * a, a]
}

fn mix4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
}

/// A mix of stops back to a premultiplied pixel, its straight color moved by `dither` (`lab_color`).
fn lab_color(m: [f32; 4], dither: f32) -> Rgba {
    if m[3] <= 1e-6 {
        return Rgba::TRANSPARENT;
    }
    let lab = [m[0] / m[3], m[1] / m[3], m[2] / m[3]];
    let lms = mat(&FROM_LAB, lab).map(|v| v * v * v);
    let rgb = mat(&FROM_LMS, lms).map(|v| display_encode(v) + dither);
    Rgba::from_straight(rgb, m[3])
}

/// Stops `k[at..]` (4 values each, `n` of them) at `t` from 0 to 1, evenly spaced (`stops_at`).
fn stops_at(k: &[f32], at: usize, n: usize, t: f32) -> [f32; 4] {
    let s = |i: usize| [k[at + 4 * i], k[at + 4 * i + 1], k[at + 4 * i + 2], k[at + 4 * i + 3]];
    let n = n.max(2);
    let seg = t.clamp(0.0, 1.0) * (n - 1) as f32;
    let i = (seg.floor() as usize).min(n - 2);
    mix4(s(i), s(i + 1), seg - i as f32)
}

/// A triangular dither of about a level in 8 bits, the same at every frame (`dither_at`).
fn dither_at(x: u32, y: u32) -> f32 {
    let h = hash_u32(x ^ hash_u32(y ^ 0x2c1b_3c6d));
    (unit(h) - unit(hash_u32(h))) / 255.0
}

// ---------------------------------------------------------------------------------------------
// Gradient

const SHAPES: &[&str] = &[n_("Linear"), n_("Radial"), n_("Angular"), n_("Diamond"), n_("Four corners")];
const REPEATS: &[&str] = &[n_("None"), n_("Repeat"), n_("Mirror")];

plugin!(Gradient, "rveg.gradient", n_("Gradient"), GENERATE, [
    ParamSpec::choice("shape", n_("Shape"), SHAPES, 0),
    ParamSpec::float("start_x", n_("Start X"), "%", -150.0, 150.0, 0.0),
    ParamSpec::float("start_y", n_("Start Y"), "%", -150.0, 150.0, -50.0),
    ParamSpec::float("end_x", n_("End X"), "%", -150.0, 150.0, 0.0),
    ParamSpec::float("end_y", n_("End Y"), "%", -150.0, 150.0, 50.0),
    ParamSpec::count("colors", n_("Colors"), 2.0, 4.0, 2.0),
    ParamSpec::color("color_1", n_("Color 1"), [0.1, 0.12, 0.4, 1.0]),
    ParamSpec::color("color_2", n_("Color 2"), [0.96, 0.5, 0.45, 1.0]),
    ParamSpec::color("color_3", n_("Color 3"), [1.0, 0.82, 0.45, 1.0]),
    ParamSpec::color("color_4", n_("Color 4"), [0.35, 0.8, 0.85, 1.0]),
    ParamSpec::choice("repeat", n_("Repeat"), REPEATS, 0),
    draw_spec(0),
]);

/// The values of a gradient (`fx_gradient` reads them at K): how it is drawn, shape, repeat,
/// number of stops, start and end (pixels), then four stops ([`stop`]).
pub const GRADIENT_LEN: usize = 25;

impl Gradient {
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; GRADIENT_LEN] {
        let mut k = [0f32; GRADIENT_LEN];
        k[..2].copy_from_slice(&draw_of(p));
        k[2] = p.choice("shape").min(SHAPES.len() as u32 - 1) as f32;
        k[3] = p.choice("repeat").min(2) as f32;
        k[4] = p.float("colors", ctx.time).round().clamp(2.0, 4.0);
        k[5..9].copy_from_slice(&[at(p, "start_x", ctx, w), at(p, "start_y", ctx, h), at(p, "end_x", ctx, w), at(p, "end_y", ctx, h)]);
        for (i, id) in ["color_1", "color_2", "color_3", "color_4"].into_iter().enumerate() {
            k[9 + 4 * i..13 + 4 * i].copy_from_slice(&stop(p.color(id)));
        }
        k
    }
}

/// A gradient's pixel centered at (`x`, `y`) on a `w` × `h` frame (`gradient_at`), before its
/// dither.
pub fn gradient_at(k: &[f32; GRADIENT_LEN], w: f32, h: f32, x: f32, y: f32) -> [f32; 4] {
    let (shape, repeat) = (k[2] as u32, k[3] as u32);
    let n = k[4] as usize;
    if shape == 4 {
        let (u, v) = ((x / w).clamp(0.0, 1.0), (y / h).clamp(0.0, 1.0));
        let s = |i: usize| [k[9 + 4 * i], k[10 + 4 * i], k[11 + 4 * i], k[12 + 4 * i]];
        return mix4(mix4(s(0), s(1), u), mix4(s(3), s(2), u), v);
    }
    let (dx, dy) = (k[7] - k[5], k[8] - k[6]);
    let len = (dx * dx + dy * dy).sqrt().max(1e-3);
    let (px, py) = (x - k[5], y - k[6]);
    // Where the pixel is along the gradient, and how fast that changes per pixel.
    let (t, slope) = match shape {
        0 => ((px * dx + py * dy) / (len * len), 1.0 / len),
        1 => ((px * px + py * py).sqrt() / len, 1.0 / len),
        2 => {
            let a = (dx * py - dy * px).atan2(dx * px + dy * py) / TAU;
            (a - a.floor(), 1.0 / (TAU * (px * px + py * py).sqrt()).max(1e-3))
        }
        _ => {
            let (ux, uy) = (dx / len, dy / len);
            (((px * ux + py * uy).abs() + (py * ux - px * uy).abs()) / len, SQRT_2 / len)
        }
    };
    let (u, wraps) = if shape == 2 {
        (t, true)
    } else {
        match repeat {
            1 => (t - t.floor(), true),
            2 => {
                let m = t - 2.0 * (t * 0.5).floor();
                (if m > 1.0 { 2.0 - m } else { m }, false)
            }
            _ => (t.clamp(0.0, 1.0), false),
        }
    };
    let c = stops_at(k, 9, n, u);
    // The seam where the gradient starts again, smoothed over a pixel.
    let e = u.min(1.0 - u) / slope;
    if wraps && e < 0.5 {
        let other = stops_at(k, 9, n, if u < 0.5 { 1.0 } else { 0.0 });
        return mix4(c, other, 0.5 - e);
    }
    c
}

impl VideoFx for Gradient {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (w, h) = (frame.width(), frame.height());
        let k = Self::settings(p, ctx, w, h);
        draw_frame(frame, [k[0], k[1]], |x, y| lab_color(gradient_at(&k, w as f32, h as f32, x as f32 + 0.5, y as f32 + 0.5), dither_at(x, y)));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_gradient", Self::settings(p, ctx, w, h).to_vec()))
    }
    fn generates(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Gradient noise

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// One of Perlin's twelve gradient directions (with four repeated), dotted with (`x`, `y`, `z`).
fn grad(h: u32, x: f32, y: f32, z: f32) -> f32 {
    let h = h & 15;
    let u = if h < 8 { x } else { y };
    let v = if h < 4 {
        y
    } else if h == 12 || h == 14 {
        x
    } else {
        z
    };
    (if h & 1 == 0 { u } else { -u }) + (if h & 2 == 0 { v } else { -v })
}

/// Gradient noise in three dimensions, about −1 to 1, 0 on the integer lattice (`gnoise`).
pub fn gnoise(x: f32, y: f32, z: f32, salt: u32) -> f32 {
    let (xi, yi, zi) = (x.floor(), y.floor(), z.floor());
    let (fx, fy, fz) = (x - xi, y - yi, z - zi);
    let (ix, iy, iz) = (xi as i32 as u32, yi as i32 as u32, zi as i32 as u32);
    let hz = [hash_u32(iz ^ salt), hash_u32(iz.wrapping_add(1) ^ salt)];
    let corner = |i: u32, j: u32, k: usize| {
        let h = hash_u32(ix.wrapping_add(i) ^ hash_u32(iy.wrapping_add(j) ^ hz[k]));
        grad(h, fx - i as f32, fy - j as f32, fz - k as f32)
    };
    let (u, v, w) = (fade(fx), fade(fy), fade(fz));
    let near = lerp(lerp(corner(0, 0, 0), corner(1, 0, 0), u), lerp(corner(0, 1, 0), corner(1, 1, 0), u), v);
    let far = lerp(lerp(corner(0, 0, 1), corner(1, 0, 1), u), lerp(corner(0, 1, 1), corner(1, 1, 1), u), v);
    lerp(near, far, w)
}

const NOISES: &[&str] = &[n_("Soft"), n_("Turbulent"), n_("Ridged"), n_("Marble")];

/// `octaves` of noise at (`x`, `y`, `z`), each twice as fine as the last and turned from it, by
/// `kind` ([`NOISES`]), weighted by `detail` from one octave to the next (`fractal`): about 0 to 1.
pub fn fractal(x: f32, y: f32, z: f32, octaves: u32, detail: f32, kind: u32, salt: u32) -> f32 {
    let (mut px, mut py, mut pz) = (x, y, z);
    let (mut sum, mut amp, mut norm) = (0.0, 1.0, 0.0);
    for o in 0..octaves {
        let n = gnoise(px, py, pz, salt.wrapping_add(o));
        sum += amp
            * match kind {
                1 => n.abs(),
                2 => (1.0 - n.abs()) * (1.0 - n.abs()),
                _ => n,
            };
        norm += amp;
        amp *= detail;
        (px, py, pz) = (1.6 * px - 1.2 * py + 17.3, 1.2 * px + 1.6 * py + 9.1, 2.0 * pz + 3.7);
    }
    let v = sum / norm;
    match kind {
        0 => 0.5 + 0.9 * v,
        1 => 1.8 * v,
        2 => v,
        _ => 0.5 + 0.5 * (std::f32::consts::PI * (0.5 * x + 4.0 * v)).sin(),
    }
}

/// The noise's cell (pixels), its drift and evolution now (cells): for a frame `h` high.
fn noise_place(p: &Params, ctx: &FxContext, h: u32, size_id: &str, base: f32) -> (f32, f32, f32, f32) {
    let t = ctx.time;
    let cell = (base * h as f32 * p.float(size_id, t) / 100.0).max(0.5);
    let now = t.seconds();
    // Drift in % of the frame's height per second, evolution in cells per second.
    let drift = |id: &str| -((p.float(id, t) / 100.0) as f64 * now * h as f64 / cell as f64) as f32;
    let z = ((p.float("speed", t) / 100.0) as f64 * now) as f32;
    (cell, drift("scroll_x"), drift("scroll_y"), z)
}

// ---------------------------------------------------------------------------------------------
// Fractal noise

plugin!(FractalNoise, "rveg.fractal_noise", n_("Fractal noise"), GENERATE, [
    ParamSpec::choice("kind", n_("Kind"), NOISES, 0),
    ParamSpec::float("size", n_("Size"), "%", 5.0, 1000.0, 100.0),
    ParamSpec::count("complexity", n_("Complexity"), 1.0, 10.0, 6.0),
    ParamSpec::float("detail", n_("Detail"), "%", 0.0, 100.0, 50.0),
    ParamSpec::float("contrast", n_("Contrast"), "%", 0.0, 400.0, 100.0),
    ParamSpec::float("brightness", n_("Brightness"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("speed", n_("Evolution speed"), "%", -500.0, 500.0, 40.0),
    ParamSpec::float("scroll_x", n_("Scroll X"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::float("scroll_y", n_("Scroll Y"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::color("color_1", n_("Color 1"), [0.0, 0.0, 0.0, 1.0]),
    ParamSpec::color("color_2", n_("Color 2"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::count("seed", n_("Seed"), 0.0, 999.0, 1.0),
    draw_spec(0),
]);

/// The values of fractal noise (`fx_fractal_noise` reads them at K): how it is drawn, kind,
/// octaves, detail, contrast, brightness, cell (pixels), drift x and y and evolution (cells),
/// seed, then two stops ([`stop`]).
pub const NOISE_LEN: usize = 20;

impl FractalNoise {
    fn settings(p: &Params, ctx: &FxContext, h: u32) -> [f32; NOISE_LEN] {
        let t = ctx.time;
        let (cell, ox, oy, z) = noise_place(p, ctx, h, "size", 0.3);
        let mut k = [0f32; NOISE_LEN];
        k[..2].copy_from_slice(&draw_of(p));
        k[2..12].copy_from_slice(&[
            p.choice("kind").min(3) as f32,
            p.float("complexity", t).round().clamp(1.0, 10.0),
            p.float("detail", t).clamp(0.0, 100.0) / 100.0,
            p.float("contrast", t).max(0.0) / 100.0,
            p.float("brightness", t) / 100.0,
            cell,
            ox,
            oy,
            z,
            p.float("seed", t).round().clamp(0.0, 999.0),
        ]);
        k[12..16].copy_from_slice(&stop(p.color("color_1")));
        k[16..20].copy_from_slice(&stop(p.color("color_2")));
        k
    }
}

/// The noise's value at the pixel centered at (`x`, `y`) on a `w` × `h` frame (`noise_at`), 0 to 1.
pub fn noise_at(k: &[f32; NOISE_LEN], w: f32, h: f32, x: f32, y: f32) -> f32 {
    let (nx, ny) = ((x - 0.5 * w) / k[7] + k[8], (y - 0.5 * h) / k[7] + k[9]);
    let v = fractal(nx, ny, k[10], k[3] as u32, k[4], k[2] as u32, 1000 * k[11] as u32);
    ((v - 0.5) * k[5] + 0.5 + k[6]).clamp(0.0, 1.0)
}

impl VideoFx for FractalNoise {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (w, h) = (frame.width() as f32, frame.height() as f32);
        let k = Self::settings(p, ctx, frame.height());
        draw_frame(frame, [k[0], k[1]], |x, y| lab_color(stops_at(&k, 12, 2, noise_at(&k, w, h, x as f32 + 0.5, y as f32 + 0.5)), 0.0));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_fractal_noise", Self::settings(p, ctx, h).to_vec()))
    }
    fn generates(&self) -> bool {
        true
    }
    /// Its finest octaves are a pixel of the project: on a thumbnail they would be grey.
    fn thumbnail_scale(&self) -> Option<f32> {
        Some(0.5)
    }
}

// ---------------------------------------------------------------------------------------------
// Turbulent displace

plugin!(TurbulentDisplace, "rveg.turbulent_displace", n_("Turbulent displace"), DISTORT, [
    ParamSpec::float("amount", n_("Amount"), n_("px"), 0.0, 300.0, 25.0),
    ParamSpec::float("size", n_("Size"), "%", 5.0, 1000.0, 100.0),
    ParamSpec::count("complexity", n_("Complexity"), 1.0, 6.0, 2.0),
    ParamSpec::float("speed", n_("Evolution speed"), "%", -500.0, 500.0, 40.0),
    ParamSpec::float("scroll_x", n_("Scroll X"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::float("scroll_y", n_("Scroll Y"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::count("seed", n_("Seed"), 0.0, 999.0, 1.0),
]);

impl TurbulentDisplace {
    /// Amount and cell (pixels), octaves, drift x and y and evolution (cells), seed
    /// (`fx_turbulent`); `None` when nothing moves.
    fn settings(p: &Params, ctx: &FxContext, h: u32) -> Option<[f32; 7]> {
        let t = ctx.time;
        let amount = p.float("amount", t).max(0.0) * ctx.scale;
        if amount < 1e-3 {
            return None;
        }
        let (cell, ox, oy, z) = noise_place(p, ctx, h, "size", 0.2);
        Some([amount, cell, p.float("complexity", t).round().clamp(1.0, 6.0), ox, oy, z, p.float("seed", t).round().clamp(0.0, 999.0)])
    }
}

/// How far the pixel centered at (`x`, `y`) takes its color from (`turbulent_at`).
pub fn turbulent_at(k: &[f32; 7], w: f32, h: f32, x: f32, y: f32) -> (f32, f32) {
    let (nx, ny) = ((x - 0.5 * w) / k[1] + k[3], (y - 0.5 * h) / k[1] + k[4]);
    let salt = 1000 * k[6] as u32 + 77;
    let octaves = k[2] as u32;
    let dx = fractal(nx, ny, k[5], octaves, 0.5, 0, salt) - 0.5;
    let dy = fractal(nx + 31.7, ny + 47.3, k[5], octaves, 0.5, 0, salt.wrapping_add(40)) - 0.5;
    (1.6 * k[0] * dx, 1.6 * k[0] * dy)
}

impl VideoFx for TurbulentDisplace {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(k) = Self::settings(p, ctx, frame.height()) {
            let src = &*frame;
            let (w, h) = (src.width() as f32, src.height() as f32);
            let out = par_frame(src.width(), src.height(), |x, y| {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let (dx, dy) = turbulent_at(&k, w, h, px, py);
                src.sample_mirror(px + dx, py + dy)
            });
            *frame = out;
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, h: u32) -> Option<FxKernel> {
        Some(Self::settings(p, ctx, h).map_or(FxKernel::Identity, |k| map_kernel("fx_turbulent", k.to_vec())))
    }
}

// ---------------------------------------------------------------------------------------------
// Grid

const PATTERNS: &[&str] = &[n_("Lines"), n_("Dots"), n_("Checkerboard"), n_("Graph paper")];

plugin!(Grid, "rveg.grid", n_("Grid"), GENERATE, [
    ParamSpec::choice("pattern", n_("Pattern"), PATTERNS, 0),
    ParamSpec::float("size", n_("Cell size"), n_("px"), 4.0, 1000.0, 80.0),
    ParamSpec::float("thickness", n_("Thickness"), n_("px"), 0.5, 200.0, 2.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
    CENTER_X,
    CENTER_Y,
    ParamSpec::float("scroll_x", n_("Scroll X"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::float("scroll_y", n_("Scroll Y"), "%/s", -400.0, 400.0, 0.0),
    ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 0.7]),
    ParamSpec::color("background", n_("Background"), [0.0, 0.0, 0.0, 0.0]),
    draw_spec(1),
]);

/// The values of a grid (`fx_grid` reads them at K): how it is drawn, pattern, cell and
/// thickness (pixels), cosine and sine of its turn, its anchor and offset along both its axes
/// (pixels), then its color and background (premultiplied).
pub const GRID_LEN: usize = 19;

impl Grid {
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; GRID_LEN] {
        let t = ctx.time;
        let size = (p.float("size", t) * ctx.scale).max(0.5);
        let a = p.float("rotation", t).to_radians();
        // A period of every pattern: a cell, two (checkerboard), five (graph paper).
        let offset = |id: &str| (((p.float(id, t) / 100.0) as f64 * ctx.time.seconds()).rem_euclid(10.0) as f32) * size;
        let mut k = [0f32; GRID_LEN];
        k[..2].copy_from_slice(&draw_of(p));
        k[2..11].copy_from_slice(&[
            p.choice("pattern").min(3) as f32,
            size,
            (p.float("thickness", t) * ctx.scale).max(0.05),
            a.cos(),
            a.sin(),
            at(p, "center_x", ctx, w),
            at(p, "center_y", ctx, h),
            offset("scroll_x"),
            offset("scroll_y"),
        ]);
        let premul = |c: [f32; 4]| Rgba::with_alpha(c[0], c[1], c[2], c[3].clamp(0.0, 1.0));
        let (c, b) = (premul(p.color("color")), premul(p.color("background")));
        k[11..19].copy_from_slice(&[c.r, c.g, c.b, c.a, b.r, b.g, b.b, b.a]);
        k
    }
}

/// How much of a line `th` pixels thick covers a pixel whose center is `d` pixels from its middle.
fn line_cover(d: f32, th: f32) -> f32 {
    (0.5 * th + 0.5 - d).min(th).clamp(0.0, 1.0)
}

/// Distance (pixels) from `u` to the nearest multiple of `size`, and on which side.
fn to_line(u: f32, size: f32) -> f32 {
    let f = u / size + 0.5;
    (f - f.floor() - 0.5) * size
}

/// A square wave of period two cells, ±1, through 0 over a pixel at its edges.
fn checker_wave(u: f32, size: f32) -> f32 {
    let f = u / size;
    let i = f.floor();
    let sign = 1.0 - 2.0 * (i - 2.0 * (i * 0.5).floor());
    let e = (f - i).min(1.0 - (f - i)) * size;
    sign * (2.0 * e).clamp(0.0, 1.0)
}

/// How much of the grid's color covers the pixel centered at (`x`, `y`) (`grid_at`).
pub fn grid_at(k: &[f32; GRID_LEN], x: f32, y: f32) -> f32 {
    let (size, th, c, s) = (k[3], k[4], k[5], k[6]);
    let (dx, dy) = (x - k[7], y - k[8]);
    let u = c * dx + s * dy + k[9];
    let v = c * dy - s * dx + k[10];
    match k[2] as u32 {
        0 => line_cover(to_line(u, size).abs(), th).max(line_cover(to_line(v, size).abs(), th)),
        1 => {
            let (du, dv) = (to_line(u, size), to_line(v, size));
            line_cover((du * du + dv * dv).sqrt(), th)
        }
        2 => 0.5 + 0.5 * checker_wave(u, size) * checker_wave(v, size),
        _ => {
            let minor = line_cover(to_line(u, size).abs(), th).max(line_cover(to_line(v, size).abs(), th));
            let major = line_cover(to_line(u, 5.0 * size).abs(), 2.0 * th).max(line_cover(to_line(v, 5.0 * size).abs(), 2.0 * th));
            (0.45 * minor).max(major)
        }
    }
}

impl VideoFx for Grid {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = Self::settings(p, ctx, frame.width(), frame.height());
        let color = Rgba { r: k[11], g: k[12], b: k[13], a: k[14] };
        let back = Rgba { r: k[15], g: k[16], b: k[17], a: k[18] };
        draw_frame(frame, [k[0], k[1]], |x, y| back.lerp(color, grid_at(&k, x as f32 + 0.5, y as f32 + 0.5)));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_grid", Self::settings(p, ctx, w, h).to_vec()))
    }
    fn generates(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Cells

const CELL_STYLES: &[&str] = &[n_("Bubbles"), n_("Crystals"), n_("Outlines"), n_("Mosaic")];

plugin!(Cells, "rveg.cells", n_("Cells"), GENERATE, [
    ParamSpec::choice("style", n_("Style"), CELL_STYLES, 0),
    ParamSpec::float("size", n_("Cell size"), n_("px"), 8.0, 1000.0, 120.0),
    ParamSpec::float("randomness", n_("Randomness"), "%", 0.0, 100.0, 85.0),
    ParamSpec::float("speed", n_("Speed"), "%", 0.0, 400.0, 30.0),
    ParamSpec::float("thickness", n_("Thickness"), n_("px"), 0.5, 100.0, 3.0),
    ParamSpec::float("contrast", n_("Contrast"), "%", 0.0, 400.0, 100.0),
    ParamSpec::float("brightness", n_("Brightness"), "%", -100.0, 100.0, 0.0),
    ParamSpec::color("color_1", n_("Color 1"), [0.06, 0.1, 0.22, 1.0]),
    ParamSpec::color("color_2", n_("Color 2"), [0.45, 0.85, 1.0, 1.0]),
    ParamSpec::count("seed", n_("Seed"), 0.0, 999.0, 1.0),
    draw_spec(0),
]);

/// The values of cells (`fx_cells` reads them at K): how they are drawn, style, cell (pixels),
/// randomness, phase of their motion (turns), thickness (pixels), contrast, seed, the lattice's
/// origin (pixels), two stops ([`stop`]), then brightness.
pub const CELLS_LEN: usize = 20;

impl Cells {
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; CELLS_LEN] {
        let t = ctx.time;
        let mut k = [0f32; CELLS_LEN];
        k[..2].copy_from_slice(&draw_of(p));
        k[2..11].copy_from_slice(&[
            p.choice("style").min(3) as f32,
            (p.float("size", t) * ctx.scale).max(1.0),
            p.float("randomness", t).clamp(0.0, 100.0) / 100.0,
            turns((p.float("speed", t) / 100.0) as f64 * 0.25 * t.seconds()),
            (p.float("thickness", t) * ctx.scale).max(0.05),
            p.float("contrast", t).max(0.0) / 100.0,
            p.float("seed", t).round().clamp(0.0, 999.0),
            0.5 * w as f32 + OFF_GRID[0],
            0.5 * h as f32 + OFF_GRID[1],
        ]);
        k[11..15].copy_from_slice(&stop(p.color("color_1")));
        k[15..19].copy_from_slice(&stop(p.color("color_2")));
        k[19] = p.float("brightness", t) / 100.0;
        k
    }
}

/// The point of cell (`i`, `j`) within it, 0 to 1 (`cell_point`), and its random number.
fn cell_point(k: &[f32; CELLS_LEN], i: i32, j: i32) -> (f32, f32, u32) {
    let h = hash_u32(i as u32 ^ hash_u32(j as u32 ^ hash_u32(k[8] as u32 ^ 0x6d2b_79f5)));
    let r = k[4];
    let phase = TAU * (unit(hash_u32(h ^ 0x1b87)) + k[5]);
    let px = 0.5 + r * (unit(h) - 0.5) + 0.25 * r * phase.cos();
    let py = 0.5 + r * (unit(hash_u32(h)) - 0.5) + 0.25 * r * phase.sin();
    (px.clamp(0.02, 0.98), py.clamp(0.02, 0.98), h)
}

/// The cells' value at the pixel centered at (`x`, `y`) (`cells_at`), 0 to 1.
pub fn cells_at(k: &[f32; CELLS_LEN], x: f32, y: f32) -> f32 {
    let size = k[3];
    let (gx, gy) = ((x - k[9]) / size, (y - k[10]) / size);
    let (cx, cy) = (gx.floor(), gy.floor());
    let (mut d1, mut d2, mut id1, mut id2) = (9.0f32, 9.0f32, 0u32, 0u32);
    for j in -1..=1 {
        for i in -1..=1 {
            let (ci, cj) = (cx as i32 + i, cy as i32 + j);
            let (px, py, h) = cell_point(k, ci, cj);
            let (ddx, ddy) = (ci as f32 + px - gx, cj as f32 + py - gy);
            let d = (ddx * ddx + ddy * ddy).sqrt();
            if d < d1 {
                (d2, id2) = (d1, id1);
                (d1, id1) = (d, h);
            } else if d < d2 {
                (d2, id2) = (d, h);
            }
        }
    }
    // How far the pixel is from the border of its cell (pixels).
    let edge = 0.5 * (d2 - d1) * size;
    let v = match k[2] as u32 {
        0 => {
            let r = (d1 / 0.7).min(1.0);
            1.0 - r * r
        }
        1 => (2.0 * (d2 - d1)).clamp(0.0, 1.0),
        2 => line_cover(edge, k[6]),
        _ => {
            let (v1, v2) = (unit(hash_u32(id1 ^ 0x51ed)), unit(hash_u32(id2 ^ 0x51ed)));
            v1 + (v2 - v1) * 0.5 * (1.0 - 2.0 * edge).clamp(0.0, 1.0)
        }
    };
    ((v - 0.5) * k[7] + 0.5 + k[19]).clamp(0.0, 1.0)
}

impl VideoFx for Cells {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = Self::settings(p, ctx, frame.width(), frame.height());
        draw_frame(frame, [k[0], k[1]], |x, y| lab_color(stops_at(&k, 11, 2, cells_at(&k, x as f32 + 0.5, y as f32 + 0.5)), 0.0));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_cells", Self::settings(p, ctx, w, h).to_vec()))
    }
    fn generates(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Sunburst

plugin!(Sunburst, "rveg.sunburst", n_("Sunburst"), GENERATE, [
    ParamSpec::count("rays", n_("Rays"), 2.0, 64.0, 16.0),
    ParamSpec::float("width", n_("Ray width"), "%", 5.0, 95.0, 50.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
    ParamSpec::float("spin", n_("Spin speed"), "°/s", -360.0, 360.0, 10.0),
    ParamSpec::float("twist", n_("Twist"), "°", -720.0, 720.0, 0.0),
    ParamSpec::float("softness", n_("Softness"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("glow", n_("Center glow"), "%", 0.0, 100.0, 35.0),
    CENTER_X,
    CENTER_Y,
    ParamSpec::color("color_1", n_("Ray color"), [1.0, 0.8, 0.3, 1.0]),
    ParamSpec::color("color_2", n_("Color between"), [1.0, 0.56, 0.18, 1.0]),
    draw_spec(0),
]);

/// The values of a sunburst (`fx_sunburst` reads them at K): how it is drawn, rays, their width
/// (fraction of a period), turn (turns), twist (turns per pixel), softness, glow, center
/// (pixels), the frame's height, then two stops ([`stop`]: between the rays, on them).
pub const SUNBURST_LEN: usize = 20;

impl Sunburst {
    fn settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; SUNBURST_LEN] {
        let t = ctx.time;
        let turn = turns((p.float("rotation", t) / 360.0) as f64 + (p.float("spin", t) / 360.0) as f64 * t.seconds());
        let mut k = [0f32; SUNBURST_LEN];
        k[..2].copy_from_slice(&draw_of(p));
        k[2..12].copy_from_slice(&[
            p.float("rays", t).round().clamp(2.0, 64.0),
            p.float("width", t).clamp(5.0, 95.0) / 100.0,
            turn,
            p.float("twist", t) / 360.0 / h.max(1) as f32,
            p.float("softness", t).clamp(0.0, 100.0) / 100.0,
            p.float("glow", t).clamp(0.0, 100.0) / 100.0,
            at(p, "center_x", ctx, w),
            at(p, "center_y", ctx, h),
            h as f32,
            0.0,
        ]);
        k[12..16].copy_from_slice(&stop(p.color("color_2")));
        k[16..20].copy_from_slice(&stop(p.color("color_1")));
        k
    }
}

/// How much of a ray covers the pixel centered at (`x`, `y`), and how far it is from the
/// center (`sunburst_at`).
pub fn sunburst_at(k: &[f32; SUNBURST_LEN], x: f32, y: f32) -> (f32, f32) {
    let (dx, dy) = (x - k[8], y - k[9]);
    let r = (dx * dx + dy * dy).sqrt();
    let (rays, width) = (k[2], k[3]);
    let a = dy.atan2(dx) / TAU + k[4] + k[5] * r;
    let f = a * rays;
    let s = f - f.floor();
    // Distance to the nearest edge of a ray, as a fraction of a period, then in pixels along the
    // circle; inside a ray, positive.
    let e = if s < width { s.min(width - s) } else { -(s - width).min(1.0 - s) };
    let period = TAU * r / rays;
    let soft = 1.0 + k[6] * 0.5 * width.min(1.0 - width) * period;
    ((0.5 + e * period / soft).clamp(0.0, 1.0), r)
}

/// The sunburst's pixel: its rays, brightened toward the center by its glow.
fn sunburst_color(k: &[f32; SUNBURST_LEN], x: f32, y: f32) -> Rgba {
    let (cover, r) = sunburst_at(k, x, y);
    let c = lab_color(stops_at(k, 12, 2, cover), 0.0);
    let g = k[7] * (1.0 - smooth01((r / (0.75 * k[10])).min(1.0)));
    Rgba::from_straight(c.straight().map(|v| v + (1.0 - v) * g), c.a)
}

impl VideoFx for Sunburst {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = Self::settings(p, ctx, frame.width(), frame.height());
        draw_frame(frame, [k[0], k[1]], |x, y| sunburst_color(&k, x as f32 + 0.5, y as f32 + 0.5));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_sunburst", Self::settings(p, ctx, w, h).to_vec()))
    }
    fn generates(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Fill

plugin!(Fill, "rveg.fill", n_("Fill"), GENERATE, [
    ParamSpec::color("color", n_("Color"), [1.0, 0.8, 0.3, 1.0]),
    draw_spec(3),
]);

impl Fill {
    /// How it is drawn, then its color (premultiplied) (`fx_fill`).
    fn settings(p: &Params) -> [f32; 6] {
        let [d, code] = draw_of(p);
        let c = p.color("color");
        let c = Rgba::with_alpha(c[0], c[1], c[2], c[3].clamp(0.0, 1.0));
        [d, code, c.r, c.g, c.b, c.a]
    }
}

impl VideoFx for Fill {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, _ctx: &FxContext) {
        let k = Self::settings(p);
        let c = Rgba { r: k[2], g: k[3], b: k[4], a: k[5] };
        draw_frame(frame, [k[0], k[1]], |_, _| c);
    }
    fn kernel(&self, p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(map_kernel("fx_fill", Self::settings(p).to_vec()))
    }
    fn generates(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn values(v: impl IntoIterator<Item = (&'static str, ParamValue)>) -> ParamValues {
        v.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
    }

    fn run(fx: &dyn VideoFx, src: &Frame, v: &ParamValues, t: f64) -> Frame {
        let mut f = src.clone();
        fx.apply(&mut f, &Params::new(fx.info().params, v), &FxContext::at(Time::from_seconds(t)));
        f
    }

    fn picture() -> Frame {
        Frame::from_fn(64, 36, |x, y| Rgba::rgb(x as f32 / 64.0, y as f32 / 36.0, 0.4))
    }

    fn close(a: Rgba, b: Rgba, tol: f32) -> bool {
        (a.r - b.r).abs() <= tol && (a.g - b.g).abs() <= tol && (a.b - b.b).abs() <= tol && (a.a - b.a).abs() <= tol
    }

    #[test]
    fn colors_come_back_from_oklab() {
        for c in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.2, 0.5, 0.9], [1.0, 0.3, 0.1]] {
            let back = lab_color(stop([c[0], c[1], c[2], 1.0]), 0.0);
            assert!(close(back, Rgba::rgb(c[0], c[1], c[2]), 2e-4), "{c:?} → {back:?}");
        }
        // Halfway from blue to yellow in OKLab is not the grey of a mix in display values.
        let (blue, yellow) = (stop([0.0, 0.0, 1.0, 1.0]), stop([1.0, 1.0, 0.0, 1.0]));
        let mid = lab_color(mix4(blue, yellow, 0.5), 0.0);
        assert!(mid.r.max(mid.g).max(mid.b) - mid.r.min(mid.g).min(mid.b) > 0.1, "{mid:?}");
        // A transparent stop takes the color of the other one.
        let fade = lab_color(mix4(stop([1.0, 0.2, 0.1, 1.0]), stop([0.0, 0.0, 0.0, 0.0]), 0.5), 0.0);
        assert!((fade.a - 0.5).abs() < 1e-5 && (fade.straight()[0] - 1.0).abs() < 1e-3, "{fade:?}");
    }

    #[test]
    fn a_gradient_goes_from_its_start_to_its_end() {
        let red = ParamValue::Color([1.0, 0.0, 0.0, 1.0]);
        let blue = ParamValue::Color([0.0, 0.0, 1.0, 1.0]);
        let f = run(&Gradient, &picture(), &values([("color_1", red.clone()), ("color_2", blue.clone())]), 0.0);
        // From the top (start) to the bottom (end), the same along a row.
        assert!(close(f.get(10, 0), Rgba::rgb(1.0, 0.0, 0.0), 0.15), "{:?}", f.get(10, 0));
        assert!(close(f.get(10, 35), Rgba::rgb(0.0, 0.0, 1.0), 0.15), "{:?}", f.get(10, 35));
        assert!(close(f.get(3, 18), f.get(60, 18), 0.01));
        // Radial: the same all around the start.
        let radial = values([("shape", ParamValue::Choice(1)), ("start_y", 0.0.into()), ("end_y", 50.0.into()), ("color_1", red.clone()), ("color_2", blue.clone())]);
        let f = run(&Gradient, &picture(), &radial, 0.0);
        assert!(close(f.get(22, 18), f.get(41, 17), 0.03) && close(f.get(32, 8), f.get(32, 27), 0.03));
        // Repeated: no step at its seam, which is smoothed over a pixel.
        let repeat = values([("repeat", ParamValue::Choice(1)), ("start_y", (-10.0).into()), ("end_y", 10.0.into()), ("color_1", red), ("color_2", blue)]);
        let f = run(&Gradient, &picture(), &repeat, 0.0);
        for y in 1..36 {
            let (a, b) = (f.get(5, y - 1), f.get(5, y));
            assert!((a.r - b.r).abs() < 0.8, "row {y}: {a:?} {b:?}");
        }
        // Inside the picture: only where it is.
        let mut cut = picture();
        for x in 0..32 {
            for y in 0..36 {
                cut.pixels_mut()[(y * 64 + x) as usize] = Rgba::TRANSPARENT;
            }
        }
        let f = run(&Gradient, &cut, &values([("draw", ParamValue::Choice(3))]), 0.0);
        assert_eq!(f.get(10, 10).a, 0.0);
        assert_eq!(f.get(50, 10).a, 1.0);
    }

    #[test]
    fn the_noise_is_smooth_varied_and_evolves() {
        let n: Vec<f32> = (0..200).map(|i| gnoise(i as f32 * 0.137 - 5.0, 3.3 - i as f32 * 0.071, 0.4, 7)).collect();
        assert!(n.iter().all(|v| v.abs() <= 1.2), "out of range");
        assert!(n.windows(2).all(|w| (w[0] - w[1]).abs() < 0.45), "not smooth");
        assert!(n.iter().cloned().fold(f32::MIN, f32::max) - n.iter().cloned().fold(f32::MAX, f32::min) > 0.5, "flat");
        assert_eq!(gnoise(3.0, -2.0, 5.0, 1), 0.0);
        let a = run(&FractalNoise, &picture(), &ParamValues::new(), 0.0);
        let b = run(&FractalNoise, &picture(), &ParamValues::new(), 1.0);
        let still = run(&FractalNoise, &picture(), &values([("speed", 0.0.into())]), 1.0);
        let still0 = run(&FractalNoise, &picture(), &values([("speed", 0.0.into())]), 0.0);
        assert_ne!(a, b);
        assert_eq!(still, still0);
        let spread = a.pixels().iter().map(|p| p.r).fold(0f32, f32::max) - a.pixels().iter().map(|p| p.r).fold(1f32, f32::min);
        assert!(spread > 0.4, "{spread}");
    }

    #[test]
    fn turbulent_displace_moves_the_picture_a_little() {
        assert_eq!(run(&TurbulentDisplace, &picture(), &values([("amount", 0.0.into())]), 0.5), picture());
        let f = run(&TurbulentDisplace, &picture(), &values([("amount", 6.0.into())]), 0.5);
        assert_ne!(f, picture());
        let moved = f.pixels().iter().zip(picture().pixels()).map(|(a, b)| (a.r - b.r).abs().max((a.g - b.g).abs())).fold(0f32, f32::max);
        assert!(moved > 0.01 && moved < 0.5, "{moved}");
    }

    #[test]
    fn a_grid_draws_lines_dots_and_squares_over_the_picture() {
        let lines = values([("size", 16.0.into()), ("thickness", 2.0.into()), ("color", ParamValue::Color([1.0, 0.0, 0.0, 1.0]))]);
        let f = run(&Grid, &picture(), &lines, 0.0);
        // A line through the center (x 32), the picture between lines.
        assert!(close(f.get(31, 5), Rgba::rgb(1.0, 0.0, 0.0), 1e-4) && close(f.get(32, 5), Rgba::rgb(1.0, 0.0, 0.0), 1e-4));
        assert_eq!(f.get(40, 26), picture().get(40, 26));
        let checker = values([("pattern", ParamValue::Choice(2)), ("size", 8.0.into()), ("color", ParamValue::Color([1.0, 1.0, 1.0, 1.0])), ("background", ParamValue::Color([0.0, 0.0, 0.0, 1.0]))]);
        let f = run(&Grid, &picture(), &checker, 0.0);
        assert!(close(f.get(28, 14), Rgba::rgb(1.0, 1.0, 1.0), 1e-4) && close(f.get(20, 14), Rgba::BLACK, 1e-4) && close(f.get(20, 6), Rgba::rgb(1.0, 1.0, 1.0), 1e-4));
    }

    #[test]
    fn cells_and_sunbursts_draw_their_patterns() {
        for style in 0..4 {
            let f = run(&Cells, &picture(), &values([("style", ParamValue::Choice(style)), ("size", 20.0.into())]), 0.3);
            let lum: Vec<f32> = f.pixels().iter().map(|p| p.luma()).collect();
            let spread = lum.iter().cloned().fold(0f32, f32::max) - lum.iter().cloned().fold(1f32, f32::min);
            assert!(spread > 0.25, "style {style}: {spread}");
        }
        let f = run(&Sunburst, &picture(), &values([("glow", 0.0.into()), ("spin", 0.0.into())]), 0.0);
        // Rays and the color between them, around the center.
        let ray = Rgba::rgb(1.0, 0.8, 0.3);
        let between = Rgba::rgb(1.0, 0.56, 0.18);
        let around: Vec<Rgba> = (0..64).map(|i| {
            let a = i as f32 / 64.0 * TAU;
            f.get((32.0 + 15.0 * a.cos()) as u32, (18.0 + 15.0 * a.sin()) as u32)
        }).collect();
        assert!(around.iter().any(|p| close(*p, ray, 0.01)) && around.iter().any(|p| close(*p, between, 0.01)));
        // Fill: inside the picture, its alpha kept.
        let mut half = picture();
        half.pixels_mut()[0] = Rgba::TRANSPARENT;
        let f = run(&Fill, &half, &ParamValues::new(), 0.0);
        assert_eq!(f.get(0, 0), Rgba::TRANSPARENT);
        assert!(close(f.get(5, 5), Rgba::rgb(1.0, 0.8, 0.3), 1e-5));
    }

    #[test]
    fn every_way_of_drawing_keeps_its_promise() {
        let d = Rgba::with_alpha(0.2, 0.4, 0.6, 0.5);
        let g = Rgba::with_alpha(1.0, 0.5, 0.0, 0.8);
        let draw = |i: u32| {
            let code = if i >= 4 { BLENDS[i as usize - 4].gpu() } else { 0.0 };
            drawn([i as f32, code], d, g)
        };
        assert_eq!(draw(0), g);
        assert_eq!(draw(1), g.over(d));
        assert_eq!(draw(2), d.over(g));
        assert_eq!(draw(3), g.scale(0.5));
        assert!(draw(4).r > draw(1).r, "light adds up");
    }
}
