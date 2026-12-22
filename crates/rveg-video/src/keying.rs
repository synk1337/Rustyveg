//! Keying and compositing: the chroma key and the luma key cut a subject out of its background;
//! the crop with rounded corners, the drop shadow and the stroke dress a picture laid over
//! another. The shadow and the stroke work on the picture as placed in the frame, after Pan/Crop
//! ([`VideoFx::framed`]): they reach past the clip's own edges, around a picture-in-picture or a
//! cut-out subject, where other editors make you nest the clip first.
//!
//! The light wrap reads the picture beneath its layer ([`VideoFx::backdrop`]): the light of the
//! background bleeds over the subject's edges, so a keyed subject sits in its new scene instead of
//! looking cut out.
//!
//! Keys, shadows and strokes share one shape on the GPU ([`FxKernel::Layered`]): a plane made from
//! the picture (the matte, the shape of the shadow or of the outline), grown or shrunk, blurred,
//! then put back with the picture. [`layered`] is the same computation on the CPU.

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::{FxContext, VideoFx, gaussian_blur, plugin};
use crate::gpu::FxKernel;
use crate::transition::par_frame;
use crate::{Frame, Rgba};

const KEYING: &str = n_("Keying");
pub(crate) const COMPOSITING: &str = n_("Compositing");

/// Rec.709 weights of red, green and blue in the luminance.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// A plane of values, one per pixel, held in a frame's four channels: the GPU's buffers and blur
/// carry it unchanged.
fn plane(w: u32, h: u32, f: impl Fn(u32, u32) -> f32 + Sync) -> Frame {
    par_frame(w, h, |x, y| {
        let v = f(x, y);
        Rgba { r: v, g: v, b: v, a: v }
    })
}

/// Share of the diagonal strokes in an octagon touching a circle (1 − 1/√2): with straight
/// strokes `a` long and diagonal ones `b` steps long, it reaches `a` + 2`b` pixels along the axes
/// and `a` + `b` diagonal steps along the diagonals.
const DIAGONAL: f32 = 1.0 - std::f32::consts::FRAC_1_SQRT_2;

/// The passes that grow or shrink a plane by `r` pixels (`fx_spread`): a direction in whole
/// pixels and a number of steps in that direction. Together they draw an octagon close to a disc,
/// at the cost of four lines instead of a whole disc per pixel; a last pass (direction 0, 0) adds
/// the fraction of a pixel left, so an animated width moves smoothly.
pub fn spread_passes(r: f32) -> Vec<(i32, i32, f32)> {
    let r = r.abs();
    let whole = r.floor();
    let b = (DIAGONAL * whole).round();
    let a = whole - 2.0 * b;
    let mut passes = Vec::with_capacity(5);
    if a > 0.0 {
        passes.extend([(1, 0, a), (0, 1, a)]);
    }
    if b > 0.0 {
        passes.extend([(1, 1, b), (1, -1, b)]);
    }
    if r - whole > 1e-3 {
        passes.push((0, 0, r - whole));
    }
    passes
}

/// One pass: the largest value along a line through each pixel (the smallest if `grow` is
/// false); with no direction, the four neighbors count by the fraction `steps`. Outside the
/// frame, the edge continues.
fn spread_pass(src: &Frame, (dx, dy, steps): (i32, i32, f32), grow: bool) -> Frame {
    let (w, h) = src.size();
    let (dx, dy) = (dx as i64, dy as i64);
    let at = |x: i64, y: i64| {
        let v = src.get_clamped(x, y).a;
        if grow { v } else { 1.0 - v }
    };
    plane(w, h, |x, y| {
        let (x, y) = (x as i64, y as i64);
        let mut v = at(x, y);
        if dx == 0 && dy == 0 {
            let near = at(x - 1, y).max(at(x + 1, y)).max(at(x, y - 1)).max(at(x, y + 1));
            v = v.max(steps * near);
        } else {
            for s in 1..=steps as i64 {
                v = v.max(at(x + dx * s, y + dy * s)).max(at(x - dx * s, y - dy * s));
            }
        }
        if grow { v } else { 1.0 - v }
    })
}

