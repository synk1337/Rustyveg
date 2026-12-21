//! Enhance: noise reduction, skin smoothing, clarity and dehaze, what DaVinci Resolve, Lightroom
//! and CapCut ("Retouch", "Clarity", "Dehaze") offer to fix a shot rather than to style it.
//!
//! All four rest on one edge-preserving smoothing, the guided filter (He, Sun and Tang), each
//! channel guided by itself: around each pixel, over a Gaussian of `sigma` pixels, a channel
//! keeps its variations stronger than √`eps` (edges, features) and is smoothed where they are
//! weaker (noise, pores, haze). It costs four blurs whatever the radius, made at a reduced size
//! when the radius is large (the fast guided filter: its coefficients vary slowly, so they are
//! computed small and enlarged, the result made at full size from them). A pass makes the plane to
//! smooth from the picture ([`plane`]: its straight color, a luminance and two color
//! differences, or its dark channel), [`guided`] smooths it, and a pass joins the picture and the
//! smoothed plane: [`denoise_join`], [`skin_join`], [`clarity_join`], [`dehaze_join`]. The
//! graphics card runs the same steps (`FxKernel::Guided`).

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::creative::{hue_chroma, hue_match};
use crate::fx::{FxContext, VideoFx, gaussian_blur, plugin};
use crate::gpu::FxKernel;
use crate::{Frame, Rgba};

