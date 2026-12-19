//! Video transitions (priority #4).
//!
//! As in Vegas, a transition lives in the **overlap** of two events on the same track: `a` is the
//! outgoing event, `b` the incoming one, `progress` goes from 0 (all `a`) to 1 (all `b`).
//! With no transition chosen, the overlap is a crossfade.
//!
//! Each transition is written twice: here for the processor ([`Transition::apply`]), and in
//! `wgsl/kernels.wgsl` for the graphics card, which receives its settings from
//! [`Transition::kernel_params`]. Everything that depends on the progress only (not on the pixel)
//! is computed here once, for both, so that the two images match.

use std::f32::consts::{PI, TAU};
use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, ParamValue, Params, PluginInfo};

use crate::fx::{FxContext, gaussian_blur};
use crate::{Frame, Rgba};

/// Direction in which the pictures move.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
    UpLeft,
    UpRight,
    DownLeft,
    DownRight,
}

impl Direction {
    /// Offset of a whole screen in this direction, in pixels.
    fn offset(self, w: f32, h: f32) -> (f32, f32) {
        match self {
            Direction::Left => (-w, 0.0),
            Direction::Right => (w, 0.0),
            Direction::Up => (0.0, -h),
            Direction::Down => (0.0, h),
            Direction::UpLeft => (-w, -h),
            Direction::UpRight => (w, -h),
            Direction::DownLeft => (-w, h),
            Direction::DownRight => (w, h),
        }
    }
}

/// Shape of a wipe that opens from the center.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Opening {
    /// Barn doors: a vertical slit that widens to the left and right.
    LeftRight,
    /// Barn doors: a horizontal slit that widens up and down.
    TopBottom,
    Rectangle,
    Diamond,
    Cross,
}

/// Line drawn along the moving edge of a wipe.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Border {
    /// Thickness, fraction of the frame height (0: no border).
    pub width: f32,
    /// Premultiplied.
    pub color: Rgba,
}

impl Border {
    pub const NONE: Border = Border { width: 0.0, color: Rgba::TRANSPARENT };
}

/// Where a transition is centered: offset from the middle of the frame, as fractions of its
/// width and height (`[0.0, 0.0]`: the middle; `[0.5, 0.5]`: the bottom right corner).
pub type Center = [f32; 2];

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Transition {
    /// Crossfade ("Cross Fade", the default for overlaps).
    CrossFade,
    /// Fade through a color (fade to black, white flash…).
    DipToColor { color: Rgba },
    /// Linear wipe; `angle` in degrees (0 = left to right), `feather` as a fraction of the screen.
    LinearWipe { angle: f32, feather: f32, border: Border },
    /// Circular iris opening from `center`.
    Iris { feather: f32, center: Center, border: Border },
    /// Clock wipe around `center`, clockwise from twelve o'clock; `feather` as a fraction of a turn.
    ClockWipe { feather: f32, center: Center, border: Border },
    /// `b` pushes `a` off the screen in the given direction.
    Push { direction: Direction },
    /// Zoom in on `a`, then `b` arrives zooming out, with radial blur (widely used in editing).
    Zoom { amount: f32, blur_samples: u32, center: Center },
    /// Both images added: the middle of the transition is brighter.
    AdditiveDissolve,
    /// `a` blurs, `b` arrives blurred and sharpens; `amount`: blur at the middle, fraction of the
    /// height (Gaussian σ).
    BlurDissolve { amount: f32 },
    /// `b` appears cell by cell, in random order; `grain`: cell size, fraction of the height
    /// (0: one pixel).
    NoiseDissolve { grain: f32, feather: f32 },
    /// Overexposure that peaks at the cut, tinted by `color` (premultiplied).
    Flash { strength: f32, color: Rgba },
    /// `b` opens from `center` with the given shape.
    CenterWipe { opening: Opening, feather: f32, center: Center, border: Border },
    /// Venetian blinds: `count` slats turn at the same time.
    Blinds { vertical: bool, count: u32, feather: f32, border: Border },
    /// Squares of a checkerboard wipe one after the other: the black ones, then the white ones.
    Checkerboard { columns: u32, feather: f32, border: Border },
    /// The dark areas of `a` go first (or the bright ones).
    LumaWipe { bright_first: bool, feather: f32 },
    /// `b` slides over `a`, or `a` slides away and uncovers `b`.
    Slide { direction: Direction, uncover: bool },
    /// Very fast push with motion blur.
    WhipPan { direction: Direction, blur: f32, samples: u32 },
    /// `a` turns and zooms around `center`, `b` arrives turning; `turns` can be negative
    /// (counterclockwise).
    Spin { turns: f32, zoom: f32, samples: u32, center: Center },
    /// Digital glitch around the cut: shifted bands, split colors.
    Glitch { strength: f32 },
    /// Blocks grow up to the middle, then shrink on `b`; `size`: largest block, fraction of the height.
    Pixelate { size: f32 },
    /// Ripples from `center` during the crossfade.
    Ripple { amount: f32, waves: f32, center: Center },
}

