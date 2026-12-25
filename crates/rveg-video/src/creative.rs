//! Creative color, beside the grade of the Color tab: gradient maps (thermal camera, night vision,
//! duotones), one color kept or changed, channel mixer, levels, photo filters, hue and saturation:
//! what Premiere Pro ("Leave Color", "Change to Color", "Channel Mixer", "Levels", "Photo
//! Filter"), DaVinci Resolve and CapCut ("Retain color", duotones) offer as effects.
//!
//! Each one works pixel by pixel on the straight color. The channel mixer, the photo filter and
//! hue and saturation are matrices (`fx_affine`); the others have their own kernel
//! (`fx_gradient_map`, `fx_keep_color`, `fx_change_color`, `fx_levels`), which computes what the
//! functions of the same name compute here.

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::Frame;
use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;

const COLOR: &str = n_("Color");

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smooth01(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

/// `x` modulo 6, in 0..6 (as the kernels compute it).
fn wrap6(x: f32) -> f32 {
    x - 6.0 * (x / 6.0).floor()
}

/// Straight color c' = M·c + o on every pixel, as `fx_affine` computes it.
pub fn affine(frame: &mut Frame, m: [[f32; 3]; 3], o: [f32; 3]) {
    frame.map_straight(|c| std::array::from_fn(|i| m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2] + o[i]));
}

/// Hue (0..6: red 0, yellow 1, green 2, cyan 3, blue 4, magenta 5) and chroma (max − min).
pub fn hue_chroma(c: [f32; 3]) -> (f32, f32) {
    let [r, g, b] = c;
    let d = r.max(g).max(b) - r.min(g).min(b);
    if d <= 1e-6 {
        return (0.0, d.max(0.0));
    }
    let h = if r >= g && r >= b {
        wrap6((g - b) / d)
    } else if g >= b {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h, d)
}

/// The color of hue `h` (0..6), saturation `s` and value `v`.
pub(crate) fn from_hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let f = |n: f32| {
        let k = wrap6(n + h);
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [f(5.0), f(3.0), f(1.0)]
}

/// How much a color of hue `h` and chroma `chroma` is of the hue `key` (all in sixths of a
/// turn): 1 within `tolerance`, 0 beyond `tolerance + softness`, smooth between. Grays (little
/// chroma) are of no hue.
pub fn hue_match(h: f32, chroma: f32, key: f32, tolerance: f32, softness: f32) -> f32 {
    let d = (h - key).abs();
    let d = d.min(6.0 - d);
    let near = if softness > 1e-6 {
        1.0 - smooth01(((d - tolerance) / softness).clamp(0.0, 1.0))
    } else if d <= tolerance {
        1.0
    } else {
        0.0
    };
    near * smooth01(((chroma - 0.02) / 0.08).clamp(0.0, 1.0))
}

// ---------------------------------------------------------------------------------------------
// Gradient map.

plugin!(GradientMap, "rveg.gradient_map", n_("Gradient map"), COLOR, [
    ParamSpec::choice("palette", n_("Palette"), &[n_("Custom"), n_("Thermal"), n_("Night vision"), n_("Infrared"), n_("Sunset"), n_("Ocean"), n_("Neon"), n_("Gold")], 0),
    ParamSpec::color("shadows", n_("Shadows"), [0.08, 0.06, 0.32, 1.0]),
    ParamSpec::color("midtones", n_("Midtones"), [0.86, 0.3, 0.52, 1.0]),
    ParamSpec::color("highlights", n_("Highlights"), [1.0, 0.92, 0.72, 1.0]),
    ParamSpec::toggle("reverse", n_("Reverse"), false),
]);

/// The gradients of the palettes after "Custom", from black to white.
const PALETTES: [&[[f32; 3]]; 7] = [
    // Thermal: black, deep blue, violet, red, orange, yellow, white.
    &[[0.0, 0.0, 0.0], [0.12, 0.0, 0.45], [0.5, 0.0, 0.6], [0.88, 0.12, 0.3], [1.0, 0.5, 0.0], [1.0, 0.86, 0.15], [1.0, 1.0, 1.0]],
    // Night vision.
    &[[0.0, 0.02, 0.0], [0.04, 0.28, 0.06], [0.3, 0.88, 0.3], [0.86, 1.0, 0.82]],
    // Infrared (false color film).
    &[[0.04, 0.0, 0.08], [0.5, 0.05, 0.3], [0.98, 0.4, 0.5], [1.0, 0.9, 0.85]],
    // Sunset.
    &[[0.1, 0.02, 0.2], [0.62, 0.1, 0.38], [1.0, 0.48, 0.22], [1.0, 0.88, 0.55]],
    // Ocean.
    &[[0.0, 0.04, 0.14], [0.0, 0.3, 0.5], [0.2, 0.72, 0.8], [0.88, 1.0, 1.0]],
    // Neon.
    &[[0.04, 0.0, 0.14], [0.85, 0.0, 0.6], [0.0, 0.88, 1.0], [1.0, 1.0, 1.0]],
    // Gold.
    &[[0.05, 0.03, 0.0], [0.45, 0.3, 0.05], [0.95, 0.75, 0.3], [1.0, 0.97, 0.86]],
];