const ENHANCE: &str = n_("Enhance");

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smooth01(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

fn rgb(p: Rgba) -> [f32; 3] {
    [p.r, p.g, p.b]
}

/// A plane: three values per pixel (of any sign), alpha 1.
fn values(c: [f32; 3]) -> Rgba {
    Rgba { r: c[0], g: c[1], b: c[2], a: 1.0 }
}

/// The plane of each pixel, from another of the same size.
fn per_pixel(src: &Frame, f: impl Fn(Rgba) -> [f32; 3]) -> Frame {
    let (w, h) = src.size();
    Frame::from_fn(w, h, |x, y| values(f(src.get(x, y))))
}

/// The plane of each pixel, from two others of the same size.
fn zip(a: &Frame, b: &Frame, f: impl Fn([f32; 3], [f32; 3]) -> [f32; 3]) -> Frame {
    let (w, h) = a.size();
    Frame::from_fn(w, h, |x, y| values(f(rgb(a.get(x, y)), rgb(b.get(x, y)))))
}

/// What is smoothed (`fx_guided_plane`, the same modes).
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Plane {
    /// The straight color.
    Color,
    /// The luminance and the differences blue − luminance, red − luminance: noise of light and
    /// noise of color apart.
    Opponent,
    /// The dark channel: the smallest channel of the color divided by the haze's.
    Dark([f32; 3]),
}

impl Plane {
    fn params(self) -> Vec<f32> {
        match self {
            Plane::Color => vec![0.0, 1.0, 1.0, 1.0],
            Plane::Opponent => vec![1.0, 1.0, 1.0, 1.0],
            Plane::Dark(a) => vec![2.0, a[0], a[1], a[2]],
        }
    }
}

/// The plane of a straight color.
pub fn plane_of(c: [f32; 3], mode: Plane) -> [f32; 3] {
    match mode {
        Plane::Color => c,
        Plane::Opponent => {
            let y = luma(c);
            [y, c[2] - y, c[0] - y]
        }
        Plane::Dark(a) => {
            let d = (c[0] / a[0].max(1e-3)).min(c[1] / a[1].max(1e-3)).min(c[2] / a[2].max(1e-3)).clamp(0.0, 1.0);
            [d; 3]
        }
    }
}

/// The color of an opponent plane's values.
fn from_opponent(v: [f32; 3]) -> [f32; 3] {
    let (r, b) = (v[0] + v[2], v[0] + v[1]);
    [r, (v[0] - 0.2126 * r - 0.0722 * b) / 0.7152, b]
}

/// The plane made from a picture (`fx_guided_plane`).
pub fn plane(src: &Frame, mode: Plane) -> Frame {
    per_pixel(src, |p| plane_of(p.straight(), mode))
}

/// How much smaller the coefficients of a guided filter of `sigma` pixels are computed: 1 up to
/// 8 pixels, then a quarter of the radius, 8 at most.
pub fn guided_scale(sigma: f32) -> u32 {
    ((sigma / 4.0).floor() as u32).clamp(1, 8)
}

/// The size the coefficients of a guided filter of `sigma` pixels are computed at, for a plane of
/// `w` × `h`.
pub fn guided_size(w: u32, h: u32, sigma: f32) -> (u32, u32) {
    let s = guided_scale(sigma);
    (w.div_ceil(s), h.div_ceil(s))
}

/// The guided filter of a plane, each channel guiding itself, over a Gaussian of `sigma`
/// pixels; `eps` per channel (`guided_*` kernels). The coefficients are computed at
/// [`guided_size`] and enlarged (bilinear, mirrored edges).
pub fn guided(p: &Frame, sigma: f32, eps: [f32; 3]) -> Frame {
    let (w, h) = p.size();
    let (lw, lh) = guided_size(w, h, sigma);
    let low = if (lw, lh) == (w, h) { p.clone() } else { p.downscale(lw, lh) };
    let ls = sigma * lw as f32 / w as f32;
    let blur = |f: &Frame| gaussian_blur(f, ls);
    let m = blur(&low);
    let m2 = blur(&per_pixel(&low, |c| [c.r * c.r, c.g * c.g, c.b * c.b]));
    let a = zip(&m, &m2, |m, m2| std::array::from_fn(|i| {
        let var = (m2[i] - m[i] * m[i]).max(0.0);
        var / (var + eps[i])
    }));
    let b = zip(&m, &a, |m, a| std::array::from_fn(|i| m[i] - a[i] * m[i]));
    let (a, b) = (blur(&a), blur(&b));
    let (sx, sy) = (lw as f32 / w as f32, lh as f32 / h as f32);
    let at = |f: &Frame, x: u32, y: u32| rgb(f.sample_mirror((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy));
    let t = Frame::from_fn(w, h, |x, y| {
        let (a, p) = (at(&a, x, y), rgb(p.get(x, y)));
        values(std::array::from_fn(|i| a[i] * p[i]))
    });
    Frame::from_fn(w, h, |x, y| {
        let (t, b) = (rgb(t.get(x, y)), at(&b, x, y));
        values(std::array::from_fn(|i| t[i] + b[i]))
    })
}

/// The picture and its smoothed plane joined pixel by pixel: `f(straight color, smoothed values)`
/// gives the straight color, alpha kept.
fn join(src: &mut Frame, smooth: &Frame, f: impl Fn([f32; 3], [f32; 3]) -> [f32; 3]) {
    let (w, _) = src.size();
    for (i, p) in src.pixels_mut().iter_mut().enumerate() {
        if p.a <= 1e-6 {
            continue;
        }
        let q = smooth.get(i as u32 % w, i as u32 / w);
        *p = Rgba::from_straight(f(p.straight(), rgb(q)), p.a);
    }
}

/// The settings of the whole of an enhancement, as both engines run it.
struct Steps {
    plane: Plane,
    sigma: f32,
    eps: [f32; 3],
    join: &'static str,
    params: Vec<f32>,
}

impl Steps {
    fn kernel(self) -> FxKernel {
        FxKernel::Guided { make: ("fx_guided_plane", self.plane.params()), sigma: self.sigma, eps: self.eps, join: (self.join, self.params) }
    }
    fn apply(self, frame: &mut Frame, f: impl Fn([f32; 3], [f32; 3], &[f32]) -> [f32; 3]) {
        let smooth = guided(&plane(frame, self.plane), self.sigma, self.eps);
        join(frame, &smooth, |c, q| f(c, q, &self.params));
    }
}

/// A radius in pixels of the full-size frame, in render pixels (half a pixel at least).
fn radius(p: &Params, ctx: &FxContext, id: &str) -> f32 {
    (p.float(id, ctx.time) * ctx.scale).max(0.5)
}

// ---------------------------------------------------------------------------------------------
// Noise reduction.

plugin!(NoiseReduction, "rveg.noise_reduction", n_("Noise reduction"), ENHANCE, [
    ParamSpec::float("strength", n_("Strength"), "%", 0.0, 100.0, 50.0),
    ParamSpec::float("color", n_("Color noise"), "%", 0.0, 100.0, 70.0),
    ParamSpec::float("radius", n_("Radius"), n_("px"), 0.5, 8.0, 2.0),
    ParamSpec::float("detail", n_("Detail kept"), "%", 0.0, 100.0, 15.0),
]);

fn denoise_steps(p: &Params, ctx: &FxContext) -> Steps {
    let k = |id, base: f32, span: f32| (base + span * p.float(id, ctx.time) / 100.0).powi(2);
    let (light, color) = (k("strength", 0.01, 0.09), k("color", 0.01, 0.15));
    Steps { plane: Plane::Opponent, sigma: radius(p, ctx, "radius"), eps: [light, color, color], join: "fx_denoise_join", params: vec![p.float("detail", ctx.time) / 100.0] }
}

/// The color of the smoothed opponent values, some of the picture's detail given back
/// (`fx_denoise_join`; `v`: detail kept).
pub fn denoise_join(c: [f32; 3], q: [f32; 3], v: &[f32]) -> [f32; 3] {
    let s = from_opponent(q);
    std::array::from_fn(|i| s[i] + (c[i] - s[i]) * v[0])
}

impl VideoFx for NoiseReduction {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        denoise_steps(p, ctx).apply(frame, denoise_join);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(denoise_steps(p, ctx).kernel())
    }
    fn cleans(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Skin smoothing.

plugin!(SkinSmoothing, "rveg.skin_smoothing", n_("Skin smoothing"), ENHANCE, [
    ParamSpec::float("smoothing", n_("Smoothing"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("radius", n_("Radius"), n_("px"), 1.0, 40.0, 6.0),
    ParamSpec::float("texture", n_("Texture kept"), "%", 0.0, 100.0, 25.0),
    ParamSpec::float("brighten", n_("Brighten"), "%", 0.0, 100.0, 15.0),
    ParamSpec::toggle("skin_only", n_("Skin tones only"), true),
]);

/// How much a straight color is of skin: an orange hue (from red to yellow), some saturation,
/// not too dark.
pub fn skin(c: [f32; 3]) -> f32 {
    let (h, chroma) = hue_chroma(c);
    let mx = c[0].max(c[1]).max(c[2]);
    let s = if mx > 1e-6 { chroma / mx } else { 0.0 };
    let hue = hue_match(h, chroma, 0.4, 0.35, 0.3);
    let saturation = 1.0 - smooth01(((s - 0.6) / 0.25).clamp(0.0, 1.0));
    let light = smooth01(((mx - 0.12) / 0.15).clamp(0.0, 1.0));
    hue * saturation * light
}

fn skin_steps(p: &Params, ctx: &FxContext) -> Steps {
    let s = p.float("smoothing", ctx.time) / 100.0;
    let eps = (0.02 + 0.08 * s).powi(2);
    let only = if p.toggle("skin_only") { 1.0 } else { 0.0 };
    let params = vec![1.0 - p.float("texture", ctx.time) / 100.0, p.float("brighten", ctx.time) / 100.0, only];
    Steps { plane: Plane::Color, sigma: radius(p, ctx, "radius"), eps: [eps; 3], join: "fx_skin_join", params }
}

/// The smoothed color where there is skin (or everywhere), lightened a little (`fx_skin_join`;
/// `v`: how much is smoothed, how much lightened, skin only).
pub fn skin_join(c: [f32; 3], q: [f32; 3], v: &[f32]) -> [f32; 3] {
    let w = if v[2] > 0.5 { skin(c) } else { 1.0 };
    let k = v[0] * w;
    let lift = 0.25 * v[1] * w;
    std::array::from_fn(|i| {
        let s = c[i] + (q[i] - c[i]) * k;
        s + (1.0 - s) * lift
    })
}

impl VideoFx for SkinSmoothing {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        skin_steps(p, ctx).apply(frame, skin_join);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(skin_steps(p, ctx).kernel())
    }
    fn cleans(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Clarity.

plugin!(Clarity, "rveg.clarity", n_("Clarity"), ENHANCE, [
    ParamSpec::float("amount", n_("Amount"), "%", -100.0, 100.0, 40.0),
    ParamSpec::float("radius", n_("Radius"), n_("px"), 4.0, 100.0, 25.0),
]);

fn clarity_steps(p: &Params, ctx: &FxContext) -> Steps {
    Steps { plane: Plane::Color, sigma: radius(p, ctx, "radius"), eps: [0.01; 3], join: "fx_clarity_join", params: vec![p.float("amount", ctx.time) / 100.0] }
}

/// More local contrast: the picture's luminance away from its smoothed one, added again (> 0);
/// or less: the picture brought to the smoothed one (< 0) (`fx_clarity_join`; `v`: amount).
pub fn clarity_join(c: [f32; 3], q: [f32; 3], v: &[f32]) -> [f32; 3] {
    let k = v[0];
    if k >= 0.0 {
        let d = 1.5 * k * (luma(c) - luma(q));
        c.map(|x| x + d)
    } else {
        std::array::from_fn(|i| c[i] + (q[i] - c[i]) * -k)
    }
}

impl VideoFx for Clarity {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        clarity_steps(p, ctx).apply(frame, clarity_join);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(clarity_steps(p, ctx).kernel())
    }
}

// ---------------------------------------------------------------------------------------------
// Dehaze.

plugin!(Dehaze, "rveg.dehaze", n_("Dehaze"), ENHANCE, [
    ParamSpec::float("amount", n_("Amount"), "%", -100.0, 100.0, 50.0),
    ParamSpec::color("haze", n_("Haze color"), [0.85, 0.88, 0.92, 1.0]),
]);

fn dehaze_steps(p: &Params, ctx: &FxContext, h: u32) -> Steps {
    let a = p.color("haze");
    let haze = [a[0].max(0.05), a[1].max(0.05), a[2].max(0.05)];
    let params = vec![p.float("amount", ctx.time) / 100.0, haze[0], haze[1], haze[2]];
    Steps { plane: Plane::Dark(haze), sigma: (0.01 * h as f32).max(0.5), eps: [1e-3; 3], join: "fx_dehaze_join", params }
}

/// The haze taken away where the smoothed dark channel says there is some (> 0), or a fog laid,
/// thicker where it is light (< 0) (`fx_dehaze_join`; `v`: amount, haze color).
pub fn dehaze_join(c: [f32; 3], q: [f32; 3], v: &[f32]) -> [f32; 3] {
    let (k, a) = (v[0], [v[1], v[2], v[3]]);
    let d = q[0];
    if k >= 0.0 {
        let t = (1.0 - 0.95 * k * d).max(0.1);
        std::array::from_fn(|i| ((c[i] - a[i]) / t + a[i]).clamp(0.0, 1.0))
    } else {
        let fog = -k * 0.75 * (0.4 + 0.6 * d);
        std::array::from_fn(|i| c[i] + (a[i] - c[i]) * fog)
    }
}

impl VideoFx for Dehaze {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let h = frame.height();
        dehaze_steps(p, ctx, h).apply(frame, dehaze_join);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, h: u32) -> Option<FxKernel> {
        Some(dehaze_steps(p, ctx, h).kernel())
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::params::defaults;
    use rveg_core::{ParamValue, ParamValues, Time};

    use super::*;
    use crate::stylize::{hash3, unit};

    fn params(info: &'static PluginInfo, set: &[(&str, ParamValue)]) -> ParamValues {
        let mut v = defaults(info.params);
        for (k, x) in set {
            v.insert((*k).to_owned(), x.clone());
        }
        v
    }

    fn run(fx: &dyn VideoFx, frame: &Frame, set: &[(&str, ParamValue)]) -> Frame {
        let values = params(fx.info(), set);
        let mut f = frame.clone();
        fx.apply(&mut f, &Params::new(fx.info().params, &values), &FxContext::at(Time::ZERO));
        f
    }

    /// Left half `left`, right half `right`, with a noise of ±`noise` per channel.
    fn halves(left: [f32; 3], right: [f32; 3], noise: f32) -> Frame {
        Frame::from_fn(64, 32, |x, y| {
            let c = if x < 32 { left } else { right };
            let n = |k: u32| (unit(hash3(x, y, k)) - 0.5) * 2.0 * noise;
            Rgba::rgb(c[0] + n(1), c[1] + n(2), c[2] + n(3))
        })
    }

    /// Mean absolute difference from the flat color, away from the edge.
    fn roughness(f: &Frame, left: [f32; 3]) -> f32 {
        let mut sum = 0.0;
        for y in 4..28 {
            for x in 4..24 {
                let c = f.get(x, y).straight();
                sum += (0..3).map(|i| (c[i] - left[i]).abs()).sum::<f32>();
            }
        }
        sum / (24.0 * 20.0 * 3.0)
    }

    #[test]
    fn noise_goes_and_edges_stay() {
        let (dark, light) = ([0.2, 0.25, 0.3], [0.8, 0.75, 0.7]);
        let noisy = halves(dark, light, 0.06);
        let clean = run(&NoiseReduction, &noisy, &[("strength", 80.0.into()), ("detail", 0.0.into())]);
        assert!(roughness(&clean, dark) < 0.4 * roughness(&noisy, dark), "{} vs {}", roughness(&clean, dark), roughness(&noisy, dark));
        // The edge stays sharp: a pixel either side keeps its side.
        assert!(clean.get(30, 16).luma() < 0.35 && clean.get(33, 16).luma() > 0.65);
        // All the detail kept: the picture unchanged.
        let same = run(&NoiseReduction, &noisy, &[("detail", 100.0.into())]);
        for (a, b) in same.pixels().iter().zip(noisy.pixels()) {
            assert!((a.r - b.r).abs() < 1e-5 && (a.g - b.g).abs() < 1e-5);
        }
    }

    #[test]
    fn skin_is_smoothed_and_the_rest_left_alone() {
        let (face, sky) = ([0.85, 0.62, 0.5], [0.3, 0.5, 0.85]);
        assert!(skin(face) > 0.9 && skin(sky) < 0.01 && skin([0.5, 0.5, 0.5]) < 0.01, "{}", skin(face));
        let noisy = halves(face, sky, 0.05);
        let smooth = run(&SkinSmoothing, &noisy, &[("texture", 0.0.into()), ("brighten", 0.0.into()), ("smoothing", 100.0.into())]);
        assert!(roughness(&smooth, face) < 0.5 * roughness(&noisy, face));
        // The sky half is untouched.
        for y in 0..32 {
            for x in 40..64 {
                assert_eq!(smooth.get(x, y), noisy.get(x, y));
            }
        }
        let everywhere = run(&SkinSmoothing, &halves(sky, face, 0.05), &[("skin_only", ParamValue::Toggle(false)), ("texture", 0.0.into()), ("brighten", 0.0.into())]);
        assert!(roughness(&everywhere, sky) < 0.6 * roughness(&halves(sky, face, 0.05), sky));
    }

    #[test]
    fn clarity_and_dehaze_change_the_contrast() {
        let flat = halves([0.4, 0.4, 0.4], [0.6, 0.6, 0.6], 0.0);
        // Clarity: the edge's sides pushed apart; negative: brought together.
        let more = run(&Clarity, &flat, &[("amount", 100.0.into()), ("radius", 8.0.into())]);
        assert!(more.get(28, 16).luma() < 0.39 && more.get(35, 16).luma() > 0.61, "{:?}", more.get(28, 16));
        let less = run(&Clarity, &flat, &[("amount", (-100.0).into()), ("radius", 8.0.into())]);
        assert!(less.get(31, 16).luma() >= 0.4 - 1e-4 && less.get(32, 16).luma() <= 0.6 + 1e-4);
        // Dehaze: a hazy gray-blue gets darker and more contrasted; fog lightens.
        let hazy = halves([0.6, 0.65, 0.72], [0.75, 0.78, 0.83], 0.0);
        let clear = run(&Dehaze, &hazy, &[("amount", 100.0.into())]);
        let (l, r) = (clear.get(8, 16).luma(), clear.get(56, 16).luma());
        let (hl, hr) = (hazy.get(8, 16).luma(), hazy.get(56, 16).luma());
        assert!(l < hl && r / l > 1.2 * hr / hl, "{l} {r}");
        let fog = run(&Dehaze, &halves([0.1, 0.2, 0.1], [0.3, 0.3, 0.3], 0.0), &[("amount", (-100.0).into())]);
        assert!(fog.get(8, 16).luma() > 0.35);
    }
}
