//! Blend modes: how a layer mixes with the picture beneath it (the tracks below, or what lies
//! under a clip).
//!
//! The formulas are those of the W3C's *Compositing and Blending* (the ones browsers, Photoshop and
//! Premiere Pro share), on display values: `B(Cb, Cs)` mixes the straight colors of the backdrop
//! and of the source, and the layer's alpha says how much of the mix replaces the backdrop:
//!
//! `co = cs·(1 − ab) + as·ab·B(Cb, Cs) + cb·(1 − as)`, `ao = as + ab·(1 − as)`
//!
//! (premultiplied `cs`, `cb`). Where nothing lies beneath (`ab` = 0), the layer stays as it is.
//! The modes that only make sense between 0 and 1 (burns, dodges, lights, the component modes)
//! read their colors clamped there; the others keep the values above 1 of bright highlights.

use crate::frame::{Frame, Rgba};
use rveg_core::i18n::trc;
use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// Normal: the layer over what lies beneath it, through its alpha.
    #[default]
    SourceAlpha,
    Darken,
    Multiply,
    ColorBurn,
    LinearBurn,
    DarkerColor,
    Lighten,
    Screen,
    ColorDodge,
    /// Linear dodge: the values add up (light over light).
    Add,
    LighterColor,
    Overlay,
    SoftLight,
    HardLight,
    VividLight,
    LinearLight,
    PinLight,
    HardMix,
    Difference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode {
    /// Every mode, by family as in the menus of image editors: normal, darken, lighten,
    /// contrast, comparison, components.
    pub const GROUPS: [&'static [BlendMode]; 6] = [
        &[BlendMode::SourceAlpha],
        &[BlendMode::Darken, BlendMode::Multiply, BlendMode::ColorBurn, BlendMode::LinearBurn, BlendMode::DarkerColor],
        &[BlendMode::Lighten, BlendMode::Screen, BlendMode::ColorDodge, BlendMode::Add, BlendMode::LighterColor],
        &[BlendMode::Overlay, BlendMode::SoftLight, BlendMode::HardLight, BlendMode::VividLight, BlendMode::LinearLight, BlendMode::PinLight, BlendMode::HardMix],
        &[BlendMode::Difference, BlendMode::Exclusion, BlendMode::Subtract, BlendMode::Divide],
        &[BlendMode::Hue, BlendMode::Saturation, BlendMode::Color, BlendMode::Luminosity],
    ];

    /// Every mode, in the order of the menus.
    pub fn all() -> impl Iterator<Item = BlendMode> {
        Self::GROUPS.into_iter().flatten().copied()
    }

    /// Name shown, translated.
    pub fn label(self) -> &'static str {
        match self {
            BlendMode::SourceAlpha => trc("blend mode", "Normal"),
            BlendMode::Darken => trc("blend mode", "Darken"),
            BlendMode::Multiply => trc("blend mode", "Multiply"),
            BlendMode::ColorBurn => trc("blend mode", "Color burn"),
            BlendMode::LinearBurn => trc("blend mode", "Linear burn"),
            BlendMode::DarkerColor => trc("blend mode", "Darker color"),
            BlendMode::Lighten => trc("blend mode", "Lighten"),
            BlendMode::Screen => trc("blend mode", "Screen"),
            BlendMode::ColorDodge => trc("blend mode", "Color dodge"),
            BlendMode::Add => trc("blend mode", "Add"),
            BlendMode::LighterColor => trc("blend mode", "Lighter color"),
            BlendMode::Overlay => trc("blend mode", "Overlay"),
            BlendMode::SoftLight => trc("blend mode", "Soft light"),
            BlendMode::HardLight => trc("blend mode", "Hard light"),
            BlendMode::VividLight => trc("blend mode", "Vivid light"),
            BlendMode::LinearLight => trc("blend mode", "Linear light"),
            BlendMode::PinLight => trc("blend mode", "Pin light"),
            BlendMode::HardMix => trc("blend mode", "Hard mix"),
            BlendMode::Difference => trc("blend mode", "Difference"),
            BlendMode::Exclusion => trc("blend mode", "Exclusion"),
            BlendMode::Subtract => trc("blend mode", "Subtract"),
            BlendMode::Divide => trc("blend mode", "Divide"),
            BlendMode::Hue => trc("blend mode", "Hue"),
            BlendMode::Saturation => trc("blend mode", "Saturation"),
            BlendMode::Color => trc("blend mode", "Color"),
            BlendMode::Luminosity => trc("blend mode", "Luminosity"),
        }
    }

    /// What the mode does, in a few words (tooltip of the menus), translated.
    pub fn hint(self) -> &'static str {
        match self {
            BlendMode::SourceAlpha => trc("blend mode", "The layer over the picture, through its transparency"),
            BlendMode::Darken | BlendMode::Multiply | BlendMode::ColorBurn | BlendMode::LinearBurn | BlendMode::DarkerColor => {
                trc("blend mode", "Darkens: white disappears (shadows, textures, ink)")
            }
            BlendMode::Lighten | BlendMode::Screen | BlendMode::ColorDodge | BlendMode::Add | BlendMode::LighterColor => {
                trc("blend mode", "Lightens: black disappears (light leaks, flares, fire, smoke)")
            }
            BlendMode::Overlay | BlendMode::SoftLight | BlendMode::HardLight | BlendMode::VividLight | BlendMode::LinearLight | BlendMode::PinLight | BlendMode::HardMix => {
                trc("blend mode", "Contrast: mid-grey disappears, the rest lightens or darkens")
            }
            BlendMode::Difference | BlendMode::Exclusion | BlendMode::Subtract | BlendMode::Divide => trc("blend mode", "Compares the two pictures (lining up shots, graphic looks)"),
            BlendMode::Hue | BlendMode::Saturation | BlendMode::Color | BlendMode::Luminosity => {
                trc("blend mode", "Takes one component of the layer: hue, saturation, color or brightness")
            }
        }
    }

    /// Number of the mode in the `composite` and `blend_layer` passes of the GPU engine.
    pub fn gpu(self) -> f32 {
        Self::all().position(|m| m == self).unwrap_or(0) as f32
    }

    /// Reads its colors between 0 and 1.
    fn clamped(self) -> bool {
        !matches!(
            self,
            BlendMode::SourceAlpha
                | BlendMode::Darken
                | BlendMode::Multiply
                | BlendMode::DarkerColor
                | BlendMode::Lighten
                | BlendMode::Screen
                | BlendMode::Add
                | BlendMode::LighterColor
                | BlendMode::Difference
                | BlendMode::Subtract
        )
    }
}