impl Transition {
    /// Blends `a` and `b` (same size) at progress `progress ∈ [0, 1]`.
    pub fn apply(&self, a: &Frame, b: &Frame, progress: f32) -> Frame {
        assert_eq!(a.size(), b.size(), "both frames of a transition have the project size");
        let p = progress.clamp(0.0, 1.0);
        let (w, h) = a.size();
        let (wf, hf) = (w as f32, h as f32);
        match *self {
            Transition::CrossFade => a.lerp(b, p),
            Transition::DipToColor { color } => {
                if p < 0.5 {
                    a.lerp(&Frame::filled(w, h, color), p * 2.0)
                } else {
                    Frame::filled(w, h, color).lerp(b, p * 2.0 - 1.0)
                }
            }
            Transition::LinearWipe { angle, feather, border } => {
                let (sin, cos) = angle.to_radians().sin_cos();
                // Coordinates normalized by the height for a visually correct angle.
                let aspect = wf / hf;
                let reach = 0.5 * (cos.abs() * aspect + sin.abs());
                let f = feather.max(1e-4);
                let bw = border.width;
                let edge = -reach - (f + bw) / 2.0 + p * (2.0 * reach + f + bw);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let (u, v) = ((x / wf - 0.5) * aspect, y / hf - 0.5);
                    (edge - (u * cos + v * sin), bw)
                })
            }
            Transition::Iris { feather, center, border } => {
                let f = feather.max(1e-4);
                let g = iris_geometry(center, border.width, wf, hf);
                let radius = edge_at(p, f, g.bw);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let r = ((x - g.cx).powi(2) + (y - g.cy).powi(2)).sqrt() / g.reach;
                    (radius - r, g.bw)
                })
            }
            Transition::ClockWipe { feather, center, border } => {
                let f = feather.max(1e-4);
                let (cx, cy) = center_px(center, wf, hf);
                let (full, px) = clock_border(border.width, hf);
                let sweep = edge_at(p, f, full);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let turn = ((x - cx).atan2(cy - y) / TAU).rem_euclid(1.0);
                    let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                    (sweep - turn, (px / (TAU * r.max(1e-3))).min(full))
                })
            }
            Transition::Push { direction } => {
                let (dx, dy) = direction.offset(wf, hf);
                let e = smooth(p);
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let ca = a.sample(px - dx * e, py - dy * e);
                    let cb = b.sample(px - dx * (e - 1.0), py - dy * (e - 1.0));
                    cb.over(ca)
                })
            }
            Transition::Zoom { amount, blur_samples, center } => {
                let za = 1.0 + amount * smooth(p);
                let zb = 1.0 + amount * (1.0 - smooth(p));
                let mix = ((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0);
                let blur = 0.25 * amount * (p * PI).sin();
                let n = blur_samples.max(1);
                let (cx, cy) = center_px(center, wf, hf);
                let radial = |src: &Frame, zoom: f32, x: f32, y: f32| {
                    let mut acc = Rgba::TRANSPARENT;
                    for k in 0..n {
                        let z = zoom * (1.0 + blur * k as f32 / n as f32);
                        acc = acc + src.sample(cx + (x - cx) / z, cy + (y - cy) / z);
                    }
                    acc.scale(1.0 / n as f32)
                };
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    match mix {
                        m if m <= 0.0 => radial(a, za, px, py),
                        m if m >= 1.0 => radial(b, zb, px, py),
                        m => radial(a, za, px, py).lerp(radial(b, zb, px, py), m),
                    }
                })
            }
            Transition::AdditiveDissolve => {
                let (ka, kb) = additive_weights(p);
                Frame::from_fn(w, h, |x, y| {
                    let c = a.get(x, y).scale(ka) + b.get(x, y).scale(kb);
                    Rgba { a: c.a.min(1.0), ..c }
                })
            }
            Transition::BlurDissolve { .. } => {
                let (sigma, mix) = self.blur_stage(p, h).expect("blur dissolve");
                let blurred = |f: &Frame| if sigma >= MIN_SIGMA { gaussian_blur(f, sigma) } else { f.clone() };
                match mix {
                    m if m <= 0.0 => blurred(a),
                    m if m >= 1.0 => blurred(b),
                    m => blurred(a).lerp(&blurred(b), m),
                }
            }
            Transition::NoiseDissolve { grain, feather } => {
                let cell = grain_cell(grain, hf);
                let f = feather.max(1e-4);
                mask_mix(a, b, |x, y| {
                    let t = (cell_noise(x as u32 / cell, y as u32 / cell, 0) >> 8) as f32 / 16_777_216.0;
                    (p * (1.0 + f) - t) / f
                })
            }
            Transition::Flash { strength, color } => {
                let (boost, m) = flash_stage(strength, p);
                Frame::from_fn(w, h, |x, y| {
                    let c = a.get(x, y).lerp(b.get(x, y), m);
                    let lift = boost * c.a;
                    Rgba { r: c.r * (1.0 + boost) + lift * color.r, g: c.g * (1.0 + boost) + lift * color.g, b: c.b * (1.0 + boost) + lift * color.b, a: c.a }
                })
            }
            Transition::CenterWipe { opening, feather, center, border } => {
                let f = feather.max(1e-4);
                let g = opening_geometry(opening, center, border.width, wf, hf);
                let edge = edge_at(p, f, g.full);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let (d, bw) = g.distance(opening, x, y);
                    (edge - d, bw)
                })
            }
            Transition::Blinds { vertical, count, feather, border } => {
                let f = feather.max(1e-4);
                let count = count.max(1);
                let size = if vertical { w } else { h };
                let bw = blinds_border(border.width, count, size, hf);
                let edge = edge_at(p, f, bw);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let c = if vertical { x as u32 } else { y as u32 };
                    let phase = (((2 * c + 1) * count) % (2 * size)) as f32 / (2 * size) as f32;
                    (edge - phase, bw)
                })
            }
            Transition::Checkerboard { columns, feather, border } => {
                let cell = checker_cell(columns, wf);
                let f = feather.max(1e-4);
                let bw = (border.width * hf / cell as f32).min(0.5);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let (ix, iy) = (x as u32, y as u32);
                    let parity = ((ix / cell + iy / cell) & 1) as f32;
                    let lp = (p * 2.0 - parity).clamp(0.0, 1.0);
                    let u = ((ix % cell) as f32 + 0.5) / cell as f32;
                    (edge_at(lp, f, bw) - u, bw)
                })
            }
            Transition::LumaWipe { bright_first, feather } => {
                let f = feather.max(1e-4);
                mask_mix(a, b, |x, y| {
                    let s = a.get(x as u32, y as u32).straight();
                    let l = (0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2]).clamp(0.0, 1.0);
                    let t = if bright_first { 1.0 - l } else { l };
                    (p * (1.0 + f) - t) / f
                })
            }
            Transition::Slide { direction, uncover } => {
                let (dx, dy) = direction.offset(wf, hf);
                let e = smooth(p);
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    if uncover {
                        a.sample(px - dx * e, py - dy * e).over(b.get(x, y))
                    } else {
                        b.sample(px - dx * (e - 1.0), py - dy * (e - 1.0)).over(a.get(x, y))
                    }
                })
            }
            Transition::WhipPan { direction, blur, samples } => {
                let (dx, dy) = direction.offset(wf, hf);
                let steps = whip_steps(blur, samples, p);
                let n = steps.len() as f32;
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let mut acc = Rgba::TRANSPARENT;
                    for &e in &steps {
                        let ca = a.sample(px - dx * e, py - dy * e);
                        acc = acc + b.sample(px - dx * (e - 1.0), py - dy * (e - 1.0)).over(ca);
                    }
                    acc.scale(1.0 / n)
                })
            }
            Transition::Spin { turns, zoom, samples, center } => {
                let (scale, m, rot_a, rot_b) = spin_stage(turns, zoom, samples, p);
                let (cx, cy) = center_px(center, wf, hf);
                let n = rot_a.len() as f32;
                let turn = |src: &Frame, rot: &[(f32, f32)], u: f32, v: f32| {
                    let mut acc = Rgba::TRANSPARENT;
                    for &(c, s) in rot {
                        acc = acc + src.sample(cx + u * c + v * s, cy - u * s + v * c);
                    }
                    acc.scale(1.0 / n)
                };
                Frame::from_fn(w, h, |x, y| {
                    let (u, v) = ((x as f32 + 0.5 - cx) / scale, (y as f32 + 0.5 - cy) / scale);
                    let ca = if m < 1.0 { turn(a, &rot_a, u, v) } else { Rgba::TRANSPARENT };
                    let cb = if m > 0.0 { turn(b, &rot_b, u, v) } else { Rgba::TRANSPARENT };
                    ca.lerp(cb, m)
                })
            }
            Transition::Glitch { strength } => {
                let g = glitch_stage(strength, p, h);
                let split = g.split * wf;
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (shift, from_b) = g.band(y, wf);
                    let src = if from_b { b } else { a };
                    let xs = px + shift;
                    let c = src.sample(xs, py);
                    Rgba { r: src.sample(xs + split, py).r, g: c.g, b: src.sample(xs - split, py).b, a: c.a }
                })
            }
            Transition::Pixelate { size } => {
                let (block, m) = pixelate_stage(size, p, h);
                let average = |src: &Frame, bx: u32, by: u32| {
                    let mut acc = Rgba::TRANSPARENT;
                    for j in 0..4 {
                        for k in 0..4 {
                            let sx = bx + ((2 * k + 1) * block) / 8;
                            let sy = by + ((2 * j + 1) * block) / 8;
                            acc = acc + src.get_clamped(sx as i64, sy as i64);
                        }
                    }
                    acc.scale(0.0625)
                };
                // One average per block, then copied to its pixels.
                let cols = w.div_ceil(block);
                let mut blocks = Vec::with_capacity((cols * h.div_ceil(block)) as usize);
                for by in (0..h).step_by(block as usize) {
                    for bx in (0..w).step_by(block as usize) {
                        let ca = if m < 1.0 { average(a, bx, by) } else { Rgba::TRANSPARENT };
                        let cb = if m > 0.0 { average(b, bx, by) } else { Rgba::TRANSPARENT };
                        blocks.push(ca.lerp(cb, m));
                    }
                }
                Frame::from_fn(w, h, |x, y| blocks[((y / block) * cols + x / block) as usize])
            }
            Transition::Ripple { amount, waves, center } => {
                let (amp, phase, m) = ripple_stage(amount, p, hf);
                let (cx, cy) = center_px(center, wf, hf);
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (u, v) = (px - cx, py - cy);
                    let d = (u * u + v * v).sqrt();
                    let (sx, sy) = if d > 1e-3 {
                        let o = amp * (d / hf * waves * TAU - phase).sin() / d;
                        (px + u * o, py + v * o)
                    } else {
                        (px, py)
                    };
                    a.sample(sx, sy).lerp(b.sample(sx, sy), m)
                })
            }
        }
    }

    /// Blur dissolve only: (σ in pixels for a frame of height `h`, then how much of `b`). Both
    /// images are blurred before being mixed: the graphics card does it in separate passes.
    pub fn blur_stage(&self, progress: f32, h: u32) -> Option<(f32, f32)> {
        let Transition::BlurDissolve { amount } = *self else { return None };
        let p = progress.clamp(0.0, 1.0);
        let sigma = amount * h as f32 * (p * PI).sin().max(0.0);
        Some((if sigma >= MIN_SIGMA { sigma } else { 0.0 }, smooth(((p - 0.25) * 2.0).clamp(0.0, 1.0))))
    }

    /// Settings of the GPU `transition` pass for a `w × h` frame: the values that follow `K` in
    /// `kernels.wgsl` (kind, progress, then the kind's own), and the table `T`.
    pub fn kernel_params(&self, progress: f32, w: u32, h: u32) -> (Vec<f32>, Vec<f32>) {
        let p = progress.clamp(0.0, 1.0);
        let (wf, hf) = (w as f32, h as f32);
        let flag = |b: bool| if b { 1.0 } else { 0.0 };
        let params = match *self {
            Transition::CrossFade => vec![0.0, progress],
            Transition::DipToColor { color } => vec![1.0, progress, color.r, color.g, color.b, color.a],
            Transition::LinearWipe { angle, feather, border } => {
                let (sin, cos) = angle.to_radians().sin_cos();
                with_color(vec![2.0, progress, sin, cos, feather, border.width], border.color)
            }
            Transition::Iris { feather, center, border } => {
                let g = iris_geometry(center, border.width, wf, hf);
                with_color(vec![3.0, progress, feather, g.cx, g.cy, g.reach, g.bw], border.color)
            }
            Transition::ClockWipe { feather, center, border } => {
                let (cx, cy) = center_px(center, wf, hf);
                let (full, px) = clock_border(border.width, hf);
                with_color(vec![4.0, progress, feather, cx, cy, full, px], border.color)
            }
            Transition::Push { direction } => {
                let (dx, dy) = direction.offset(wf, hf);
                vec![5.0, progress, dx, dy]
            }
            Transition::Zoom { amount, blur_samples, center } => {
                let (cx, cy) = center_px(center, wf, hf);
                vec![6.0, progress, amount, blur_samples as f32, cx, cy]
            }
            Transition::AdditiveDissolve => vec![7.0, progress],
            // The blur comes first (see `blur_stage`), then a crossfade.
            Transition::BlurDissolve { .. } => vec![0.0, self.blur_stage(p, h).map_or(p, |s| s.1)],
            Transition::NoiseDissolve { grain, feather } => vec![9.0, progress, grain_cell(grain, hf) as f32, feather],
            Transition::Flash { strength, color } => {
                let (boost, m) = flash_stage(strength, p);
                vec![10.0, progress, boost, m, color.r, color.g, color.b]
            }
            Transition::CenterWipe { opening, feather, center, border } => {
                let code = match opening {
                    Opening::LeftRight => 0.0,
                    Opening::TopBottom => 1.0,
                    Opening::Rectangle => 2.0,
                    Opening::Diamond => 3.0,
                    Opening::Cross => 4.0,
                };
                let g = opening_geometry(opening, center, border.width, wf, hf);
                with_color(vec![11.0, progress, code, feather, g.cx, g.cy, g.rx, g.ry, g.bu, g.bv, g.bd, g.full], border.color)
            }
            Transition::Blinds { vertical, count, feather, border } => {
                let count = count.max(1);
                let bw = blinds_border(border.width, count, if vertical { w } else { h }, hf);
                with_color(vec![13.0, progress, flag(vertical), count as f32, feather, bw], border.color)
            }
            Transition::Checkerboard { columns, feather, border } => {
                let cell = checker_cell(columns, wf);
                with_color(vec![14.0, progress, cell as f32, feather, (border.width * hf / cell as f32).min(0.5)], border.color)
            }
            Transition::LumaWipe { bright_first, feather } => vec![15.0, progress, flag(bright_first), feather],
            Transition::Slide { direction, uncover } => {
                let (dx, dy) = direction.offset(wf, hf);
                vec![16.0, progress, dx, dy, flag(uncover)]
            }
            Transition::WhipPan { direction, blur, samples } => {
                let (dx, dy) = direction.offset(wf, hf);
                let steps = whip_steps(blur, samples, p);
                let n = steps.len() as f32;
                return (vec![17.0, progress, dx, dy, n], steps);
            }
            Transition::Spin { turns, zoom, samples, center } => {
                let (scale, m, rot_a, rot_b) = spin_stage(turns, zoom, samples, p);
                let (cx, cy) = center_px(center, wf, hf);
                let table = rot_a.iter().chain(&rot_b).flat_map(|&(c, s)| [c, s]).collect();
                return (vec![18.0, progress, scale, m, rot_a.len() as f32, cx, cy], table);
            }
            Transition::Glitch { strength } => {
                let g = glitch_stage(strength, p, h);
                vec![19.0, progress, g.g, g.step as f32, g.band as f32, g.split * wf, flag(g.use_b)]
            }
            Transition::Pixelate { size } => {
                let (block, m) = pixelate_stage(size, p, h);
                vec![20.0, progress, block as f32, m]
            }
            Transition::Ripple { amount, waves, center } => {
                let (amp, phase, m) = ripple_stage(amount, p, hf);
                let (cx, cy) = center_px(center, wf, hf);
                vec![21.0, progress, amp, phase, waves, m, cx, cy]
            }
        };
        (params, Vec::new())
    }
}

