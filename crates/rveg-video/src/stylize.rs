//! Stylize effects: film grain, damaged film, VHS tape, digital glitch, posterize, cartoon and
//! edges. Their randomness comes from an integer hash of the position and the frame number,
//! computed the same way on the GPU: a frame always looks the same, and the grain, dust and noise
//! change with every frame as they would on film or tape.

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::{FxContext, VideoFx, gaussian_blur, plugin, value_noise};
use crate::gpu::FxKernel;
use crate::transition::{hash_u32, par_frame};
use crate::{Frame, Rgba};

const STYLIZE: &str = n_("Stylize");

/// Uniform random number in [0, 1) from a hash (`unit` in WGSL).
pub fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / 16_777_216.0
}

/// Hash of three numbers (`hash3` in WGSL).
pub fn hash3(a: u32, b: u32, c: u32) -> u32 {
    hash_u32(a ^ hash_u32(b ^ hash_u32(c)))
}

/// Number of the rendered frame, counted from the start of the chain's owner.
fn frame_number(ctx: &FxContext) -> u32 {
    ctx.frame_rate.frame_at(ctx.time).max(0) as u32
}

fn smooth01(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// A staircase with slightly softened steps: `x` rounded to a whole number (`posterize_step`).
pub fn soft_round(x: f32) -> f32 {
    let i = x.floor();
    i + smooth01(((x - i - 0.46) / 0.08).clamp(0.0, 1.0))
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// The straight color of a premultiplied pixel and its alpha, processed by `f`.
fn on_straight(p: Rgba, f: impl FnOnce([f32; 3]) -> [f32; 3]) -> Rgba {
    if p.a <= 1e-6 { p } else { Rgba::from_straight(f(p.straight()), p.a) }
}

// ---------------------------------------------------------------------------------------------
// Film grain

plugin!(FilmGrain, "rveg.film_grain", n_("Film grain"), STYLIZE, [
    ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 0.3),
    ParamSpec::float("size", n_("Size"), n_("px"), 0.5, 8.0, 1.5),
    ParamSpec::toggle("color", n_("Color grain"), false),
]);

/// Grain of channel `ch` at the pixel centered at (`x`, `y`): smooth noise on a grid of cells
/// 1 / `inv_cell` pixels wide, about −1 to 1 (`grain_noise`).
pub fn grain_noise(x: f32, y: f32, inv_cell: f32, frame: u32, ch: u32) -> f32 {
    let (gx, gy) = (x * inv_cell, y * inv_cell);
    let (ix, iy) = (gx.floor(), gy.floor());
    let (tx, ty) = (smooth01(gx - ix), smooth01(gy - iy));
    let salt = frame.wrapping_mul(4).wrapping_add(ch);
    let v = |i: f32, j: f32| {
        let h = hash3(i as u32, j as u32, salt);
        (unit(h) + unit(hash_u32(h)) + unit(hash_u32(h ^ 0x9e37_79b9)) - 1.5) * 2.0
    };
    let top = v(ix, iy) + (v(ix + 1.0, iy) - v(ix, iy)) * tx;
    let bottom = v(ix, iy + 1.0) + (v(ix + 1.0, iy + 1.0) - v(ix, iy + 1.0)) * tx;
    top + (bottom - top) * ty
}

/// Grain settings: amount, 1 / cell size, frame, color (`fx_grain`).
fn grain_settings(p: &Params, ctx: &FxContext) -> Option<[f32; 4]> {
    let amount = p.float("amount", ctx.time);
    if amount <= 0.0 {
        return None;
    }
    let size = p.float("size", ctx.time) * ctx.scale;
    // Grains finer than a pixel blend together: in a reduced preview, as in the final render seen
    // at that size, the grain is fainter.
    let amount = amount * size.min(1.0);
    Some([amount, 1.0 / size.max(0.5), frame_number(ctx) as f32, if p.toggle("color") { 1.0 } else { 0.0 }])
}

/// Film grain on `src` (`fx_grain`): strongest in the mid-tones, as on film.
pub fn grain(src: &Frame, k: [f32; 4]) -> Frame {
    let [amount, inv_cell, frame, color] = k;
    let frame = frame as u32;
    par_frame(src.width(), src.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        on_straight(src.get(x, y), |c| {
            let l = luma(c).clamp(0.0, 1.0);
            let k = amount * 0.16 * (0.35 + 2.6 * l * (1.0 - l));
            let mono = grain_noise(px, py, inv_cell, frame, 0);
            let n = |ch: u32| if color > 0.5 { grain_noise(px, py, inv_cell, frame, ch) } else { mono };
            [c[0] + k * n(0), c[1] + k * n(1), c[2] + k * n(2)]
        })
    })
}

