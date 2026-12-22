//! Cutting a clip out along windows drawn on it ([`rveg_core::window`]): the "Mask" effect keeps
//! what is inside them and makes the rest transparent. What comes after it in the chain (stroke,
//! drop shadow…) dresses the cut-out.
//!
//! **Smart edge** ([`settle`]). A window drawn roughly around a subject cuts through its outline
//! here and leaves some background there. Near the edge, the colors on both sides are averaged
//! apart, inside and outside; each pixel then goes to the side its color is closest to, in
//! proportion between the two (hair and blur stay half transparent). Done a few times, each time
//! closer to the edge found, it settles on the outline. Where the two sides look alike, the window
//! as it was drawn decides.

use rveg_core::i18n::n_;
use rveg_core::window::MaskOp;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::enhance::guided_size;
use crate::fx::{FxContext, VideoFx, gaussian_blur, mask_weights, plugin};
use crate::gpu::FxKernel;
use crate::transition::par_frame;
use crate::{Frame, Rgba};

plugin!(Mask, "rveg.mask", n_("Mask"), crate::keying::COMPOSITING, [
    ParamSpec::float("edge", n_("Smart edge"), "px", 0.0, 200.0, 0.0),
    ParamSpec::float("outside", n_("Outside"), "%", 0.0, 100.0, 0.0),
    ParamSpec::choice("view", n_("Show"), &[n_("Result"), n_("Matte")], 0),
]);

/// How far each pass looks around the edge, as shares of the reach (standard deviation).
const PASSES: [f32; 6] = [1.0, 1.0, 0.7, 0.4, 0.2, 0.1];

/// How much the shares between the two sides are pulled apart: a color a little off the average
/// of its side still belongs to it whole.
pub const CONTRAST: f32 = 1.8;

/// How much a place well inside (or outside) needs a clearer color to change sides: a highlight
/// on the subject is not a hole.
pub const PRIOR: f32 = 1.2;

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The line between the two sides around a place (`cut_line`): `inside`, the picture times its
/// matte, and `all`, the picture, both averaged around. Gives the plane (a, b) such that a·color
/// + b is the share of the inside in a color, and how sure it is (0 to 1), which multiplies them.
fn line(inside: Rgba, all: Rgba) -> (Rgba, f32) {
    let outside = all.a - inside.a;
    if inside.a < 1e-4 || outside < 1e-4 {
        return (Rgba::TRANSPARENT, 0.0);
    }
    let f = [inside.r / inside.a, inside.g / inside.a, inside.b / inside.a];
    let b = [(all.r - inside.r) / outside, (all.g - inside.g) / outside, (all.b - inside.b) / outside];
    let d = [f[0] - b[0], f[1] - b[1], f[2] - b[2]];
    let d2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    // Both sides are near, and they do not look alike.
    let sure = smoothstep(0.03, 0.15, inside.a.min(outside) / all.a) * smoothstep(0.04, 0.12, d2.sqrt());
    let k = CONTRAST * sure / d2.max(1e-6);
    let at = (b[0] * d[0] + b[1] * d[1] + b[2] * d[2]) * k;
    (Rgba { r: d[0] * k, g: d[1] * k, b: d[2] * k, a: (0.5 - 0.5 * CONTRAST + PRIOR * (inside.a / all.a - 0.5)) * sure - at }, sure)
}

/// The passes of a smart edge that looks up to `reach` pixels away (none: the edge as drawn).
fn sigmas(reach: f32) -> Vec<f32> {
    if reach > 0.3 { PASSES.iter().map(|p| (reach * p).max(0.7)).collect() } else { Vec::new() }
}