/// Below this σ (pixels), a blur changes nothing visible: it is skipped.
const MIN_SIGMA: f32 = 0.15;

fn smooth(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

/// Kernel settings followed by a (premultiplied) border color.
fn with_color(mut params: Vec<f32>, c: Rgba) -> Vec<f32> {
    params.extend([c.r, c.g, c.b, c.a]);
    params
}

/// Position of the edge of a wipe at progress `p`, when it crosses a distance of 1: it starts
/// and ends far enough for its feather `f` and its border `bw` to be off the picture.
fn edge_at(p: f32, f: f32, bw: f32) -> f32 {
    -(f + bw) / 2.0 + p * (1.0 + f + bw)
}

/// Center of a transition, in pixels.
fn center_px(center: Center, wf: f32, hf: f32) -> (f32, f32) {
    (wf * (0.5 + center[0]), hf * (0.5 + center[1]))
}

/// Iris: its center and the distance to the farthest corner (pixels), and the border in
/// fractions of that distance.
struct IrisGeometry {
    cx: f32,
    cy: f32,
    reach: f32,
    bw: f32,
}

fn iris_geometry(center: Center, border: f32, wf: f32, hf: f32) -> IrisGeometry {
    let (cx, cy) = center_px(center, wf, hf);
    let reach = (cx.max(wf - cx).powi(2) + cy.max(hf - cy).powi(2)).sqrt();
    IrisGeometry { cx, cy, reach, bw: border * hf / reach }
}

/// Clock wipe border: (thickness in turns where it is complete, in pixels). Closer to the
/// center than 15 % of the height, it narrows to a point.
fn clock_border(border: f32, hf: f32) -> (f32, f32) {
    ((border / (TAU * 0.15)).min(0.25), border * hf)
}

/// Blinds border, in fractions of a slat.
fn blinds_border(border: f32, count: u32, size: u32, hf: f32) -> f32 {
    (border * hf * count as f32 / size as f32).min(0.5)
}

/// Opening from a center: the distances to the farthest edge of the frame on each side
/// (pixels), the border measured along each axis (`bu`, `bv`) and along the diagonal of a
/// diamond (`bd`), and the largest of those this shape uses.
struct OpeningGeometry {
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    bu: f32,
    bv: f32,
    bd: f32,
    full: f32,
}

fn opening_geometry(opening: Opening, center: Center, border: f32, wf: f32, hf: f32) -> OpeningGeometry {
    let (cx, cy) = center_px(center, wf, hf);
    let (rx, ry) = (cx.max(wf - cx), cy.max(hf - cy));
    let px = border * hf;
    let (bu, bv) = (px / rx, px / ry);
    let bd = px * 0.5 * (1.0 / (rx * rx) + 1.0 / (ry * ry)).sqrt();
    let full = match opening {
        Opening::LeftRight => bu,
        Opening::TopBottom => bv,
        Opening::Rectangle | Opening::Cross => bu.max(bv),
        Opening::Diamond => bd,
    };
    OpeningGeometry { cx, cy, rx, ry, bu, bv, bd, full }
}

impl OpeningGeometry {
    /// Distance of pixel `(x, y)` from the center, from 0 to 1 at the farthest edge, and the
    /// thickness of the border there in the same unit.
    fn distance(&self, opening: Opening, x: f32, y: f32) -> (f32, f32) {
        let u = (x - self.cx).abs() / self.rx;
        let v = (y - self.cy).abs() / self.ry;
        match opening {
            Opening::LeftRight => (u, self.bu),
            Opening::TopBottom => (v, self.bv),
            Opening::Rectangle if u >= v => (u, self.bu),
            Opening::Rectangle => (v, self.bv),
            Opening::Diamond => ((u + v) / 2.0, self.bd),
            Opening::Cross if u <= v => (u, self.bu),
            Opening::Cross => (v, self.bv),
        }
    }
}

/// 32-bit integer hash (identical on the graphics card: `hash_u32`).
fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// Random number of the cell `(cx, cy)` (`cell_noise` in WGSL).
fn cell_noise(cx: u32, cy: u32, salt: u32) -> u32 {
    hash_u32(cx ^ hash_u32(cy ^ salt))
}

/// Weights of `a` and `b` in an additive dissolve.
fn additive_weights(p: f32) -> (f32, f32) {
    ((2.0 * (1.0 - p)).min(1.0), (2.0 * p).min(1.0))
}

/// Side of a noise cell, in whole pixels.
fn grain_cell(grain: f32, hf: f32) -> u32 {
    (grain * hf).round().max(1.0) as u32
}

/// Side of a checkerboard square, in whole pixels.
fn checker_cell(columns: u32, wf: f32) -> u32 {
    (wf / columns.max(1) as f32).round().max(1.0) as u32
}

/// Flash: (exposure boost, how much of `b`).
fn flash_stage(strength: f32, p: f32) -> (f32, f32) {
    let peak = 1.0 - (2.0 * p - 1.0).abs();
    (strength * peak * peak, smooth(((p - 0.5) * 6.0 + 0.5).clamp(0.0, 1.0)))
}

/// Whip pan: the push positions averaged for one frame (motion blur).
fn whip_steps(blur: f32, samples: u32, p: f32) -> Vec<f32> {
    let e = smooth(smooth(p));
    let s = (p * PI).sin().max(0.0);
    let span = blur * 0.35 * s * s;
    let n = samples.clamp(1, 64);
    (0..n).map(|k| e + span * ((k as f32 + 0.5) / n as f32 - 0.5)).collect()
}

/// Spin: (zoom, how much of `b`, rotations (cos, sin) averaged for `a`, then for `b`).
#[allow(clippy::type_complexity)]
fn spin_stage(turns: f32, zoom: f32, samples: u32, p: f32) -> (f32, f32, Vec<(f32, f32)>, Vec<(f32, f32)>) {
    let s = (p * PI).sin().max(0.0);
    let angle = turns * TAU * smooth(p);
    let spread = turns * TAU * 0.15 * s;
    let n = samples.clamp(1, 64);
    let rotations = |base: f32| -> Vec<(f32, f32)> {
        (0..n)
            .map(|k| {
                let (sin, cos) = (base + spread * ((k as f32 + 0.5) / n as f32 - 0.5)).sin_cos();
                (cos, sin)
            })
            .collect()
    };
    (1.0 + zoom * s, ((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0), rotations(angle), rotations(angle - turns * TAU))
}

/// Settings of a glitch at one instant.
struct GlitchStage {
    /// Strength now (0 at both ends, highest at the cut).
    g: f32,
    /// Changes 20 times during the transition: the bands jump.
    step: u32,
    /// Height of a band, in pixels.
    band: u32,
    /// Color split, fraction of the width.
    split: f32,
    use_b: bool,
}

impl GlitchStage {
    /// Shift (pixels) of the band of row `y`, and whether it shows `b`.
    fn band(&self, y: u32, wf: f32) -> (f32, bool) {
        let h = cell_noise(y / self.band, self.step, 0x5bd1_e995);
        let shift = if ((h & 255) as f32) < self.g * 180.0 { (((h >> 8) & 1023) as f32 / 1023.0 - 0.5) * self.g * 0.25 * wf } else { 0.0 };
        let swap = (((h >> 20) & 255) as f32) < self.g * 60.0;
        (shift, self.use_b != swap)
    }
}

fn glitch_stage(strength: f32, p: f32, h: u32) -> GlitchStage {
    let g = strength * (1.0 - (2.0 * p - 1.0).abs());
    GlitchStage { g, step: (p * 20.0).floor() as u32, band: (h as f32 / 18.0).round().max(2.0) as u32, split: g * 0.012, use_b: p >= 0.5 }
}

/// Pixelate: (block side in pixels, how much of `b`).
fn pixelate_stage(size: f32, p: f32, h: u32) -> (u32, f32) {
    let block = (size * h as f32 * (p * PI).sin().max(0.0)).round().max(1.0) as u32;
    (block, smooth(((p - 0.5) * 3.0 + 0.5).clamp(0.0, 1.0)))
}

/// Ripple: (amplitude in pixels, phase, how much of `b`).
fn ripple_stage(amount: f32, p: f32, hf: f32) -> (f32, f32, f32) {
    (amount * 0.04 * hf * (p * PI).sin().max(0.0), p * TAU * 2.0, smooth(p))
}

/// Transition as a plug-in (id + declared parameters).
pub trait TransitionFx: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    fn apply(&self, a: &Frame, b: &Frame, progress: f32, p: &Params, ctx: &FxContext) -> Frame;
    /// The equivalent built-in transition that the GPU engine can render (None: CPU).
    fn builtin(&self, _p: &Params, _ctx: &FxContext) -> Option<Transition> {
        None
    }
    /// Played backward (an iris that closes, a zoom that pulls back…): [`TransitionFx::apply`]
    /// swaps the two images and runs the progress from 1 to 0; the GPU engine does the same
    /// with the built-in transition.
    fn reversed(&self, _p: &Params) -> bool {
        false
    }
}

/// Built-in plug-in: builds the [`Transition`] from the parameters.
#[derive(Debug)]
pub struct BuiltinTransition {
    info: &'static PluginInfo,
    build: fn(&Params, &FxContext) -> Transition,
}

impl TransitionFx for BuiltinTransition {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }
    fn apply(&self, a: &Frame, b: &Frame, progress: f32, p: &Params, ctx: &FxContext) -> Frame {
        let t = (self.build)(p, ctx);
        if self.reversed(p) { t.apply(b, a, 1.0 - progress) } else { t.apply(a, b, progress) }
    }
    fn builtin(&self, p: &Params, ctx: &FxContext) -> Option<Transition> {
        Some((self.build)(p, ctx))
    }
    fn reversed(&self, p: &Params) -> bool {
        self.info.params.iter().any(|s| s.id == REVERSE.id) && p.toggle(REVERSE.id)
    }
}

