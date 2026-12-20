//! Blurs, light and lens effects, computed in **linear light**: a blur averages light, as a lens
//! does, so highlights spread and stay bright instead of turning grey; bloom and light rays add
//! light where there is some to add.
//!
//! Each effect has a GPU twin ([`FxKernel`]) made of the same steps: the frame is brought to
//! linear light with the display curve of the color pipeline, processed, and brought back.
//! Directional, radial and zoom blurs average copies of the picture shifted, turned or scaled
//! along a path, in two passes ([`SmearPass`], shared with the transitions): the first spreads a
//! few copies over the whole path, the second fills the gaps between them, so a long blur costs
//! two dozen samples per pixel and shows no steps.

use std::f32::consts::PI;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::color::{display_decode, display_encode};
use crate::fx::{FxContext, VideoFx, gaussian_blur, plugin};
use crate::gpu::FxKernel;
use crate::transition::{SmearPass, par_frame, still_flare};
use crate::{Frame, Rgba};

const BLUR: &str = n_("Blur");
const LIGHT: &str = n_("Light");
const LENS: &str = n_("Lens");

const CENTER_X: ParamSpec = ParamSpec::float("center_x", n_("Center X"), "%", -50.0, 50.0, 0.0);
const CENTER_Y: ParamSpec = ParamSpec::float("center_y", n_("Center Y"), "%", -50.0, 50.0, 0.0);
const LINEAR: ParamSpec = ParamSpec::toggle("linear", n_("Linear light"), true);

/// Smallest blur computed (sigma, pixels): below, the kernel is the picture itself.
const MIN_SIGMA: f32 = 0.2;

// ---------------------------------------------------------------------------------------------
// Linear light

/// Premultiplied frame → linear light: each straight color decoded with the display curve
/// (`fx_linear` in WGSL, direction 0).
pub fn to_linear(f: &mut Frame) {
    f.map_in_place(|p| if p.a <= 1e-6 { p } else { Rgba::from_straight(p.straight().map(display_decode), p.a) });
}

/// Linear light → display curve (`fx_linear`, direction 1).
pub fn to_display(f: &mut Frame) {
    f.map_in_place(|p| if p.a <= 1e-6 { p } else { Rgba::from_straight(p.straight().map(display_encode), p.a) });
}

/// `body` between [`to_linear`] and [`to_display`] when `linear`.
fn in_light(frame: &mut Frame, linear: bool, body: impl FnOnce(&mut Frame)) {
    if linear {
        to_linear(frame);
    }
    body(frame);
    if linear {
        to_display(frame);
    }
}

/// The GPU twin of [`in_light`].
fn kernel_in_light(linear: bool, body: Vec<FxKernel>) -> FxKernel {
    let mut seq = Vec::new();
    if linear {
        seq.push(FxKernel::Linear(true));
    }
    seq.extend(body);
    if linear {
        seq.push(FxKernel::Linear(false));
    }
    FxKernel::Seq(seq)
}

/// The center of an effect, in pixels of a `w` × `h` frame.
fn center(p: &Params, ctx: &FxContext, w: u32, h: u32) -> (f32, f32) {
    ((0.5 + p.float("center_x", ctx.time) / 100.0) * w as f32, (0.5 + p.float("center_y", ctx.time) / 100.0) * h as f32)
}

/// Half the diagonal of a frame: the farthest a pixel lies from its center.
fn half_diagonal(w: u32, h: u32) -> f32 {
    ((w * w + h * h) as f32).sqrt() / 2.0
}

/// Samples per pass for a path `span` pixels long: the second pass then steps by about a pixel.
fn taps_for(span: f32) -> usize {
    (span.max(0.0).sqrt().ceil() as usize).clamp(2, 32)
}

/// The two passes of a blur along a path: `at(u)` is the tap at fraction `u` of the path (−½ to
/// ½, the path centered on the pixel); the first pass spreads `n` taps over the whole path, the
/// second `n` taps over one step of the first.
fn two_passes(w: u32, h: u32, n: usize, mirror: bool, at: impl Fn(f32) -> [f32; 6]) -> Vec<SmearPass> {
    let pass = |span: f32| SmearPass { width: w, height: h, taps: (0..n).map(|i| at(((i as f32 + 0.5) / n as f32 - 0.5) * span)).collect(), mirror, under: None };
    vec![pass(1.0), pass(1.0 / n as f32)]
}

