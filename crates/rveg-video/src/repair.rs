//! Repairs of real footage, as DaVinci Resolve's Revival effects do and Vegas does not:
//!
//! - **deflicker**: a time-lapse whose exposure jumps from frame to frame, lights that flicker
//!   at a high frame rate. Each frame is measured on a grid of cells ([`CELLS`], the GPU's
//!   `downscale`), the brightness of each region (or of the whole picture) brought toward its
//!   **median** over the frames around, which a passer-by in one of them does not move;
//! - **dust and dead pixels**: what is in this frame and in neither the frame before nor the one
//!   after, which agree (dust and hairs on a film scan, a drop on the lens for one frame); a pixel
//!   brighter or darker than all its neighbors (a hot or dead pixel of the sensor);
//! - **temporal noise reduction**: each pixel averaged with the same point in the frames around,
//!   **followed along the optical flow** ([`Flow`]) so the camera may move, and only where they
//!   agree (around 3 × 3 pixels), so nothing that moves leaves a ghost;
//! - **patch**: what is inside the effect's mask covered with another part of the picture (a
//!   logo, a boom mike, a passer-by), its colors matched to the surroundings: the difference
//!   between the picture and the patch around the mask, interpolated inside from all directions
//!   (a membrane, as Photoshop's healing brush), or the surroundings alone filled in. The mask
//!   is the effect's own: drawn, animated and **tracked** like any other.
//!
//! The first three are effects of time ([`Temporal::Repair`]): the engine plans the clip at the
//! frames around and hands them to [`repair`]; the GPU runs the same steps (`deflicker_*`,
//! `dust`, `tnr_*`, `fx_patch`).

use std::f32::consts::TAU;

use rveg_core::i18n::n_;
use rveg_core::window::MaskOp;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::flow::{Flow, flow_size};
use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;
use crate::time::Temporal;
use crate::transition::par_frame;
use crate::{Frame, Rgba};

const REPAIR: &str = n_("Repair");

/// The grid each frame is measured on by the deflicker (an average per cell).
pub const CELLS: (u32, u32) = (64, 36);
/// Cells of [`CELLS`] per region of the deflicker, on each side: 16 × 9 regions.
const REGION: u32 = 4;
/// The largest correction of the deflicker: a gain between 1/2 and 2.
const MAX_GAIN: f32 = 2.0;
/// Directions in which a pixel of a patch looks for the edge of its mask.
pub const PATCH_RAYS: u32 = 24;
/// Weight of the mask below which a point is outside it.
const OUTSIDE: f32 = 1e-3;

/// What a repair of time does with the picture now and the frames around it.
#[derive(Clone, Debug, PartialEq)]
pub enum Repair {
    /// Each region's brightness (or the whole picture's) toward its median over the frames.
    Deflicker { strength: f32, regions: bool },
    /// What is in this frame only (the others: the frame before, then the frame after), below
    /// `threshold` of difference; with `pixels`, the hot and dead pixels too; `show`: in red.
    Dust { threshold: f32, pixels: bool, show: bool },
    /// Averaged with the frames around where they agree within `sigma`, `follow`ed along the
    /// optical flow.
    Denoise { sigma: f32, follow: bool },
}

/// The picture `now` repaired with `others`, the frames around it (as [`Temporal::Repair`]
/// lists them).
pub fn repair(now: &Frame, others: &[Frame], r: &Repair) -> Frame {
    let others: Vec<&Frame> = others.iter().filter(|f| f.size() == now.size()).collect();
    match *r {
        Repair::Deflicker { strength, regions } => {
            let (cw, ch) = CELLS;
            let cells: Vec<Frame> = std::iter::once(now).chain(others.iter().copied()).map(|f| f.downscale(cw, ch)).collect();
            let (gw, gh) = gain_grid(regions);
            let gains = deflicker_gains(&cells, strength, regions);
            deflicker_apply(now, &gains, gw, gh)
        }
        Repair::Dust { threshold, pixels, show } => {
            let (before, after) = match others.as_slice() {
                [b, a, ..] => (*b, *a),
                _ => (now, now),
            };
            par_frame(now.width(), now.height(), |x, y| dust_pixel(now, before, after, x as i64, y as i64, threshold, pixels, show))
        }
        Repair::Denoise { sigma, follow } => {
            let (w, h) = now.size();
            let (fw, fh) = flow_size(w, h);
            let small = follow.then(|| now.downscale(fw, fh));
            // Each frame around adds its weighted color and its weight, one after the other
            // (`tnr_acc`), then the picture now counts once more (`tnr_end`).
            let mut acc = vec![(Rgba::TRANSPARENT, 0.0f32); (w * h) as usize];
            for other in others {
                let flow = small.as_ref().map(|s| Flow::between(s, &other.downscale(fw, fh)));
                crate::secondary::par_chunks(&mut acc, w as usize, |start, chunk| {
                    for (k, (sum, total)) in chunk.iter_mut().enumerate() {
                        let i = (start + k) as u32;
                        let (v, k) = denoise_tap(now, other, flow.as_ref(), i % w, i / w, sigma);
                        *sum = *sum + v.scale(k);
                        *total += k;
                    }
                });
            }
            Frame::from_fn(w, h, |x, y| {
                let (sum, total) = acc[(y * w + x) as usize];
                (now.get(x, y) + sum).scale(1.0 / (1.0 + total))
            })
        }
    }
}