/// Id of the default transition of an overlap.
pub const CROSSFADE_ID: &str = "rveg.crossfade";

const DISSOLVE: &str = n_("Dissolve");
const WIPE: &str = n_("Wipe");
const MOTION: &str = n_("Motion");
const STYLIZED: &str = n_("Stylize");

const fn feather(default: f32) -> ParamSpec {
    ParamSpec::float("feather", n_("Feather"), "", 0.0, 1.0, default)
}

/// Settings shared by several transitions.
const CENTER_X: ParamSpec = ParamSpec::float("center_x", n_("Center X"), "%", -50.0, 50.0, 0.0);
const CENTER_Y: ParamSpec = ParamSpec::float("center_y", n_("Center Y"), "%", -50.0, 50.0, 0.0);
const BORDER: ParamSpec = ParamSpec::float("border", n_("Border"), "%", 0.0, 5.0, 0.0);
const BORDER_COLOR: ParamSpec = ParamSpec::color("border_color", n_("Border color"), [1.0, 1.0, 1.0, 1.0]);
const REVERSE: ParamSpec = ParamSpec::toggle("reverse", n_("Reverse"), false);

static CROSSFADE: PluginInfo = PluginInfo { id: CROSSFADE_ID, name: n_("Crossfade"), category: DISSOLVE, params: &[] };
static DIP: PluginInfo = PluginInfo {
    id: "rveg.dip_to_color",
    name: n_("Dip to color"),
    category: DISSOLVE,
    params: &[ParamSpec::color("color", n_("Color"), [0.0, 0.0, 0.0, 1.0])],
};
static ADDITIVE: PluginInfo = PluginInfo { id: "rveg.additive_dissolve", name: n_("Additive dissolve"), category: DISSOLVE, params: &[] };
static BLUR_DISSOLVE: PluginInfo = PluginInfo {
    id: "rveg.blur_dissolve",
    name: n_("Blur dissolve"),
    category: DISSOLVE,
    params: &[ParamSpec::float("amount", n_("Blur"), "%", 0.0, 10.0, 2.5)],
};
static NOISE: PluginInfo = PluginInfo {
    id: "rveg.noise_dissolve",
    name: n_("Noise dissolve"),
    category: DISSOLVE,
    params: &[ParamSpec::float("grain", n_("Grain size"), "%", 0.0, 10.0, 1.0), feather(0.2)],
};
static FLASH: PluginInfo = PluginInfo {
    id: "rveg.flash",
    name: n_("Flash"),
    category: DISSOLVE,
    params: &[ParamSpec::float("strength", n_("Strength"), "", 0.0, 4.0, 1.5), ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0])],
};
static LINEAR_WIPE: PluginInfo = PluginInfo {
    id: "rveg.linear_wipe",
    name: n_("Linear wipe"),
    category: WIPE,
    params: &[ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 0.0), feather(0.1), BORDER, BORDER_COLOR],
};
static IRIS: PluginInfo = PluginInfo {
    id: "rveg.iris",
    name: n_("Iris"),
    category: WIPE,
    params: &[feather(0.05), CENTER_X, CENTER_Y, BORDER, BORDER_COLOR, REVERSE],
};
static CLOCK: PluginInfo = PluginInfo {
    id: "rveg.clock_wipe",
    name: n_("Clock wipe"),
    category: WIPE,
    params: &[ParamSpec::float("feather", n_("Feather"), "", 0.0, 0.5, 0.02), CENTER_X, CENTER_Y, BORDER, BORDER_COLOR, REVERSE],
};
const OPENINGS: &[&str] = &[n_("Left and right"), n_("Top and bottom")];
static BARN_DOORS: PluginInfo = PluginInfo {
    id: "rveg.barn_doors",
    name: n_("Barn doors"),
    category: WIPE,
    params: &[ParamSpec::choice("opening", n_("Opening"), OPENINGS, 0), feather(0.05), BORDER, BORDER_COLOR, REVERSE],
};
const SHAPES: &[&str] = &[n_("Rectangle"), n_("Diamond"), n_("Cross")];
static SHAPE_IRIS: PluginInfo = PluginInfo {
    id: "rveg.shape_iris",
    name: n_("Shape iris"),
    category: WIPE,
    params: &[ParamSpec::choice("shape", n_("Shape"), SHAPES, 0), feather(0.05), CENTER_X, CENTER_Y, BORDER, BORDER_COLOR, REVERSE],
};
const ORIENTATIONS: &[&str] = &[n_("Horizontal"), n_("Vertical")];
static BLINDS: PluginInfo = PluginInfo {
    id: "rveg.blinds",
    name: n_("Blinds"),
    category: WIPE,
    params: &[
        ParamSpec::choice("orientation", n_("Orientation"), ORIENTATIONS, 0),
        ParamSpec::count("count", n_("Slats"), 2.0, 40.0, 10.0),
        feather(0.1),
        BORDER,
        BORDER_COLOR,
        REVERSE,
    ],
};
static CHECKER: PluginInfo = PluginInfo {
    id: "rveg.checkerboard",
    name: n_("Checkerboard"),
    category: WIPE,
    params: &[ParamSpec::count("columns", n_("Columns"), 2.0, 32.0, 8.0), feather(0.1), BORDER, BORDER_COLOR, REVERSE],
};
const ORDERS: &[&str] = &[n_("Dark areas first"), n_("Bright areas first")];
static LUMA: PluginInfo = PluginInfo {
    id: "rveg.luma_wipe",
    name: n_("Luma wipe"),
    category: WIPE,
    params: &[ParamSpec::choice("order", n_("Order"), ORDERS, 0), feather(0.2)],
};
const DIRECTIONS: &[&str] = &[n_("To the left"), n_("To the right"), n_("Upward"), n_("Downward")];
/// A slide can also go diagonally: the moving picture covers the other one, there is no hole
/// (a diagonal push would leave two corners empty).
const SLIDE_DIRECTIONS: &[&str] = &[
    n_("To the left"),
    n_("To the right"),
    n_("Upward"),
    n_("Downward"),
    n_("Up and to the left"),
    n_("Up and to the right"),
    n_("Down and to the left"),
    n_("Down and to the right"),
];
static PUSH: PluginInfo = PluginInfo {
    id: "rveg.push",
    name: n_("Push"),
    category: MOTION,
    params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0)],
};
const SLIDES: &[&str] = &[n_("The new clip slides in"), n_("The old clip slides out")];
static SLIDE: PluginInfo = PluginInfo {
    id: "rveg.slide",
    name: n_("Slide"),
    category: MOTION,
    params: &[ParamSpec::choice("direction", n_("Direction"), SLIDE_DIRECTIONS, 0), ParamSpec::choice("motion", n_("Motion"), SLIDES, 0)],
};
static WHIP: PluginInfo = PluginInfo {
    id: "rveg.whip_pan",
    name: n_("Whip pan"),
    category: MOTION,
    params: &[
        ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0),
        ParamSpec::float("blur", n_("Motion blur"), "", 0.0, 1.0, 0.6),
        ParamSpec::count("blur_samples", n_("Blur quality"), 1.0, 32.0, 12.0),
    ],
};
static ZOOM: PluginInfo = PluginInfo {
    id: "rveg.zoom",
    name: n_("Zoom"),
    category: MOTION,
    params: &[
        ParamSpec::float("amount", n_("Intensity"), "", 0.0, 4.0, 1.4),
        ParamSpec::count("blur_samples", n_("Blur quality"), 1.0, 32.0, 10.0),
        CENTER_X,
        CENTER_Y,
        REVERSE,
    ],
};
static SPIN: PluginInfo = PluginInfo {
    id: "rveg.spin",
    name: n_("Spin"),
    category: MOTION,
    params: &[
        ParamSpec::float("turns", n_("Turns"), "", -3.0, 3.0, 1.0),
        ParamSpec::float("zoom", n_("Zoom"), "", 0.0, 3.0, 1.0),
        ParamSpec::count("blur_samples", n_("Blur quality"), 1.0, 32.0, 8.0),
        CENTER_X,
        CENTER_Y,
    ],
};
static GLITCH: PluginInfo = PluginInfo {
    id: "rveg.glitch",
    name: n_("Glitch"),
    category: STYLIZED,
    params: &[ParamSpec::float("strength", n_("Strength"), "", 0.0, 1.0, 0.7)],
};
static PIXELATE: PluginInfo = PluginInfo {
    // "rveg.pixelate" is the video effect.
    id: "rveg.mosaic",
    name: n_("Pixelate"),
    category: STYLIZED,
    params: &[ParamSpec::float("size", n_("Block size"), "%", 0.0, 20.0, 6.0)],
};
static RIPPLE: PluginInfo = PluginInfo {
    id: "rveg.ripple",
    name: n_("Ripple dissolve"),
    category: STYLIZED,
    params: &[ParamSpec::float("amount", n_("Intensity"), "", 0.0, 1.0, 0.5), ParamSpec::float("waves", n_("Waves"), "", 1.0, 20.0, 6.0), CENTER_X, CENTER_Y],
};