/// Luminosity of the component modes (W3C weights).
fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn map3(c: [f32; 3], f: impl Fn(f32) -> f32) -> [f32; 3] {
    [f(c[0]), f(c[1]), f(c[2])]
}

fn zip3(a: [f32; 3], b: [f32; 3], f: impl Fn(f32, f32) -> f32) -> [f32; 3] {
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2])]
}

fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut c = c;
    if n < 0.0 && l - n > 1e-6 {
        c = map3(c, |v| l + (v - l) * l / (l - n));
    }
    if x > 1.0 && x - l > 1e-6 {
        c = map3(c, |v| l + (v - l) * (1.0 - l) / (x - l));
    }
    c
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color(map3(c, |v| v + d))
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if x > n { map3(c, |v| (v - n) * s / (x - n)) } else { [0.0; 3] }
}

fn color_burn(b: f32, s: f32) -> f32 {
    if b >= 1.0 {
        1.0
    } else if s <= 0.0 {
        0.0
    } else {
        1.0 - ((1.0 - b) / s).min(1.0)
    }
}

fn color_dodge(b: f32, s: f32) -> f32 {
    if b <= 0.0 {
        0.0
    } else if s >= 1.0 {
        1.0
    } else {
        (b / (1.0 - s)).min(1.0)
    }
}

fn hard_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 { b * 2.0 * s } else { let t = 2.0 * s - 1.0; b + t - b * t }
}

fn soft_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b - (1.0 - 2.0 * s) * b * (1.0 - b)
    } else {
        let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
        b + (2.0 * s - 1.0) * (d - b)
    }
}

