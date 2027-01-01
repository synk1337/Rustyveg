//! Secondary corrections and correction layers (step 5, § 4.6 points 4 and 5).
//!
//! A **layer** is a complete correction (the same settings as the primary grade), limited by a
//! mask:
//! - an HSL **qualifier** isolates a color (hue, saturation, luminance), with mask refinement
//!   (cleaning of blacks and whites, blur);
//! - soft **windows** (ellipse, rectangle, free shape, gradient) limit the correction to an area;
//!   several windows are joined, and the qualifier is restricted to their area.
//!
//! Layers apply after the primary grade, on the viewed image (Rec.709), from top to bottom. In
//! **series**, a layer reads the result of the previous one; in **parallel**, it reads the same
//! image as the previous one and their corrections add up (two secondaries on different colors
//! do not get in each other's way).
//!
//! Everything is measured as a fraction of the image height (windows, softness, blur): the
//! reduced preview gives the same mask as the export.

use rveg_core::{Envelope, Time};
use serde::{Deserialize, Serialize};

use crate::color::{ColorSpace, Grade, GradeOp, Rendering, hue_sat};
use crate::gpu::LayerPass;
use rveg_core::window::MaskOp;

// ---------------------------------------------------------------------------------------------
// Qualifier

/// Selection of a color by hue, saturation and luminance ranges (on the viewed image).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Qualifier {
    pub enabled: bool,
    pub use_hue: bool,
    /// Center of the hue range (0..1, red = 0, green = ⅓, blue = ⅔).
    pub hue_center: f32,
    /// Width of the range (0..1; 1 = all hues).
    pub hue_width: f32,
    pub hue_soft: f32,
    pub use_sat: bool,
    pub sat_low: f32,
    pub sat_high: f32,
    pub sat_soft: f32,
    pub use_lum: bool,
    pub lum_low: f32,
    pub lum_high: f32,
    pub lum_soft: f32,
    /// Everything except the chosen color.
    pub invert: bool,
    /// Mask blur: radius as a % of the image height.
    pub blur: f32,
    /// Cleaning, after the blur: below `clean_black` the mask falls to 0 (isolated dots disappear),
    /// above 1 − `clean_white` it rises to 1 (small holes are filled).
    pub clean_black: f32,
    pub clean_white: f32,
}

impl Default for Qualifier {
    fn default() -> Qualifier {
        Qualifier {
            enabled: true,
            use_hue: true,
            hue_center: 0.0,
            hue_width: 0.12,
            hue_soft: 0.06,
            use_sat: true,
            sat_low: 0.12,
            sat_high: 1.0,
            sat_soft: 0.08,
            use_lum: false,
            lum_low: 0.0,
            lum_high: 1.0,
            lum_soft: 0.08,
            invert: false,
            clean_black: 0.0,
            clean_white: 0.0,
            blur: 0.0,
        }
    }
}

/// 1 between `lo` and `hi`, 0 beyond `soft`, smooth transition; a bound at 0 (or 1) excludes
/// nothing below (or above).
fn band(x: f32, lo: f32, hi: f32, soft: f32) -> f32 {
    let soft = soft.max(1e-4);
    let low = if lo <= 0.0 { 1.0 } else { smoothstep(lo - soft, lo, x) };
    let high = if hi >= 1.0 { 1.0 } else { 1.0 - smoothstep(hi, hi + soft, x) };
    low * high
}