fn run_passes(frame: &mut Frame, passes: &[SmearPass]) {
    for pass in passes {
        *frame = pass.apply(frame, None);
    }
}

// ---------------------------------------------------------------------------------------------
// Directional, radial and zoom blurs

plugin!(DirectionalBlur, "rveg.directional_blur", n_("Directional blur"), BLUR, [
    ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("length", n_("Length"), n_("px"), 0.0, 500.0, 30.0),
    LINEAR,
]);

impl DirectionalBlur {
    fn passes(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Vec<SmearPass>> {
        let length = p.float("length", ctx.time) * ctx.scale;
        if length < 0.5 {
            return None;
        }
        let (sin, cos) = p.float("angle", ctx.time).to_radians().sin_cos();
        Some(two_passes(w, h, taps_for(length), true, |u| [1.0, 0.0, 0.0, 1.0, u * length * cos, u * length * sin]))
    }
}

impl VideoFx for DirectionalBlur {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(passes) = Self::passes(p, ctx, frame.width(), frame.height()) {
            in_light(frame, p.toggle("linear"), |f| run_passes(f, &passes));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match Self::passes(p, ctx, w, h) {
            Some(passes) => kernel_in_light(p.toggle("linear"), vec![FxKernel::Smear(passes)]),
            None => FxKernel::Identity,
        })
    }
}

plugin!(RadialBlur, "rveg.radial_blur", n_("Radial blur"), BLUR, [
    ParamSpec::float("angle", n_("Angle"), "°", 0.0, 90.0, 10.0),
    CENTER_X,
    CENTER_Y,
    LINEAR,
]);

impl RadialBlur {
    fn passes(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Vec<SmearPass>> {
        let angle = p.float("angle", ctx.time).to_radians();
        let span = angle * half_diagonal(w, h);
        if span < 0.5 {
            return None;
        }
        let (cx, cy) = center(p, ctx, w, h);
        Some(two_passes(w, h, taps_for(span), true, |u| {
            let (s, c) = (u * angle).sin_cos();
            [c, -s, s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]
        }))
    }
}

impl VideoFx for RadialBlur {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(passes) = Self::passes(p, ctx, frame.width(), frame.height()) {
            in_light(frame, p.toggle("linear"), |f| run_passes(f, &passes));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match Self::passes(p, ctx, w, h) {
            Some(passes) => kernel_in_light(p.toggle("linear"), vec![FxKernel::Smear(passes)]),
            None => FxKernel::Identity,
        })
    }
}

plugin!(ZoomBlur, "rveg.zoom_blur", n_("Zoom blur"), BLUR, [
    ParamSpec::float("amount", n_("Amount"), "%", 0.0, 95.0, 20.0),
    CENTER_X,
    CENTER_Y,
    LINEAR,
]);

/// The passes of a zoom toward (`cx`, `cy`): each pixel gathers the picture between itself and
/// the point `amount` (0 to 1) of the way to the center, in two passes of scalings.
fn zoom_passes(amount: f32, (cx, cy): (f32, f32), w: u32, h: u32, mirror: bool) -> Option<Vec<SmearPass>> {
    let amount = amount.clamp(0.0, 0.95);
    let span = amount * half_diagonal(w, h);
    if span < 0.5 {
        return None;
    }
    // Scale factors evenly spread on a log scale, from 1 down to 1 − amount.
    let q = (1.0 - amount).ln();
    Some(two_passes(w, h, taps_for(span), mirror, |u| {
        let s = (q * (u + 0.5)).exp();
        [s, 0.0, 0.0, s, (1.0 - s) * cx, (1.0 - s) * cy]
    }))
}