/// The colors of the gradient, evenly spread from the darkest to the lightest.
fn stops(p: &Params) -> Vec<[f32; 3]> {
    match p.choice("palette") {
        0 => ["shadows", "midtones", "highlights"].map(|id| {
            let c = p.color(id);
            [c[0], c[1], c[2]]
        }).to_vec(),
        k => PALETTES[(k as usize - 1).min(PALETTES.len() - 1)].to_vec(),
    }
}

/// The color of the gradient at `l` (0..1).
fn gradient_at(stops: &[[f32; 3]], l: f32) -> [f32; 3] {
    let n = stops.len() - 1;
    let s = l * n as f32;
    let i = (s.floor() as usize).min(n - 1);
    let t = s - i as f32;
    let (a, b) = (stops[i], stops[i + 1]);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Each pixel takes the color of the gradient at its luminance (`fx_gradient_map`).
pub fn gradient_map(frame: &mut Frame, stops: &[[f32; 3]], reverse: bool) {
    frame.map_straight(|c| {
        let l = luma(c).clamp(0.0, 1.0);
        gradient_at(stops, if reverse { 1.0 - l } else { l })
    });
}

impl VideoFx for GradientMap {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, _ctx: &FxContext) {
        gradient_map(frame, &stops(p), p.toggle("reverse"));
    }
    fn kernel(&self, p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let stops = stops(p);
        let params = vec![stops.len() as f32, if p.toggle("reverse") { 1.0 } else { 0.0 }];
        Some(FxKernel::Map { entry: "fx_gradient_map", params, table: stops.concat() })
    }
}

// ---------------------------------------------------------------------------------------------
// One color kept, or changed.

plugin!(KeepColor, "rveg.keep_color", n_("Keep one color"), COLOR, [
    ParamSpec::color("color", n_("Color to keep"), [0.85, 0.12, 0.12, 1.0]),
    ParamSpec::float("tolerance", n_("Tolerance"), "°", 0.0, 180.0, 25.0),
    ParamSpec::float("softness", n_("Softness"), "°", 0.0, 90.0, 20.0),
    ParamSpec::float("amount", n_("Desaturation"), "%", 0.0, 100.0, 100.0),
    ParamSpec::toggle("invert", n_("Remove this color instead"), false),
]);

/// The values of `fx_keep_color`: hue kept, tolerance and softness (sixths of a turn),
/// desaturation (0..1), inverted.
fn keep_values(p: &Params, ctx: &FxContext) -> [f32; 5] {
    let c = p.color("color");
    let key = hue_chroma([c[0], c[1], c[2]]).0;
    let invert = if p.toggle("invert") { 1.0 } else { 0.0 };
    [key, p.float("tolerance", ctx.time) / 60.0, p.float("softness", ctx.time) / 60.0, p.float("amount", ctx.time) / 100.0, invert]
}

/// Everything turns gray but the hue `v[0]` (or, inverted, only that hue) (`fx_keep_color`).
pub fn keep_color(frame: &mut Frame, v: [f32; 5]) {
    let [key, tolerance, softness, amount, invert] = v;
    frame.map_straight(|c| {
        let (h, chroma) = hue_chroma(c);
        let w = hue_match(h, chroma, key, tolerance, softness);
        let keep = if invert > 0.5 { 1.0 - w } else { w };
        let k = amount * (1.0 - keep);
        let l = luma(c);
        c.map(|x| x + (l - x) * k)
    });
}

impl VideoFx for KeepColor {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        keep_color(frame, keep_values(p, ctx));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_keep_color", params: keep_values(p, ctx).to_vec(), table: Vec::new() })
    }
}