impl VideoFx for FilmGrain {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(k) = grain_settings(p, ctx) {
            *frame = grain(frame, k);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(grain_settings(p, ctx).map_or(FxKernel::Identity, |k| FxKernel::Map { entry: "fx_grain", params: k.to_vec(), table: Vec::new() }))
    }
}

// ---------------------------------------------------------------------------------------------
// Damaged film

plugin!(FilmDamage, "rveg.film_damage", n_("Damaged film"), STYLIZE, [
    ParamSpec::float("scratches", n_("Scratches"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("dust", n_("Dust"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("flicker", n_("Flicker"), "", 0.0, 1.0, 0.3),
    ParamSpec::float("weave", n_("Gate weave"), n_("px"), 0.0, 10.0, 1.5),
]);

/// What a frame of damaged film shows: its offset in the gate, its brightness, its scratches
/// (x, half width, strength: < 0 dark, > 0 light) and its dust (x, y, radius, strength).
#[derive(Clone, Debug, PartialEq)]
pub struct Damage {
    pub dx: f32,
    pub dy: f32,
    pub gain: f32,
    pub scratches: Vec<[f32; 3]>,
    pub dust: Vec<[f32; 4]>,
}

/// At most this many scratches at once.
const SCRATCH_SLOTS: u32 = 5;

impl Damage {
    pub fn at(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Damage {
        let t = ctx.time;
        let f = frame_number(ctx);
        let k = ctx.scale;
        let (wf, hf) = (w as f32, h as f32);
        let weave = p.float("weave", t) * k;
        let flicker = p.float("flicker", t);
        let gain = 1.0 + flicker * (0.12 * (2.0 * unit(hash3(f, 1, 77)) - 1.0) + 0.05 * value_noise(f as f32 / 2.0, 5));
        // A scratch lasts a few frames, wandering a little, then another one may take its slot.
        let amount = p.float("scratches", t);
        let scratches = (0..SCRATCH_SLOTS)
            .filter_map(|slot| {
                let life = 9;
                let s = hash3((f + slot * 5) / life, slot, 101);
                if unit(s) >= amount * 0.8 {
                    return None;
                }
                let age = ((f + slot * 5) % life) as f32;
                let drift = age * (unit(hash_u32(s ^ 2)) - 0.5) * 0.6 * k;
                let jitter = (unit(hash3(f, slot, 7)) - 0.5) * k;
                let x = unit(hash_u32(s ^ 1)) * wf + drift + jitter;
                let half = (0.4 + 1.2 * unit(hash_u32(s ^ 3))) * k.max(0.5);
                let strength = (0.25 + 0.5 * unit(hash_u32(s ^ 5))) * if unit(hash_u32(s ^ 4)) < 0.25 { 1.0 } else { -1.0 };
                Some([x, half, strength])
            })
            .collect();
        let count = (p.float("dust", t) * 18.0 * (0.5 + unit(hash3(f, 2, 55)))).round() as u32;
        let dust = (0..count.min(24))
            .map(|i| {
                let s = hash3(f, i, 202);
                let size = unit(hash_u32(s ^ 3));
                let strength = if unit(hash_u32(s ^ 4)) < 0.2 { 0.8 } else { -0.85 };
                [unit(s) * wf, unit(hash_u32(s)) * hf, (0.7 + 2.5 * size * size) * k.max(0.5), strength]
            })
            .collect();
        Damage {
            dx: weave * value_noise(f as f32 / 3.0, 11),
            dy: 0.6 * weave * value_noise(f as f32 / 3.0, 23),
            gain,
            scratches,
            dust,
        }
    }

    pub fn apply(&self, src: &Frame) -> Frame {
        par_frame(src.width(), src.height(), |x, y| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            on_straight(src.sample_mirror(px - self.dx, py - self.dy), |c| {
                let mut c = c.map(|v| v * self.gain);
                let mut mark = |m: f32, strength: f32| {
                    let target = if strength > 0.0 { 1.0 } else { 0.02 };
                    let m = m * strength.abs();
                    c = c.map(|v| v + (target - v) * m);
                };
                for &[sx, half, strength] in &self.scratches {
                    let t = (1.0 - (px - sx).abs() / half).clamp(0.0, 1.0);
                    mark(t * t, strength);
                }
                for &[dx, dy, r, strength] in &self.dust {
                    let d = ((px - dx) * (px - dx) + (py - dy) * (py - dy)).sqrt() / r;
                    mark(smooth01((1.0 - d).clamp(0.0, 1.0)), strength);
                }
                c
            })
        })
    }

    fn kernel(&self) -> FxKernel {
        let table = self.scratches.iter().flatten().chain(self.dust.iter().flatten()).copied().collect();
        FxKernel::Map {
            entry: "fx_damage",
            params: vec![self.dx, self.dy, self.gain, self.scratches.len() as f32, self.dust.len() as f32],
            table,
        }
    }
}

impl VideoFx for FilmDamage {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = Damage::at(p, ctx, frame.width(), frame.height()).apply(frame);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(Damage::at(p, ctx, w, h).kernel())
    }
}

// ---------------------------------------------------------------------------------------------
// VHS

plugin!(Vhs, "rveg.vhs", n_("VHS"), STYLIZE, [
    ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 0.6),
    ParamSpec::float("bleed", n_("Color bleed"), n_("px"), 0.0, 30.0, 6.0),
    ParamSpec::float("noise", n_("Noise"), "", 0.0, 1.0, 0.3),
    ParamSpec::float("tracking", n_("Tape tracking"), "", 0.0, 1.0, 0.3),
]);

/// A VHS frame (`fx_vhs`): line jitter (pixels), color bleed (pixels) and its number of
/// samples, wear, noise, the tracking band (position, half height, shift in pixels), the frame,
/// the render scale.
fn vhs_settings(p: &Params, ctx: &FxContext, h: u32) -> [f32; 10] {
    let t = ctx.time;
    let k = ctx.scale;
    let hf = h as f32;
    let bleed = p.float("bleed", t) * k;
    let half = 0.07 * hf;
    let travel = (t.seconds() * 0.11 + 0.37).rem_euclid(1.0) as f32;
    [
        p.float("amount", t) * 1.2 * k,
        bleed,
        ((bleed / 1.5).ceil() + 1.0).clamp(1.0, 16.0),
        p.float("amount", t),
        p.float("noise", t),
        travel * (hf + 2.0 * half) - half,
        half,
        p.float("tracking", t) * 24.0 * k,
        frame_number(ctx) as f32,
        k,
    ]
}

/// Straight RGB → YIQ, the colors of analog video.
fn yiq(c: [f32; 3]) -> [f32; 3] {
    [
        0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2],
        0.596 * c[0] - 0.274 * c[1] - 0.322 * c[2],
        0.211 * c[0] - 0.523 * c[1] + 0.312 * c[2],
    ]
}

fn from_yiq(c: [f32; 3]) -> [f32; 3] {
    [c[0] + 0.956 * c[1] + 0.621 * c[2], c[0] - 0.272 * c[1] - 0.647 * c[2], c[0] - 1.106 * c[1] + 1.703 * c[2]]
}

/// A VHS tape's picture (`fx_vhs`).
pub fn vhs(src: &Frame, s: [f32; 10]) -> Frame {
    let [jitter, bleed, taps, wear, noise, band_y, band_half, band_px, frame, k] = s;
    let frame = frame as u32;
    let taps = taps as u32;
    par_frame(src.width(), src.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let band = (1.0 - (py - band_y).abs() / band_half).clamp(0.0, 1.0);
        let shift = (unit(hash3(y, frame, 31)) - 0.5) * 2.0 * jitter + band * band_px * (0.3 + 0.7 * unit(hash3(y, frame, 37)));
        let sx = px + shift;
        let center = src.sample_mirror(sx, py);
        // The color lags behind the brightness, smeared to the right.
        let mut acc = Rgba::TRANSPARENT;
        for i in 0..taps {
            let o = if taps > 1 { bleed * i as f32 / (taps - 1) as f32 } else { 0.0 };
            acc = acc + src.sample_mirror(sx - o, py);
        }
        let chroma = yiq(acc.scale(1.0 / taps as f32).straight());
        let luma = yiq(center.straight())[0];
        let mut l = luma + (0.06 + 0.88 * luma - luma) * wear;
        // Noise finer than a preview pixel blends together, as in the final render seen that small.
        l += (unit(hash3(x, y, frame.wrapping_mul(3).wrapping_add(1))) - 0.5) * noise * 0.25 * (1.0 + 3.0 * band) * k.min(1.0);
        // Now and then a white dropout streaks across a line.
        if unit(hash3(y, frame, 41)) < noise * 0.015 {
            let start = unit(hash3(y, frame, 43)) * src.width() as f32;
            let len = (20.0 + 60.0 * unit(hash3(y, frame, 47))) * k;
            if px >= start && px < start + len {
                l += (1.0 - l) * 0.7 * (1.0 - (px - start) / len);
            }
        }
        let sat = 1.0 - 0.25 * wear;
        if center.a <= 1e-6 {
            return center;
        }
        Rgba::from_straight(from_yiq([l, chroma[1] * sat, chroma[2] * sat]), center.a)
    })
}