fn direction(p: &Params) -> Direction {
    use Direction::*;
    [Left, Right, Up, Down, UpLeft, UpRight, DownLeft, DownRight][p.choice("direction").min(7) as usize]
}

fn center(p: &Params, ctx: &FxContext) -> Center {
    [p.float(CENTER_X.id, ctx.time) / 100.0, p.float(CENTER_Y.id, ctx.time) / 100.0]
}

fn border(p: &Params, ctx: &FxContext) -> Border {
    let c = p.color(BORDER_COLOR.id);
    Border { width: p.float(BORDER.id, ctx.time) / 100.0, color: Rgba::with_alpha(c[0], c[1], c[2], c[3]) }
}

fn count(p: &Params, id: &str, ctx: &FxContext) -> u32 {
    p.float(id, ctx.time).round().max(1.0) as u32
}

/// All built-in transitions, in the order of the library.
pub fn builtin() -> Vec<Arc<dyn TransitionFx>> {
    let t = |info: &'static PluginInfo, build: fn(&Params, &FxContext) -> Transition| -> Arc<dyn TransitionFx> {
        Arc::new(BuiltinTransition { info, build })
    };
    vec![
        t(&CROSSFADE, |_, _| Transition::CrossFade),
        t(&DIP, |p, _| {
            let c = p.color("color");
            Transition::DipToColor { color: Rgba::with_alpha(c[0], c[1], c[2], c[3]) }
        }),
        t(&ADDITIVE, |_, _| Transition::AdditiveDissolve),
        t(&BLUR_DISSOLVE, |p, ctx| Transition::BlurDissolve { amount: p.float("amount", ctx.time) / 100.0 }),
        t(&NOISE, |p, ctx| Transition::NoiseDissolve { grain: p.float("grain", ctx.time) / 100.0, feather: p.float("feather", ctx.time) }),
        t(&FLASH, |p, ctx| {
            let c = p.color("color");
            Transition::Flash { strength: p.float("strength", ctx.time), color: Rgba::with_alpha(c[0], c[1], c[2], c[3]) }
        }),
        t(&LINEAR_WIPE, |p, ctx| Transition::LinearWipe { angle: p.float("angle", ctx.time), feather: p.float("feather", ctx.time), border: border(p, ctx) }),
        t(&IRIS, |p, ctx| Transition::Iris { feather: p.float("feather", ctx.time), center: center(p, ctx), border: border(p, ctx) }),
        t(&CLOCK, |p, ctx| Transition::ClockWipe { feather: p.float("feather", ctx.time), center: center(p, ctx), border: border(p, ctx) }),
        t(&BARN_DOORS, |p, ctx| Transition::CenterWipe {
            opening: if p.choice("opening") == 1 { Opening::TopBottom } else { Opening::LeftRight },
            feather: p.float("feather", ctx.time),
            center: [0.0, 0.0],
            border: border(p, ctx),
        }),
        t(&SHAPE_IRIS, |p, ctx| Transition::CenterWipe {
            opening: [Opening::Rectangle, Opening::Diamond, Opening::Cross][p.choice("shape").min(2) as usize],
            feather: p.float("feather", ctx.time),
            center: center(p, ctx),
            border: border(p, ctx),
        }),
        t(&BLINDS, |p, ctx| Transition::Blinds {
            vertical: p.choice("orientation") == 1,
            count: count(p, "count", ctx),
            feather: p.float("feather", ctx.time),
            border: border(p, ctx),
        }),
        t(&CHECKER, |p, ctx| Transition::Checkerboard { columns: count(p, "columns", ctx), feather: p.float("feather", ctx.time), border: border(p, ctx) }),
        t(&LUMA, |p, ctx| Transition::LumaWipe { bright_first: p.choice("order") == 1, feather: p.float("feather", ctx.time) }),
        t(&PUSH, |p, _| Transition::Push { direction: direction(p) }),
        t(&SLIDE, |p, _| Transition::Slide { direction: direction(p), uncover: p.choice("motion") == 1 }),
        t(&WHIP, |p, ctx| Transition::WhipPan { direction: direction(p), blur: p.float("blur", ctx.time), samples: count(p, "blur_samples", ctx) }),
        t(&ZOOM, |p, ctx| Transition::Zoom { amount: p.float("amount", ctx.time), blur_samples: count(p, "blur_samples", ctx), center: center(p, ctx) }),
        t(&SPIN, |p, ctx| Transition::Spin {
            turns: p.float("turns", ctx.time),
            zoom: p.float("zoom", ctx.time),
            samples: count(p, "blur_samples", ctx),
            center: center(p, ctx),
        }),
        t(&GLITCH, |p, ctx| Transition::Glitch { strength: p.float("strength", ctx.time) }),
        t(&PIXELATE, |p, ctx| Transition::Pixelate { size: p.float("size", ctx.time) / 100.0 }),
        t(&RIPPLE, |p, ctx| Transition::Ripple { amount: p.float("amount", ctx.time), waves: p.float("waves", ctx.time), center: center(p, ctx) }),
    ]
}