plugin!(ChangeColor, "rveg.change_color", n_("Change color"), COLOR, [
    ParamSpec::color("from", n_("Color to change"), [0.85, 0.12, 0.12, 1.0]),
    ParamSpec::color("to", n_("New color"), [0.1, 0.4, 0.95, 1.0]),
    ParamSpec::float("tolerance", n_("Tolerance"), "°", 0.0, 180.0, 25.0),
    ParamSpec::float("softness", n_("Softness"), "°", 0.0, 90.0, 20.0),
]);

/// HSV saturation of a color.
fn saturation(c: [f32; 3]) -> f32 {
    let mx = c[0].max(c[1]).max(c[2]);
    if mx > 1e-6 { (mx - c[0].min(c[1]).min(c[2])) / mx } else { 0.0 }
}

/// What a changed color keeps of its hue's distance to the color picked: a third (the shades of the
/// color changed stay varied, close to the new one).
const SPREAD: f32 = 0.35;

/// The values of `fx_change_color`: hue changed, tolerance and softness (sixths of a turn), new
/// hue and saturation ratio towards the new color.
fn change_values(p: &Params, ctx: &FxContext) -> [f32; 5] {
    let (from, to) = (p.color("from"), p.color("to"));
    let (from, to) = ([from[0], from[1], from[2]], [to[0], to[1], to[2]]);
    let key = hue_chroma(from).0;
    let ratio = (saturation(to) / saturation(from).max(0.05)).clamp(0.0, 4.0);
    [key, p.float("tolerance", ctx.time) / 60.0, p.float("softness", ctx.time) / 60.0, hue_chroma(to).0, ratio]
}

/// The hue `v[0]` turned into the new one, its shading kept: the hue brought to the new one (a
/// third of its distance to the color picked kept), saturation scaled, value unchanged
/// (`fx_change_color`).
pub fn change_color(frame: &mut Frame, v: [f32; 5]) {
    let [key, tolerance, softness, to, ratio] = v;
    frame.map_straight(|c| {
        let (h, chroma) = hue_chroma(c);
        let w = hue_match(h, chroma, key, tolerance, softness);
        if w <= 0.0 {
            return c;
        }
        let off = wrap6(h - key + 3.0) - 3.0;
        let new = from_hsv(wrap6(to + off * SPREAD), (saturation(c) * ratio).min(1.0), c[0].max(c[1]).max(c[2]));
        std::array::from_fn(|i| c[i] + (new[i] - c[i]) * w)
    });
}

impl VideoFx for ChangeColor {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        change_color(frame, change_values(p, ctx));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_change_color", params: change_values(p, ctx).to_vec(), table: Vec::new() })
    }
}

// ---------------------------------------------------------------------------------------------
// Channel mixer.

plugin!(ChannelMixer, "rveg.channel_mixer", n_("Channel mixer"), COLOR, [
    ParamSpec::float("rr", n_("Red from red"), "%", -200.0, 200.0, 100.0),
    ParamSpec::float("rg", n_("Red from green"), "%", -200.0, 200.0, 0.0),
    ParamSpec::float("rb", n_("Red from blue"), "%", -200.0, 200.0, 0.0),
    ParamSpec::float("gr", n_("Green from red"), "%", -200.0, 200.0, 0.0),
    ParamSpec::float("gg", n_("Green from green"), "%", -200.0, 200.0, 100.0),
    ParamSpec::float("gb", n_("Green from blue"), "%", -200.0, 200.0, 0.0),
    ParamSpec::float("br", n_("Blue from red"), "%", -200.0, 200.0, 0.0),
    ParamSpec::float("bg", n_("Blue from green"), "%", -200.0, 200.0, 0.0),
    ParamSpec::float("bb", n_("Blue from blue"), "%", -200.0, 200.0, 100.0),
]);

fn mixer(p: &Params, ctx: &FxContext) -> [[f32; 3]; 3] {
    let f = |id| p.float(id, ctx.time) / 100.0;
    [[f("rr"), f("rg"), f("rb")], [f("gr"), f("gg"), f("gb")], [f("br"), f("bg"), f("bb")]]
}

impl VideoFx for ChannelMixer {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        affine(frame, mixer(p, ctx), [0.0; 3]);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Affine { m: mixer(p, ctx), o: [0.0; 3] })
    }
}

// ---------------------------------------------------------------------------------------------
// Levels.