impl VideoFx for Vhs {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = vhs(frame, vhs_settings(p, ctx, frame.height()));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_vhs", params: vhs_settings(p, ctx, h).to_vec(), table: Vec::new() })
    }
}

// ---------------------------------------------------------------------------------------------
// Glitch

plugin!(Glitch, "rveg.fx_glitch", n_("Digital glitch"), STYLIZE, [
    ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("block", n_("Block size"), n_("px"), 4.0, 400.0, 60.0),
    ParamSpec::float("split", n_("Color split"), n_("px"), 0.0, 100.0, 12.0),
    ParamSpec::float("rate", n_("Rate"), n_("Hz"), 1.0, 30.0, 8.0),
    ParamSpec::float("seed", n_("Seed"), "", 0.0, 9999.0, 1.0),
]);

/// A glitched instant: the color split everywhere, the bands torn sideways (y0, y1, shift,
/// split) and the blocks moved (x0, y0, x1, y1, dx, dy), in pixels (`fx_glitch`).
#[derive(Clone, Debug, PartialEq)]
pub struct Tear {
    pub split: f32,
    pub bands: Vec<[f32; 4]>,
    pub blocks: Vec<[f32; 6]>,
}

impl Tear {
    pub fn at(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Tear> {
        let t = ctx.time;
        let amount = p.float("amount", t);
        if amount <= 0.0 {
            return None;
        }
        // The picture holds for 1 / rate seconds, then tears another way (or not at all).
        let slot = (t.seconds() * p.float("rate", t) as f64).floor() as u32;
        let s = slot.wrapping_add((p.float("seed", t) as u32).wrapping_mul(7919));
        if unit(hash3(s, 1, 71)) >= 0.25 + 0.75 * amount {
            return None;
        }
        let k = ctx.scale;
        let (wf, hf) = (w as f32, h as f32);
        let block = p.float("block", t) * k;
        let split = p.float("split", t) * k;
        let sign = |h: u32| if h & 1 == 0 { 1.0 } else { -1.0 };
        let n = 1 + (amount * 7.0 * unit(hash3(s, 2, 71))).round() as u32;
        let bands = (0..n)
            .map(|i| {
                let r = hash3(s, i, 73);
                let y0 = (unit(r) * hf).floor();
                let height = (block * (0.15 + 1.2 * unit(hash_u32(r)))).round().max(2.0);
                let shift = (unit(hash_u32(r ^ 1)) - 0.5) * 4.0 * amount * block;
                let tear = split * (0.3 + 0.7 * unit(hash_u32(r ^ 2))) * sign(hash_u32(r ^ 3));
                [y0, y0 + height, shift, tear]
            })
            .collect();
        let m = (amount * 5.0 * unit(hash3(s, 3, 71))).round() as u32;
        let blocks = (0..m)
            .map(|i| {
                let r = hash3(s, i, 79);
                let (x0, y0) = ((unit(r) * wf).floor(), (unit(hash_u32(r)) * hf).floor());
                let bw = (block * (0.5 + 1.5 * unit(hash_u32(r ^ 1)))).round().max(2.0);
                let bh = (block * (0.3 + 0.8 * unit(hash_u32(r ^ 2)))).round().max(2.0);
                let dx = (unit(hash_u32(r ^ 3)) - 0.5) * 2.0 * block;
                let dy = (unit(hash_u32(r ^ 4)) - 0.5) * block;
                [x0, y0, x0 + bw, y0 + bh, dx, dy]
            })
            .collect();
        Some(Tear { split: 0.25 * amount * split, bands, blocks })
    }

    pub fn apply(&self, src: &Frame) -> Frame {
        par_frame(src.width(), src.height(), |x, y| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (mut ox, mut oy, mut split) = (0.0, 0.0, self.split);
            for &[y0, y1, shift, tear] in &self.bands {
                if py >= y0 && py < y1 {
                    ox = shift;
                    split = tear;
                }
            }
            for &[x0, y0, x1, y1, dx, dy] in &self.blocks {
                if px >= x0 && px < x1 && py >= y0 && py < y1 {
                    ox += dx;
                    oy += dy;
                }
            }
            let (sx, sy) = (px + ox, py + oy);
            let (r, g, b) = (src.sample_mirror(sx + split, sy), src.sample_mirror(sx, sy), src.sample_mirror(sx - split, sy));
            Rgba { r: r.r, g: g.g, b: b.b, a: r.a.max(g.a).max(b.a) }
        })
    }