/// Distance between two hues (0..0.5).
fn hue_distance(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(1.0);
    d.min(1.0 - d)
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

impl Qualifier {
    /// Weight (0..1) of a viewed color, before refinement and inversion.
    pub fn weight(&self, c: [f32; 3]) -> f32 {
        let c = c.map(|v| v.max(0.0));
        let (h, s) = hue_sat(c);
        let mut m = 1.0;
        if self.use_hue && self.hue_width < 1.0 {
            let half = self.hue_width.max(0.0) * 0.5;
            m *= 1.0 - smoothstep(half, half + self.hue_soft.max(1e-4), hue_distance(h, self.hue_center));
        }
        if self.use_sat {
            m *= band(s, self.sat_low, self.sat_high, self.sat_soft);
        }
        if self.use_lum {
            m *= band(luma(c), self.lum_low, self.lum_high, self.lum_soft);
        }
        m
    }

    /// Eyedropper: sets the ranges to a viewed color; `extend` widens them to include it.
    pub fn pick(&mut self, c: [f32; 3], extend: bool) {
        let c = c.map(|v| v.max(0.0));
        let (h, s) = hue_sat(c);
        let y = luma(c);
        if !extend {
            self.enabled = true;
            if s < 0.08 {
                // A gray: its hue means nothing, so we select by saturation and luminance.
                self.use_hue = false;
                (self.sat_low, self.sat_high) = (0.0, (s + 0.08).min(1.0));
            } else {
                self.use_hue = true;
                self.hue_center = h;
                self.hue_width = 0.06;
                (self.sat_low, self.sat_high) = ((s - 0.2).max(0.02), if s > 0.75 { 1.0 } else { s + 0.25 });
            }
            self.use_sat = true;
            self.use_lum = true;
            (self.lum_low, self.lum_high) = ((y - 0.25).max(0.0), if y > 0.75 { 1.0 } else { y + 0.25 });
            return;
        }
        if self.use_hue && s >= 0.08 && hue_distance(h, self.hue_center) > self.hue_width * 0.5 {
            // Widen the hue arc on the nearest side.
            let (lo, hi) = (self.hue_center - self.hue_width * 0.5, self.hue_center + self.hue_width * 0.5);
            let up = (h - hi).rem_euclid(1.0);
            let down = (lo - h).rem_euclid(1.0);
            let (lo, hi) = if up <= down { (lo, hi + up + 0.01) } else { (lo - down - 0.01, hi) };
            self.hue_width = (hi - lo).min(1.0);
            self.hue_center = ((lo + hi) * 0.5).rem_euclid(1.0);
        }
        self.sat_low = self.sat_low.min((s - 0.05).max(0.0));
        self.sat_high = self.sat_high.max(if s > 0.9 { 1.0 } else { s + 0.05 });
        self.lum_low = self.lum_low.min((y - 0.05).max(0.0));
        self.lum_high = self.lum_high.max(if y > 0.9 { 1.0 } else { y + 0.05 });
    }
}

// ---------------------------------------------------------------------------------------------
// Windows

pub use rveg_core::window::{Window, WindowKind, WindowShape};

// ---------------------------------------------------------------------------------------------
// Layers

/// A correction layer: a complete correction, limited by its mask.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer {
    pub name: String,
    pub enabled: bool,
    /// Reads the same image as the previous layer (instead of its result).
    pub parallel: bool,
    pub opacity: Envelope<f32>,
    /// Its settings (the source space, the rendering and the LUT are those of the primary).
    pub correction: Grade,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualifier: Option<Qualifier>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<Window>,
}

impl Default for Layer {
    fn default() -> Layer {
        Layer { name: String::new(), enabled: true, parallel: false, opacity: Envelope::constant(1.0), correction: Grade::default(), qualifier: None, windows: Vec::new() }
    }
}

impl Layer {
    /// Changes nothing in the image.
    pub fn is_neutral(&self) -> bool {
        !self.enabled || self.correction.is_neutral() || (self.opacity.is_constant() && self.opacity.value_at(Time::ZERO) <= 0.0)
    }

    /// The envelopes shifted by `dt` (trimmed event start).
    pub fn shifted(&self, dt: Time) -> Layer {
        let mut l = self.clone();
        l.opacity = self.opacity.shifted(dt);
        l.correction = self.correction.shifted(dt);
        l.windows = self.windows.iter().map(|w| w.shifted(dt)).collect();
        l
    }

    /// The envelopes `factor` times as long, around 0.
    pub fn stretched(&self, factor: f64) -> Layer {
        let mut l = self.clone();
        l.opacity = self.opacity.stretched(factor);
        l.correction = self.correction.stretched(factor);
        l.windows = self.windows.iter().map(|w| w.stretched(factor)).collect();
        l
    }

    /// Cuts at local time `at`.
    pub fn split_at(&self, at: Time) -> (Layer, Layer) {
        let (mut a, mut b) = (self.clone(), self.clone());
        (a.opacity, b.opacity) = self.opacity.split_at(at);
        (a.correction, b.correction) = self.correction.split_at(at);
        (a.windows, b.windows) = self.windows.iter().map(|w| w.split_at(at)).unzip();
        (a, b)
    }