plugin!(Levels, "rveg.levels", n_("Levels"), COLOR, [
    ParamSpec::choice("channel", n_("Channel"), &[n_("RGB"), n_("Red"), n_("Green"), n_("Blue")], 0),
    ParamSpec::float("in_black", n_("Input black"), "", 0.0, 1.0, 0.0),
    ParamSpec::float("in_white", n_("Input white"), "", 0.0, 1.0, 1.0),
    ParamSpec::float("gamma", n_("Gamma"), "", 0.1, 10.0, 1.0),
    ParamSpec::float("out_black", n_("Output black"), "", 0.0, 1.0, 0.0),
    ParamSpec::float("out_white", n_("Output white"), "", 0.0, 1.0, 1.0),
]);

/// The values of `fx_levels`: input black and range, 1 / gamma, output black and range, then
/// the channels changed (1 or 0).
fn levels_values(p: &Params, ctx: &FxContext) -> [f32; 8] {
    let f = |id| p.float(id, ctx.time);
    let on = match p.choice("channel") {
        1 => [1.0, 0.0, 0.0],
        2 => [0.0, 1.0, 0.0],
        3 => [0.0, 0.0, 1.0],
        _ => [1.0; 3],
    };
    let ib = f("in_black");
    let ob = f("out_black");
    [ib, (f("in_white") - ib).max(1e-4), 1.0 / f("gamma").max(0.01), ob, f("out_white") - ob, on[0], on[1], on[2]]
}

/// Each channel chosen: from the input black and white to the output ones, through the gamma
/// (`fx_levels`).
pub fn levels(frame: &mut Frame, v: [f32; 8]) {
    let [ib, in_range, inv_gamma, ob, out_range, ..] = v;
    let on = [v[5], v[6], v[7]];
    frame.map_straight(|c| {
        std::array::from_fn(|i| {
            if on[i] < 0.5 {
                return c[i];
            }
            let x = ((c[i] - ib) / in_range).clamp(0.0, 1.0);
            let y = if x > 0.0 { x.powf(inv_gamma) } else { 0.0 };
            ob + out_range * y
        })
    });
}

impl VideoFx for Levels {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        levels(frame, levels_values(p, ctx));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_levels", params: levels_values(p, ctx).to_vec(), table: Vec::new() })
    }
}

// ---------------------------------------------------------------------------------------------
// Photo filter.

plugin!(PhotoFilter, "rveg.photo_filter", n_("Photo filter"), COLOR, [
    ParamSpec::choice("filter", n_("Filter"), &[n_("Warming"), n_("Warming, light"), n_("Cooling"), n_("Cooling, light"), n_("Sepia"), n_("Red"), n_("Green"), n_("Blue"), n_("Custom")], 0),
    ParamSpec::color("color", n_("Color"), [1.0, 0.6, 0.2, 1.0]),
    ParamSpec::float("density", n_("Density"), "%", 0.0, 100.0, 25.0),
    ParamSpec::toggle("luminosity", n_("Preserve luminosity"), true),
]);

/// The colors of the filters before "Custom" (those of the photographic filters: 85, 81, 80,
/// 82, sepia, red, green, blue).
const FILTERS: [[f32; 3]; 8] = [
    [0.925, 0.541, 0.0],
    [0.922, 0.694, 0.075],
    [0.0, 0.427, 1.0],
    [0.0, 0.71, 1.0],
    [0.675, 0.478, 0.2],
    [0.918, 0.102, 0.102],
    [0.098, 0.788, 0.098],
    [0.114, 0.208, 0.918],
];

/// The picture seen through a colored filter: each channel multiplied by the filter's, as much
/// as the density; with the luminosity preserved, the luminance lost (or gained) given back to
/// the three channels. A matrix.
fn photo_matrix(p: &Params, ctx: &FxContext) -> [[f32; 3]; 3] {
    let f = match p.choice("filter") as usize {
        k if k < FILTERS.len() => FILTERS[k],
        _ => {
            let c = p.color("color");
            [c[0], c[1], c[2]]
        }
    };
    let k = p.float("density", ctx.time) / 100.0;
    let d = f.map(|x| 1.0 - k + k * x);
    let w = [0.2126, 0.7152, 0.0722];
    let keep = p.toggle("luminosity");
    std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let own = if i == j { d[i] } else { 0.0 };
            own + if keep { w[j] * (1.0 - d[j]) } else { 0.0 }
        })
    })
}

impl VideoFx for PhotoFilter {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        affine(frame, photo_matrix(p, ctx), [0.0; 3]);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Affine { m: photo_matrix(p, ctx), o: [0.0; 3] })
    }
}