    fn kernel(&self) -> FxKernel {
        let table = self.bands.iter().flatten().chain(self.blocks.iter().flatten()).copied().collect();
        FxKernel::Map { entry: "fx_glitch", params: vec![self.bands.len() as f32, self.blocks.len() as f32, self.split], table }
    }
}

impl VideoFx for Glitch {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(tear) = Tear::at(p, ctx, frame.width(), frame.height()) {
            *frame = tear.apply(frame);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(Tear::at(p, ctx, w, h).map_or(FxKernel::Identity, |t| t.kernel()))
    }
}

// ---------------------------------------------------------------------------------------------
// Posterize, cartoon, edges

plugin!(Posterize, "rveg.posterize", n_("Posterize"), STYLIZE, [ParamSpec::count("levels", n_("Tone levels"), 2.0, 32.0, 5.0)]);

/// Each channel brought to `levels` values (`fx_posterize`).
pub fn posterize(frame: &mut Frame, levels: f32) {
    let n = levels - 1.0;
    frame.map_straight(|c| c.map(|v| soft_round(v * n) / n));
}

impl VideoFx for Posterize {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        posterize(frame, p.float("levels", ctx.time).round().max(2.0));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_posterize", params: vec![p.float("levels", ctx.time).round().max(2.0)], table: Vec::new() })
    }
}