/// `B(Cb, Cs)`: the mix of backdrop `b` and source `s` (straight colors).
pub fn mix(mode: BlendMode, b: [f32; 3], s: [f32; 3]) -> [f32; 3] {
    let (b, s) = if mode.clamped() { (map3(b, |v| v.clamp(0.0, 1.0)), map3(s, |v| v.clamp(0.0, 1.0))) } else { (b, s) };
    match mode {
        BlendMode::SourceAlpha => s,
        BlendMode::Darken => zip3(b, s, f32::min),
        BlendMode::Multiply => zip3(b, s, |b, s| b * s),
        BlendMode::ColorBurn => zip3(b, s, color_burn),
        BlendMode::LinearBurn => zip3(b, s, |b, s| (b + s - 1.0).max(0.0)),
        BlendMode::DarkerColor => if lum(s) < lum(b) { s } else { b },
        BlendMode::Lighten => zip3(b, s, f32::max),
        BlendMode::Screen => zip3(b, s, |b, s| b + s - b * s),
        BlendMode::ColorDodge => zip3(b, s, color_dodge),
        BlendMode::Add => zip3(b, s, |b, s| b + s),
        BlendMode::LighterColor => if lum(s) > lum(b) { s } else { b },
        BlendMode::Overlay => zip3(b, s, |b, s| hard_light(s, b)),
        BlendMode::SoftLight => zip3(b, s, soft_light),
        BlendMode::HardLight => zip3(b, s, hard_light),
        BlendMode::VividLight => zip3(b, s, |b, s| if s <= 0.5 { color_burn(b, 2.0 * s) } else { color_dodge(b, 2.0 * s - 1.0) }),
        BlendMode::LinearLight => zip3(b, s, |b, s| (b + 2.0 * s - 1.0).clamp(0.0, 1.0)),
        BlendMode::PinLight => zip3(b, s, |b, s| if s <= 0.5 { b.min(2.0 * s) } else { b.max(2.0 * s - 1.0) }),
        BlendMode::HardMix => zip3(b, s, |b, s| if b + s >= 1.0 { 1.0 } else { 0.0 }),
        BlendMode::Difference => zip3(b, s, |b, s| (b - s).abs()),
        BlendMode::Exclusion => zip3(b, s, |b, s| b + s - 2.0 * b * s),
        BlendMode::Subtract => zip3(b, s, |b, s| (b - s).max(0.0)),
        BlendMode::Divide => zip3(b, s, |b, s| if s <= 0.0 { if b > 0.0 { 1.0 } else { 0.0 } } else { (b / s).min(1.0) }),
        BlendMode::Hue => set_lum(set_sat(s, sat(b)), lum(b)),
        BlendMode::Saturation => set_lum(set_sat(b, sat(s)), lum(b)),
        BlendMode::Color => set_lum(s, lum(b)),
        BlendMode::Luminosity => set_lum(b, lum(s)),
    }
}

/// The source `s` once mixed with backdrop `d`, as a layer to lay over `d` normally: its color is
/// `cs·(1 − ab) + as·ab·B(Cb, Cs)`, its alpha that of `s` (all premultiplied). Laid over `d`, it
/// gives the blend; faded or mixed by a transition first, it fades the blend.
pub fn layer_pixel(mode: BlendMode, d: Rgba, s: Rgba) -> Rgba {
    match mode {
        BlendMode::SourceAlpha => s,
        // Light adds up, even where the layer has no alpha (a flare's glow).
        BlendMode::Add => Rgba { r: s.r + s.a * d.r, g: s.g + s.a * d.g, b: s.b + s.a * d.b, a: s.a },
        _ if s.a <= 0.0 => Rgba::TRANSPARENT,
        _ if d.a <= 0.0 => s,
        _ => {
            let m = mix(mode, d.straight(), s.straight());
            let k = s.a * d.a;
            let keep = 1.0 - d.a;
            Rgba { r: s.r * keep + k * m[0], g: s.g * keep + k * m[1], b: s.b * keep + k * m[2], a: s.a }
        }
    }
}

/// Lays `layer` (at `opacity`) over `out` with `mode`.
pub fn composite(out: &mut Frame, layer: &Frame, opacity: f32, mode: BlendMode) {
    for (d, s) in out.pixels_mut().iter_mut().zip(layer.pixels()) {
        let s = s.scale(opacity);
        if s.a <= 0.0 && (mode != BlendMode::Add || s.r == 0.0 && s.g == 0.0 && s.b == 0.0) {
            continue;
        }
        *d = layer_pixel(mode, *d, s).over(*d);
    }
}

/// `layer` mixed with what lies beneath it (`below`, same size), as a layer to lay normally.
pub fn blended(layer: &Frame, below: &Frame, mode: BlendMode) -> Frame {
    if mode == BlendMode::SourceAlpha || layer.size() != below.size() {
        return layer.clone();
    }
    let mut out = layer.clone();
    for (s, d) in out.pixels_mut().iter_mut().zip(below.pixels()) {
        *s = layer_pixel(mode, *d, *s);
    }
    out
}

/// How much of a track its matte pixel `m` lets through: the matte's alpha, or its brightness
/// (as laid over black), `invert`ed if asked.
pub fn coverage(m: Rgba, luma: bool, invert: bool) -> f32 {
    let c = if luma { m.luma() } else { m.a }.clamp(0.0, 1.0);
    if invert { 1.0 - c } else { c }
}