/// The size of the deflicker's grid of gains: its regions, or one for the whole picture.
pub fn gain_grid(regions: bool) -> (u32, u32) {
    if regions { (CELLS.0 / REGION, CELLS.1 / REGION) } else { (1, 1) }
}

/// Average luminance of region (`rx`, `ry`) of `cells` (a frame reduced to [`CELLS`]), or of
/// the whole of it (`deflicker_gains` in WGSL: the same sums, in the same order).
fn region_mean(cells: &Frame, rx: u32, ry: u32, regions: bool) -> f32 {
    let mut sum = 0.0f32;
    if regions {
        for cy in 0..REGION {
            for cx in 0..REGION {
                sum += cells.get(rx * REGION + cx, ry * REGION + cy).luma();
            }
        }
        return sum / (REGION * REGION) as f32;
    }
    for y in 0..CELLS.1 {
        for x in 0..CELLS.0 {
            sum += cells.get(x, y).luma();
        }
    }
    sum / (CELLS.0 * CELLS.1) as f32
}

/// The gain of each region of the frame `cells[0]`: its median over all the frames divided by
/// its own, at most ×2 or ½, to the power `strength` (0 to 1). A dark frame stays as it is.
pub fn deflicker_gains(cells: &[Frame], strength: f32, regions: bool) -> Vec<f32> {
    let (gw, gh) = gain_grid(regions);
    let mut out = Vec::with_capacity((gw * gh) as usize);
    for ry in 0..gh {
        for rx in 0..gw {
            let values: Vec<f32> = cells.iter().map(|c| region_mean(c, rx, ry, regions)).collect();
            let center = values[0];
            let median = median(values);
            let gain = if center < 1e-3 { 1.0 } else { (median / center).clamp(1.0 / MAX_GAIN, MAX_GAIN) };
            out.push(gain.powf(strength));
        }
    }
    out
}

/// The median of `v` (the mean of the middle two for an even count).
fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) * 0.5 }
}

/// The gain of the grid `gains` (`gw` × `gh`) at a pixel of a `w` × `h` frame, bilinear between
/// the centers of its regions (`deflicker_apply`).
fn gain_at(gains: &[f32], gw: u32, gh: u32, x: u32, y: u32, w: u32, h: u32) -> f32 {
    let gx = ((x as f32 + 0.5) * gw as f32 / w as f32 - 0.5).clamp(0.0, (gw - 1) as f32);
    let gy = ((y as f32 + 0.5) * gh as f32 / h as f32 - 0.5).clamp(0.0, (gh - 1) as f32);
    let (x0, y0) = (gx.floor() as u32, gy.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(gw - 1), (y0 + 1).min(gh - 1));
    let (tx, ty) = (gx - x0 as f32, gy - y0 as f32);
    let g = |i: u32, j: u32| gains[(j * gw + i) as usize];
    let top = g(x0, y0) * (1.0 - tx) + g(x1, y0) * tx;
    let bottom = g(x0, y1) * (1.0 - tx) + g(x1, y1) * tx;
    top * (1.0 - ty) + bottom * ty
}