/// Sobel gradient of the luminance around (`px`, `py`), neighbors `d` pixels away, divided so
/// that a step from black to white gives 1.
pub(crate) fn sobel(src: &Frame, px: f32, py: f32, d: f32) -> (f32, f32) {
    let l = |i: f32, j: f32| src.sample_mirror(px + i * d, py + j * d).luma();
    let gx = (l(1.0, -1.0) + 2.0 * l(1.0, 0.0) + l(1.0, 1.0)) - (l(-1.0, -1.0) + 2.0 * l(-1.0, 0.0) + l(-1.0, 1.0));
    let gy = (l(-1.0, 1.0) + 2.0 * l(0.0, 1.0) + l(1.0, 1.0)) - (l(-1.0, -1.0) + 2.0 * l(0.0, -1.0) + l(1.0, -1.0));
    (gx / 4.0, gy / 4.0)
}

plugin!(Cartoon, "rveg.cartoon", n_("Cartoon"), STYLIZE, [
    ParamSpec::float("smoothing", n_("Smoothing"), n_("px"), 0.0, 20.0, 3.0),
    ParamSpec::count("levels", n_("Tone levels"), 2.0, 16.0, 6.0),
    ParamSpec::float("outlines", n_("Outlines"), "", 0.0, 1.0, 0.8),
    ParamSpec::float("width", n_("Line width"), n_("px"), 0.5, 6.0, 1.5),
    ParamSpec::float("threshold", n_("Threshold"), "", 0.0, 1.0, 0.2),
]);