// ---------------------------------------------------------------------------------------------
// Hue and saturation.

plugin!(HueSaturation, "rveg.hue_saturation", n_("Hue and saturation"), COLOR, [
    ParamSpec::float("hue", n_("Hue"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("saturation", n_("Saturation"), "%", 0.0, 300.0, 100.0),
    ParamSpec::float("lightness", n_("Lightness"), "%", -100.0, 100.0, 0.0),
]);

fn product(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j]))
}

/// The hue turned around the grays (luminance kept), the saturation scaled, then the lightness
/// towards white (> 0) or black (< 0): one matrix and an offset.
fn hue_saturation(p: &Params, ctx: &FxContext) -> ([[f32; 3]; 3], [f32; 3]) {
    let a = p.float("hue", ctx.time).to_radians();
    let (sin, cos) = a.sin_cos();
    let turn = [
        [0.213 + cos * 0.787 - sin * 0.213, 0.715 - cos * 0.715 - sin * 0.715, 0.072 - cos * 0.072 + sin * 0.928],
        [0.213 - cos * 0.213 + sin * 0.143, 0.715 + cos * 0.285 + sin * 0.140, 0.072 - cos * 0.072 - sin * 0.283],
        [0.213 - cos * 0.213 - sin * 0.787, 0.715 - cos * 0.715 + sin * 0.715, 0.072 + cos * 0.928 + sin * 0.072],
    ];
    let s = p.float("saturation", ctx.time) / 100.0;
    let saturate = [
        [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
    ];
    let l = p.float("lightness", ctx.time) / 100.0;
    let (scale, lift) = if l >= 0.0 { (1.0 - l, l) } else { (1.0 + l, 0.0) };
    (product(saturate, turn).map(|row| row.map(|v| v * scale)), [lift; 3])
}

impl VideoFx for HueSaturation {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (m, o) = hue_saturation(p, ctx);
        affine(frame, m, o);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (m, o) = hue_saturation(p, ctx);
        Some(FxKernel::Affine { m, o })
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::params::defaults;
    use rveg_core::{ParamValue, ParamValues, Time};

    use super::*;
    use crate::Rgba;

    fn params(info: &'static PluginInfo, set: &[(&str, ParamValue)]) -> ParamValues {
        let mut v = defaults(info.params);
        for (k, x) in set {
            v.insert((*k).to_owned(), x.clone());
        }
        v
    }

    /// Red, green, blue, yellow, gray and a dark red, one pixel each.
    fn swatches() -> Frame {
        let colors = [[0.8, 0.1, 0.1], [0.1, 0.7, 0.2], [0.1, 0.2, 0.8], [0.9, 0.85, 0.1], [0.5, 0.5, 0.5], [0.35, 0.05, 0.08]];
        Frame::from_fn(colors.len() as u32, 1, |x, _| {
            let c = colors[x as usize];
            Rgba::rgb(c[0], c[1], c[2])
        })
    }

    fn run(fx: &dyn VideoFx, set: &[(&str, ParamValue)]) -> Vec<[f32; 3]> {
        let values = params(fx.info(), set);
        let mut f = swatches();
        fx.apply(&mut f, &Params::new(fx.info().params, &values), &FxContext::at(Time::ZERO));
        f.pixels().iter().map(|p| p.straight()).collect()
    }

    fn gray(c: [f32; 3]) -> bool {
        (c[0] - c[1]).abs() < 1e-4 && (c[1] - c[2]).abs() < 1e-4
    }

    #[test]
    fn every_color_effect_does_nothing_at_its_neutral_values() {
        let before: Vec<[f32; 3]> = swatches().pixels().iter().map(|p| p.straight()).collect();
        type Case<'a> = (&'a dyn VideoFx, &'a [(&'a str, ParamValue)]);
        let neutral: [Case; 4] = [
            (&ChannelMixer, &[]),
            (&Levels, &[]),
            (&HueSaturation, &[]),
            (&PhotoFilter, &[("density", 0.0.into())]),
        ];
        for (fx, set) in neutral {
            for (a, b) in run(fx, set).iter().zip(&before) {
                assert!((0..3).all(|i| (a[i] - b[i]).abs() < 2e-3), "{}: {a:?} for {b:?}", fx.info().id);
            }
        }
    }

    #[test]
    fn one_color_is_kept_or_changed_and_grays_stay_gray() {
        let kept = run(&KeepColor, &[]);
        assert!(!gray(kept[0]) && !gray(kept[5]), "the reds stay red: {kept:?}");
        assert!(gray(kept[1]) && gray(kept[2]) && gray(kept[3]) && gray(kept[4]), "the rest turns gray: {kept:?}");
        let removed = run(&KeepColor, &[("invert", ParamValue::Toggle(true))]);
        assert!(gray(removed[0]) && !gray(removed[1]) && !gray(removed[2]));
        // Red into blue: the reds turn blue with their shading, the rest is untouched.
        let changed = run(&ChangeColor, &[]);
        let before: Vec<[f32; 3]> = swatches().pixels().iter().map(|p| p.straight()).collect();
        let blue = hue_chroma([0.1, 0.4, 0.95]).0;
        for i in [0, 5] {
            let (h, _) = hue_chroma(changed[i]);
            assert!((h - blue).abs() < 0.15, "pixel {i} is blue: {:?}", changed[i]);
            assert!((changed[i][2] - before[i][0]).abs() < 1e-4, "its value is kept");
        }
        for i in 1..5 {
            assert_eq!(changed[i], before[i]);
        }
    }

    #[test]
    fn gradient_maps_follow_the_luminance() {
        let thermal = run(&GradientMap, &[("palette", ParamValue::Choice(1))]);
        // The brightest swatch (yellow) is the hottest, the dark red the coldest.
        let heat = |c: [f32; 3]| c[0] + c[1] - c[2];
        assert!(heat(thermal[3]) > heat(thermal[4]) && heat(thermal[4]) > heat(thermal[5]), "{thermal:?}");
        let night = run(&GradientMap, &[("palette", ParamValue::Choice(2))]);
        assert!(night.iter().all(|c| c[1] >= c[0] && c[1] >= c[2]), "night vision is green: {night:?}");
        let custom = run(&GradientMap, &[("shadows", ParamValue::Color([0.0, 0.0, 1.0, 1.0])), ("midtones", ParamValue::Color([0.0, 0.0, 1.0, 1.0])), ("highlights", ParamValue::Color([0.0, 0.0, 1.0, 1.0]))]);
        assert!(custom.iter().all(|c| *c == [0.0, 0.0, 1.0]));
        let reverse = run(&GradientMap, &[("palette", ParamValue::Choice(1)), ("reverse", ParamValue::Toggle(true))]);
        assert!(heat(reverse[3]) < heat(reverse[5]));
    }

    #[test]
    fn levels_mixer_filter_and_hue_do_what_they_say() {
        // Levels on the red alone: its blacks lifted, green and blue untouched.
        let l = run(&Levels, &[("channel", ParamValue::Choice(1)), ("out_black", 0.2.into())]);
        let before: Vec<[f32; 3]> = swatches().pixels().iter().map(|p| p.straight()).collect();
        assert!((l[2][0] - (0.2 + 0.8 * 0.1)).abs() < 1e-5 && l[2][1] == before[2][1] && l[2][2] == before[2][2]);
        // Input white at 0.5: everything above is white.
        let l = run(&Levels, &[("in_white", 0.5.into())]);
        assert!((l[3][0] - 1.0).abs() < 1e-6 && (l[4][0] - 1.0).abs() < 1e-6);
        // Red and blue swapped.
        let m = run(&ChannelMixer, &[("rr", 0.0.into()), ("rb", 100.0.into()), ("bb", 0.0.into()), ("br", 100.0.into())]);
        assert!((m[0][2] - 0.8).abs() < 1e-6 && (m[0][0] - 0.1).abs() < 1e-6);
        // A warming filter warms the gray, its luminance kept.
        let w = run(&PhotoFilter, &[("density", 60.0.into())]);
        assert!(w[4][0] > w[4][2] && (luma(w[4]) - 0.5).abs() < 1e-4, "{:?}", w[4]);
        // Half a turn of hue: red becomes cyan-ish; no saturation: gray.
        let h = run(&HueSaturation, &[("hue", 180.0.into())]);
        assert!(h[0][0] < h[0][1] && h[0][0] < h[0][2], "{:?}", h[0]);
        let s = run(&HueSaturation, &[("saturation", 0.0.into())]);
        assert!(s.iter().all(|c| gray(*c)));
        let white = run(&HueSaturation, &[("lightness", 100.0.into())]);
        assert!(white.iter().all(|c| c.iter().all(|v| (v - 1.0).abs() < 1e-6)));
    }
}