/// A plane grown (`r` > 0) or shrunk (`r` < 0) by `r` pixels.
pub fn spread(src: Frame, r: f32) -> Frame {
    if r.abs() < 1e-3 {
        return src;
    }
    spread_passes(r).into_iter().fold(src, |plane, pass| spread_pass(&plane, pass, r > 0.0))
}

/// The CPU twin of [`FxKernel::Layered`]: a plane made from the picture, grown or shrunk by
/// `spread` pixels, blurred by `sigma`, then `join` of each pixel and the plane's value there.
fn layered(frame: &mut Frame, make: impl Fn(&Frame, u32, u32) -> f32 + Sync, spread_by: f32, sigma: f32, join: impl Fn(Rgba, f32) -> Rgba + Sync) {
    let (w, h) = frame.size();
    let src = &*frame;
    let mut layer = spread(plane(w, h, |x, y| make(src, x, y)), spread_by);
    if sigma > 0.15 {
        layer = gaussian_blur(&layer, sigma);
    }
    *frame = par_frame(w, h, |x, y| join(src.get(x, y), layer.get(x, y).a));
}

/// Blur of a softness given in pixels of the project (the radius of the Gaussian blur effect).
fn sigma_of(px: f32, ctx: &FxContext) -> f32 {
    px * ctx.scale / 3.0
}