/// Cartoon settings: smoothing (sigma), then levels, outlines, line width, threshold.
fn cartoon_settings(p: &Params, ctx: &FxContext) -> (f32, [f32; 4]) {
    let t = ctx.time;
    let sigma = p.float("smoothing", t) * ctx.scale / 2.0;
    let width = (p.float("width", t) * ctx.scale).max(0.5);
    (sigma, [p.float("levels", t).round().max(2.0), p.float("outlines", t), width, p.float("threshold", t)])
}

/// Flat colors and ink outlines on a softened frame (`fx_cartoon`).
pub fn cartoon(soft: &Frame, k: [f32; 4]) -> Frame {
    let [levels, outlines, width, threshold] = k;
    let n = levels - 1.0;
    par_frame(soft.width(), soft.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (gx, gy) = sobel(soft, px, py, width);
        let edge = smooth01(((((gx * gx + gy * gy).sqrt()) - 0.5 * threshold) / (0.5 * threshold + 0.02)).clamp(0.0, 1.0));
        on_straight(soft.get(x, y), |c| {
            let l = luma(c);
            let flat = soft_round(l * n) / n;
            let k = (flat + 0.03) / (l + 0.03);
            let c = c.map(|v| v * k);
            let y = luma(c);
            c.map(|v| (y + (v - y) * 1.25) * (1.0 - outlines * edge))
        })
    })
}

impl VideoFx for Cartoon {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (sigma, k) = cartoon_settings(p, ctx);
        if sigma >= 0.2 {
            *frame = gaussian_blur(frame, sigma);
        }
        *frame = cartoon(frame, k);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (sigma, k) = cartoon_settings(p, ctx);
        let flat = FxKernel::Map { entry: "fx_cartoon", params: k.to_vec(), table: Vec::new() };
        Some(if sigma >= 0.2 { FxKernel::Seq(vec![FxKernel::Blur { sigma }, flat]) } else { flat })
    }
}

const EDGE_LOOKS: &[&str] = &[n_("Neon"), n_("Pencil sketch"), n_("Emboss")];