/// Keeps of `frame` what its `matte` (same size) lets through ([`coverage`]).
pub fn cut_out(frame: &mut Frame, matte: &Frame, luma: bool, invert: bool) {
    if frame.size() != matte.size() {
        return;
    }
    for (p, m) in frame.pixels_mut().iter_mut().zip(matte.pixels()) {
        *p = p.scale(coverage(*m, luma, invert));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    /// The classic results: what disappears in each family, and the reference values.
    #[test]
    fn the_modes_give_the_known_mixes() {
        let grey = [0.5; 3];
        let (white, black) = ([1.0; 3], [0.0; 3]);
        let c = [0.8, 0.4, 0.2];
        // White disappears when darkening, black when lightening, mid-grey in the contrast modes.
        for m in [BlendMode::Darken, BlendMode::Multiply, BlendMode::ColorBurn, BlendMode::LinearBurn] {
            assert!(close(mix(m, c, white), c), "{m:?}");
        }
        for m in [BlendMode::Lighten, BlendMode::Screen, BlendMode::ColorDodge, BlendMode::Add] {
            assert!(close(mix(m, c, black), c), "{m:?}");
        }
        for m in [BlendMode::SoftLight, BlendMode::HardLight, BlendMode::VividLight, BlendMode::LinearLight, BlendMode::PinLight] {
            assert!(close(mix(m, c, grey), c), "{m:?}");
        }
        // Overlay is hard light with the roles swapped: mid-grey backdrop keeps the source.
        assert!(close(mix(BlendMode::Overlay, grey, c), c));
        assert!(close(mix(BlendMode::Multiply, c, grey), [0.4, 0.2, 0.1]));
        assert!(close(mix(BlendMode::Screen, c, grey), [0.9, 0.7, 0.6]));
        assert!(close(mix(BlendMode::Difference, c, c), black));
        assert!(close(mix(BlendMode::Exclusion, c, white), [0.2, 0.6, 0.8]));
        assert!(close(mix(BlendMode::Subtract, c, grey), [0.3, 0.0, 0.0]));
        assert!(close(mix(BlendMode::Divide, c, white), c));
        assert!(close(mix(BlendMode::HardMix, c, grey), [1.0, 0.0, 0.0]));
        // Component modes: the color or the saturation of a grey source turns the backdrop grey at
        // its own brightness; the other components keep the backdrop's brightness.
        assert!(close(mix(BlendMode::Color, c, grey), [lum(c); 3]));
        assert!(close(mix(BlendMode::Saturation, c, grey), [lum(c); 3]));
        assert!((lum(mix(BlendMode::Luminosity, c, grey)) - 0.5).abs() < 1e-5);
        assert!((lum(mix(BlendMode::Color, c, [0.1, 0.9, 0.3])) - lum(c)).abs() < 1e-5);
        assert!((lum(mix(BlendMode::Hue, c, [0.1, 0.9, 0.3])) - lum(c)).abs() < 1e-5);
    }

    /// The layer form gives the blend once laid over the backdrop, keeps the layer where nothing
    /// lies beneath, and fades with the layer's alpha.
    #[test]
    fn a_blended_layer_laid_over_its_backdrop_gives_the_blend() {
        let d = Rgba::rgb(0.6, 0.3, 0.9);
        let s = Rgba::with_alpha(0.2, 0.8, 0.5, 0.75);
        for m in BlendMode::all() {
            let co = layer_pixel(m, d, s).over(d);
            let b = mix(m, d.straight(), s.straight());
            let expected = [d.r * 0.25 + 0.75 * b[0], d.g * 0.25 + 0.75 * b[1], d.b * 0.25 + 0.75 * b[2]];
            if m == BlendMode::Add {
                assert!((co.r - (d.r + s.r)).abs() < 1e-5);
            } else {
                assert!(close([co.r, co.g, co.b], expected), "{m:?}");
            }
            assert!((co.a - 1.0).abs() < 1e-6);
            assert_eq!(layer_pixel(m, Rgba::TRANSPARENT, s), s, "{m:?}");
        }
        // The historical modes keep their results: add, multiply and screen over an opaque picture.
        let mut out = Frame::filled(1, 1, d);
        composite(&mut out, &Frame::filled(1, 1, s), 1.0, BlendMode::Multiply);
        let p = out.get(0, 0);
        assert!((p.r - (s.r * d.r + d.r * (1.0 - s.a))).abs() < 1e-6);
        let mut out = Frame::filled(1, 1, d);
        composite(&mut out, &Frame::filled(1, 1, s), 1.0, BlendMode::Screen);
        assert!((out.get(0, 0).g - (s.g + d.g - s.g * d.g)).abs() < 1e-6);
        assert_eq!(BlendMode::all().count(), 26);
        assert_eq!(BlendMode::SourceAlpha.gpu(), 0.0);
        // Projects saved with the four modes of before read back.
        assert_eq!(serde_json::from_str::<BlendMode>("\"source_alpha\"").unwrap(), BlendMode::SourceAlpha);
        assert_eq!(serde_json::from_str::<BlendMode>("\"screen\"").unwrap(), BlendMode::Screen);
    }
}