    pub fn is_animated(&self) -> bool {
        !self.opacity.is_constant() || self.correction.is_animated() || self.windows.iter().any(Window::is_animated)
    }
}

/// Show a layer's mask in the preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskStyle {
    /// The area chosen by color (corrected), the rest in gray.
    Highlight,
    /// The mask in black and white.
    Matte,
    /// The image entering the layer (for the eyedroppers).
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaskView {
    /// Index in `Grade::layers`.
    pub layer: usize,
    pub style: MaskStyle,
}

/// Layer evaluated at an instant.
pub(crate) struct LayerOp {
    pub(crate) index: usize,
    parallel: bool,
    opacity: f32,
    op: GradeOp,
    qualifier: Option<Qualifier>,
    windows: Option<MaskOp>,
}

impl LayerOp {
    pub(crate) fn new(l: &Layer, index: usize, t: Time) -> Option<LayerOp> {
        if !l.enabled {
            return None;
        }
        let correction = Grade { input: ColorSpace::Rec709, data_levels: false, rendering: Rendering::None, lut: None, layers: Vec::new(), ..l.correction.clone() };
        Some(LayerOp {
            index,
            parallel: l.parallel,
            opacity: l.opacity.value_at(t).clamp(0.0, 1.0),
            op: GradeOp::new(&correction, t, ColorSpace::Rec709, None),
            qualifier: l.qualifier.clone().filter(|q| q.enabled),
            windows: MaskOp::new(&l.windows, t),
        })
    }

    /// Changes no pixel.
    pub(crate) fn is_noop(&self) -> bool {
        self.opacity <= 0.0 || self.op.is_identity()
    }

    /// Layer mask (0..1) on the image `colors` (straight colors, `w` × `h`).
    fn mask(&self, colors: &[[f32; 3]], w: usize, h: usize) -> Vec<f32> {
        let n = colors.len();
        let mut m = vec![self.opacity; n];
        if let Some(q) = &self.qualifier {
            par_chunks(&mut m, 1, |start, chunk| {
                for (k, v) in chunk.iter_mut().enumerate() {
                    *v = q.weight(colors[start + k]);
                }
            });
            box_blur3(&mut m, w, h, q.blur.max(0.0) / 100.0 * h as f32);
            let span = 1.0 - q.clean_white - q.clean_black;
            if (q.clean_black > 0.0 || q.clean_white > 0.0) && span > 0.01 {
                for v in &mut m {
                    *v = ((*v - q.clean_black) / span).clamp(0.0, 1.0);
                }
            }
            for v in &mut m {
                *v = if q.invert { 1.0 - *v } else { *v } * self.opacity;
            }
        }
        if let Some(windows) = &self.windows {
            for (v, k) in m.iter_mut().zip(crate::fx::mask_weights(windows, w as u32, h as u32)) {
                *v *= k;
            }
        }
        m
    }
}

/// Pixels on each side that a moving average of the mask takes, for a blur of `radius` pixels.
fn blur_reach(radius: f32) -> usize {
    (radius * 0.5).round() as usize
}

impl LayerOp {
    /// The passes of this layer on the graphics card, on pictures `h` pixels high (`wgsl/layers.wgsl`).
    fn gpu(&self, h: u32) -> LayerPass {
        let flag = |b: bool| if b { 1.0 } else { 0.0 };
        let windows = self.windows.as_ref().map_or_else(Vec::new, MaskOp::pack);
        let mut layer = self.op.gpu_block(windows);
        layer.params.resize(132, 0.0);
        let p = &mut layer.params;
        p[113] = self.opacity;
        p[114] = self.windows.as_ref().map_or(0, MaskOp::len) as f32;
        p[131] = flag(!self.op.is_identity());
        let mut blurred = None;
        if let Some(q) = &self.qualifier {
            let span = 1.0 - q.clean_white - q.clean_black;
            let cleaned = (q.clean_black > 0.0 || q.clean_white > 0.0) && span > 0.01;
            let (cut, span) = if cleaned { (q.clean_black, span) } else { (0.0, 1.0) };
            let key = [
                flag(q.use_hue && q.hue_width < 1.0),
                q.hue_center,
                q.hue_width.max(0.0) * 0.5,
                q.hue_soft.max(1e-4),
                flag(q.use_sat),
                q.sat_low,
                q.sat_high,
                q.sat_soft,
                flag(q.use_lum),
                q.lum_low,
                q.lum_high,
                q.lum_soft,
                flag(q.invert),
                cut,
                span,
            ];
            let reach = blur_reach(q.blur.max(0.0) / 100.0 * h as f32);
            p[115] = if reach > 0 { 2.0 } else { 1.0 };
            p[116..131].copy_from_slice(&key);
            blurred = (reach > 0).then(|| (key.to_vec(), reach));
        }
        LayerPass { blurred, layer }
    }
}