impl ZoomBlur {
    fn passes(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Vec<SmearPass>> {
        zoom_passes(p.float("amount", ctx.time) / 100.0, center(p, ctx, w, h), w, h, true)
    }
}

impl VideoFx for ZoomBlur {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(passes) = Self::passes(p, ctx, frame.width(), frame.height()) {
            in_light(frame, p.toggle("linear"), |f| run_passes(f, &passes));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match Self::passes(p, ctx, w, h) {
            Some(passes) => kernel_in_light(p.toggle("linear"), vec![FxKernel::Smear(passes)]),
            None => FxKernel::Identity,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Lens blur and tilt-shift

const SHAPES: &[&str] = &[n_("Circle"), n_("Pentagon"), n_("Hexagon"), n_("Octagon")];
const BLADES: [u32; 4] = [0, 5, 6, 8];

plugin!(LensBlur, "rveg.lens_blur", n_("Lens blur"), BLUR, [
    ParamSpec::float("radius", n_("Radius"), n_("px"), 0.0, 100.0, 12.0),
    ParamSpec::choice("shape", n_("Iris"), SHAPES, 0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("highlights", n_("Highlights"), "", 0.0, 10.0, 2.0),
    ParamSpec::float("threshold", n_("Threshold"), "", 0.0, 1.0, 0.8),
]);

/// Offsets (pixels) of the samples of a lens blur of `radius`: a golden-angle spiral filling the
/// iris (a disk, or a polygon of `blades` sides turned by `rotation`), and the blur that first
/// softens the picture so the gaps between the samples do not show (sigma, 0: none).
pub fn bokeh_taps(radius: f32, blades: u32, rotation: f32) -> (Vec<[f32; 2]>, f32) {
    let spacing = (radius / 8.0).max(1.0);
    let n = ((PI * radius * radius / (spacing * spacing)).round() as usize).clamp(1, 256);
    let golden = PI * (3.0 - 5f32.sqrt());
    let taps = (0..n)
        .map(|i| {
            let theta = i as f32 * golden;
            let mut r = radius * ((i as f32 + 0.5) / n as f32).sqrt();
            if blades >= 3 {
                // Distance to the polygon's edge in that direction (vertices on the circle).
                let side = 2.0 * PI / blades as f32;
                let a = (theta - rotation).rem_euclid(side) - side / 2.0;
                r *= (side / 2.0).cos() / a.cos();
            }
            [r * theta.cos(), r * theta.sin()]
        })
        .collect();
    (taps, if spacing > 1.0 { 0.5 * spacing } else { 0.0 })
}

/// Lens blur settings at an instant: highlight threshold (linear), gain, taps, softening.
fn lens_settings(p: &Params, ctx: &FxContext) -> Option<(f32, f32, Vec<[f32; 2]>, f32)> {
    let radius = p.float("radius", ctx.time) * ctx.scale;
    if radius < 0.5 {
        return None;
    }
    let blades = BLADES[(p.choice("shape") as usize).min(BLADES.len() - 1)];
    let (taps, soften) = bokeh_taps(radius, blades, p.float("rotation", ctx.time).to_radians());
    Some((display_decode(p.float("threshold", ctx.time)), p.float("highlights", ctx.time), taps, soften))
}

/// Brings up what is brighter than `threshold` (linear), up to `1 + gain` times: once spread by
/// the lens blur, a light stays bright, as it would in a camera (`fx_highlights`).
pub fn lift_highlights(f: &mut Frame, threshold: f32, gain: f32) {
    let span = (1.0 - threshold).max(1e-3);
    f.map_in_place(|p| {
        let w = ((p.luma() - threshold) / span).clamp(0.0, 1.0);
        let k = 1.0 + gain * w * w;
        Rgba { r: p.r * k, g: p.g * k, b: p.b * k, a: p.a }
    });
}

/// Average of `taps` offsets around each pixel, mirror image outside the frame (`fx_bokeh`).
pub fn bokeh(src: &Frame, taps: &[[f32; 2]]) -> Frame {
    let n = taps.len().max(1) as f32;
    par_frame(src.width(), src.height(), |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let mut acc = Rgba::TRANSPARENT;
        for t in taps {
            acc = acc + src.sample_mirror(px + t[0], py + t[1]);
        }
        acc.scale(1.0 / n)
    })
}

impl VideoFx for LensBlur {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let Some((threshold, gain, taps, soften)) = lens_settings(p, ctx) else { return };
        in_light(frame, true, |f| {
            lift_highlights(f, threshold, gain);
            if soften > 0.0 {
                *f = gaussian_blur(f, soften);
            }
            *f = bokeh(f, &taps);
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let Some((threshold, gain, taps, soften)) = lens_settings(p, ctx) else { return Some(FxKernel::Identity) };
        let mut steps = vec![FxKernel::Highlights { threshold, gain }];
        if soften > 0.0 {
            steps.push(FxKernel::Blur { sigma: soften });
        }
        steps.push(FxKernel::Bokeh { taps });
        Some(kernel_in_light(true, steps))
    }
}

plugin!(TiltShift, "rveg.tilt_shift", n_("Tilt-shift"), BLUR, [
    ParamSpec::float("radius", n_("Blur"), n_("px"), 0.0, 100.0, 20.0),
    ParamSpec::float("focus", n_("Focus"), "%", -50.0, 50.0, 0.0),
    ParamSpec::float("angle", n_("Angle"), "°", -90.0, 90.0, 0.0),
    ParamSpec::float("band", n_("Sharp band"), "%", 0.0, 100.0, 20.0),
    ParamSpec::float("feather", n_("Transition"), "%", 1.0, 100.0, 30.0),
]);

/// The focus line of a tilt-shift (`fx_tilt`): a point of it and its direction (pixels), the
/// half height of the sharp band and the width of the transition to the full blur.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusLine {
    pub x: f32,
    pub y: f32,
    pub sin: f32,
    pub cos: f32,
    pub half_band: f32,
    pub feather: f32,
}

impl FocusLine {
    /// How blurred the pixel centered at (`x`, `y`) is, from 0 (sharp) to 1.
    pub fn amount(&self, x: f32, y: f32) -> f32 {
        let d = (-(x - self.x) * self.sin + (y - self.y) * self.cos).abs();
        ((d - self.half_band) / self.feather).clamp(0.0, 1.0)
    }

    pub fn params(&self) -> [f32; 6] {
        [self.x, self.y, self.sin, self.cos, self.half_band, self.feather]
    }
}

/// Number of blurred levels a tilt-shift mixes between (the sharp picture is level 0).
pub const TILT_LEVELS: usize = 3;

/// One level of the tilt-shift on top of the previous ones: `level` (1 to [`TILT_LEVELS`]) where
/// the blur amount reaches it (`fx_tilt`).
pub fn tilt_level(below: &Frame, blurred: &Frame, level: usize, line: &FocusLine) -> Frame {
    par_frame(below.width(), below.height(), |x, y| {
        let s = TILT_LEVELS as f32 * line.amount(x as f32 + 0.5, y as f32 + 0.5);
        let t = (s - (level - 1) as f32).clamp(0.0, 1.0);
        below.get(x, y).lerp(blurred.get(x, y), t)
    })
}

fn tilt_settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<([f32; TILT_LEVELS], FocusLine)> {
    let sigma = p.float("radius", ctx.time) * ctx.scale / 3.0;
    if sigma < MIN_SIGMA {
        return None;
    }
    let hf = h as f32;
    let (sin, cos) = p.float("angle", ctx.time).to_radians().sin_cos();
    let line = FocusLine {
        x: w as f32 / 2.0,
        y: (0.5 + p.float("focus", ctx.time) / 100.0) * hf,
        sin,
        cos,
        half_band: p.float("band", ctx.time) / 200.0 * hf,
        feather: (p.float("feather", ctx.time) / 100.0 * hf).max(1e-3),
    };
    let sigmas = std::array::from_fn(|k| (sigma * (k + 1) as f32 / TILT_LEVELS as f32).max(MIN_SIGMA));
    Some((sigmas, line))
}

impl VideoFx for TiltShift {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let Some((sigmas, line)) = tilt_settings(p, ctx, frame.width(), frame.height()) else { return };
        in_light(frame, true, |f| {
            let sharp = f.clone();
            for (k, sigma) in sigmas.iter().enumerate() {
                *f = tilt_level(f, &gaussian_blur(&sharp, *sigma), k + 1, &line);
            }
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match tilt_settings(p, ctx, w, h) {
            Some((sigmas, line)) => kernel_in_light(true, vec![FxKernel::TiltShift { sigmas, line: line.params() }]),
            None => FxKernel::Identity,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Bloom and light rays

/// The light above `threshold` (linear luminance), with a soft knee of width `knee`, and no
/// alpha: what blooms (`fx_bright`).
pub fn bright_part(src: &Frame, threshold: f32, knee: f32) -> Frame {
    let mut out = src.clone();
    out.map_in_place(|p| {
        let l = p.luma();
        let soft = (l - threshold + knee).clamp(0.0, 2.0 * knee);
        let soft = soft * soft / (4.0 * knee + 1e-5);
        let k = soft.max(l - threshold) / l.max(1e-5);
        Rgba { r: p.r * k, g: p.g * k, b: p.b * k, a: 0.0 }
    });
    out
}

/// `a` plus `light` × `weight` per channel, alpha of `a` (`fx_accumulate`).
pub fn accumulate(a: &Frame, light: &Frame, weight: [f32; 3]) -> Frame {
    let mut out = a.clone();
    for (p, l) in out.pixels_mut().iter_mut().zip(light.pixels()) {
        p.r += l.r * weight[0];
        p.g += l.g * weight[1];
        p.b += l.b * weight[2];
    }
    out
}

plugin!(Bloom, "rveg.bloom", n_("Bloom"), LIGHT, [
    ParamSpec::float("threshold", n_("Threshold"), "", 0.0, 1.0, 0.6),
    ParamSpec::float("knee", n_("Softness"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("radius", n_("Radius"), n_("px"), 1.0, 200.0, 30.0),
    ParamSpec::float("spread", n_("Spread"), "", 0.0, 1.0, 0.6),
    ParamSpec::float("intensity", n_("Intensity"), "", 0.0, 5.0, 1.0),
    ParamSpec::color("tint", n_("Tint"), [1.0, 1.0, 1.0, 1.0]),
]);

/// Number of sizes a bloom spreads its light at, each twice the previous one.
const BLOOM_LEVELS: usize = 4;

/// A bloom at an instant: threshold and knee (linear), and per level the blur that leads to it
/// from the previous one (sigma) and its weight per channel.
type BloomSettings = (f32, f32, Vec<(f32, [f32; 3])>);

fn bloom_settings(p: &Params, ctx: &FxContext) -> Option<BloomSettings> {
    let t = ctx.time;
    let intensity = p.float("intensity", t);
    if intensity <= 0.0 {
        return None;
    }
    let threshold = display_decode(p.float("threshold", t));
    let knee = threshold * p.float("knee", t) + 1e-4;
    let sigma = (p.float("radius", t) * ctx.scale / 3.0).max(MIN_SIGMA);
    let spread = p.float("spread", t);
    let tint = p.color("tint");
    let weights: Vec<f32> = (0..BLOOM_LEVELS).map(|k| spread.powi(k as i32)).collect();
    let total: f32 = weights.iter().sum();
    // Level k has sigma σ·2^k: from the previous one, a blur of σ·√(4^k − 4^(k−1)).
    let levels = weights
        .iter()
        .enumerate()
        .map(|(k, w)| {
            let step = if k == 0 { sigma } else { sigma * ((4f32.powi(k as i32) - 4f32.powi(k as i32 - 1)).sqrt()) };
            let w = intensity * w / total;
            (step.max(MIN_SIGMA), [tint[0] * w, tint[1] * w, tint[2] * w])
        })
        .collect();
    Some((threshold, knee, levels))
}

/// Bloom on a linear frame: the bright part spread level after level, each added back.
pub fn bloom(src: &Frame, threshold: f32, knee: f32, levels: &[(f32, [f32; 3])]) -> Frame {
    let mut level = bright_part(src, threshold, knee);
    let mut out = src.clone();
    for (sigma, weight) in levels {
        level = gaussian_blur(&level, *sigma);
        out = accumulate(&out, &level, *weight);
    }
    out
}

impl VideoFx for Bloom {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let Some((threshold, knee, levels)) = bloom_settings(p, ctx) else { return };
        in_light(frame, true, |f| *f = bloom(f, threshold, knee, &levels));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(match bloom_settings(p, ctx) {
            Some((threshold, knee, levels)) => kernel_in_light(true, vec![FxKernel::Bloom { threshold, knee, levels }]),
            None => FxKernel::Identity,
        })
    }
}

plugin!(LightRays, "rveg.fx_light_rays", n_("Light rays"), LIGHT, [
    ParamSpec::float("length", n_("Length"), "%", 0.0, 95.0, 40.0),
    ParamSpec::float("threshold", n_("Threshold"), "", 0.0, 1.0, 0.7),
    ParamSpec::float("intensity", n_("Intensity"), "", 0.0, 5.0, 1.0),
    ParamSpec::color("color", n_("Color"), [1.0, 0.95, 0.85, 1.0]),
    ParamSpec::float("center_x", n_("Center X"), "%", -50.0, 50.0, 0.0),
    ParamSpec::float("center_y", n_("Center Y"), "%", -50.0, 50.0, -30.0),
]);

/// Light rays at an instant: threshold and knee (linear), the passes that stretch the light from
/// the center, and its weight per channel.
type RaysSettings = (f32, f32, Vec<SmearPass>, [f32; 3]);

fn rays_settings(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<RaysSettings> {
    let t = ctx.time;
    let intensity = p.float("intensity", t);
    if intensity <= 0.0 {
        return None;
    }
    let passes = zoom_passes(p.float("length", t) / 100.0, center(p, ctx, w, h), w, h, false)?;
    let threshold = display_decode(p.float("threshold", t));
    let color = p.color("color");
    Some((threshold, 0.5 * threshold + 1e-4, passes, [0, 1, 2].map(|c| color[c] * intensity)))
}

impl VideoFx for LightRays {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let Some((threshold, knee, passes, weight)) = rays_settings(p, ctx, frame.width(), frame.height()) else { return };
        in_light(frame, true, |f| {
            let mut rays = bright_part(f, threshold, knee);
            run_passes(&mut rays, &passes);
            *f = accumulate(f, &rays, weight);
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match rays_settings(p, ctx, w, h) {
            Some((threshold, knee, passes, weight)) => kernel_in_light(true, vec![FxKernel::Rays { threshold, knee, passes, weight }]),
            None => FxKernel::Identity,
        })
    }
}

plugin!(LensFlare, "rveg.fx_lens_flare", n_("Lens flare"), LIGHT, [
    ParamSpec::float("strength", n_("Strength"), "", 0.0, 3.0, 1.0),
    ParamSpec::color("color", n_("Color"), [1.0, 0.92, 0.8, 1.0]),
    ParamSpec::float("center_x", n_("Center X"), "%", -50.0, 50.0, -25.0),
    ParamSpec::float("center_y", n_("Center Y"), "%", -50.0, 50.0, -25.0),
]);

impl LensFlare {
    /// The flare of the lens flare transition at its brightest, without the burn of the cut.
    fn stage(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<crate::transition::FlareStage> {
        let strength = p.float("strength", ctx.time);
        if strength <= 0.0 {
            return None;
        }
        let c = p.color("color");
        let center = [p.float("center_x", ctx.time) / 100.0, p.float("center_y", ctx.time) / 100.0];
        Some(still_flare(center, Rgba { r: c[0], g: c[1], b: c[2], a: 1.0 }, strength, w as f32, h as f32))
    }
}

impl VideoFx for LensFlare {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let Some(stage) = Self::stage(p, ctx, frame.width(), frame.height()) else { return };
        let hf = frame.height() as f32;
        let src = frame.clone();
        *frame = par_frame(src.width(), src.height(), |x, y| {
            let k = stage.light(x as f32 + 0.5, y as f32 + 0.5, hf);
            crate::transition::expose(src.get(x, y), k.map(|v| 1.0 - (-v).exp()))
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match Self::stage(p, ctx, w, h) {
            Some(s) => FxKernel::Flare { x: s.sx, y: s.sy, hf: h as f32, tint: s.tint, ghosts: s.ghosts.clone() },
            None => FxKernel::Identity,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Chromatic aberration

const FRINGES: &[&str] = &[n_("Lens (from the center)"), n_("Shift")];

plugin!(ChromaticAberration, "rveg.chromatic_aberration", n_("Chromatic aberration"), LENS, [
    ParamSpec::float("amount", n_("Amount"), n_("px"), 0.0, 50.0, 6.0),
    ParamSpec::choice("mode", n_("Mode"), FRINGES, 0),
    ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 0.0),
    CENTER_X,
    CENTER_Y,
]);

/// How the red and blue channels move apart (`fx_chromatic`): from the center (`radial`: red
/// scaled by 1 + `k`, blue by 1 − `k`), or shifted by ±(`dx`, `dy`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fringe {
    pub radial: bool,
    pub cx: f32,
    pub cy: f32,
    pub k: f32,
    pub dx: f32,
    pub dy: f32,
}

impl Fringe {
    pub fn params(&self) -> [f32; 6] {
        [if self.radial { 1.0 } else { 0.0 }, self.cx, self.cy, self.k, self.dx, self.dy]
    }

    /// Where the red and the blue of the pixel centered at (`x`, `y`) come from.
    fn sources(&self, x: f32, y: f32) -> ((f32, f32), (f32, f32)) {
        if self.radial {
            let (dx, dy) = (x - self.cx, y - self.cy);
            ((self.cx + dx * (1.0 + self.k), self.cy + dy * (1.0 + self.k)), (self.cx + dx * (1.0 - self.k), self.cy + dy * (1.0 - self.k)))
        } else {
            ((x + self.dx, y + self.dy), (x - self.dx, y - self.dy))
        }
    }

    pub fn apply(&self, src: &Frame) -> Frame {
        par_frame(src.width(), src.height(), |x, y| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let ((rx, ry), (bx, by)) = self.sources(px, py);
            let (r, g, b) = (src.sample_mirror(rx, ry), src.get(x, y), src.sample_mirror(bx, by));
            Rgba { r: r.r, g: g.g, b: b.b, a: r.a.max(g.a).max(b.a) }
        })
    }
}

impl ChromaticAberration {
    fn fringe(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Fringe> {
        let amount = p.float("amount", ctx.time) * ctx.scale;
        if amount < 0.05 {
            return None;
        }
        let (cx, cy) = center(p, ctx, w, h);
        let (sin, cos) = p.float("angle", ctx.time).to_radians().sin_cos();
        Some(Fringe { radial: p.choice("mode") == 0, cx, cy, k: amount / half_diagonal(w, h), dx: amount / 2.0 * cos, dy: amount / 2.0 * sin })
    }
}

impl VideoFx for ChromaticAberration {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(f) = Self::fringe(p, ctx, frame.width(), frame.height()) {
            *frame = f.apply(frame);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(match Self::fringe(p, ctx, w, h) {
            Some(f) => FxKernel::Chromatic(f.params()),
            None => FxKernel::Identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn run(fx: &dyn VideoFx, frame: &mut Frame, v: &ParamValues) {
        fx.apply(frame, &Params::new(fx.info().params, v), &FxContext::at(Time::ZERO));
    }

    /// A white dot in the middle of a dark frame.
    fn dot(w: u32, h: u32) -> Frame {
        Frame::from_fn(w, h, |x, y| if x == w / 2 && y == h / 2 { Rgba::WHITE } else { Rgba::rgb(0.05, 0.05, 0.05) })
    }

    #[test]
    fn linear_light_goes_there_and_back() {
        let src = Frame::from_fn(8, 8, |x, y| Rgba::with_alpha(x as f32 / 7.0, y as f32 / 7.0, 0.3, 0.5 + 0.5 * (x % 2) as f32));
        let mut f = src.clone();
        to_linear(&mut f);
        assert!(f.get(4, 0).r < src.get(4, 0).r, "the mid-tones get darker in linear light");
        to_display(&mut f);
        for (a, b) in f.pixels().iter().zip(src.pixels()) {
            assert!((a.r - b.r).abs() < 1e-5 && (a.g - b.g).abs() < 1e-5 && a.a == b.a);
        }
    }

    #[test]
    fn a_blur_in_linear_light_keeps_highlights_bright() {
        // Half white, half black: in linear light the edge is brighter than in display values.
        let src = Frame::from_fn(40, 8, |x, _| if x < 20 { Rgba::WHITE } else { Rgba::BLACK });
        let edge = |linear: bool| {
            let mut f = src.clone();
            run(&DirectionalBlur, &mut f, &values([("length", 20.0.into()), ("linear", linear.into())]));
            f.get(22, 4).r
        };
        assert!(edge(true) > edge(false) + 0.1, "{} vs {}", edge(true), edge(false));
    }

    #[test]
    fn the_directional_blur_streaks_along_its_angle_only() {
        let mut f = dot(41, 41);
        run(&DirectionalBlur, &mut f, &values([("length", 16.0.into())]));
        assert!(f.get(26, 20).r > 0.1, "streak to the right");
        assert!(f.get(14, 20).r > 0.1, "and to the left");
        assert!(f.get(20, 26).r < 0.06, "nothing above or below");
        let mut f = dot(41, 41);
        run(&DirectionalBlur, &mut f, &values([("length", 16.0.into()), ("angle", 90.0.into())]));
        assert!(f.get(20, 26).r > 0.1 && f.get(26, 20).r < 0.06);
    }

    #[test]
    fn radial_and_zoom_blurs_leave_their_center_sharp() {
        let frame = Frame::from_fn(64, 64, |x, y| if (x / 4 + y / 4) % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE });
        for fx in [&RadialBlur as &dyn VideoFx, &ZoomBlur] {
            let mut f = frame.clone();
            // In display values: the geometry alone (in linear light, the faintest share of white
            // already lifts a black pixel well up).
            run(fx, &mut f, &values([("angle", 20.0.into()), ("amount", 40.0.into()), ("linear", false.into())]));
            // How much a 4 × 4 square of pixels changed.
            let change = |x0: u32, y0: u32| (0..16).map(|i| (f.get(x0 + i % 4, y0 + i / 4).r - frame.get(x0 + i % 4, y0 + i / 4).r).abs()).sum::<f32>() / 16.0;
            let (center, corner) = (change(32, 32), change(2, 2));
            assert!(corner > 0.2 && center < corner / 3.0, "{}: center {center}, corner {corner}", fx.info().id);
        }
    }

    #[test]
    fn the_lens_blur_turns_a_bright_point_into_its_iris() {
        let mut round = dot(61, 61);
        run(&LensBlur, &mut round, &values([("radius", 10.0.into()), ("highlights", 6.0.into()), ("threshold", 0.5.into())]));
        // A disk of light, about as bright at its edge as at its center.
        let (c, edge, out) = (round.get(30, 30).r, round.get(37, 30).r, round.get(43, 30).r);
        assert!(edge > 0.5 * c && out < 0.6 * edge, "center {c}, edge {edge}, outside {out}");
        // A hexagon: a vertex reaches farther than a flat side.
        let mut hex = dot(61, 61);
        run(&LensBlur, &mut hex, &values([("radius", 12.0.into()), ("shape", ParamValue::Choice(2)), ("highlights", 6.0.into()), ("threshold", 0.5.into())]));
        assert!(hex.get(41, 30).r > hex.get(30, 41).r + 0.01, "vertex {} vs side {}", hex.get(41, 30).r, hex.get(30, 41).r);
    }

    #[test]
    fn the_tilt_shift_keeps_its_band_sharp() {
        let frame = Frame::from_fn(64, 64, |x, y| if (x / 2 + y / 2) % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE });
        let mut f = frame.clone();
        run(&TiltShift, &mut f, &values([("radius", 12.0.into())]));
        let contrast = |y: u32| (f.get(30, y).r - f.get(32, y).r).abs();
        assert!(contrast(32) > 0.9, "sharp in the band");
        assert!(contrast(2) < 0.2, "blurred at the top");
        assert!(contrast(61) < 0.2, "and at the bottom");
    }

    #[test]
    fn bloom_and_rays_add_light_only_around_highlights() {
        // A small white square in the middle of a dark frame.
        let src = Frame::from_fn(61, 61, |x, y| if (28..33).contains(&x) && (28..33).contains(&y) { Rgba::WHITE } else { Rgba::rgb(0.05, 0.05, 0.05) });
        let mut bloomed = src.clone();
        run(&Bloom, &mut bloomed, &ParamValues::new());
        assert!(bloomed.get(36, 30).r > src.get(36, 30).r + 0.05, "a halo around the light: {}", bloomed.get(36, 30).r);
        let dark = Frame::filled(20, 20, Rgba::rgb(0.3, 0.3, 0.3));
        let mut f = dark.clone();
        run(&Bloom, &mut f, &ParamValues::new());
        assert_eq!(f, dark, "below the threshold, nothing");
        let mut rays = src.clone();
        run(&LightRays, &mut rays, &values([("center_y", 0.0.into()), ("center_x", (-40.0).into()), ("length", 60.0.into())]));
        // From a light on the left of the dot, the ray goes on to the right of it.
        let added = |x: u32| rays.get(x, 30).r - src.get(x, 30).r;
        assert!(added(40) > 0.02 && added(20).abs() < 0.01, "right {}, left {}", added(40), added(20));
    }

    #[test]
    fn chromatic_aberration_parts_red_and_blue_away_from_the_center() {
        let src = Frame::from_fn(64, 64, |x, _| if x < 50 { Rgba::BLACK } else { Rgba::WHITE });
        let mut f = src.clone();
        run(&ChromaticAberration, &mut f, &values([("amount", 8.0.into())]));
        // Near the edge on the right: red reaches farther in than blue.
        let p = f.get(48, 32);
        assert!(p.r > p.g && p.b < 0.05 && p.a == 1.0, "{p:?}");
        // At the center, nothing moves.
        assert_eq!(f.get(32, 32), src.get(32, 32));
    }

    #[test]
    fn the_lens_flare_lights_up_its_source() {
        let mut f = Frame::filled(64, 36, Rgba::rgb(0.1, 0.1, 0.1));
        run(&LensFlare, &mut f, &values([("center_x", 0.0.into()), ("center_y", 0.0.into())]));
        assert!(f.get(32, 18).r > 0.8 && f.get(2, 2).r < f.get(32, 18).r);
    }
}