/// The frame with each pixel's color times its gain. On display values: for a power curve, the
/// ratio of two displayed brightnesses is the ratio of the light to that power, so the same gain
/// evens out what the camera's exposure did.
pub fn deflicker_apply(frame: &Frame, gains: &[f32], gw: u32, gh: u32) -> Frame {
    let (w, h) = frame.size();
    par_frame(w, h, |x, y| {
        let p = frame.get(x, y);
        let g = gain_at(gains, gw, gh, x, y, w, h);
        Rgba { r: p.r * g, g: p.g * g, b: p.b * g, a: p.a }
    })
}

/// How much of pixel (x, y) of `now` is dust: brighter or darker than in both frames around
/// by more than `t`, while they agree (`dust_spot` in WGSL).
fn dust_spot(now: &Frame, before: &Frame, after: &Frame, x: i64, y: i64, t: f32) -> f32 {
    let (c, b, a) = (now.get_clamped(x, y).luma(), before.get_clamped(x, y).luma(), after.get_clamped(x, y).luma());
    let (db, da) = (c - b, c - a);
    if db * da <= 0.0 {
        return 0.0;
    }
    let apart = db.abs().min(da.abs());
    let agree = (b - a).abs();
    smoothstep(t, t * 1.5, apart) * (1.0 - smoothstep(t * 0.5, t, agree))
}

/// One pixel of the dust removal: the dust (grown by a pixel, so its soft edge goes too)
/// replaced by the average of the frames around; a hot or dead pixel by its neighbors'; in red
/// with `show` (`dust` in WGSL).
#[allow(clippy::too_many_arguments)]
fn dust_pixel(now: &Frame, before: &Frame, after: &Frame, x: i64, y: i64, t: f32, pixels: bool, show: bool) -> Rgba {
    let mut k = 0.0f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            k = k.max(dust_spot(now, before, after, x + dx, y + dy, t));
        }
    }
    let c = now.get_clamped(x, y);
    let mut out = c.lerp((before.get_clamped(x, y) + after.get_clamped(x, y)).scale(0.5), k);
    let mut removed = k;
    if pixels {
        let l = c.luma();
        let (mut lo, mut hi, mut sum) = (f32::MAX, f32::MIN, Rgba::TRANSPARENT);
        for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let n = now.get_clamped(x + dx, y + dy);
            let ln = n.luma();
            lo = lo.min(ln);
            hi = hi.max(ln);
            sum = sum + n;
        }
        let odd = (l - hi).max(lo - l);
        let kp = smoothstep(t, t * 1.5, odd);
        out = out.lerp(sum.scale(0.125), kp);
        removed = removed.max(kp);
    }
    if show { out.lerp(Rgba { r: c.a, g: 0.0, b: 0.0, a: c.a }, removed) } else { out }
}