/// The matte `drawn` over the picture, settled on the outline it is close to: a pass for each
/// of `sigmas`.
pub fn settle(src: &Frame, drawn: &[f32], sigmas: &[f32]) -> Vec<f32> {
    let (w, h) = src.size();
    let mut matte = drawn.to_vec();
    for &sigma in sigmas {
        let (lw, lh) = guided_size(w, h, sigma);
        let low = |f: Frame| if (lw, lh) == (w, h) { f } else { f.downscale(lw, lh) };
        let ls = sigma * lw as f32 / w as f32;
        let inside = gaussian_blur(&low(par_frame(w, h, |x, y| src.get(x, y).scale(matte[(y * w + x) as usize]))), ls);
        let all = gaussian_blur(&low(src.clone()), ls);
        let lines = par_frame(lw, lh, |x, y| line(inside.get(x, y), all.get(x, y)).0);
        let sure = par_frame(lw, lh, |x, y| {
            let s = line(inside.get(x, y), all.get(x, y)).1;
            Rgba { r: s, g: s, b: s, a: s }
        });
        let (sx, sy) = (lw as f32 / w as f32, lh as f32 / h as f32);
        let next = par_frame(w, h, |x, y| {
            let i = (y * w + x) as usize;
            let (u, v) = ((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy);
            let s = sure.sample_mirror(u, v).a;
            let c = src.get(x, y).straight();
            let l = lines.sample_mirror(u, v);
            let share = if s > 1e-3 { ((l.r * c[0] + l.g * c[1] + l.b * c[2] + l.a) / s).clamp(0.0, 1.0) } else { 0.0 };
            let m = matte[i] + (share - matte[i]) * s;
            Rgba { r: m, g: m, b: m, a: m }
        });
        for (m, n) in matte.iter_mut().zip(next.pixels()) {
            *m = n.a;
        }
    }
    matte
}

impl VideoFx for Mask {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Without a window, the whole picture stays.
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    fn owns_mask(&self) -> bool {
        true
    }
    fn apply_in(&self, frame: &mut Frame, p: &Params, ctx: &FxContext, mask: Option<&MaskOp>) {
        let Some(mask) = mask else { return };
        let (w, h) = frame.size();
        let drawn = mask_weights(mask, w, h);
        let reach = p.float("edge", ctx.time) * ctx.scale;
        let matte = settle(frame, &drawn, &sigmas(reach));
        let outside = p.float("outside", ctx.time) / 100.0;
        let view = p.choice("view") == 1;
        for (c, m) in frame.pixels_mut().iter_mut().zip(matte) {
            *c = if view {
                let v = m * c.a;
                Rgba { r: v, g: v, b: v, a: 1.0 }
            } else {
                c.scale(m + (1.0 - m) * outside)
            };
        }
    }
    fn kernel_in(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32, mask: Option<&MaskOp>) -> Option<FxKernel> {
        Some(match mask {
            Some(mask) => FxKernel::Cut {
                windows: mask.len() as u32,
                table: mask.pack(),
                sigmas: sigmas(p.float("edge", ctx.time) * ctx.scale),
                outside: p.float("outside", ctx.time) / 100.0,
                view: p.choice("view") == 1,
            },
            None => FxKernel::Identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;
    use rveg_core::window::Window;

    /// A textured disc on a textured background, its edge half a pixel soft.
    fn scene(w: u32, h: u32) -> (Frame, impl Fn(f32, f32) -> f32) {
        let truth = move |x: f32, y: f32| (0.5 + (h as f32 * 0.3 - (x - w as f32 / 2.0).hypot(y - h as f32 / 2.0))).clamp(0.0, 1.0);
        let grain = |x: u32, y: u32| ((x.wrapping_mul(7919) ^ y.wrapping_mul(104729)).wrapping_mul(2654435761) >> 24) as f32 / 255.0 - 0.5;
        let f = Frame::from_fn(w, h, |x, y| {
            let n = 0.12 * grain(x, y);
            let (inside, outside) = (Rgba::rgb(0.7 + n, 0.35 + n, 0.25 + n), Rgba::rgb(0.25 + n, 0.4 + n, 0.35 + n));
            outside.lerp(inside, truth(x as f32 + 0.5, y as f32 + 0.5))
        });
        (f, truth)
    }

    #[test]
    fn a_rough_mask_settles_on_the_outline() {
        let (w, h) = (320, 180);
        let (src, truth) = scene(w, h);
        // A square drawn around the disc, off by up to a fifth of its radius.
        let side = 0.62;
        let square = rveg_core::path::Path::corners([[-side / 2.0, -side / 2.0], [side / 2.0, -side / 2.0], [side / 2.0, side / 2.0], [-side / 2.0, side / 2.0]]);
        let mut rough = Window::drawn(&square, 0.0).unwrap();
        // Its corners cut, or they would be far from the disc.
        rough.edit_path(|p| p.points = (0..8).map(|k| (k as f32 * std::f32::consts::FRAC_PI_4 + 0.39).sin_cos()).map(|(s, c)| rveg_core::path::PathPoint::corner([c * 0.56, s * 0.56])).collect());
        let mask = MaskOp::new(&[rough], Time::ZERO).unwrap();
        let drawn = mask_weights(&mask, w, h);
        let gap = |m: &[f32]| m.iter().enumerate().map(|(i, m)| (m - truth((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5)).abs()).sum::<f32>() / (w * h) as f32;
        let settled = settle(&src, &drawn, &sigmas(20.0));
        assert!(gap(&drawn) > 0.012, "drawn: {}", gap(&drawn));
        assert!(gap(&settled) < 0.0015, "settled: {}", gap(&settled));
        // Nothing to cling to: the edge stays as drawn.
        let plain = Frame::filled(w, h, Rgba::rgb(0.4, 0.5, 0.6));
        assert_eq!(settle(&plain, &drawn, &sigmas(20.0)), drawn);
    }

    #[test]
    fn a_mask_cuts_the_picture_out() {
        let mask = MaskOp::new(&[Window::new(rveg_core::window::WindowKind::Ellipse)], Time::ZERO).unwrap();
        let run = |values: &[(&str, rveg_core::ParamValue)], mix: f32, mask: Option<&MaskOp>| {
            let mut f = Frame::filled(80, 45, Rgba::WHITE);
            let values = values.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
            crate::fx::apply_masked(&Mask, &mut f, &Params::new(Mask::INFO.params, &values), &FxContext::at(Time::ZERO), mix, mask);
            (f.get(40, 22), f.get(2, 2))
        };
        assert_eq!(run(&[], 1.0, Some(&mask)), (Rgba::WHITE, Rgba::TRANSPARENT));
        assert_eq!(run(&[("outside", 25.0.into())], 1.0, Some(&mask)).1.a, 0.25);
        assert_eq!(run(&[], 0.5, Some(&mask)).1.a, 0.5, "half mixed, half there");
        assert_eq!(run(&[("view", rveg_core::ParamValue::Choice(1))], 1.0, Some(&mask)), (Rgba::WHITE, Rgba::BLACK));
        assert_eq!(run(&[], 1.0, None), (Rgba::WHITE, Rgba::WHITE), "no window: the whole picture");
    }
}