/// The layers as the graphics card runs them, as [`apply_layers`] does, and whether the mask of the
/// last one is shown (`true`: in black and white).
pub(crate) fn layer_passes(layers: &[LayerOp], h: u32, view: Option<MaskView>) -> (Vec<Vec<LayerPass>>, Option<bool>) {
    let mut groups = Vec::new();
    for group in groups_of(layers) {
        let target = view.filter(|v| group.iter().any(|l| l.index == v.layer));
        if target.is_some_and(|v| v.style == MaskStyle::Input) {
            break;
        }
        let mut active: Vec<&LayerOp> = group.iter().filter(|l| !l.is_noop() || target.is_some()).collect();
        // The mask that is shown comes last: what the layers of a group add does not depend on their order.
        active.sort_by_key(|l| target.is_some_and(|v| l.index == v.layer));
        if !active.is_empty() {
            groups.push(active.iter().map(|l| l.gpu(h)).collect());
        }
        if let Some(v) = target {
            return (groups, Some(v.style == MaskStyle::Matte));
        }
    }
    (groups, None)
}

/// The layers, those that read the same image together.
fn groups_of(layers: &[LayerOp]) -> impl Iterator<Item = &[LayerOp]> {
    layers.chunk_by(|_, next| next.parallel)
}

/// Applies the layers to the image `colors` (straight colors, already graded by the primary).
/// With `view`, stops at the shown layer and displays its mask instead.
pub(crate) fn apply_layers(layers: &[LayerOp], colors: &mut [[f32; 3]], w: usize, h: usize, view: Option<MaskView>) {
    for group in groups_of(layers) {
        let target = view.and_then(|v| group.iter().position(|l| l.index == v.layer).map(|k| (k, v.style)));
        if let Some((_, MaskStyle::Input)) = target {
            return;
        }
        let active: Vec<&LayerOp> = group.iter().filter(|l| !l.is_noop() || target.is_some()).collect();
        if active.is_empty() {
            continue;
        }
        let masks: Vec<Vec<f32>> = active.iter().map(|l| l.mask(colors, w, h)).collect();
        par_chunks(colors, 1, |start, chunk| {
            for (k, c) in chunk.iter_mut().enumerate() {
                let p = start + k;
                let input = *c;
                let mut out = input;
                for (l, m) in active.iter().zip(&masks) {
                    let m = m[p];
                    if m > 1e-5 && !l.op.is_identity() {
                        let d = l.op.pixel(input);
                        for ch in 0..3 {
                            out[ch] += m * (d[ch] - input[ch]);
                        }
                    }
                }
                *c = out;
            }
        });
        if let Some((k, style)) = target {
            let index = group[k].index;
            let m = &masks[active.iter().position(|l| l.index == index).expect("shown layer")];
            par_chunks(colors, 1, |start, chunk| {
                for (k, c) in chunk.iter_mut().enumerate() {
                    let m = m[start + k];
                    *c = match style {
                        MaskStyle::Matte => [m; 3],
                        _ => {
                            let grey = luma(*c) * 0.45 + 0.12;
                            [0, 1, 2].map(|ch| grey + (c[ch] - grey) * m)
                        }
                    };
                }
            });
            return;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tools

pub(crate) fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Processes `data` in chunks (multiples of `align`) spread over the cores; `f` receives the
/// index of the first element of each chunk.
pub(crate) fn par_chunks<T: Send>(data: &mut [T], align: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let n = data.len();
    let threads = if n >= 150_000 { std::thread::available_parallelism().map_or(1, |t| t.get()).min(16) } else { 1 };
    if threads <= 1 {
        f(0, data);
        return;
    }
    let align = align.max(1);
    let size = n.div_ceil(threads).div_ceil(align) * align;
    std::thread::scope(|s| {
        for (k, chunk) in data.chunks_mut(size).enumerate() {
            let f = &f;
            s.spawn(move || f(k * size, chunk));
        }
    });
}

/// Blur of a mask (three passes of moving average ≈ Gaussian), radius in pixels.
fn box_blur3(m: &mut [f32], w: usize, h: usize, radius: f32) {
    let b = blur_reach(radius);
    if b == 0 || w == 0 || h == 0 {
        return;
    }
    for _ in 0..3 {
        // Rows (in parallel).
        par_chunks(m, w, |_, rows| {
            let mut pre = vec![0.0f64; w + 1];
            for row in rows.chunks_mut(w) {
                for (x, v) in row.iter().enumerate() {
                    pre[x + 1] = pre[x] + *v as f64;
                }
                for (x, v) in row.iter_mut().enumerate() {
                    let (a, z) = (x.saturating_sub(b), (x + b + 1).min(w));
                    *v = ((pre[z] - pre[a]) / (z - a) as f64) as f32;
                }
            }
        });
        // Columns: a running sum per column, row after row.
        let src = m.to_vec();
        let mut acc = vec![0.0f64; w];
        for row in src.chunks(w).take(b.min(h - 1) + 1) {
            for (a, v) in acc.iter_mut().zip(row) {
                *a += *v as f64;
            }
        }
        for y in 0..h {
            let count = ((y + b).min(h - 1) - y.saturating_sub(b) + 1) as f64;
            for (x, a) in acc.iter().enumerate() {
                m[y * w + x] = (*a / count) as f32;
            }
            if y + b + 1 < h {
                for (a, v) in acc.iter_mut().zip(&src[(y + b + 1) * w..(y + b + 2) * w]) {
                    *a += *v as f64;
                }
            }
            if y >= b {
                for (a, v) in acc.iter_mut().zip(&src[(y - b) * w..(y - b + 1) * w]) {
                    *a -= *v as f64;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Wheel;
    use crate::{Frame, Rgba};

    fn layer(correction: Grade) -> Layer {
        Layer { correction, ..Layer::default() }
    }

    fn graded(layers: Vec<Layer>) -> Grade {
        Grade { layers, ..Grade::default() }
    }

    fn render(g: &Grade, frame: &Frame) -> Frame {
        let mut f = frame.clone();
        GradeOp::new(g, Time::ZERO, ColorSpace::Rec709, None).apply(&mut f);
        f
    }

    fn desaturate() -> Grade {
        Grade { saturation: Envelope::constant(0.0), ..Grade::default() }
    }

    fn is_grey(p: Rgba) -> bool {
        (p.r - p.g).abs() < 1e-3 && (p.g - p.b).abs() < 1e-3
    }

    #[test]
    fn the_qualifier_isolates_one_hue() {
        // Left half red, right half blue; we desaturate only the red.
        let frame = Frame::from_fn(40, 20, |x, _| if x < 20 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.15, 0.25, 0.8) });
        let mut l = layer(desaturate());
        let mut q = Qualifier::default();
        q.pick([0.8, 0.2, 0.15], false);
        l.qualifier = Some(q.clone());
        let out = render(&graded(vec![l.clone()]), &frame);
        assert!(is_grey(out.get(5, 5)), "red is desaturated: {:?}", out.get(5, 5));
        assert_eq!(out.get(35, 5), frame.get(35, 5), "blue does not move");
        // Inverted: the opposite.
        l.qualifier = Some(Qualifier { invert: true, ..q.clone() });
        let out = render(&graded(vec![l.clone()]), &frame);
        assert_eq!(out.get(5, 5), frame.get(5, 5));
        assert!(is_grey(out.get(35, 5)));
        // The "extend" eyedropper includes the blue.
        let mut wide = q.clone();
        wide.pick([0.15, 0.25, 0.8], true);
        l.qualifier = Some(wide);
        let out = render(&graded(vec![l]), &frame);
        assert!(is_grey(out.get(5, 5)) && is_grey(out.get(35, 5)));
        // A gray is never taken for a hue.
        assert_eq!(q.weight([0.5, 0.5, 0.5]), 0.0);
    }

    #[test]
    fn windows_limit_the_correction_with_soft_edges() {
        let frame = Frame::filled(64, 36, Rgba::rgb(0.6, 0.3, 0.2));
        let mut l = layer(desaturate());
        l.windows = vec![Window::new(WindowKind::Ellipse)];
        let out = render(&graded(vec![l.clone()]), &frame);
        assert!(is_grey(out.get(32, 18)), "the center is corrected");
        assert_eq!(out.get(1, 1), frame.get(1, 1), "the corner is not");
        // In between, the softness gives a blend.
        let edge = (0..32).map(|x| out.get(x, 18)).find(|p| !is_grey(*p) && *p != frame.get(0, 0));
        assert!(edge.is_some(), "a softened edge");
        // Inverted rectangle: the outside only.
        let mut rect = Window::new(WindowKind::Rectangle);
        rect.invert = true;
        l.windows = vec![rect];
        let out = render(&graded(vec![l.clone()]), &frame);
        assert_eq!(out.get(32, 18), frame.get(32, 18));
        assert!(is_grey(out.get(1, 1)));
        // Gradient downward: corrected at the top, untouched at the bottom, in-between in the middle.
        l.windows = vec![Window::new(WindowKind::Gradient)];
        let out = render(&graded(vec![l.clone()]), &frame);
        let sat = |p: Rgba| p.r - p.b;
        assert!(sat(out.get(32, 0)) < sat(out.get(32, 18)) && sat(out.get(32, 18)) < sat(out.get(32, 35)));
        // Polygon: inside / outside.
        l.windows = vec![Window::new(WindowKind::Polygon)];
        let out = render(&graded(vec![l]), &frame);
        assert!(is_grey(out.get(32, 18)));
        assert_eq!(out.get(2, 2), frame.get(2, 2));
    }


    #[test]
    fn masks_do_not_depend_on_the_resolution() {
        // Same image at 160×90 and 80×45: same mask, to the pixel.
        let make = |w: u32, h: u32| Frame::from_fn(w, h, |x, _| if x < w / 2 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.2, 0.6, 0.2) });
        let mut l = layer(desaturate());
        l.windows = vec![Window { shape: Envelope::constant(WindowShape { x: 0.3, y: -0.1, width: 0.5, height: 0.4, angle: 30.0, soft: 0.2, ..WindowShape::default() }), ..Window::new(WindowKind::Ellipse) }];
        l.qualifier = Some(Qualifier { blur: 5.0, ..Qualifier::default() });
        let g = graded(vec![l]);
        let (big, small) = (render(&g, &make(160, 90)), render(&g, &make(80, 45)));
        let down = big.downscale(80, 45);
        let worst = down.pixels().iter().zip(small.pixels()).map(|(a, b)| (a.r - b.r).abs().max((a.g - b.g).abs())).fold(0.0f32, f32::max);
        assert!(worst < 0.06, "error {worst}");
    }

    #[test]
    fn refinement_cleans_and_blurs_the_mask() {
        // A red, with an isolated blue pixel inside.
        let frame = Frame::from_fn(60, 40, |x, y| if (x, y) == (15, 20) { Rgba::rgb(0.2, 0.3, 0.8) } else if x < 30 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.2, 0.2, 0.2) });
        let q = Qualifier { hue_center: 0.02, ..Qualifier::default() };
        let mut l = layer(desaturate());
        l.qualifier = Some(q.clone());
        let op = LayerOp::new(&l, 0, Time::ZERO).unwrap();
        let colors: Vec<[f32; 3]> = frame.pixels().iter().map(|p| p.straight()).collect();
        let hard = op.mask(&colors, 60, 40);
        assert!(hard[20 * 60 + 15] < 0.01, "the hole is there");
        // Blur: the hole is half filled, the edge becomes gradual.
        l.qualifier = Some(Qualifier { blur: 10.0, ..q.clone() });
        let soft = LayerOp::new(&l, 0, Time::ZERO).unwrap().mask(&colors, 60, 40);
        assert!(soft[20 * 60 + 15] > 0.5);
        assert!(soft[20 * 60 + 30] > 0.05 && soft[20 * 60 + 30] < 0.95);
        // White cleaning: what was half selected becomes fully selected.
        l.qualifier = Some(Qualifier { blur: 10.0, clean_white: 0.5, ..q });
        let clean = LayerOp::new(&l, 0, Time::ZERO).unwrap().mask(&colors, 60, 40);
        assert!(clean[20 * 60 + 15] > 0.99);
    }

    #[test]
    fn serial_layers_see_the_previous_result_parallel_ones_do_not() {
        let frame = Frame::filled(8, 8, Rgba::rgb(0.8, 0.2, 0.15));
        let red = Qualifier { hue_center: 0.0, ..Qualifier::default() };
        let mut second = layer(Grade { exposure: Envelope::constant(1.0), ..Grade::default() });
        second.qualifier = Some(red);
        // Series: the first layer desaturated everything, the red qualifier finds nothing.
        let serial = render(&graded(vec![layer(desaturate()), second.clone()]), &frame).get(4, 4);
        let grey = render(&graded(vec![layer(desaturate())]), &frame).get(4, 4);
        assert!((serial.r - grey.r).abs() < 1e-5);
        // Parallel: it sees the original red, the exposure adds to the desaturation.
        second.parallel = true;
        let parallel = render(&graded(vec![layer(desaturate()), second]), &frame).get(4, 4);
        assert!(parallel.r > grey.r + 0.1, "{parallel:?} vs {grey:?}");
    }

    #[test]
    fn opacity_intensity_and_mask_views() {
        let frame = Frame::from_fn(20, 10, |x, _| if x < 10 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.2, 0.3, 0.8) });
        let mut l = layer(desaturate());
        l.qualifier = Some(Qualifier::default());
        l.opacity = Envelope::constant(0.5);
        let g = graded(vec![l]);
        let half = render(&g, &frame).get(2, 2);
        assert!(half.r < 0.8 && half.r > luma([0.8, 0.2, 0.15]) + 0.05, "halfway: {half:?}");
        // The grade's intensity also doses the layers.
        let none = render(&Grade { intensity: Envelope::constant(0.0), ..g.clone() }, &frame);
        assert_eq!(none, frame);
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let view = |style| {
            let mut f = frame.clone();
            op.apply_with(&mut f, Some(MaskView { layer: 0, style }));
            f
        };
        let matte = view(MaskStyle::Matte);
        assert!((matte.get(2, 2).r - 0.5).abs() < 1e-3 && matte.get(15, 2).r < 1e-3);
        let highlight = view(MaskStyle::Highlight);
        assert!(is_grey(highlight.get(15, 2)), "outside the mask: gray");
        assert_eq!(view(MaskStyle::Input), frame, "layer input = primary image");
    }

    #[test]
    fn layers_split_shift_and_compare() {
        let mut l = layer(Grade { gain: Envelope::constant(Wheel { x: 0.0, y: 0.3, master: 0.0 }), ..Grade::default() });
        assert!(!graded(vec![l.clone()]).is_neutral());
        assert!(graded(vec![Layer { enabled: false, ..l.clone() }]).is_neutral());
        l.windows = vec![Window::new(WindowKind::Ellipse)];
        l.windows[0].shape = Envelope::from_keys([
            rveg_core::Keyframe::at(0.0, WindowShape { x: -0.5, ..l.windows[0].shape.value_at(Time::ZERO) }, rveg_core::Curve::Linear),
            rveg_core::Keyframe::at(2.0, WindowShape { x: 0.5, ..l.windows[0].shape.value_at(Time::ZERO) }, rveg_core::Curve::Linear),
        ]);
        let g = graded(vec![l]);
        assert!(g.is_animated());
        let (a, b) = g.split_at(Time::from_seconds(1.0));
        assert!(b.layers[0].windows[0].shape.value_at(Time::ZERO).x.abs() < 1e-6, "the window resumes where it was cut");
        assert!((a.layers[0].windows[0].shape.value_at(Time::ZERO).x + 0.5).abs() < 1e-6);
        let s = g.shifted(Time::ZERO - Time::from_seconds(1.0));
        assert!(s.layers[0].windows[0].shape.value_at(Time::ZERO).x.abs() < 1e-6);
        // Saving: everything comes back identical.
        let text = serde_json::to_string(&g).unwrap();
        assert_eq!(serde_json::from_str::<Grade>(&text).unwrap(), g);
    }
}