/// Bilinear sampling of `f` with its edges extended (`tnr_sample` in WGSL).
fn sample_clamped(f: &Frame, x: f32, y: f32) -> Rgba {
    let (fx, fy) = (x - 0.5, y - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let top = f.get_clamped(x0, y0).lerp(f.get_clamped(x0 + 1, y0), tx);
    let bottom = f.get_clamped(x0, y0 + 1).lerp(f.get_clamped(x0 + 1, y0 + 1), tx);
    top.lerp(bottom, ty)
}

/// Where pixel (x, y) of the frame `now` is in `other`, in pixels: its motion along `flow`
/// (from `now` to `other`, halfway between them: looked up halfway, twice), and how much the
/// motion leaves unexplained there (`tnr_motion` in WGSL).
fn motion(flow: &Flow, x: u32, y: u32, w: u32, h: u32) -> ([f32; 2], f32) {
    let (sx, sy) = (w as f32 / flow.width as f32, h as f32 / flow.height as f32);
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let mut g = flow.at(px / sx - 0.5, py / sy - 0.5);
    for _ in 0..2 {
        let (mx, my) = (px + g[0] * sx * 0.5, py + g[1] * sy * 0.5);
        g = flow.at(mx / sx - 0.5, my / sy - 0.5);
    }
    let (mx, my) = (px + g[0] * sx * 0.5, py + g[1] * sy * 0.5);
    ([g[0] * sx, g[1] * sy], flow.miss_at(mx / sx - 0.5, my / sy - 0.5))
}

/// The color of pixel (x, y) of `now` in `other` and its weight: how well they agree around it
/// (their 3 × 3 averages, the largest difference of a channel, against `sigma`), less what the
/// motion leaves unexplained (`tnr_acc` in WGSL).
fn denoise_tap(now: &Frame, other: &Frame, flow: Option<&Flow>, x: u32, y: u32, sigma: f32) -> (Rgba, f32) {
    let (w, h) = now.size();
    let (f, miss) = match flow {
        Some(flow) => motion(flow, x, y, w, h),
        None => ([0.0, 0.0], 0.0),
    };
    let (sx, sy) = (x as f32 + 0.5 + f[0], y as f32 + 0.5 + f[1]);
    let (mut box_now, mut box_other) = (Rgba::TRANSPARENT, Rgba::TRANSPARENT);
    for dy in -1..=1 {
        for dx in -1..=1 {
            box_now = box_now + now.get_clamped(x as i64 + dx, y as i64 + dy);
            box_other = box_other + sample_clamped(other, sx + dx as f32, sy + dy as f32);
        }
    }
    let d = (box_now + box_other.scale(-1.0)).scale(1.0 / 9.0);
    let apart = d.r.abs().max(d.g.abs()).max(d.b.abs()).max(d.a.abs()) / sigma.max(1e-4);
    let k = (-apart * apart).exp() * (1.0 - miss.clamp(0.0, 1.0));
    (sample_clamped(other, sx, sy), k)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Frames `-n..=n` around now, now left out.
fn around(n: i32) -> Vec<i32> {
    (-n..=n).filter(|k| *k != 0).collect()
}

plugin!(Deflicker, "rveg.deflicker", n_("Deflicker"), REPAIR, [
    ParamSpec::count("frames", n_("Frames around"), 1.0, 12.0, 4.0),
    ParamSpec::float("strength", n_("Strength"), "%", 0.0, 100.0, 100.0),
    ParamSpec::choice("area", n_("Evens out"), &[n_("Each region"), n_("The whole picture")], 0),
]);

impl VideoFx for Deflicker {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Alone (a still, the library), it changes nothing: the engine does the work.
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        let strength = p.float("strength", ctx.time) / 100.0;
        (strength > 0.0).then(|| Temporal::Repair {
            frames: around(p.float("frames", ctx.time).round().clamp(1.0, 12.0) as i32),
            repair: Repair::Deflicker { strength, regions: p.choice("area") == 0 },
        })
    }
}

plugin!(Dust, "rveg.dust", n_("Dust and dead pixels"), REPAIR, [
    ParamSpec::float("sensitivity", n_("Sensitivity"), "%", 0.0, 100.0, 50.0),
    ParamSpec::toggle("pixels", n_("Hot and dead pixels too"), true),
    ParamSpec::toggle("show", n_("Show what it removes"), false),
]);

impl Dust {
    /// The difference that counts as dust: from 0.3 (only what stands out) to 0.04.
    fn threshold(p: &Params, ctx: &FxContext) -> f32 {
        0.3 - 0.26 * (p.float("sensitivity", ctx.time) / 100.0).clamp(0.0, 1.0)
    }
}

impl VideoFx for Dust {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        Some(Temporal::Repair { frames: vec![-1, 1], repair: Repair::Dust { threshold: Self::threshold(p, ctx), pixels: p.toggle("pixels"), show: p.toggle("show") } })
    }
}

plugin!(TemporalDenoise, "rveg.temporal_nr", n_("Temporal noise reduction"), REPAIR, [
    ParamSpec::count("frames", n_("Frames around"), 1.0, 3.0, 2.0),
    ParamSpec::float("strength", n_("Strength"), "%", 0.0, 100.0, 50.0),
    ParamSpec::toggle("follow", n_("Follow the motion"), true),
]);

impl VideoFx for TemporalDenoise {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    fn cleans(&self) -> bool {
        true
    }
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        let strength = (p.float("strength", ctx.time) / 100.0).clamp(0.0, 1.0);
        (strength > 0.0).then(|| Temporal::Repair {
            frames: around(p.float("frames", ctx.time).round().clamp(1.0, 3.0) as i32),
            repair: Repair::Denoise { sigma: 0.01 + 0.09 * strength, follow: p.toggle("follow") },
        })
    }
}