plugin!(FindEdges, "rveg.find_edges", n_("Find edges"), STYLIZE, [
    ParamSpec::choice("look", n_("Look"), EDGE_LOOKS, 0),
    ParamSpec::float("strength", n_("Strength"), "", 0.0, 5.0, 3.0),
    ParamSpec::float("width", n_("Line width"), n_("px"), 0.5, 6.0, 1.0),
]);

fn edges_settings(p: &Params, ctx: &FxContext) -> [f32; 3] {
    [p.choice("look") as f32, p.float("strength", ctx.time), (p.float("width", ctx.time) * ctx.scale).max(0.5)]
}

/// The outlines of the picture (`fx_edges`): glowing in their colors on black, drawn in pencil
/// on paper, or embossed.
pub fn edges(src: &Frame, k: [f32; 3]) -> Frame {
    let [look, strength, width] = k;
    par_frame(src.width(), src.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (gx, gy) = sobel(src, px, py, width);
        let m = ((gx * gx + gy * gy).sqrt() * strength * 2.0).clamp(0.0, 1.0);
        on_straight(src.get(x, y), |c| match look as u32 {
            0 => {
                let top = c[0].max(c[1]).max(c[2]).max(0.2);
                c.map(|v| v / top * m)
            }
            1 => {
                let v = 1.0 - 0.9 * m;
                [0.96 * v, 0.95 * v, 0.92 * v]
            }
            _ => [0.5 + (gx + gy) * 0.35 * strength; 3],
        })
    })
}