/// A ready-made setting of a transition, shown after it in the library.
#[derive(Debug, Clone, Copy)]
pub struct Preset {
    /// Stable identifier (favorites refer to it).
    pub id: &'static str,
    pub name: &'static str,
    /// Id of the transition it sets.
    pub transition: &'static str,
    /// The values that differ from the transition's defaults.
    pub values: &'static [(&'static str, PresetValue)],
}

#[derive(Debug, Clone, Copy)]
pub enum PresetValue {
    Float(f32),
    Choice(u32),
    Color([f32; 4]),
    Toggle(bool),
}

impl From<PresetValue> for ParamValue {
    fn from(v: PresetValue) -> ParamValue {
        match v {
            PresetValue::Float(x) => x.into(),
            PresetValue::Choice(c) => ParamValue::Choice(c),
            PresetValue::Color(c) => ParamValue::Color(c),
            PresetValue::Toggle(b) => ParamValue::Toggle(b),
        }
    }
}

use PresetValue::{Choice, Color, Float, Toggle};

/// Built-in presets.
pub const PRESETS: &[Preset] = &[
    Preset { id: "preset.dip_to_white", name: n_("Dip to white"), transition: "rveg.dip_to_color", values: &[("color", Color([1.0, 1.0, 1.0, 1.0]))] },
    Preset { id: "preset.dreamy_blur", name: n_("Dreamy blur"), transition: "rveg.blur_dissolve", values: &[("amount", Float(6.0))] },
    Preset { id: "preset.overexposed", name: n_("Overexposed"), transition: "rveg.flash", values: &[("strength", Float(3.5))] },
    Preset { id: "preset.wipe_down", name: n_("Wipe down"), transition: "rveg.linear_wipe", values: &[("angle", Float(90.0)), ("feather", Float(0.05))] },
    Preset { id: "preset.soft_wipe", name: n_("Soft wipe"), transition: "rveg.linear_wipe", values: &[("angle", Float(-30.0)), ("feather", Float(0.6))] },
    Preset { id: "preset.bordered_wipe", name: n_("Bordered wipe"), transition: "rveg.linear_wipe", values: &[("feather", Float(0.0)), ("border", Float(0.8))] },
    Preset { id: "preset.soft_iris", name: n_("Soft iris"), transition: "rveg.iris", values: &[("feather", Float(0.5))] },
    Preset { id: "preset.closing_iris", name: n_("Closing iris"), transition: "rveg.iris", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.diamond", name: n_("Diamond"), transition: "rveg.shape_iris", values: &[("shape", Choice(1))] },
    Preset { id: "preset.vertical_blinds", name: n_("Vertical blinds"), transition: "rveg.blinds", values: &[("orientation", Choice(1)), ("count", Float(16.0))] },
    Preset { id: "preset.push_up", name: n_("Push up"), transition: "rveg.push", values: &[("direction", Choice(2))] },
    Preset { id: "preset.whip_right", name: n_("Whip pan right"), transition: "rveg.whip_pan", values: &[("direction", Choice(1))] },
    Preset { id: "preset.whip_up", name: n_("Whip pan up"), transition: "rveg.whip_pan", values: &[("direction", Choice(2))] },
    Preset { id: "preset.punch_zoom", name: n_("Punch zoom"), transition: "rveg.zoom", values: &[("amount", Float(3.0))] },
    Preset { id: "preset.diagonal_slide", name: n_("Diagonal slide"), transition: "rveg.slide", values: &[("direction", Choice(7))] },
    Preset { id: "preset.reverse_zoom", name: n_("Reverse zoom"), transition: "rveg.zoom", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.spin_back", name: n_("Counterclockwise spin"), transition: "rveg.spin", values: &[("turns", Float(-1.0))] },
    Preset { id: "preset.heavy_glitch", name: n_("Heavy glitch"), transition: "rveg.glitch", values: &[("strength", Float(1.0))] },
    Preset { id: "preset.big_pixels", name: n_("Big pixels"), transition: "rveg.mosaic", values: &[("size", Float(15.0))] },
];

/// Wipe with a border: `edge(x, y)` (pixel center) gives `s`, how far the edge has gone past
/// the pixel (> 0: `b`, in the unit of the feather `f`), and the border thickness there.
fn wipe_mix(a: &Frame, b: &Frame, f: f32, color: Rgba, edge: impl Fn(f32, f32) -> (f32, f32)) -> Frame {
    let (w, _) = a.size();
    let mut out = a.clone();
    for (i, px) in out.pixels_mut().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
        let (s, bw) = edge(x, y);
        *px = wipe_pixel(*px, b.pixels()[i], color, s, f, bw);
    }
    out
}

/// One pixel of a wipe (`wipe_pixel` in WGSL).
fn wipe_pixel(a: Rgba, b: Rgba, color: Rgba, s: f32, f: f32, bw: f32) -> Rgba {
    if bw <= 0.0 {
        let m = smooth((s / f + 0.5).clamp(0.0, 1.0));
        return if m > 0.0 { a.lerp(b, m) } else { a };
    }
    let mb = smooth(((s - bw / 2.0) / f + 0.5).clamp(0.0, 1.0));
    let ma = smooth(((-s - bw / 2.0) / f + 0.5).clamp(0.0, 1.0));
    a.scale(ma) + b.scale(mb) + color.scale((1.0 - ma - mb).max(0.0))
}

/// Mask blend: `mask(x, y)` (pixel center) is ≤ 0 for `a`, ≥ 1 for `b`.
fn mask_mix(a: &Frame, b: &Frame, mask: impl Fn(f32, f32) -> f32) -> Frame {
    let (w, _) = a.size();
    let mut out = a.clone();
    for (i, px) in out.pixels_mut().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
        let m = smooth(mask(x, y).clamp(0.0, 1.0));
        if m > 0.0 {
            *px = px.lerp(b.pixels()[i], m);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE_LINE: Border = Border { width: 0.03, color: Rgba::WHITE };

    const ALL: [Transition; 34] = [
        Transition::CrossFade,
        Transition::DipToColor { color: Rgba::BLACK },
        Transition::LinearWipe { angle: 30.0, feather: 0.1, border: Border::NONE },
        Transition::LinearWipe { angle: -120.0, feather: 0.0, border: WHITE_LINE },
        Transition::Iris { feather: 0.05, center: [0.0, 0.0], border: Border::NONE },
        Transition::Iris { feather: 0.05, center: [-0.3, 0.2], border: WHITE_LINE },
        Transition::ClockWipe { feather: 0.02, center: [0.0, 0.0], border: Border::NONE },
        Transition::ClockWipe { feather: 0.02, center: [0.25, -0.1], border: WHITE_LINE },
        Transition::Push { direction: Direction::Left },
        Transition::Push { direction: Direction::Down },
        Transition::Slide { direction: Direction::UpRight, uncover: true },
        Transition::Zoom { amount: 1.0, blur_samples: 6, center: [0.0, 0.0] },
        Transition::Zoom { amount: 1.0, blur_samples: 6, center: [0.2, 0.3] },
        Transition::AdditiveDissolve,
        Transition::BlurDissolve { amount: 0.05 },
        Transition::NoiseDissolve { grain: 0.0, feather: 0.2 },
        Transition::NoiseDissolve { grain: 0.1, feather: 0.0 },
        Transition::Flash { strength: 2.0, color: Rgba::WHITE },
        Transition::CenterWipe { opening: Opening::LeftRight, feather: 0.05, center: [0.0, 0.0], border: Border::NONE },
        Transition::CenterWipe { opening: Opening::Diamond, feather: 0.05, center: [0.1, 0.1], border: WHITE_LINE },
        Transition::CenterWipe { opening: Opening::Cross, feather: 0.0, center: [0.0, 0.0], border: Border::NONE },
        Transition::CenterWipe { opening: Opening::Rectangle, feather: 0.0, center: [-0.2, 0.0], border: WHITE_LINE },
        Transition::Blinds { vertical: true, count: 5, feather: 0.1, border: Border::NONE },
        Transition::Blinds { vertical: false, count: 4, feather: 0.0, border: WHITE_LINE },
        Transition::Checkerboard { columns: 6, feather: 0.1, border: Border::NONE },
        Transition::LumaWipe { bright_first: true, feather: 0.2 },
        Transition::Slide { direction: Direction::Right, uncover: false },
        Transition::Slide { direction: Direction::Up, uncover: true },
        Transition::WhipPan { direction: Direction::Left, blur: 1.0, samples: 7 },
        Transition::Spin { turns: -1.0, zoom: 1.0, samples: 8, center: [0.0, 0.0] },
        Transition::Glitch { strength: 1.0 },
        Transition::Pixelate { size: 0.2 },
        Transition::Ripple { amount: 1.0, waves: 6.0, center: [0.0, 0.0] },
        Transition::Ripple { amount: 1.0, waves: 6.0, center: [0.3, -0.2] },
    ];

    #[test]
    fn every_transition_starts_on_a_and_ends_on_b() {
        let a = Frame::filled(32, 18, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(32, 18, Rgba::rgb(0.0, 0.0, 1.0));
        for t in ALL {
            let start = t.apply(&a, &b, 0.0);
            let end = t.apply(&a, &b, 1.0);
            // The border is ignored: zoom and push resample the edges.
            for y in 2..16 {
                for x in 2..30 {
                    assert!((start.get(x, y).r - 1.0).abs() < 1e-4, "{t:?} at the start");
                    assert!((end.get(x, y).b - 1.0).abs() < 1e-4, "{t:?} at the end");
                }
            }
        }
    }

    #[test]
    fn every_transition_mixes_both_images_halfway() {
        // A gradient on each side, from black to white: no transition may stay on one image in
        // the middle.
        let a = Frame::from_fn(48, 27, |x, y| {
            let l = x as f32 / 47.0;
            Rgba::rgb(l, l * 0.8, y as f32 / 26.0)
        });
        let b = Frame::from_fn(48, 27, |x, y| Rgba::rgb(0.1, 0.4 + y as f32 / 60.0, 0.2 + x as f32 / 100.0));
        for t in ALL {
            let mid = t.apply(&a, &b, 0.5);
            assert!(mid.pixels().iter().all(|p| p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite()), "{t:?}");
            assert_ne!(mid, a, "{t:?} stays on a");
            assert_ne!(mid, b, "{t:?} is already on b");
        }
    }

    #[test]
    fn plugins_have_unique_ids_and_run_with_defaults() {
        let a = Frame::filled(16, 9, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(16, 9, Rgba::rgb(0.0, 0.0, 1.0));
        let all = builtin();
        let mut ids: Vec<_> = all.iter().map(|t| t.info().id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        assert!(ids.contains(&CROSSFADE_ID));
        for t in all {
            let v = rveg_core::params::defaults(t.info().params);
            let ctx = FxContext::at(rveg_core::Time::ZERO);
            let end = t.apply(&a, &b, 1.0, &Params::new(t.info().params, &v), &ctx);
            assert!(end.get(8, 4).b > 0.99, "{}", t.info().name);
        }
    }

    #[test]
    fn presets_name_existing_transitions_and_parameters() {
        let all = builtin();
        let mut ids: Vec<_> = PRESETS.iter().map(|p| p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), PRESETS.len());
        for preset in PRESETS {
            let t = all.iter().find(|t| t.info().id == preset.transition).unwrap_or_else(|| panic!("{}", preset.id));
            for (id, _) in preset.values {
                assert!(t.info().params.iter().any(|p| p.id == *id), "{}: {id}", preset.id);
            }
        }
    }

    #[test]
    fn wipe_halfway_shows_both_sides() {
        let a = Frame::filled(40, 20, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(40, 20, Rgba::rgb(0.0, 0.0, 1.0));
        let mid = Transition::LinearWipe { angle: 0.0, feather: 0.01, border: Border::NONE }.apply(&a, &b, 0.5);
        assert!(mid.get(2, 10).b > 0.99, "b enters from the left");
        assert!(mid.get(37, 10).r > 0.99, "a stays on the right");
    }

    #[test]
    fn checkerboard_halfway_is_a_checkerboard() {
        let a = Frame::filled(40, 20, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(40, 20, Rgba::rgb(0.0, 0.0, 1.0));
        let mid = Transition::Checkerboard { columns: 4, feather: 0.0, border: Border::NONE }.apply(&a, &b, 0.5);
        assert!(mid.get(5, 5).b > 0.99, "first square: b");
        assert!(mid.get(15, 5).r > 0.99, "second square: still a");
        assert!(mid.get(15, 15).b > 0.99, "below it: b");
    }

    #[test]
    fn a_wipe_border_follows_the_edge() {
        let a = Frame::filled(100, 50, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(100, 50, Rgba::rgb(0.0, 0.0, 1.0));
        let green = Border { width: 0.1, color: Rgba::rgb(0.0, 1.0, 0.0) };
        let wipe = Transition::LinearWipe { angle: 0.0, feather: 0.0, border: green };
        let mid = wipe.apply(&a, &b, 0.5);
        assert!(mid.get(50, 25).g > 0.99, "the line is in the middle");
        assert!(mid.get(5, 25).b > 0.99 && mid.get(95, 25).r > 0.99, "b on the left, a on the right");
        // 10 % of the height: 5 pixels wide.
        let wide = (0..100).filter(|&x| mid.get(x, 25).g > 0.5).count();
        assert!((4..=6).contains(&wide), "{wide} pixels");
        // Off the picture at both ends.
        assert!(wipe.apply(&a, &b, 0.0).pixels().iter().all(|p| p.g < 1e-4));
        assert!(wipe.apply(&a, &b, 1.0).pixels().iter().all(|p| p.g < 1e-4));
        // Same thickness around an off-center iris and a rectangle.
        for t in [
            Transition::Iris { feather: 0.0, center: [0.2, 0.0], border: green },
            Transition::CenterWipe { opening: Opening::Rectangle, feather: 0.0, center: [0.2, 0.0], border: green },
        ] {
            let mid = t.apply(&a, &b, 0.35);
            let row = (0..100).filter(|&x| mid.get(x, 25).g > 0.5).count();
            assert!((8..=12).contains(&row), "{t:?}: {row} pixels on both sides");
        }
    }

    #[test]
    fn the_center_moves_the_iris() {
        let a = Frame::filled(100, 50, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(100, 50, Rgba::rgb(0.0, 0.0, 1.0));
        let iris = |center| Transition::Iris { feather: 0.0, center, border: Border::NONE }.apply(&a, &b, 0.15);
        let middle = iris([0.0, 0.0]);
        assert!(middle.get(50, 25).b > 0.99 && middle.get(10, 10).r > 0.99);
        let corner = iris([-0.4, -0.3]);
        assert!(corner.get(10, 10).b > 0.99, "opens from the top left");
        assert!(corner.get(50, 25).r > 0.99);
        // Off center, the iris still covers the whole picture at the end.
        let end = Transition::Iris { feather: 0.0, center: [-0.4, -0.3], border: Border::NONE }.apply(&a, &b, 1.0);
        assert!(end.get(99, 49).b > 0.99);
    }

    #[test]
    fn reverse_plays_a_transition_backward() {
        let a = Frame::filled(40, 20, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(40, 20, Rgba::rgb(0.0, 0.0, 1.0));
        let all = builtin();
        let iris = all.iter().find(|t| t.info().id == "rveg.iris").unwrap();
        let ctx = FxContext::at(rveg_core::Time::ZERO);
        let mut v = rveg_core::params::defaults(iris.info().params);
        let open = iris.apply(&a, &b, 0.3, &Params::new(iris.info().params, &v), &ctx);
        v.insert("reverse".into(), ParamValue::Toggle(true));
        let p = Params::new(iris.info().params, &v);
        assert!(iris.reversed(&p));
        let closing = iris.apply(&a, &b, 0.3, &p, &ctx);
        assert!(open.get(20, 10).b > 0.99 && open.get(1, 1).r > 0.99, "opening: b in the middle");
        assert!(closing.get(20, 10).r > 0.99 && closing.get(1, 1).b > 0.99, "closing: b around");
        assert!(closing.get(20, 10) == iris.apply(&a, &b, 0.0, &p, &ctx).get(20, 10), "starts on a");
        assert!(iris.apply(&a, &b, 1.0, &p, &ctx).get(20, 10).b > 0.99, "ends on b");
        // A transition without the setting is never reversed.
        let push = all.iter().find(|t| t.info().id == "rveg.push").unwrap();
        assert!(!push.reversed(&Params::new(push.info().params, &v)));
    }

    #[test]
    fn a_diagonal_slide_covers_from_the_corner() {
        let a = Frame::filled(40, 20, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(40, 20, Rgba::rgb(0.0, 0.0, 1.0));
        let mid = Transition::Slide { direction: Direction::DownRight, uncover: false }.apply(&a, &b, 0.5);
        assert!(mid.get(5, 2).b > 0.99, "b comes from the top left");
        assert!(mid.get(35, 18).r > 0.99 && mid.get(35, 2).r > 0.99, "a stays under it");
    }
}