plugin!(Patch, "rveg.patch", n_("Patch"), REPAIR, [
    ParamSpec::choice("mode", n_("Cover with"), &[n_("Another part of the picture"), n_("The surroundings")], 0),
    ParamSpec::float("source_x", n_("Source X"), "%", -100.0, 100.0, 30.0),
    ParamSpec::float("source_y", n_("Source Y"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("match", n_("Match the surroundings"), "%", 0.0, 100.0, 100.0),
]);

/// What a patch takes from where: covered with the picture `offset` away (pixels) or filled in
/// from its surroundings, matched to them by `matching` (0 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PatchOp {
    pub fill: bool,
    pub offset: [f32; 2],
    pub matching: f32,
}

impl PatchOp {
    pub fn new(p: &Params, ctx: &FxContext, h: u32) -> PatchOp {
        let k = h as f32 / 100.0;
        PatchOp {
            fill: p.choice("mode") == 1,
            offset: [p.float("source_x", ctx.time) * k, p.float("source_y", ctx.time) * k],
            matching: (p.float("match", ctx.time) / 100.0).clamp(0.0, 1.0),
        }
    }

    /// The kernel's settings: mode, offset, matching, then the mask's window count (its windows
    /// in the table, `MaskOp::pack`).
    pub fn params(&self, mask: &MaskOp) -> Vec<f32> {
        vec![if self.fill { 1.0 } else { 0.0 }, self.offset[0], self.offset[1], self.matching, mask.len() as f32]
    }
}

/// How far from (px, py), in direction (dx, dy), the mask ends: doubling the step until outside,
/// then halving the gap six times, plus two pixels; or the frame's edge, if it comes first
/// (`patch_ray` in WGSL).
fn patch_ray(inside: &impl Fn(f32, f32) -> bool, px: f32, py: f32, dx: f32, dy: f32, w: f32, h: f32) -> f32 {
    let reach = |p: f32, d: f32, n: f32| if d > 1e-6 { (n - 0.5 - p) / d } else if d < -1e-6 { (0.5 - p) / d } else { f32::MAX };
    let edge = reach(px, dx, w).min(reach(py, dy, h)).max(0.0);
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    loop {
        if hi >= edge {
            hi = edge;
            if inside(px + edge * dx, py + edge * dy) {
                return edge;
            }
            break;
        }
        if !inside(px + hi * dx, py + hi * dy) {
            break;
        }
        lo = hi;
        hi *= 2.0;
    }
    for _ in 0..6 {
        let mid = (lo + hi) * 0.5;
        if inside(px + mid * dx, py + mid * dy) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (hi + 2.0).min(edge)
}

/// The picture around (x, y), softened: four samples a pixel and a half apart, its outside the
/// mirror image (`patch_soft` in WGSL).
fn patch_soft(f: &Frame, x: f32, y: f32) -> Rgba {
    (f.sample_mirror(x - 0.75, y - 0.75) + f.sample_mirror(x + 0.75, y - 0.75) + f.sample_mirror(x - 0.75, y + 0.75) + f.sample_mirror(x + 0.75, y + 0.75)).scale(0.25)
}

/// The frame with what is inside `mask` covered (`fx_patch`): outside, as it was (the mask then
/// mixes the two, its soft edge included).
pub fn patch(frame: &Frame, mask: &MaskOp, op: PatchOp) -> Frame {
    let (w, h) = frame.size();
    let (wf, hf) = (w as f32, h as f32);
    let pixel = 1.0 / hf;
    let inside = |x: f32, y: f32| mask.weight((x - wf * 0.5) * pixel, (y - hf * 0.5) * pixel, pixel) > OUTSIDE;
    par_frame(w, h, |x, y| {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        if !inside(px, py) {
            return frame.get(x, y);
        }
        let (mut sum, mut total) = (Rgba::TRANSPARENT, 0.0f32);
        for j in 0..PATCH_RAYS {
            let a = (j as f32 + 0.5) * TAU / PATCH_RAYS as f32;
            let (dx, dy) = (a.cos(), a.sin());
            let r = patch_ray(&inside, px, py, dx, dy, wf, hf);
            let (qx, qy) = (px + r * dx, py + r * dy);
            let around = patch_soft(frame, qx, qy);
            let d = if op.fill { around } else { around + patch_soft(frame, qx + op.offset[0], qy + op.offset[1]).scale(-1.0) };
            let k = 1.0 / r.max(0.5);
            sum = sum + d.scale(k);
            total += k;
        }
        let d = sum.scale(1.0 / total);
        if op.fill { d } else { frame.sample_mirror(px + op.offset[0], py + op.offset[1]) + d.scale(op.matching) }
    })
}

impl VideoFx for Patch {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Without a mask, nothing to cover.
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    fn apply_in(&self, frame: &mut Frame, p: &Params, ctx: &FxContext, mask: Option<&MaskOp>) {
        if let Some(mask) = mask {
            *frame = patch(frame, mask, PatchOp::new(p, ctx, frame.height()));
        }
    }
    fn kernel_in(&self, p: &Params, ctx: &FxContext, _w: u32, h: u32, mask: Option<&MaskOp>) -> Option<FxKernel> {
        Some(match mask {
            Some(mask) => FxKernel::Map { entry: "fx_patch", params: PatchOp::new(p, ctx, h).params(mask), table: mask.pack() },
            None => FxKernel::Identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;
    use rveg_core::window::{Window, WindowKind, WindowShape};

    fn gradient(w: u32, h: u32, k: f32) -> Frame {
        Frame::from_fn(w, h, |x, y| {
            let v = (0.2 + 0.5 * x as f32 / w as f32 + 0.1 * y as f32 / h as f32) * k;
            Rgba::rgb(v, v * 0.9, v * 0.8)
        })
    }

    #[test]
    fn the_deflicker_brings_a_frame_back_to_the_brightness_of_those_around() {
        // A time-lapse: one frame a third brighter than the six around it.
        let around: Vec<Frame> = [0.98, 1.02, 1.0, 0.99, 1.01, 1.0].iter().map(|k| gradient(64, 36, *k)).collect();
        let now = gradient(64, 36, 1.33);
        for regions in [false, true] {
            let out = repair(&now, &around, &Repair::Deflicker { strength: 1.0, regions });
            let (got, want) = (out.get(20, 10).luma(), gradient(64, 36, 1.0).get(20, 10).luma());
            assert!((got - want).abs() < 0.01, "{regions}: {got} instead of {want}");
        }
        // A passer-by in one of the others does not move the median.
        let mut odd = around.clone();
        odd[0] = gradient(64, 36, 0.3);
        let out = repair(&gradient(64, 36, 1.0), &odd, &Repair::Deflicker { strength: 1.0, regions: true });
        assert!((out.get(30, 20).luma() - gradient(64, 36, 1.0).get(30, 20).luma()).abs() < 0.01);
        // Half the strength: half the way (in ratio).
        let out = repair(&now, &around, &Repair::Deflicker { strength: 0.5, regions: false });
        let ratio = out.get(20, 10).luma() / now.get(20, 10).luma();
        assert!((ratio - (1.0f32 / 1.33).sqrt()).abs() < 0.01, "{ratio}");
    }

    #[test]
    fn dust_in_one_frame_goes_and_what_moves_stays() {
        let still = gradient(40, 30, 1.0);
        let mut dusty = still.clone();
        for (x, y) in [(10, 10), (11, 10), (10, 11), (11, 11), (30, 20)] {
            dusty.set(x, y, Rgba::rgb(0.02, 0.02, 0.02));
        }
        let r = Repair::Dust { threshold: 0.17, pixels: false, show: false };
        let out = repair(&dusty, &[still.clone(), still.clone()], &r);
        for (x, y) in [(10, 10), (11, 11), (30, 20), (5, 5)] {
            assert!((out.get(x, y).luma() - still.get(x, y).luma()).abs() < 0.01, "({x}, {y})");
        }
        // Something that moves (different before and after) is not dust.
        let before = Frame::from_fn(40, 30, |x, y| if x < 20 { Rgba::BLACK } else { still.get(x, y) });
        let out = repair(&dusty, &[before, still.clone()], &r);
        assert!(out.get(10, 10).luma() < 0.1, "kept: the frames around do not agree");
        // A hot pixel, in every frame: its neighbors' color.
        let mut hot = still.clone();
        hot.set(25, 5, Rgba::WHITE);
        let out = repair(&hot, &[hot.clone(), hot.clone()], &Repair::Dust { threshold: 0.17, pixels: true, show: false });
        assert!((out.get(25, 5).luma() - still.get(25, 5).luma()).abs() < 0.02);
        let shown = repair(&hot, &[hot.clone(), hot.clone()], &Repair::Dust { threshold: 0.17, pixels: true, show: true });
        assert!(shown.get(25, 5).r > 0.9 && shown.get(25, 5).g < 0.1, "shown in red");
    }

    fn noisy(base: &Frame, seed: u32) -> Frame {
        let (w, _) = base.size();
        Frame::from_fn(base.width(), base.height(), |x, y| {
            let n = crate::stylize::hash3(x + y * w, seed, 3) as f32 / u32::MAX as f32 - 0.5;
            let p = base.get(x, y);
            Rgba::rgb(p.r + n * 0.08, p.g + n * 0.08, p.b + n * 0.08)
        })
    }

    fn error(a: &Frame, b: &Frame) -> f32 {
        a.pixels().iter().zip(b.pixels()).map(|(p, q)| (p.r - q.r).abs()).sum::<f32>() / a.pixels().len() as f32
    }

    #[test]
    fn temporal_noise_reduction_averages_what_agrees_and_follows_the_camera() {
        let clean = gradient(96, 64, 1.0);
        let frames: Vec<Frame> = (0..5).map(|k| noisy(&clean, k)).collect();
        for follow in [false, true] {
            let out = repair(&frames[2], &[frames[0].clone(), frames[1].clone(), frames[3].clone(), frames[4].clone()], &Repair::Denoise { sigma: 0.05, follow });
            assert!(error(&out, &clean) < error(&frames[2], &clean) * 0.6, "{follow}: {} vs {}", error(&out, &clean), error(&frames[2], &clean));
        }
        // Something new in this frame only leaves no ghost: a white square stays white.
        let mut now = frames[2].clone();
        for y in 20..40 {
            for x in 30..50 {
                now.set(x, y, Rgba::WHITE);
            }
        }
        let out = repair(&now, &[frames[1].clone(), frames[3].clone()], &Repair::Denoise { sigma: 0.05, follow: false });
        assert!(out.get(40, 30).luma() > 0.97, "{:?}", out.get(40, 30));
    }

    fn mask(kind: WindowKind, x: f32, y: f32, width: f32, height: f32, soft: f32) -> MaskOp {
        let shape = WindowShape { x, y, width, height, soft, ..Window::new(kind).shape.value_at(Time::ZERO) };
        MaskOp::new(&[Window { shape: rveg_core::Envelope::constant(shape), ..Window::new(kind) }], Time::ZERO).unwrap()
    }

    #[test]
    fn a_patch_covers_a_logo_with_matched_colors() {
        // A smooth background, a white logo in the middle.
        let bg = gradient(120, 80, 1.0);
        let mut logo = bg.clone();
        for y in 34..46 {
            for x in 52..68 {
                logo.set(x, y, Rgba::WHITE);
            }
        }
        let m = mask(WindowKind::Rectangle, 0.0, 0.0, 0.3, 0.25, 0.0);
        for fill in [false, true] {
            let out = patch(&logo, &m, PatchOp { fill, offset: [30.0, 0.0], matching: 1.0 });
            // The logo is gone: the background's colors, even though the source (30 px to the
            // right) is brighter.
            for (x, y) in [(60, 40), (53, 35), (66, 45)] {
                assert!((out.get(x, y).r - bg.get(x, y).r).abs() < 0.03, "{fill} ({x}, {y}): {:?} vs {:?}", out.get(x, y), bg.get(x, y));
            }
            assert_eq!(out.get(5, 5), logo.get(5, 5), "outside the mask: as it was");
        }
        // Not matched: the source's own colors, brighter.
        let out = patch(&logo, &m, PatchOp { fill: false, offset: [30.0, 0.0], matching: 0.0 });
        assert!(out.get(60, 40).r > bg.get(60, 40).r + 0.05);
    }

    #[test]
    fn effects_of_repair_read_the_frames_around() {
        let ctx = FxContext::at(Time::from_seconds(1.0));
        let v = rveg_core::ParamValues::new();
        let p = Params::new(Deflicker::INFO.params, &v);
        assert_eq!(Deflicker.temporal(&p, &ctx), Some(Temporal::Repair { frames: vec![-4, -3, -2, -1, 1, 2, 3, 4], repair: Repair::Deflicker { strength: 1.0, regions: true } }));
        let p = Params::new(Dust::INFO.params, &v);
        assert!(matches!(Dust.temporal(&p, &ctx), Some(Temporal::Repair { frames, .. }) if frames == vec![-1, 1]));
        let p = Params::new(TemporalDenoise::INFO.params, &v);
        assert!(matches!(TemporalDenoise.temporal(&p, &ctx), Some(Temporal::Repair { frames, repair: Repair::Denoise { follow: true, .. } }) if frames == vec![-2, -1, 1, 2]));
    }
}