impl VideoFx for FindEdges {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = edges(frame, edges_settings(p, ctx));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_edges", params: edges_settings(p, ctx).to_vec(), table: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn at(fx: &dyn VideoFx, src: &Frame, v: &ParamValues, seconds: f64) -> Frame {
        let mut f = src.clone();
        fx.apply(&mut f, &Params::new(fx.info().params, v), &FxContext::at(Time::from_seconds(seconds)));
        f
    }

    fn gradient() -> Frame {
        Frame::from_fn(64, 36, |x, y| Rgba::rgb(x as f32 / 63.0, y as f32 / 35.0, 0.4))
    }

    fn mean_abs_diff(a: &Frame, b: &Frame) -> f32 {
        a.pixels().iter().zip(b.pixels()).map(|(p, q)| (p.r - q.r).abs() + (p.g - q.g).abs() + (p.b - q.b).abs()).sum::<f32>() / a.pixels().len() as f32
    }

    #[test]
    fn grain_changes_every_frame_but_not_on_average() {
        let src = Frame::filled(64, 36, Rgba::rgb(0.5, 0.5, 0.5));
        let v = ParamValues::new();
        let (a, b) = (at(&FilmGrain, &src, &v, 0.0), at(&FilmGrain, &src, &v, 1.0 / 30.0));
        assert_ne!(a, b, "a new grain each frame");
        assert_eq!(a, at(&FilmGrain, &src, &v, 0.0), "the same frame, the same grain");
        let mean = a.pixels().iter().map(|p| p.r).sum::<f32>() / a.pixels().len() as f32;
        assert!((mean - 0.5).abs() < 0.02, "mean {mean}");
        assert!(mean_abs_diff(&a, &src) > 0.03);
        // Monochrome by default; colored on request.
        assert!(a.pixels().iter().all(|p| (p.r - p.g).abs() < 1e-6));
        let c = at(&FilmGrain, &src, &values([("color", true.into())]), 0.0);
        assert!(c.pixels().iter().any(|p| (p.r - p.g).abs() > 0.01));
    }

    #[test]
    fn damaged_film_scratches_dusts_and_moves() {
        let src = Frame::filled(128, 72, Rgba::rgb(0.6, 0.55, 0.5));
        let v = values([("scratches", 1.0.into()), ("dust", 1.0.into())]);
        let frames: Vec<Frame> = (0..8).map(|i| at(&FilmDamage, &src, &v, i as f64 / 30.0)).collect();
        assert!(frames.iter().all(|f| mean_abs_diff(f, &src) > 0.001));
        assert!(frames.windows(2).all(|w| w[0] != w[1]), "every frame differs");
        // Dark marks and, now and then, light ones.
        assert!(frames.iter().any(|f| f.pixels().iter().any(|p| p.r < 0.3)));
        let none = values([("scratches", 0.0.into()), ("dust", 0.0.into()), ("flicker", 0.0.into()), ("weave", 0.0.into())]);
        assert_eq!(at(&FilmDamage, &src, &none, 0.4), src);
    }

    #[test]
    fn vhs_smears_color_to_the_right_and_keeps_the_picture() {
        // A red bar on grey: its color trails on its right.
        let src = Frame::from_fn(96, 32, |x, _| if (40..48).contains(&x) { Rgba::rgb(0.9, 0.1, 0.1) } else { Rgba::rgb(0.5, 0.5, 0.5) });
        let quiet = values([("noise", 0.0.into()), ("tracking", 0.0.into()), ("amount", 0.0.into()), ("bleed", 8.0.into())]);
        let f = at(&Vhs, &src, &quiet, 0.0);
        let redness = |x: u32| f.get(x, 16).r - f.get(x, 16).g;
        assert!(redness(52) > 0.15, "red trails right: {}", redness(52));
        assert!(redness(36) < 0.05, "not left: {}", redness(36));
        assert!(mean_abs_diff(&at(&Vhs, &src, &ParamValues::new(), 0.5), &src) < 0.25);
    }

    #[test]
    fn the_glitch_tears_some_instants_and_holds_between_changes() {
        let src = gradient();
        let v = values([("amount", 1.0.into())]);
        let torn = (0..30).filter(|i| at(&Glitch, &src, &v, *i as f64 / 30.0) != src).count();
        assert!(torn > 20, "{torn} torn frames out of 30");
        // At 8 changes per second, frames 0 to 3 share a tear.
        assert_eq!(at(&Glitch, &src, &v, 0.0), at(&Glitch, &src, &v, 3.0 / 30.0));
        assert_eq!(at(&Glitch, &src, &values([("amount", 0.0.into())]), 0.2), src);
    }

    #[test]
    fn posterize_keeps_few_values() {
        let src = gradient();
        let f = at(&Posterize, &src, &values([("levels", 3.0.into())]), 0.0);
        // Away from the softened steps, only 0, ½ and 1 remain.
        let near = |v: f32| [0.0, 0.5, 1.0].iter().any(|l| (v - l).abs() < 0.02);
        let count = f.pixels().iter().filter(|p| near(p.r)).count();
        assert!(count as f32 > 0.9 * f.pixels().len() as f32, "{count}");
    }

    #[test]
    fn cartoon_and_edges_draw_the_outlines() {
        // A light disk on a dark background.
        let src = Frame::from_fn(64, 64, |x, y| {
            let d = ((x as f32 - 32.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
            if d < 18.0 { Rgba::rgb(0.9, 0.7, 0.3) } else { Rgba::rgb(0.15, 0.25, 0.5) }
        });
        let toon = at(&Cartoon, &src, &values([("smoothing", 0.0.into())]), 0.0);
        assert!(toon.get(50, 32).luma() < 0.1, "a dark line on the edge: {:?}", toon.get(50, 32));
        assert!(toon.get(32, 32).luma() > 0.5, "flat inside");
        let neon = at(&FindEdges, &src, &ParamValues::new(), 0.0);
        assert!(neon.get(50, 32).luma() > 0.3 && neon.get(32, 32).luma() < 0.01 && neon.get(5, 5).luma() < 0.01);
        let sketch = at(&FindEdges, &src, &values([("look", ParamValue::Choice(1))]), 0.0);
        assert!(sketch.get(50, 32).luma() < 0.5 && sketch.get(32, 32).luma() > 0.9);
    }
}