plugin!(ChromaKey, "rveg.chroma_key", n_("Chroma key"), KEYING, [
    ParamSpec::color("key", n_("Key color"), [0.2, 0.7, 0.3, 1.0]),
    ParamSpec::float("tolerance", n_("Tolerance"), "", 0.0, 1.0, 0.4),
    ParamSpec::float("softness", n_("Softness"), "", 0.0, 1.0, 0.3),
    ParamSpec::float("spill", n_("Spill removal"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("shrink", n_("Shrink edges"), "px", -10.0, 10.0, 0.0),
    ParamSpec::float("soften", n_("Soften edges"), "px", 0.0, 20.0, 0.0),
    ParamSpec::choice("view", n_("Show"), &[n_("Result"), n_("Matte")], 0),
]);

/// A chroma key at an instant (`fx_key_matte`, `fx_key_apply`). How much of the screen a color
/// holds is its key channel above the larger of the two others, relative to the key's own: a
/// "color difference" key, as studio keyers do. It is proportional in a pixel half screen and
/// half hair, so fine hair stays half transparent; yellows and cyans keep their green and stay
/// whole; a shadow on the screen is less of the screen, and stays a light shadow unless the
/// tolerance takes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chroma {
    /// The key's main channel, then the two others.
    pub channels: [usize; 3],
    /// How far the key's main channel stands above the others.
    pub reach: f32,
    /// Below `low`, a color is kept whole; from `high`, it is removed; between, partly.
    pub low: f32,
    pub high: f32,
    /// Share of the spill removed from what stays.
    pub spill: f32,
}

impl Chroma {
    pub fn new(p: &Params, ctx: &FxContext) -> Self {
        let k = p.color("key");
        let main = if k[1] >= k[0] && k[1] >= k[2] {
            1
        } else if k[2] >= k[0] {
            2
        } else {
            0
        };
        let channels = [main, (main + 1) % 3, (main + 2) % 3];
        let reach = (k[main] - k[channels[1]].max(k[channels[2]])).max(0.05);
        let high = 1.0 - p.float("tolerance", ctx.time);
        let low = high - p.float("softness", ctx.time).max(0.01);
        Chroma { channels, reach, low, high, spill: p.float("spill", ctx.time) }
    }

    /// How much of the screen the straight color `c` holds: 1 for the key, 0 or less for colors
    /// without it.
    pub fn screen(&self, c: [f32; 3]) -> f32 {
        let [m, j, k] = self.channels;
        (c[m] - c[j].max(c[k])) / self.reach
    }

    /// What stays of a straight color: 1 whole, 0 removed.
    pub fn matte(&self, c: [f32; 3]) -> f32 {
        1.0 - ((self.screen(c) - self.low) / (self.high - self.low)).clamp(0.0, 1.0)
    }

    /// The key's color reflected on the subject, taken away: the main channel brought down to the
    /// larger of the others, by the share `spill`, and what it weighed in the brightness given back
    /// to all three, so the subject neither darkens nor changes brightness.
    pub fn despill(&self, mut c: [f32; 3]) -> [f32; 3] {
        let [m, j, k] = self.channels;
        let excess = (c[m] - c[j].max(c[k])).max(0.0) * self.spill;
        c[m] -= excess;
        c.map(|v| v + excess * LUMA[m])
    }

    fn params(&self) -> [f32; 3] {
        self.channels.map(|c| c as f32)
    }
}

impl VideoFx for ChromaKey {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let key = Chroma::new(p, ctx);
        let matte_view = p.choice("view") == 1;
        let shrink = p.float("shrink", ctx.time) * ctx.scale;
        let sigma = sigma_of(p.float("soften", ctx.time), ctx);
        layered(frame, |f, x, y| key.matte(f.get(x, y).straight()), -shrink, sigma, |p, m| {
            if matte_view {
                let v = m * p.a;
                Rgba { r: v, g: v, b: v, a: 1.0 }
            } else {
                Rgba::from_straight(key.despill(p.straight()), p.a * m)
            }
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let key = Chroma::new(p, ctx);
        let [m, j, k] = key.params();
        Some(FxKernel::Layered {
            make: ("fx_key_matte", vec![m, j, k, key.reach, key.low, key.high]),
            spread: -p.float("shrink", ctx.time) * ctx.scale,
            sigma: sigma_of(p.float("soften", ctx.time), ctx),
            join: ("fx_key_apply", vec![m, j, k, key.spill, LUMA[key.channels[0]], if p.choice("view") == 1 { 1.0 } else { 0.0 }]),
        })
    }
}

plugin!(LumaKey, "rveg.luma_key", n_("Luma key"), KEYING, [
    ParamSpec::choice("remove", n_("Remove"), &[n_("Dark areas"), n_("Bright areas")], 0),
    ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 0.2),
    ParamSpec::float("softness", n_("Softness"), "", 0.0, 1.0, 0.15),
]);

/// Luma key at an instant (`fx_luma_key`): bright areas removed, the dark ones removed instead,
/// up to `amount` of the range, then a ramp `softness` wide.
fn luma_settings(p: &Params, ctx: &FxContext) -> [f32; 3] {
    [p.choice("remove") as f32, p.float("amount", ctx.time), p.float("softness", ctx.time).max(1e-3)]
}

/// What stays of a pixel of luminance `l` (on straight values).
fn luma_matte([bright, amount, softness]: [f32; 3], l: f32) -> f32 {
    let over = if bright > 0.5 { 1.0 - amount - l } else { l - amount };
    (over / softness).clamp(0.0, 1.0)
}

impl VideoFx for LumaKey {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let s = luma_settings(p, ctx);
        frame.map_in_place(|px| {
            let [r, g, b] = px.straight();
            px.scale(luma_matte(s, LUMA[0] * r + LUMA[1] * g + LUMA[2] * b))
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_luma_key", params: luma_settings(p, ctx).to_vec(), table: vec![] })
    }
}

plugin!(Crop, "rveg.crop", n_("Crop"), COMPOSITING, [
    ParamSpec::float("left", n_("Left"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("right", n_("Right"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("top", n_("Top"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("bottom", n_("Bottom"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("radius", n_("Corner radius"), "%", 0.0, 50.0, 8.0),
    ParamSpec::float("feather", n_("Feather"), "px", 0.0, 100.0, 0.0),
]);

/// The rectangle kept by a crop, in pixels (`fx_crop`): left, top, right, bottom edges, the
/// corners' radius and the width of the edges' ramp.
fn crop_rect(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; 6] {
    let (w, h) = (w as f32, h as f32);
    let t = ctx.time;
    let (x0, x1) = (p.float("left", t) / 100.0 * w, w - p.float("right", t) / 100.0 * w);
    let (y0, y1) = (p.float("top", t) / 100.0 * h, h - p.float("bottom", t) / 100.0 * h);
    let short = (x1 - x0).min(y1 - y0).max(0.0);
    let radius = (p.float("radius", t) / 100.0 * short).min(short / 2.0);
    [x0, y0, x1, y1, radius, (p.float("feather", t) * ctx.scale).max(1.0)]
}

/// How much of the pixel centered at (`x`, `y`) the rounded rectangle covers.
fn crop_cover([x0, y0, x1, y1, radius, ramp]: [f32; 6], x: f32, y: f32) -> f32 {
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let (qx, qy) = ((x - (x0 + x1) / 2.0).abs() - (x1 - x0) / 2.0 + radius, (y - (y0 + y1) / 2.0).abs() - (y1 - y0) / 2.0 + radius);
    let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - radius;
    (0.5 - d / ramp).clamp(0.0, 1.0)
}

impl VideoFx for Crop {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (w, h) = frame.size();
        let rect = crop_rect(p, ctx, w, h);
        let src = &*frame;
        *frame = par_frame(w, h, |x, y| src.get(x, y).scale(crop_cover(rect, x as f32 + 0.5, y as f32 + 0.5)));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_crop", params: crop_rect(p, ctx, w, h).to_vec(), table: vec![] })
    }
}

/// A layer of `color` (straight) shaped by the plane, laid under the picture (`fx_under`).
fn under(p: Rgba, color: [f32; 4], strength: f32, v: f32) -> Rgba {
    let a = color[3] * strength * v;
    p + Rgba { r: color[0] * a, g: color[1] * a, b: color[2] * a, a }.scale(1.0 - p.a)
}

/// The picture's alpha at (`x` − `dx`, `y` − `dy`), between pixels (`fx_alpha_at`).
fn alpha_at(f: &Frame, x: u32, y: u32, dx: f32, dy: f32) -> f32 {
    f.sample(x as f32 + 0.5 - dx, y as f32 + 0.5 - dy).a
}

plugin!(DropShadow, "rveg.drop_shadow", n_("Drop shadow"), COMPOSITING, [
    ParamSpec::color("color", n_("Color"), [0.0, 0.0, 0.0, 1.0]),
    ParamSpec::float("opacity", n_("Opacity"), "%", 0.0, 100.0, 70.0),
    ParamSpec::float("distance", n_("Distance"), "px", 0.0, 300.0, 16.0),
    ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 135.0),
    ParamSpec::float("softness", n_("Softness"), "px", 0.0, 200.0, 24.0),
]);

/// Where the shadow falls, in render pixels: `angle` turns clockwise from straight up.
fn shadow_offset(p: &Params, ctx: &FxContext) -> (f32, f32) {
    let d = p.float("distance", ctx.time) * ctx.scale;
    let (sin, cos) = p.float("angle", ctx.time).to_radians().sin_cos();
    (d * sin, -d * cos)
}

impl VideoFx for DropShadow {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn framed(&self) -> bool {
        true
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (dx, dy) = shadow_offset(p, ctx);
        let (color, strength) = (p.color("color"), p.float("opacity", ctx.time) / 100.0);
        let sigma = sigma_of(p.float("softness", ctx.time), ctx);
        layered(frame, |f, x, y| alpha_at(f, x, y, dx, dy), 0.0, sigma, |p, v| under(p, color, strength, v));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (dx, dy) = shadow_offset(p, ctx);
        let c = p.color("color");
        Some(FxKernel::Layered {
            make: ("fx_alpha_at", vec![dx, dy]),
            spread: 0.0,
            sigma: sigma_of(p.float("softness", ctx.time), ctx),
            join: ("fx_under", vec![c[0], c[1], c[2], c[3] * p.float("opacity", ctx.time) / 100.0]),
        })
    }
}

plugin!(Stroke, "rveg.stroke", n_("Stroke"), COMPOSITING, [
    ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::float("width", n_("Width"), "px", 0.0, 100.0, 8.0),
    ParamSpec::float("softness", n_("Softness"), "px", 0.0, 100.0, 0.0),
    ParamSpec::float("opacity", n_("Opacity"), "%", 0.0, 100.0, 100.0),
]);

impl VideoFx for Stroke {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn framed(&self) -> bool {
        true
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (color, strength) = (p.color("color"), p.float("opacity", ctx.time) / 100.0);
        let width = p.float("width", ctx.time) * ctx.scale;
        let sigma = sigma_of(p.float("softness", ctx.time), ctx);
        layered(frame, |f, x, y| f.get(x, y).a, width, sigma, |p, v| under(p, color, strength, v));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let c = p.color("color");
        Some(FxKernel::Layered {
            make: ("fx_alpha_at", vec![0.0, 0.0]),
            spread: p.float("width", ctx.time) * ctx.scale,
            sigma: sigma_of(p.float("softness", ctx.time), ctx),
            join: ("fx_under", vec![c[0], c[1], c[2], c[3] * p.float("opacity", ctx.time) / 100.0]),
        })
    }
}

plugin!(LightWrap, "rveg.light_wrap", n_("Light wrap"), COMPOSITING, [
    ParamSpec::float("width", n_("Width"), "px", 1.0, 200.0, 30.0),
    ParamSpec::float("strength", n_("Strength"), "%", 0.0, 100.0, 60.0),
    ParamSpec::choice("mode", n_("Mode"), &[n_("Light only"), n_("Light and shadow")], 0),
]);

impl LightWrap {
    /// Blur of the plane (render pixels), strength (0..1), and whether only the light comes over.
    fn settings(p: &Params, ctx: &FxContext) -> (f32, f32, bool) {
        let sigma = (p.float("width", ctx.time) * ctx.scale / 2.0).max(0.2);
        (sigma, p.float("strength", ctx.time) / 100.0, p.choice("mode") == 0)
    }
}

/// The picture `s` lit at its edges by `b`, the blurred plane: the colors beneath in its color
/// channels, the picture's alpha blurred in its alpha (`fx_wrap`). The wrap is strongest at the
/// edge (where the blurred alpha is one half) and fades inward.
fn wrap(s: Rgba, b: Rgba, strength: f32, light_only: bool) -> Rgba {
    if s.a <= 0.0 {
        return s;
    }
    let w = (2.0 * strength * (1.0 - b.a)).clamp(0.0, 1.0);
    let f = |c: f32, bg: f32| if light_only { c + w * bg * (s.a - c) } else { c + w * (s.a * bg - c) };
    Rgba { r: f(s.r, b.r), g: f(s.g, b.g), b: f(s.b, b.b), a: s.a }
}

impl VideoFx for LightWrap {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn framed(&self) -> bool {
        true
    }
    fn backdrop(&self) -> bool {
        true
    }
    /// Alone, without a picture beneath: nothing to wrap.
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn apply_over(&self, frame: &mut Frame, below: &Frame, p: &Params, ctx: &FxContext) {
        if frame.size() != below.size() {
            return;
        }
        let (sigma, strength, light_only) = Self::settings(p, ctx);
        let (w, h) = frame.size();
        // The colors beneath, with the picture's alpha (`fx_wrap_plane`), blurred together.
        let mut plane = par_frame(w, h, |x, y| Rgba { a: frame.get(x, y).a, ..below.get(x, y) });
        if sigma > 0.15 {
            plane = gaussian_blur(&plane, sigma);
        }
        for (s, b) in frame.pixels_mut().iter_mut().zip(plane.pixels()) {
            *s = wrap(*s, *b, strength, light_only);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (sigma, strength, light_only) = Self::settings(p, ctx);
        Some(FxKernel::Backdrop { make: ("fx_wrap_plane", vec![]), sigma, join: ("fx_wrap", vec![strength, if light_only { 1.0 } else { 0.0 }]) })
    }
}

plugin!(FrostedGlass, "rveg.frosted_glass", n_("Frosted glass"), COMPOSITING, [
    ParamSpec::float("blur", n_("Blur"), "px", 0.0, 200.0, 24.0),
    ParamSpec::float("tint", n_("Tint"), "%", 0.0, 100.0, 20.0),
    ParamSpec::float("haze", n_("Haze"), "%", 0.0, 100.0, 10.0),
]);

impl FrostedGlass {
    /// Blur of what lies beneath (render pixels), how much of the clip's own color shows, and
    /// the white haze (0..1).
    fn settings(p: &Params, ctx: &FxContext) -> (f32, f32, f32) {
        let sigma = p.float("blur", ctx.time) * ctx.scale / 2.0;
        (sigma, p.float("tint", ctx.time) / 100.0, p.float("haze", ctx.time) / 100.0)
    }
}

/// The clip `s` turned to glass over `b`, the blurred picture beneath: `b` within its alpha,
/// toward its own color by `tint`, then toward white by `haze` (`fx_glass`).
pub fn glass(s: Rgba, b: Rgba, tint: f32, haze: f32) -> Rgba {
    let mix = |c: f32, bg: f32| {
        let g = bg * (1.0 - tint) * s.a + c * tint;
        g + (s.a - g) * haze
    };
    Rgba { r: mix(s.r, b.r), g: mix(s.g, b.g), b: mix(s.b, b.b), a: s.a }
}

impl VideoFx for FrostedGlass {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn framed(&self) -> bool {
        true
    }
    fn backdrop(&self) -> bool {
        true
    }
    /// Alone, without a picture beneath: the clear glass shows nothing.
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (_, tint, haze) = Self::settings(p, ctx);
        frame.map_in_place(|s| glass(s, Rgba::TRANSPARENT, tint, haze));
    }
    fn apply_over(&self, frame: &mut Frame, below: &Frame, p: &Params, ctx: &FxContext) {
        if frame.size() != below.size() {
            return;
        }
        let (sigma, tint, haze) = Self::settings(p, ctx);
        let plane = if sigma > 0.15 { gaussian_blur(below, sigma) } else { below.clone() };
        for (s, b) in frame.pixels_mut().iter_mut().zip(plane.pixels()) {
            *s = glass(*s, *b, tint, haze);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (sigma, tint, haze) = Self::settings(p, ctx);
        Some(FxKernel::Backdrop { make: ("fx_below", vec![]), sigma, join: ("fx_glass", vec![tint, haze]) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    /// Through the glass, what lies beneath, blurred and tinted, where the clip is; nothing
    /// outside it.
    #[test]
    fn frosted_glass_blurs_what_lies_beneath_within_the_clip() {
        // Stripes beneath, a red card above (the card of the other tests, alpha 0 around it).
        let below = par_frame(60, 60, |x, _| if x % 2 == 0 { Rgba::WHITE } else { Rgba::BLACK });
        let mut f = Frame::filled(60, 60, Rgba::TRANSPARENT);
        for y in 20..40 {
            for x in 20..40 {
                f.set(x, y, Rgba::rgb(1.0, 0.0, 0.0));
            }
        }
        let p = values([("blur", 8.0.into()), ("tint", 25.0.into()), ("haze", 0.0.into())]);
        let ctx = FxContext::at(Time::ZERO);
        FrostedGlass.apply_over(&mut f, &below, &Params::new(FrostedGlass.info().params, &p), &ctx);
        let c = f.get(30, 30);
        // Gray (the stripes blurred) three quarters, red one quarter.
        assert!((c.r - (0.75 * 0.5 + 0.25)).abs() < 0.03 && (c.g - 0.375).abs() < 0.03 && c.a == 1.0, "{c:?}");
        assert!((f.get(30, 30).g - f.get(31, 30).g).abs() < 0.02, "the stripes are gone");
        assert_eq!(f.get(5, 5), Rgba::TRANSPARENT);
    }

    /// The light of the background comes over the subject's edges, not into its middle nor
    /// around it; alone, the effect changes nothing.
    #[test]
    fn the_light_wrap_lights_the_edges_from_the_background() {
        let subject = card();
        let below = Frame::filled(60, 60, Rgba::rgb(1.0, 0.9, 0.4));
        let mut f = subject.clone();
        // A wrap narrower than the 20-pixel subject.
        let p = values([("width", 6.0.into())]);
        let ctx = FxContext::at(Time::ZERO);
        LightWrap.apply_over(&mut f, &below, &Params::new(LightWrap.info().params, &p), &ctx);
        let (edge, middle, outside) = ((20, 30), (30, 30), (5, 30));
        let lift = |(x, y): (u32, u32)| f.get(x, y).r - subject.get(x, y).r;
        assert!(lift(edge) > 0.05, "the edge takes the light: {}", lift(edge));
        assert!(lift(middle) < lift(edge) * 0.5, "less in the middle");
        assert_eq!(f.get(outside.0, outside.1), Rgba::TRANSPARENT, "nothing around the subject");
        assert_eq!(f.get(edge.0, edge.1).a, 1.0);
        // Over black, only the light comes: nothing changes.
        let mut dark = subject.clone();
        LightWrap.apply_over(&mut dark, &Frame::filled(60, 60, Rgba::BLACK), &Params::new(LightWrap.info().params, &p), &ctx);
        assert_eq!(dark.pixels(), subject.pixels());
        let mut alone = subject.clone();
        run(&LightWrap, &mut alone, &p);
        assert_eq!(alone.pixels(), subject.pixels());
    }

    fn run(fx: &dyn VideoFx, frame: &mut Frame, v: &ParamValues) {
        fx.apply(frame, &Params::new(fx.info().params, v), &FxContext::at(Time::ZERO));
    }

    /// A picture-in-picture: an opaque square in the middle of a transparent frame.
    fn card() -> Frame {
        Frame::from_fn(60, 60, |x, y| if (20..40).contains(&x) && (20..40).contains(&y) { Rgba::rgb(0.8, 0.5, 0.3) } else { Rgba::TRANSPARENT })
    }

    #[test]
    fn chroma_key_removes_the_screen_keeps_skin_yellow_and_half_of_a_hair() {
        let screen = [0.25, 0.65, 0.3];
        let hair = [0.35, 0.25, 0.2];
        let half: [f32; 3] = std::array::from_fn(|i| (screen[i] + hair[i]) / 2.0);
        let colors = [screen, [0.15, 0.45, 0.2], [0.9, 0.6, 0.5], [0.9, 0.85, 0.2], hair, half];
        let mut f = Frame::from_fn(colors.len() as u32, 1, |x, _| {
            let [r, g, b] = colors[x as usize];
            Rgba::rgb(r, g, b)
        });
        run(&ChromaKey, &mut f, &ParamValues::new());
        let alpha: Vec<f32> = (0..colors.len() as u32).map(|x| f.get(x, 0).a).collect();
        assert_eq!(&alpha[..2], &[0.0, 0.0], "the screen, even in shadow, goes");
        assert_eq!(&alpha[2..5], &[1.0, 1.0, 1.0], "skin, yellow and hair stay");
        assert!(alpha[5] > 0.2 && alpha[5] < 0.8, "a pixel half hair keeps part of it: {}", alpha[5]);
    }

    #[test]
    fn spill_removal_takes_the_green_off_the_subject_without_darkening_it() {
        let mut f = Frame::filled(1, 1, Rgba::rgb(0.6, 0.7, 0.5));
        let before = f.get(0, 0).luma();
        run(&ChromaKey, &mut f, &values([("spill", 1.0.into()), ("tolerance", 0.0.into()), ("softness", 0.01.into())]));
        let p = f.get(0, 0);
        assert!((p.a - 1.0).abs() < 1e-6);
        assert!(p.g <= p.r.max(p.b) + 1e-5, "no green cast left: {p:?}");
        assert!((p.luma() - before).abs() < 1e-5);
    }

    #[test]
    fn matte_view_shows_what_stays_in_white() {
        let mut f = Frame::from_fn(2, 1, |x, _| if x == 0 { Rgba::rgb(0.1, 0.8, 0.15) } else { Rgba::rgb(0.9, 0.6, 0.5) });
        run(&ChromaKey, &mut f, &values([("view", ParamValue::Choice(1))]));
        assert_eq!((f.get(0, 0).r, f.get(0, 0).a), (0.0, 1.0));
        assert_eq!((f.get(1, 0).r, f.get(1, 0).a), (1.0, 1.0));
    }

    #[test]
    fn growing_and_shrinking_a_plane_moves_its_edges_by_the_radius() {
        let square = plane(41, 41, |x, y| if (15..26).contains(&x) && (15..26).contains(&y) { 1.0 } else { 0.0 });
        let grown = spread(square.clone(), 5.0);
        // Along the axes and the diagonals, out to 5 pixels and no further.
        assert_eq!(grown.get(20, 10).a, 1.0);
        assert_eq!(grown.get(20, 9).a, 0.0);
        assert_eq!(grown.get(29, 29).a, 1.0, "a corner, 4 pixels out on both sides: within 5 px");
        assert_eq!(grown.get(30, 30).a, 0.0, "5 out on both sides: 7 px away, beyond");
        let shrunk = spread(square, -3.0);
        assert_eq!(shrunk.get(18, 20).a, 1.0);
        assert_eq!(shrunk.get(17, 20).a, 0.0);
    }

    #[test]
    fn luma_key_removes_the_dark_or_the_bright() {
        let mut f = Frame::from_fn(3, 1, |x, _| {
            let v = [0.05, 0.5, 0.95][x as usize];
            Rgba::rgb(v, v, v)
        });
        let mut g = f.clone();
        run(&LumaKey, &mut f, &ParamValues::new());
        assert_eq!([f.get(0, 0).a, f.get(1, 0).a, f.get(2, 0).a], [0.0, 1.0, 1.0]);
        run(&LumaKey, &mut g, &values([("remove", ParamValue::Choice(1))]));
        assert_eq!([g.get(0, 0).a, g.get(1, 0).a, g.get(2, 0).a], [1.0, 1.0, 0.0]);
    }

    #[test]
    fn crop_cuts_the_edges_and_rounds_the_corners() {
        let mut f = Frame::filled(100, 100, Rgba::WHITE);
        run(&Crop, &mut f, &values([("left", 10.0.into()), ("radius", 20.0.into())]));
        assert_eq!(f.get(5, 50).a, 0.0, "cropped on the left");
        assert_eq!(f.get(50, 50).a, 1.0);
        assert_eq!(f.get(11, 1).a, 0.0, "the corner is round");
        assert_eq!(f.get(99, 99).a, 0.0);
        assert_eq!(f.get(99, 50).a, 1.0);
    }

    #[test]
    fn drop_shadow_falls_down_right_under_the_picture() {
        let mut f = card();
        run(&DropShadow, &mut f, &values([("softness", 0.0.into()), ("distance", 10.0.into())]));
        assert_eq!(f.get(30, 30), card().get(30, 30), "the picture stays on top");
        let shadow = f.get(44, 44);
        assert!((shadow.a - 0.7).abs() < 1e-3 && shadow.r == 0.0, "{shadow:?}");
        assert_eq!(f.get(15, 15).a, 0.0, "nothing up and to the left");
    }

    #[test]
    fn stroke_outlines_the_picture() {
        let mut f = card();
        run(&Stroke, &mut f, &values([("width", 4.0.into())]));
        assert_eq!(f.get(17, 30), Rgba::WHITE);
        assert_eq!(f.get(14, 30).a, 0.0);
        assert_eq!(f.get(30, 30), card().get(30, 30));
    }
}
