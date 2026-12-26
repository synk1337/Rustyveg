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
//!
//! Motion blur (push, slide, whip pan, zoom, spin) is continuous: the first pass averages a few
//! positions of the motion, then [`SmearPass`]es (`smear` in WGSL) fill the gaps between them,
//! each with a few samples closer together. Whatever the length of the trail, its samples end up
//! less than a pixel apart, for a few dozen reads per pixel.

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, ParamValue, Params, PluginInfo};

use crate::flow::{Flow, flow_size};
use crate::flare;
use crate::fx::{FxContext, gaussian_blur};
use crate::gpu::FxKernel;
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

/// Order in which the squares of a grid go.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TileOrder {
    Random,
    /// From the top left corner.
    Diagonal,
    FromCenter,
}

impl TileOrder {
    /// Code of the order on the graphics card.
    fn code(self) -> f32 {
        match self {
            TileOrder::Random => 0.0,
            TileOrder::Diagonal => 1.0,
            TileOrder::FromCenter => 2.0,
        }
    }
}

/// Shape of a shape wipe.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    Star { points: u32 },
    Heart,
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

/// The stage of a 3D transition, each from 0 (none) to 1: how far the camera pulls back while the
/// pictures turn, the mirror floor under them, and the gloss of their faces (a glint of light
/// that slides over them as they turn).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Stage {
    pub pull: f32,
    pub mirror: f32,
    pub gloss: f32,
}

impl Stage {
    pub const NONE: Stage = Stage { pull: 0.0, mirror: 0.0, gloss: 0.0 };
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
    /// Clock wipe around `center`, clockwise from twelve o'clock; `feather` as a fraction of a turn
    /// (of a blade's turn: with several `blades`, a pinwheel).
    ClockWipe { feather: f32, center: Center, border: Border, blades: u32 },
    /// `b` pushes `a` off the screen in the given direction; `blur`: motion blur, 0 to 1.
    Push { direction: Direction, blur: f32 },
    /// Zoom in on `a`, then `b` arrives zooming out, with radial blur (widely used in editing).
    Zoom { amount: f32, center: Center },
    /// Both images added: the middle of the transition is brighter.
    AdditiveDissolve,
    /// `a` blurs, `b` arrives blurred and sharpens; `amount`: blur at the middle, fraction of the
    /// height (Gaussian σ).
    BlurDissolve { amount: f32 },
    /// `b` appears cell by cell, in random order; `grain`: cell size, fraction of the height
    /// (0: one pixel).
    NoiseDissolve { grain: f32, feather: f32 },
    /// Overexposure that builds up faster and faster to the cut, where the picture burns out to
    /// `color` (premultiplied), then falls off as fast on `b`.
    Flash { strength: f32, color: Rgba },
    /// `b` opens from `center` with the given shape.
    CenterWipe { opening: Opening, feather: f32, center: Center, border: Border },
    /// Venetian blinds: `count` slats turn at the same time.
    Blinds { vertical: bool, count: u32, feather: f32, border: Border },
    /// Squares of a checkerboard wipe one after the other: the black ones, then the white ones.
    Checkerboard { columns: u32, feather: f32, border: Border },
    /// The dark areas of `a` go first (or the bright ones).
    LumaWipe { bright_first: bool, feather: f32 },
    /// `b` slides over `a`, or `a` slides away and uncovers `b`; `blur`: motion blur, 0 to 1.
    Slide { direction: Direction, uncover: bool, blur: f32 },
    /// Very fast push with a strong motion blur (`blur`, 0 to 1).
    WhipPan { direction: Direction, blur: f32 },
    /// `a` turns and zooms around `center`, `b` arrives turning; `turns` can be negative
    /// (counterclockwise).
    Spin { turns: f32, zoom: f32, center: Center },
    /// Digital glitch around the cut: jittering bands, blocks that jump (and show the other
    /// clip), split colors.
    Glitch { strength: f32 },
    /// Blocks grow up to the middle, then shrink on `b`; `size`: largest block, fraction of the height.
    Pixelate { size: f32 },
    /// Ripples from `center` during the crossfade.
    Ripple { amount: f32, waves: f32, center: Center },
    /// `b` appears in dots on a grid (`size`: fraction of the height) that grow and merge,
    /// those nearest `center` first (`spread`: how much later the farthest start, 0 to 0.9).
    Dots { size: f32, spread: f32, feather: f32, center: Center, border: Border },
    /// The pictures fold into a kaleidoscope around `center` (`segments` mirrored pairs) that
    /// turns (`spin`: turns over the transition), `b` taking over inside it.
    Kaleidoscope { segments: u32, spin: f32, center: Center },
    /// `a` drips down in columns that fall at their own pace and uncover `b`; `irregularity`:
    /// how far apart they start, 0 to 1.
    Drip { columns: u32, irregularity: f32, seed: u32 },
    /// Red, green and blue go over to `b` one after the other (blue first when `reverse`);
    /// `spread`: how far apart, 0 to 0.9.
    ColorPhase { spread: f32, reverse: bool },
    /// The pictures are two faces of a cube that turns; `direction`: where `a` goes.
    Cube { direction: Direction, stage: Stage },
    /// `a` is the front of a card that turns over, `b` its back.
    Flip { direction: Direction, stage: Stage },
    /// `a` opens in two doors that swing away from the viewer and uncover `b` (of its stage,
    /// only the gloss).
    Doors { vertical: bool, stage: Stage },
    /// The two pictures change places, `a` passing behind `b`.
    Swap { direction: Direction, stage: Stage },
    /// `a` peels off like a page rolled on a cylinder (`radius`: fraction of the height) and
    /// uncovers `b`; `direction`: where the page goes.
    PageCurl { direction: Direction, radius: f32 },
    /// The squares of a grid turn over one after the other, `b` on their back (`flip`), or
    /// shrink away and uncover `b`.
    Tiles { columns: u32, order: TileOrder, flip: bool },
    /// Soft colored lights drift across the frame during the crossfade; `seed` places them.
    LightLeak { color: Rgba, strength: f32, seed: u32 },
    /// `a` burns away in glowing patches that uncover `b`; `size`: patches per frame height.
    FilmBurn { color: Rgba, strength: f32, size: f32, seed: u32 },
    /// A band of light sweeps across, the cut hidden in its glow; `angle` in degrees, `width`
    /// fraction of the height.
    LightSweep { angle: f32, width: f32, color: Rgba, strength: f32 },
    /// The pictures alternate in flashes around the cut (`flashes` flashes of `b`).
    Strobe { flashes: u32, strength: f32, color: Rgba },
    /// A light shines into the lens at `center` (sliding a little across the frame), with its
    /// halo, streak and ghosts, and burns in at the cut.
    /// The light at `center`, going across by `travel` (× the width), burns the frame in; the flare
    /// itself is laid over it ([`FlareTransition`]).
    LensFlare { center: Center, travel: f32, color: Rgba, burn: f32 },
    /// The bright parts of the pictures cast rays away from `center`, longest at the cut;
    /// `length`: fraction of the way to the center.
    LightRays { center: Center, length: f32, color: Rgba, strength: f32 },
    /// `b` drops in from the side opposite `direction` and bounces on the far edge.
    Bounce { direction: Direction, blur: f32 },
    /// `a` stretches along an axis, `b` arrives stretched and settles.
    Stretch { vertical: bool, amount: f32 },
    /// Camera shake around the cut.
    Shake { strength: f32 },
    /// The pictures twist around `center` during the crossfade; `turns` can be negative.
    Swirl { turns: f32, center: Center },
    /// Lens bulge (`amount` > 0) or pinch (< 0) around `center` during the crossfade.
    Lens { amount: f32, center: Center },
    /// The color channels separate during the crossfade; `angle` in degrees.
    RgbSplit { amount: f32, angle: f32 },
    /// Organic blots of `b` spread from `center` like ink; `size`: blots per frame height.
    Ink { size: f32, feather: f32, center: Center, border: Border, seed: u32 },
    /// Hexagonal cells open one after the other; `size`: their width, fraction of the height.
    Honeycomb { size: f32, from_center: bool, feather: f32, border: Border },
    /// The pictures ripple like a liquid and `b` seeps in; `size`: waves per frame height.
    Liquid { amount: f32, size: f32 },
    /// Thin bands of `a` blow away in `direction`; `spread`: how far apart they leave (0 to 0.8).
    Wind { direction: Direction, spread: f32 },
    /// Strips of `b` slide in from both sides, one after the other.
    Slices { vertical: bool, count: u32 },
    /// `b` opens from `center` as a star or a heart.
    ShapeWipe { shape: Shape, feather: f32, center: Center, border: Border },
    /// Linear wipe with a wavy edge; `amplitude`: fraction of the height, `waves` per frame height.
    WaveWipe { angle: f32, feather: f32, border: Border, amplitude: f32, waves: f32 },
    /// Smooth cut: hides a jump cut (the same shot, a moment taken out) by following the motion
    /// from one picture to the other (optical flow, [`crate::flow`]) while it dissolves them;
    /// `amount`: how much of the motion is followed (0: a crossfade).
    SmoothCut { amount: f32 },
}

impl Transition {
    /// Blends `a` and `b` (same size) at progress `progress ∈ [0, 1]`.
    pub fn apply(&self, a: &Frame, b: &Frame, progress: f32) -> Frame {
        assert_eq!(a.size(), b.size(), "both frames of a transition have the project size");
        let (w, h) = a.size();
        let first = self.first_pass(a, b, progress.clamp(0.0, 1.0));
        let (_, passes) = self.smear(progress, w, h);
        passes.iter().fold(first, |f, s| {
            let under = s.under.map(|side| match side {
                Side::A => a,
                Side::B => b,
            });
            s.apply(&f, under)
        })
    }

    /// The `transition` kernel on the processor: the picture the smear passes start from.
    fn first_pass(&self, a: &Frame, b: &Frame, p: f32) -> Frame {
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
            Transition::LinearWipe { angle, feather, border } | Transition::WaveWipe { angle, feather, border, .. } => {
                let (sin, cos) = angle.to_radians().sin_cos();
                let (amp, waves, phase) = self.wave(p);
                // Coordinates normalized by the height for a visually correct angle.
                let aspect = wf / hf;
                let reach = 0.5 * (cos.abs() * aspect + sin.abs()) + amp;
                let f = feather.max(1e-4);
                let bw = border.width;
                let edge = -reach - (f + bw) / 2.0 + p * (2.0 * reach + f + bw);
                wipe_mix(a, b, f, border.color, |x, y| {
                    let (u, v) = ((x / wf - 0.5) * aspect, y / hf - 0.5);
                    (edge - (u * cos + v * sin) + amp * (TAU * waves * (v * cos - u * sin) + phase).sin(), bw)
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
            Transition::ClockWipe { feather, center, border, blades } => {
                let f = feather.max(1e-4);
                let (cx, cy) = center_px(center, wf, hf);
                let (full, px) = clock_border(border.width, hf, blades);
                let sweep = edge_at(p, f, full);
                let n = blades as f32;
                wipe_mix(a, b, f, border.color, |x, y| {
                    let turn = ((x - cx).atan2(cy - y) / TAU).rem_euclid(1.0);
                    let turn = if blades > 1 { turn * n - (turn * n).floor() } else { turn };
                    let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                    (sweep - turn, (px / (TAU * r.max(1e-3))).min(full))
                })
            }
            Transition::Push { .. } | Transition::Slide { .. } | Transition::WhipPan { .. } | Transition::Bounce { .. } => {
                let t = self.travel(p, wf, hf).expect("a picture that moves");
                let (mx, my) = t.margin(0);
                let (dx, dy) = t.d;
                // A single level: the picture that stays still is laid under it now.
                let still = t.levels.len() == 1;
                let taps: Vec<f32> = t.levels[0].iter().map(|o| t.e + o).collect();
                let n = taps.len() as f32;
                par_frame(w + 2 * mx, h + 2 * my, |x, y| {
                    let (px, py) = (x as f32 + 0.5 - mx as f32, y as f32 + 0.5 - my as f32);
                    let mut acc = Rgba::TRANSPARENT;
                    for &e in &taps {
                        acc = acc
                            + match t.moving {
                                Moving::A => a.sample(px - dx * e, py - dy * e),
                                Moving::B => b.sample(px - dx * (e - 1.0), py - dy * (e - 1.0)),
                                // Side by side, they never overlap: added, their edges meet
                                // without a seam (laid one over the other, the half-covered
                                // pixels of both would let a dark line through).
                                Moving::Both => b.sample(px - dx * (e - 1.0), py - dy * (e - 1.0)) + a.sample(px - dx * e, py - dy * e),
                            };
                    }
                    let c = acc.scale(1.0 / n);
                    match t.moving {
                        Moving::B if still => c.over(a.get(x, y)),
                        Moving::A if still => c.over(b.get(x, y)),
                        _ => c,
                    }
                })
            }
            Transition::Zoom { amount, center } => {
                let z = zoom_stage(amount, center, p, wf, hf);
                let n = z.first.len() as f32;
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (mut ca, mut cb) = (Rgba::TRANSPARENT, Rgba::TRANSPARENT);
                    for &f in &z.first {
                        if z.m < 1.0 {
                            let s = z.za * f;
                            ca = ca + a.sample(z.cx + (px - z.cx) / s, z.cy + (py - z.cy) / s);
                        }
                        if z.m > 0.0 {
                            let s = z.zb * f;
                            cb = cb + b.sample(z.cx + (px - z.cx) / s, z.cy + (py - z.cy) / s);
                        }
                    }
                    ca.scale(1.0 / n).lerp(cb.scale(1.0 / n), z.m)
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
            Transition::Flash { color, .. } | Transition::Strobe { color, .. } => {
                let f = self.flash(p).expect("a flash");
                Frame::from_fn(w, h, |x, y| {
                    let c = a.get(x, y).lerp(b.get(x, y), f.m);
                    let lift = f.lift * c.a;
                    Rgba {
                        r: c.r * (1.0 + f.gain * color.r) + lift * color.r,
                        g: c.g * (1.0 + f.gain * color.g) + lift * color.g,
                        b: c.b * (1.0 + f.gain * color.b) + lift * color.b,
                        a: c.a,
                    }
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
            Transition::Spin { turns, zoom, center } => {
                let s = spin_stage(turns, zoom, center, p, wf, hf);
                let n = s.rot_a.len() as f32;
                let turn = |src: &Frame, rot: &[(f32, f32)], u: f32, v: f32| {
                    let mut acc = Rgba::TRANSPARENT;
                    for &(c, sn) in rot {
                        acc = acc + src.sample_mirror(s.cx + u * c + v * sn, s.cy - u * sn + v * c);
                    }
                    acc.scale(1.0 / n)
                };
                par_frame(w, h, |x, y| {
                    let (u, v) = ((x as f32 + 0.5 - s.cx) / s.scale, (y as f32 + 0.5 - s.cy) / s.scale);
                    let ca = if s.m < 1.0 { turn(a, &s.rot_a, u, v) } else { Rgba::TRANSPARENT };
                    let cb = if s.m > 0.0 { turn(b, &s.rot_b, u, v) } else { Rgba::TRANSPARENT };
                    ca.lerp(cb, s.m)
                })
            }
            Transition::Glitch { strength } => {
                let g = glitch_stage(strength, p, w, h);
                par_frame(w, h, |x, y| {
                    let (shift, split, from_b) = g.at(x, y);
                    let src = if from_b { b } else { a };
                    let (xs, py) = (x as f32 + 0.5 + shift, y as f32 + 0.5);
                    let c = src.sample_mirror(xs, py);
                    Rgba { r: src.sample_mirror(xs + split, py).r, g: c.g, b: src.sample_mirror(xs - split, py).b, a: c.a }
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
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (u, v) = (px - cx, py - cy);
                    let d = (u * u + v * v).sqrt();
                    let (sx, sy) = if d > 1e-3 {
                        let o = amp * (d / hf * waves * TAU - phase).sin() / d;
                        (px + u * o, py + v * o)
                    } else {
                        (px, py)
                    };
                    a.sample_mirror(sx, sy).lerp(b.sample_mirror(sx, sy), m)
                })
            }
            Transition::Cube { .. } | Transition::Flip { .. } | Transition::Doors { .. } | Transition::Swap { .. } => {
                let cards = self.cards(p, wf, hf).expect("pictures in 3D");
                par_frame(w, h, |x, y| cards.pixel(a, b, x, y))
            }
            Transition::PageCurl { direction, radius } => {
                let curl = curl_stage(direction, radius, p, wf, hf);
                par_frame(w, h, |x, y| curl.pixel(a, b, x, y, wf, hf))
            }
            Transition::Tiles { columns, order, flip } => {
                let grid = TileGrid::new(columns, order, flip, w, h);
                par_frame(w, h, |x, y| grid.pixel(a, b, p, x, y))
            }
            Transition::LightLeak { color, strength, seed } => {
                let l = leak_stage(color, strength, seed, p, wf, hf);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let mut light = [0.0f32; 3];
                    for blob in &l.blobs {
                        let (dx, dy) = (px - blob[0], py - blob[1]);
                        let e = (-(dx * dx + dy * dy) * blob[2]).exp();
                        for (v, c) in light.iter_mut().zip(&blob[3..]) {
                            *v += c * e;
                        }
                    }
                    expose(a.get(x, y).lerp(b.get(x, y), l.m), light.map(|v| 1.0 - (-l.gain * v).exp()))
                })
            }
            Transition::FilmBurn { color, strength, size, seed } => {
                let (front, window) = burn_stage(p);
                let salt = seed.wrapping_mul(4);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let d = front - fbm(px / hf * size, py / hf * size, salt);
                    let m = smooth((d / 0.3 + 0.5).clamp(0.0, 1.0));
                    let glow = (-(d / 0.15) * (d / 0.15)).exp() * window;
                    let hot = (-(d / 0.05) * (d / 0.05)).exp() * window;
                    let tint = [color.r, color.g, color.b].map(|c| c * (2.0 * glow + 0.5 * window) + 1.5 * hot);
                    expose(a.get(x, y).lerp(b.get(x, y), m), tint.map(|t| 1.0 - (-strength * t).exp()))
                })
            }
            Transition::LightSweep { angle, width, color, strength } => {
                let g = sweep_stage(angle, width, p, wf, hf);
                let aspect = wf / hf;
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (u, v) = ((px / wf - 0.5) * aspect, py / hf - 0.5);
                    let s = g.edge - (u * g.cos + v * g.sin);
                    let m = smooth((s / g.feather + 0.5).clamp(0.0, 1.0));
                    let glow = (-(s / g.width) * (s / g.width)).exp() * g.env;
                    let k = [color.r, color.g, color.b].map(|c| 1.0 - (-strength * 2.0 * glow * c).exp());
                    expose(a.get(x, y).lerp(b.get(x, y), m), k)
                })
            }
            Transition::Dots { size, spread, feather, center, border } => {
                let g = dots_geometry(size, spread, center, border.width, feather, p, wf, hf);
                wipe_mix(a, b, g.f, border.color, |x, y| (g.edge(x, y), g.bw))
            }
            Transition::Kaleidoscope { segments, spin, center } => {
                let k = kaleidoscope_stage(segments, spin, center, p, wf, hf);
                par_frame(w, h, |x, y| {
                    let direct = a.get(x, y).lerp(b.get(x, y), k.m);
                    if k.k <= 0.0 {
                        return direct;
                    }
                    let (sx, sy) = k.source(x as f32 + 0.5, y as f32 + 0.5);
                    direct.lerp(a.sample_mirror(sx, sy).lerp(b.sample_mirror(sx, sy), k.m), k.k)
                })
            }
            Transition::Drip { columns, irregularity, seed } => {
                let drops = drip_drops(columns, irregularity, seed, p, hf);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let drop = drops[drip_column(px, wf, columns)];
                    // `a` hangs from `drop` pixels below the top.
                    let cover = (py + 0.5 - drop).clamp(0.0, 1.0);
                    if cover <= 0.0 {
                        return b.get(x, y);
                    }
                    let c = a.sample(px, (py - drop).max(0.5));
                    if cover >= 1.0 { c } else { b.get(x, y).lerp(c, cover) }
                })
            }
            Transition::ColorPhase { spread, reverse } => {
                let m = color_phase(spread, reverse, p);
                par_frame(w, h, |x, y| {
                    let (ca, cb) = (a.get(x, y), b.get(x, y));
                    Rgba { r: ca.r + (cb.r - ca.r) * m[0], g: ca.g + (cb.g - ca.g) * m[1], b: ca.b + (cb.b - ca.b) * m[2], a: ca.a + (cb.a - ca.a) * m[3] }
                })
            }
            Transition::LensFlare { center, travel, color, burn } => {
                let s = flood_stage(center, travel, burn, p, wf, hf);
                par_frame(w, h, |x, y| {
                    let (dx, dy) = ((x as f32 + 0.5 - s.sx) / hf, (y as f32 + 0.5 - s.sy) / hf);
                    let k = s.burn * (0.4 + (-(dx * dx + dy * dy) / 0.49).exp());
                    expose(a.get(x, y).lerp(b.get(x, y), s.m), [color.r, color.g, color.b].map(|c| 1.0 - (-k * c).exp()))
                })
            }
            Transition::LightRays { center, length, color, strength } => {
                let r = rays_stage(center, length, strength, p, wf, hf);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let mut acc = 0.0;
                    for i in 0..RAY_STEPS {
                        let t = r.reach * i as f32 / RAY_STEPS as f32;
                        let (sx, sy) = (px + (r.sx - px) * t, py + (r.sy - py) * t);
                        let c = a.sample(sx, sy).lerp(b.sample(sx, sy), r.m);
                        acc += (c.luma() - r.threshold).max(0.0) * (1.0 - i as f32 / RAY_STEPS as f32);
                    }
                    let rays = acc * r.gain;
                    let k = [color.r, color.g, color.b].map(|c| 1.0 - (-rays * c).exp());
                    expose(a.get(x, y).lerp(b.get(x, y), r.m), k)
                })
            }
            Transition::Stretch { .. } | Transition::Shake { .. } => {
                let (m, ta, tb) = self.affine(p, wf, hf).expect("an affine motion");
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let at = |t: &[f32; 6], f: &Frame| f.sample_mirror(t[0] * px + t[1] * py + t[4], t[2] * px + t[3] * py + t[5]);
                    let ca = if m < 1.0 { at(&ta, a) } else { Rgba::TRANSPARENT };
                    let cb = if m > 0.0 { at(&tb, b) } else { Rgba::TRANSPARENT };
                    ca.lerp(cb, m)
                })
            }
            Transition::Swirl { .. } | Transition::Lens { .. } => {
                let warp = self.warp(p, wf, hf).expect("a radial warp");
                par_frame(w, h, |x, y| {
                    let (sx, sy) = warp.at(x as f32 + 0.5, y as f32 + 0.5);
                    a.sample_mirror(sx, sy).lerp(b.sample_mirror(sx, sy), warp.m)
                })
            }
            Transition::RgbSplit { amount, angle } => {
                let s = split_stage(amount, angle, p, wf);
                let (cx, cy) = (wf / 2.0, hf / 2.0);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (rx, ry) = (cx + (px - cx) * (1.0 + s.zoom) + s.dx, cy + (py - cy) * (1.0 + s.zoom) + s.dy);
                    let (bx, by) = (cx + (px - cx) * (1.0 - s.zoom) - s.dx, cy + (py - cy) * (1.0 - s.zoom) - s.dy);
                    let split = |f: &Frame| {
                        let c = f.sample_mirror(px, py);
                        Rgba { r: f.sample_mirror(rx, ry).r, g: c.g, b: f.sample_mirror(bx, by).b, a: c.a }
                    };
                    split(a).lerp(split(b), s.m)
                })
            }
            Transition::Ink { size, feather, center, border, seed } => {
                let f = feather.max(1e-4);
                let g = InkGeometry::new(size, center, border.width, seed, wf, hf);
                let edge = edge_at(p, f, g.bw);
                wipe_mix(a, b, f, border.color, |x, y| (edge - g.threshold(x, y, hf), g.bw))
            }
            Transition::Honeycomb { size, from_center, feather, border } => {
                let f = feather.max(1e-4);
                let g = HexGrid::new(size, from_center, border.width, w, h);
                par_frame(w, h, |x, y| {
                    let (t, d) = g.at(x as i32, y as i32);
                    let q = ((p - t * (1.0 - HEX_TIME)) / HEX_TIME).clamp(0.0, 1.0);
                    wipe_pixel(a.get(x, y), b.get(x, y), border.color, edge_at(q, f, g.bw) - d, f, g.bw)
                })
            }
            Transition::Liquid { amount, size } => {
                let (amp, flow) = liquid_stage(amount, p, hf);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let (nx, ny) = (px / hf * size, py / hf * size);
                    let sx = px + (value_noise(nx + flow, ny, 21) - 0.5) * 2.0 * amp;
                    let sy = py + (value_noise(nx, ny + flow, 22) - 0.5) * 2.0 * amp;
                    let t = fbm(nx * 0.8, ny * 0.8, 40);
                    a.sample_mirror(sx, sy).lerp(b.sample_mirror(sx, sy), smooth(((p * 1.35 - t) / 0.35).clamp(0.0, 1.0)))
                })
            }
            Transition::SmoothCut { amount } => {
                let (fw, fh) = flow_size(w, h);
                let flow = Flow::between(&a.downscale(fw, fh), &b.downscale(fw, fh));
                morph(a, b, &flow, &Morph::new(&flow, amount * flow.trust, p, wf, hf))
            }
            Transition::Wind { direction, spread } => {
                let g = wind_stage(direction, spread, wf, hf);
                par_frame(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let band = if g.dx == 0.0 { x / g.band } else { y / g.band };
                    let delay = g.spread * ((cell_noise(band, 0, 0x3c6e_f372) >> 8) as f32 / 16_777_216.0);
                    let q = ((p - delay) / (1.0 - g.spread)).clamp(0.0, 1.0);
                    let shift = g.travel * q * q;
                    let (mut acc, mut cov) = (Rgba::TRANSPARENT, 0.0);
                    // A short streak behind each band: a continuous trail (samples a few pixels
                    // apart at most), never copies.
                    let trail = (0.36 * shift).min(0.04 * hf);
                    for k in 0..WIND_TAPS {
                        let o = shift - trail * k as f32 / (WIND_TAPS - 1) as f32;
                        let (sx, sy) = (px - g.dx * o, py - g.dy * o);
                        acc = acc + a.sample_mirror(sx, sy);
                        cov += if g.dx == 0.0 { cover(sy, 0.0, hf) } else { cover(sx, 0.0, wf) };
                    }
                    let n = 1.0 / WIND_TAPS as f32;
                    b.get(x, y).lerp(acc.scale(n), cov * n * (1.0 - q))
                })
            }
            Transition::Slices { vertical, count } => {
                let count = count.max(1);
                par_frame(w, h, |x, y| {
                    let k = if vertical { x * count / w } else { y * count / h };
                    let side = if k % 2 == 1 { -1.0 } else { 1.0 };
                    let delay = SLICE_SPREAD * k as f32 / (count.max(2) - 1) as f32;
                    let q = ((p - delay) / (1.0 - SLICE_SPREAD)).clamp(0.0, 1.0);
                    let e = 1.0 - (1.0 - q) * (1.0 - q) * (1.0 - q);
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    if vertical {
                        let sy = py + (1.0 - e) * hf * side;
                        a.get(x, y).lerp(b.sample_mirror(px, sy), cover(sy, 0.0, hf))
                    } else {
                        let sx = px + (1.0 - e) * wf * side;
                        a.get(x, y).lerp(b.sample_mirror(sx, py), cover(sx, 0.0, wf))
                    }
                })
            }
            Transition::ShapeWipe { shape, feather, center, border } => {
                let f = feather.max(1e-4);
                let g = ShapeGeometry::new(shape, center, border.width, wf, hf);
                let edge = edge_at(p, f, g.bw);
                wipe_mix(a, b, f, border.color, |x, y| (edge - g.distance(x, y), g.bw))
            }
        }
    }

    /// The motion blur passes that follow the first one ([`Transition::kernel_params`]) for a
    /// `w × h` frame, and the size of the picture that first pass draws: the frame, or more when
    /// the next passes read around it.
    pub fn smear(&self, progress: f32, w: u32, h: u32) -> ((u32, u32), Vec<SmearPass>) {
        let p = progress.clamp(0.0, 1.0);
        let (wf, hf) = (w as f32, h as f32);
        match *self {
            Transition::Push { .. } | Transition::Slide { .. } | Transition::WhipPan { .. } | Transition::Bounce { .. } => {
                let t = self.travel(p, wf, hf).expect("a picture that moves");
                let (mx, my) = t.margin(0);
                let last = t.levels.len() - 1;
                let passes = (1..t.levels.len())
                    .map(|l| {
                        let (ix, iy) = t.margin(l - 1);
                        let (ox, oy) = t.margin(l);
                        let (sx, sy) = (ix as f32 - ox as f32, iy as f32 - oy as f32);
                        SmearPass {
                            width: w + 2 * ox,
                            height: h + 2 * oy,
                            taps: t.levels[l].iter().map(|o| [1.0, 0.0, 0.0, 1.0, sx - t.d.0 * o, sy - t.d.1 * o]).collect(),
                            mirror: false,
                            under: if l == last { t.moving.still() } else { None },
                        }
                    })
                    .collect();
                ((w + 2 * mx, h + 2 * my), passes)
            }
            Transition::Zoom { amount, center } => {
                let z = zoom_stage(amount, center, p, wf, hf);
                let passes = z
                    .rest
                    .iter()
                    .map(|level| SmearPass {
                        width: w,
                        height: h,
                        taps: level
                            .iter()
                            .map(|&f| {
                                let k = 1.0 / f;
                                [k, 0.0, 0.0, k, z.cx - z.cx * k, z.cy - z.cy * k]
                            })
                            .collect(),
                        mirror: false,
                        under: None,
                    })
                    .collect();
                ((w, h), passes)
            }
            Transition::Spin { turns, zoom, center } => {
                let s = spin_stage(turns, zoom, center, p, wf, hf);
                let passes = s
                    .rest
                    .iter()
                    .map(|level| SmearPass {
                        width: w,
                        height: h,
                        taps: level
                            .iter()
                            .map(|&t| {
                                let (sin, cos) = t.sin_cos();
                                [cos, sin, -sin, cos, s.cx - cos * s.cx - sin * s.cy, s.cy + sin * s.cx - cos * s.cy]
                            })
                            .collect(),
                        mirror: true,
                        under: None,
                    })
                    .collect();
                ((w, h), passes)
            }
            _ => ((w, h), Vec::new()),
        }
    }

    /// Push, slide and whip pan: where the pictures are, what moves, and the motion blur.
    fn travel(&self, p: f32, wf: f32, hf: f32) -> Option<Travel> {
        // Push and slide: the trail follows the speed of their ease (1 at the middle).
        let speed = 4.0 * p * (1.0 - p);
        let (direction, e, span, moving) = match *self {
            Transition::Push { direction, blur } => (direction, smooth(p), blur * 0.15 * speed, Moving::Both),
            Transition::Slide { direction, uncover, blur } => (direction, smooth(p), blur * 0.15 * speed, if uncover { Moving::A } else { Moving::B }),
            Transition::WhipPan { direction, blur } => {
                let s = (p * PI).sin().max(0.0);
                (direction, smooth(smooth(p)), blur * 0.35 * s * s, Moving::Both)
            }
            Transition::Bounce { direction, blur } => {
                let (e, speed) = bounce(p);
                (direction, e, blur * 0.04 * speed, Moving::B)
            }
            _ => return None,
        };
        // The trail never reaches before the start or past the end: the far edges of the
        // pictures stay out of the frame (no black fringe in the first and last frames).
        let span = span.min(2.0 * e).min(2.0 * (1.0 - e)).max(0.0);
        let d = direction.offset(wf, hf);
        Some(Travel { d, e, moving, levels: levels(span, span * d.0.hypot(d.1)) })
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
            Transition::LinearWipe { angle, feather, border } | Transition::WaveWipe { angle, feather, border, .. } => {
                let (sin, cos) = angle.to_radians().sin_cos();
                let (amp, waves, phase) = self.wave(p);
                let mut params = with_color(vec![2.0, progress, sin, cos, feather, border.width], border.color);
                params.extend([amp, waves, phase]);
                params
            }
            Transition::Iris { feather, center, border } => {
                let g = iris_geometry(center, border.width, wf, hf);
                with_color(vec![3.0, progress, feather, g.cx, g.cy, g.reach, g.bw], border.color)
            }
            Transition::ClockWipe { feather, center, border, blades } => {
                let (cx, cy) = center_px(center, wf, hf);
                let (full, px) = clock_border(border.width, hf, blades);
                let mut params = with_color(vec![4.0, progress, feather, cx, cy, full, px], border.color);
                params.push(blades as f32);
                params
            }
            Transition::Push { .. } | Transition::Slide { .. } | Transition::WhipPan { .. } | Transition::Bounce { .. } => {
                let t = self.travel(p, wf, hf).expect("a picture that moves");
                let (mx, my) = t.margin(0);
                let moving = match t.moving {
                    Moving::Both => 0.0,
                    Moving::B => 1.0,
                    Moving::A => 2.0,
                };
                let taps = t.levels[0].iter().map(|o| t.e + o).collect();
                let params = vec![17.0, progress, t.d.0, t.d.1, t.levels[0].len() as f32, -(mx as f32), -(my as f32), moving, flag(t.levels.len() == 1)];
                return (params, taps);
            }
            Transition::Zoom { amount, center } => {
                let z = zoom_stage(amount, center, p, wf, hf);
                return (vec![6.0, progress, z.za, z.zb, z.m, z.first.len() as f32, z.cx, z.cy], z.first);
            }
            Transition::AdditiveDissolve => vec![7.0, progress],
            // The blur comes first (see `blur_stage`), then a crossfade.
            Transition::BlurDissolve { .. } => vec![0.0, self.blur_stage(p, h).map_or(p, |s| s.1)],
            Transition::NoiseDissolve { grain, feather } => vec![9.0, progress, grain_cell(grain, hf) as f32, feather],
            Transition::Flash { color, .. } | Transition::Strobe { color, .. } => {
                let f = self.flash(p).expect("a flash");
                vec![10.0, progress, f.gain, f.m, color.r, color.g, color.b, f.lift]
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
            Transition::Spin { turns, zoom, center } => {
                let s = spin_stage(turns, zoom, center, p, wf, hf);
                let table = s.rot_a.iter().chain(&s.rot_b).flat_map(|&(c, s)| [c, s]).collect();
                return (vec![18.0, progress, s.scale, s.m, s.rot_a.len() as f32, s.cx, s.cy], table);
            }
            Transition::Glitch { strength } => {
                let g = glitch_stage(strength, p, w, h);
                vec![
                    19.0,
                    progress,
                    g.step as f32,
                    g.band as f32,
                    g.block_w as f32,
                    g.block_h as f32,
                    g.jitter_odds,
                    g.jump_odds,
                    g.jitter,
                    g.jump,
                    g.split,
                    flag(g.use_b),
                ]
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
            Transition::Cube { .. } | Transition::Flip { .. } | Transition::Doors { .. } | Transition::Swap { .. } => {
                let cards = self.cards(p, wf, hf).expect("pictures in 3D");
                let (back, opacity) = match cards.back {
                    None => (0.0, 0.0),
                    Some((Side::A, k)) => (1.0, k),
                    Some((Side::B, k)) => (2.0, k),
                };
                let table = cards
                    .cards
                    .iter()
                    .flat_map(|c| [flag(c.src == Side::B), c.shade, c.opacity].into_iter().chain(c.clip).chain(c.h).chain(c.o).chain(c.u).chain(c.v).chain(c.n).chain([c.fade]))
                    .collect();
                let l = &cards.light;
                let params = vec![22.0, progress, cards.cards.len() as f32, flag(cards.over), back, opacity, l.gloss, l.floor, l.eye, l.fade, l.from[0], l.from[1], l.from[2], SHINE];
                return (params, table);
            }
            Transition::PageCurl { direction, radius } => {
                let c = curl_stage(direction, radius, p, wf, hf);
                vec![23.0, progress, c.dx, c.dy, c.c, c.r, c.shadow]
            }
            Transition::Tiles { columns, order, flip } => {
                let g = TileGrid::new(columns, order, flip, w, h);
                vec![24.0, progress, g.cell as f32, flag(flip), order.code(), g.cols as f32, g.rows as f32]
            }
            Transition::LightLeak { color, strength, seed } => {
                let l = leak_stage(color, strength, seed, p, wf, hf);
                let mut params = vec![25.0, progress, l.m, l.gain];
                params.extend(l.blobs.iter().flatten());
                params
            }
            Transition::FilmBurn { color, strength, size, seed } => {
                let (front, window) = burn_stage(p);
                vec![26.0, progress, front, window, strength, size, seed.wrapping_mul(4) as f32, color.r, color.g, color.b]
            }
            Transition::LightSweep { angle, width, color, strength } => {
                let g = sweep_stage(angle, width, p, wf, hf);
                vec![27.0, progress, g.sin, g.cos, g.edge, g.width, g.feather, g.env, strength, color.r, color.g, color.b]
            }
            Transition::Dots { size, spread, feather, center, border } => {
                let g = dots_geometry(size, spread, center, border.width, feather, p, wf, hf);
                with_color(vec![40.0, progress, g.f, g.cx, g.cy, g.cell, g.reach, g.spread, g.bw, g.sweep], border.color)
            }
            Transition::Kaleidoscope { segments, spin, center } => {
                let k = kaleidoscope_stage(segments, spin, center, p, wf, hf);
                vec![41.0, progress, k.k, k.m, k.cx, k.cy, k.turn, k.half, k.zoom]
            }
            Transition::Drip { columns, irregularity, seed } => {
                return (vec![42.0, progress, columns as f32], drip_drops(columns, irregularity, seed, p, hf));
            }
            Transition::ColorPhase { spread, reverse } => {
                let mut params = vec![43.0, progress];
                params.extend(color_phase(spread, reverse, p));
                params
            }
            Transition::LensFlare { center, travel, color, burn } => {
                let s = flood_stage(center, travel, burn, p, wf, hf);
                vec![38.0, progress, s.m, s.sx, s.sy, s.burn, color.r, color.g, color.b]
            }
            Transition::LightRays { center, length, color, strength } => {
                let r = rays_stage(center, length, strength, p, wf, hf);
                vec![39.0, progress, r.m, r.sx, r.sy, r.reach, r.threshold, r.gain, RAY_STEPS as f32, color.r, color.g, color.b]
            }
            Transition::Stretch { .. } | Transition::Shake { .. } => {
                let (m, ta, tb) = self.affine(p, wf, hf).expect("an affine motion");
                let mut params = vec![28.0, progress, m];
                params.extend(ta);
                params.extend(tb);
                params
            }
            Transition::Swirl { .. } | Transition::Lens { .. } => {
                let r = self.warp(p, wf, hf).expect("a radial warp");
                vec![29.0, progress, r.twist, r.k, r.radius, r.m, r.cx, r.cy]
            }
            Transition::RgbSplit { amount, angle } => {
                let s = split_stage(amount, angle, p, wf);
                vec![30.0, progress, s.dx, s.dy, s.zoom, s.m, wf / 2.0, hf / 2.0]
            }
            Transition::Ink { size, feather, center, border, seed } => {
                let g = InkGeometry::new(size, center, border.width, seed, wf, hf);
                with_color(vec![31.0, progress, g.size, g.salt as f32, feather, g.cx, g.cy, g.inv_reach, g.bw], border.color)
            }
            Transition::Honeycomb { size, from_center, feather, border } => {
                let g = HexGrid::new(size, from_center, border.width, w, h);
                with_color(vec![32.0, progress, g.dx as f32, g.dy as f32, flag(from_center), feather, g.bw, g.inv_far], border.color)
            }
            Transition::Liquid { amount, size } => {
                let (amp, flow) = liquid_stage(amount, p, hf);
                vec![33.0, progress, amp, size, flow]
            }
            Transition::Wind { direction, spread } => {
                let g = wind_stage(direction, spread, wf, hf);
                vec![34.0, progress, g.dx, g.dy, g.band as f32, g.spread, g.travel]
            }
            Transition::Slices { vertical, count } => vec![35.0, progress, flag(vertical), count.max(1) as f32, SLICE_SPREAD],
            Transition::ShapeWipe { shape, feather, center, border } => {
                let g = ShapeGeometry::new(shape, center, border.width, wf, hf);
                with_color(vec![36.0, progress, g.code, g.points, g.ratio, feather, g.cx, g.cy, g.inv_reach, g.bw], border.color)
            }
            // Without its flow, a crossfade: the GPU engine estimates the flow first
            // (`flow_grid`), then calls `flow_params`.
            Transition::SmoothCut { .. } => vec![0.0, progress],
        };
        (params, Vec::new())
    }

    /// The grid of the optical flow this transition follows, for frames of `w × h` (the smooth
    /// cut); `None` for the others.
    pub fn flow_grid(&self, w: u32, h: u32) -> Option<(u32, u32)> {
        matches!(self, Transition::SmoothCut { .. }).then(|| flow_size(w, h))
    }

    /// Settings and table of the `transition` kernel for a transition that follows `flow`
    /// (estimated between both pictures reduced to [`Transition::flow_grid`]).
    pub fn flow_params(&self, progress: f32, flow: &Flow) -> (Vec<f32>, Vec<f32>) {
        let amount = match *self {
            Transition::SmoothCut { amount } => amount,
            _ => 0.0,
        };
        (vec![37.0, progress, flow.width as f32, flow.height as f32, amount * flow.trust, MISS_SHARP], flow.table())
    }

    /// Wave wipe: (amplitude, waves, phase) of its edge; nothing for a straight wipe.
    fn wave(&self, p: f32) -> (f32, f32, f32) {
        match *self {
            Transition::WaveWipe { amplitude, waves, .. } => (amplitude, waves, p * TAU * 1.5),
            _ => (0.0, 0.0, 0.0),
        }
    }

    /// Flash and strobe: the exposure and the cut at one instant.
    fn flash(&self, p: f32) -> Option<FlashStage> {
        match *self {
            Transition::Flash { strength, .. } => Some(flash_stage(strength, p)),
            Transition::Strobe { flashes, strength, .. } => Some(strobe_stage(flashes, strength, p)),
            _ => None,
        }
    }

    /// Stretch and shake: how much of `b`, and where each picture is read (`[a, b, c, d, e, f]`:
    /// x' = a·x + b·y + e, y' = c·x + d·y + f, for the pixel center (x, y)).
    fn affine(&self, p: f32, wf: f32, hf: f32) -> Option<(f32, [f32; 6], [f32; 6])> {
        let (cx, cy) = (wf / 2.0, hf / 2.0);
        match *self {
            Transition::Stretch { vertical, amount } => {
                let s = smooth(p);
                let stretch = |z: f32| {
                    if vertical { [1.0, 0.0, 0.0, 1.0 / z, 0.0, cy - cy / z] } else { [1.0 / z, 0.0, 0.0, 1.0, cx - cx / z, 0.0] }
                };
                let m = smooth(((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0));
                Some((m, stretch(1.0 + amount * s), stretch(1.0 + amount * (1.0 - s))))
            }
            Transition::Shake { strength } => {
                let env = (p * PI).sin().max(0.0);
                // Smooth random values that change 16 times during the transition.
                let t = p * 16.0;
                let k = t.floor() as u32;
                let f = smooth(t - k as f32);
                let wobble = |salt: u32| {
                    let at = |i: u32| (cell_noise(i, salt, 0x1b87_3593) >> 8) as f32 / 8_388_608.0 - 1.0;
                    at(k) + (at(k + 1) - at(k)) * f
                };
                let amp = strength * env;
                let (tx, ty, angle) = (wobble(1) * 0.06 * hf * amp, wobble(2) * 0.06 * hf * amp, wobble(3) * 0.06 * amp);
                let scale = 1.0 + 0.1 * amp;
                let (sin, cos) = angle.sin_cos();
                let (m0, m1, m2, m3) = (cos / scale, sin / scale, -sin / scale, cos / scale);
                let (ox, oy) = (cx + tx, cy + ty);
                let t = [m0, m1, m2, m3, cx - m0 * ox - m1 * oy, cy - m2 * ox - m3 * oy];
                Some((smooth(((p - 0.5) * 6.0 + 0.5).clamp(0.0, 1.0)), t, t))
            }
            _ => None,
        }
    }

    /// Swirl and lens at one instant.
    fn warp(&self, p: f32, wf: f32, hf: f32) -> Option<Warp> {
        let env = (p * PI).sin().max(0.0);
        let (twist, k, center, m) = match *self {
            Transition::Swirl { turns, center } => (turns * TAU * env, 0.0, center, smooth(((p - 0.5) * 2.0 + 0.5).clamp(0.0, 1.0))),
            Transition::Lens { amount, center } => (0.0, amount * 0.7 * env, center, smooth(((p - 0.5) * 3.0 + 0.5).clamp(0.0, 1.0))),
            _ => return None,
        };
        let (cx, cy) = center_px(center, wf, hf);
        Some(Warp { twist, k, radius: far_corner(cx, cy, wf, hf), m, cx, cy })
    }

    /// Cube, flip, doors and swap at one instant.
    fn cards(&self, p: f32, wf: f32, hf: f32) -> Option<Cards> {
        let lift = (p * PI).sin().max(0.0);
        let e = smooth(p);
        let across = [0.0, 1.0, 0.0];
        // The camera pulls back while the pictures turn.
        let pulled = |direction: Direction, stage: Stage| {
            let (mut sp, s) = Space::of(direction, wf, hf);
            sp.push = stage.pull * lift * PULL * wf.max(hf);
            (sp, s)
        };
        let (sp, cards, over, back, stage) = match *self {
            Transition::Cube { direction, stage } => {
                let (sp, s) = pulled(direction, stage);
                let (l, m) = sp.sides();
                // Pushed back a little while it turns: its edge stays behind the screen.
                let c = [0.0, 0.0, l / 2.0 + 0.3 * l * lift];
                let t = s * FRAC_PI_2 * e;
                let at = |v: V3| add3(c, turn(t, v));
                let face_a = sp.card(Side::A, at([-l / 2.0, -m / 2.0, -l / 2.0]), turn(t, [1.0, 0.0, 0.0]), across, NO_CLIP, 1.0);
                let face_b = sp.card(Side::B, at([s * l / 2.0, -m / 2.0, -s * l / 2.0]), turn(t, [0.0, 0.0, s]), across, NO_CLIP, 1.0);
                (sp, face_a.into_iter().chain(face_b).collect::<Vec<_>>(), false, None, stage)
            }
            Transition::Flip { direction, stage } => {
                let (sp, s) = pulled(direction, stage);
                let (l, m) = sp.sides();
                let c = [0.0, 0.0, 0.5 * l * lift];
                let t = s * PI * e;
                let at = |v: V3| add3(c, turn(t, v));
                let front = sp.card(Side::A, at([-l / 2.0, -m / 2.0, 0.0]), turn(t, [1.0, 0.0, 0.0]), across, NO_CLIP, 1.0);
                let back = sp.card(Side::B, at([l / 2.0, -m / 2.0, 0.0]), turn(t, [-1.0, 0.0, 0.0]), across, NO_CLIP, 1.0);
                (sp, front.into_iter().chain(back).collect(), false, None, stage)
            }
            Transition::Doors { vertical, stage } => {
                let sp = Space { vertical, w: wf, h: hf, push: 0.0 };
                let (l, m) = sp.sides();
                // Each door turns on its hinge, at an edge of the frame, and swings away from the
                // viewer: its inner edge shrinks into the distance. Open at a right angle, a door
                // would still show on the side, like the wall of a corridor: it ends a little
                // further, along the line from the camera to its hinge (then seen from behind,
                // it is no longer drawn).
                let open = FRAC_PI_2 + (l / 2.0 / (CAMERA * wf.max(hf))).atan() + 0.01;
                let (sin, cos) = (open * e).sin_cos();
                let left = sp.card(Side::A, [-l / 2.0, -m / 2.0, 0.0], [cos, 0.0, sin], across, [NO_CLIP[0], l / 2.0], 1.0);
                let right = sp.card(Side::A, [l / 2.0 - l * cos, -m / 2.0, l * sin], [cos, 0.0, -sin], across, [l / 2.0, NO_CLIP[1]], 1.0);
                // `b` comes in under them (unseen behind opaque doors, it keeps a transparent
                // `a` from showing it at once). In front of `b`, the doors have no floor.
                let stage = Stage { pull: 0.0, mirror: 0.0, ..stage };
                (sp, left.into_iter().chain(right).collect(), false, Some((Side::B, smooth((p * 5.0).min(1.0)))), stage)
            }
            Transition::Swap { direction, stage } => {
                let (sp, s) = pulled(direction, stage);
                let (l, m) = sp.sides();
                // `a` goes back on one side, `b` comes forward from the other; they pass each other
                // at the middle, turned toward each other.
                let card = |src: Side, side: f32, z: f32, opacity: f32| {
                    let t = -side * s * 0.4 * lift;
                    let c = [side * s * 0.55 * l * lift, 0.0, z];
                    sp.card(src, add3(c, turn(t, [-l / 2.0, -m / 2.0, 0.0])), turn(t, [1.0, 0.0, 0.0]), across, NO_CLIP, opacity)
                };
                let a = card(Side::A, -1.0, 0.5 * l * lift * (0.5 + e), (4.0 * (1.0 - p)).min(1.0));
                let b = card(Side::B, 1.0, 0.5 * l * lift * (1.5 - e), (4.0 * p).min(1.0));
                let cards = if p >= 0.5 { [a, b] } else { [b, a] };
                (sp, cards.into_iter().flatten().collect(), true, None, stage)
            }
            _ => return None,
        };
        // The reflections, farther than everything (under the floor), in the same order.
        // The floor shows as the pictures leave the screen.
        let mirror = MIRROR * stage.mirror * lift;
        let mut all: Vec<Card> = if mirror > 0.0 { cards.iter().filter_map(|c| sp.reflect(c, mirror)).collect() } else { Vec::new() };
        all.extend(cards);
        let light = Light { gloss: stage.gloss * lift, floor: hf / 2.0, eye: CAMERA * wf.max(hf), fade: MIRROR_FADE * hf, from: unit3(LIGHT_FROM) };
        Some(Cards { cards: all, over, back, light })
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
    let reach = far_corner(cx, cy, wf, hf);
    IrisGeometry { cx, cy, reach, bw: border * hf / reach }
}

/// Clock wipe border: (thickness in turns where it is complete, in pixels). Closer to the
/// center than 15 % of the height, it narrows to a point.
fn clock_border(border: f32, hf: f32, blades: u32) -> (f32, f32) {
    let n = blades as f32;
    ((n * border / (TAU * 0.15)).min(0.25), n * border * hf)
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
pub(crate) fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// Random number of the cell `(cx, cy)` (`cell_noise` in WGSL).
pub(crate) fn cell_noise(cx: u32, cy: u32, salt: u32) -> u32 {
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

/// Flash at one instant.
struct FlashStage {
    /// Exposure: the picture is multiplied by `1 + gain` (tinted by the color).
    gain: f32,
    /// The color added on top, at the very peak.
    lift: f32,
    /// How much of `b`: the cut happens hidden in the peak.
    m: f32,
}

/// The exposure climbs in stops (2 per unit of strength at the cut) along t⁴: barely
/// anything for the first third, then faster and faster. The picture is burnt out for about a
/// tenth of the transition only, instead of a long white plateau.
fn flash_stage(strength: f32, p: f32) -> FlashStage {
    let t = 1.0 - (2.0 * p - 1.0).abs();
    let t4 = (t * t) * (t * t);
    FlashStage { gain: (strength * 2.0 * t4).exp2() - 1.0, lift: 0.5 * strength * t4 * t4, m: smooth(((p - 0.5) * 8.0 + 0.5).clamp(0.0, 1.0)) }
}

/// Distance from `(cx, cy)` to the farthest corner of a `wf × hf` frame.
fn far_corner(cx: f32, cy: f32, wf: f32, hf: f32) -> f32 {
    (cx.max(wf - cx).powi(2) + cy.max(hf - cy).powi(2)).sqrt()
}

/// A motion blur cut in levels: each level averages `n` samples spread over its width and
/// fills the gaps between those of the level before. Together they are `n^levels` samples
/// evenly spread over `span` (in the unit of the motion), centered on 0, for `n × levels`
/// reads per pixel. `px`: the longest trail, in pixels; the samples end up less than a pixel
/// apart (`n` ≤ 16, four levels at most).
fn levels(span: f32, px: f32) -> Vec<Vec<f32>> {
    if px.is_nan() || px <= 1.0 {
        return vec![vec![0.0]];
    }
    let count = (px.ln() / 16f32.ln()).ceil().clamp(1.0, 4.0);
    let n = px.powf(1.0 / count).ceil().clamp(2.0, 16.0) as u32;
    let mut width = span;
    (0..count as u32)
        .map(|_| {
            let level = (0..n).map(|k| width * ((k as f32 + 0.5) / n as f32 - 0.5)).collect();
            width /= n as f32;
            level
        })
        .collect()
}

/// How far the samples of a level reach on either side of 0.
fn reach(level: &[f32]) -> f32 {
    level.iter().fold(0.0, |m, o| m.max(o.abs()))
}

/// What moves in a push, a slide or a whip pan.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Moving {
    /// Both pictures (push, whip pan): `b` follows `a`.
    Both,
    /// `a` leaves and uncovers `b`.
    A,
    /// `b` slides in over `a`.
    B,
}

impl Moving {
    /// The picture that stays still, under the one that moves.
    fn still(self) -> Option<Side> {
        match self {
            Moving::Both => None,
            Moving::A => Some(Side::B),
            Moving::B => Some(Side::A),
        }
    }
}

/// A push, a slide or a whip pan at one instant.
struct Travel {
    /// A whole screen in the direction of the motion (pixels).
    d: (f32, f32),
    /// Position: 0 when `a` is in place, 1 when `b` is.
    e: f32,
    moving: Moving,
    /// Motion blur, in the unit of `e`.
    levels: Vec<Vec<f32>>,
}

impl Travel {
    /// Margin (pixels, on each side, in x and y) of the picture drawn by level `l`: how far
    /// outside the frame the levels after it read.
    fn margin(&self, l: usize) -> (u32, u32) {
        let rest: f32 = self.levels[l + 1..].iter().map(|level| reach(level)).sum();
        let m = |d: f32| if rest > 0.0 && d != 0.0 { (rest * d.abs()).ceil() as u32 + 2 } else { 0 };
        (m(self.d.0), m(self.d.1))
    }
}

/// Zoom at one instant.
struct ZoomStage {
    /// Zoom on `a`, on `b`, and how much of `b`.
    za: f32,
    zb: f32,
    m: f32,
    cx: f32,
    cy: f32,
    /// Radial blur: each pixel averages the zooms from z to z·r (evenly in log). The factors of
    /// the first level, then of the next ones (≥ 1: they read closer to the center, inside the
    /// frame).
    first: Vec<f32>,
    rest: Vec<Vec<f32>>,
}

fn zoom_stage(amount: f32, center: Center, p: f32, wf: f32, hf: f32) -> ZoomStage {
    let s = smooth(p);
    let (cx, cy) = center_px(center, wf, hf);
    let r = 1.0 + 0.25 * amount * (p * PI).sin().max(0.0);
    let lv = levels(1.0, far_corner(cx, cy, wf, hf) * r.ln());
    // Exponents from 0 to 1: the next levels are moved to start at 0, the first one makes up
    // for it.
    let reaches: Vec<f32> = lv.iter().map(|level| reach(level)).collect();
    let after: f32 = reaches[1..].iter().sum();
    ZoomStage {
        za: 1.0 + amount * s,
        zb: 1.0 + amount * (1.0 - s),
        m: ((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0),
        cx,
        cy,
        first: lv[0].iter().map(|o| r.powf(0.5 + o - after)).collect(),
        rest: lv[1..].iter().zip(&reaches[1..]).map(|(level, rc)| level.iter().map(|o| r.powf(o + rc)).collect()).collect(),
    }
}

/// Spin at one instant.
struct SpinStage {
    /// Zoom, how much of `b`, center.
    scale: f32,
    m: f32,
    cx: f32,
    cy: f32,
    /// Rotations (cos, sin) of the first level, for `a`, then for `b`.
    rot_a: Vec<(f32, f32)>,
    rot_b: Vec<(f32, f32)>,
    /// Angles of the next levels (radians).
    rest: Vec<Vec<f32>>,
}

fn spin_stage(turns: f32, zoom: f32, center: Center, p: f32, wf: f32, hf: f32) -> SpinStage {
    let s = (p * PI).sin().max(0.0);
    let angle = turns * TAU * smooth(p);
    let spread = turns * TAU * 0.15 * s;
    let (cx, cy) = center_px(center, wf, hf);
    let lv = levels(spread, spread.abs() * far_corner(cx, cy, wf, hf));
    let rotations = |base: f32| -> Vec<(f32, f32)> {
        lv[0]
            .iter()
            .map(|o| {
                let (sin, cos) = (base + o).sin_cos();
                (cos, sin)
            })
            .collect()
    };
    SpinStage {
        scale: 1.0 + zoom * s,
        m: ((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0),
        cx,
        cy,
        rot_a: rotations(angle),
        rot_b: rotations(angle - turns * TAU),
        rest: lv[1..].to_vec(),
    }
}

/// Settings of a glitch at one instant.
struct GlitchStage {
    /// Changes 24 times during the transition: everything jumps.
    step: u32,
    /// Height of a thin band, size of a block (pixels).
    band: u32,
    block_w: u32,
    block_h: u32,
    /// Out of 256: how many bands jitter, how many blocks jump.
    jitter_odds: f32,
    jump_odds: f32,
    /// Largest shift of a band, of a block (pixels, both ways).
    jitter: f32,
    jump: f32,
    /// Color split (pixels): red one way, blue the other; twice as wide in a block that jumps.
    split: f32,
    use_b: bool,
}

impl GlitchStage {
    /// Shift and color split (pixels) at pixel `(x, y)`, and whether it shows `b`.
    fn at(&self, x: u32, y: u32) -> (f32, f32, bool) {
        let hr = cell_noise(y / self.band, self.step, 0x5bd1_e995);
        let hb = cell_noise(x / self.block_w, y / self.block_h, self.step ^ 0x9e37_79b9);
        let mut shift = if ((hr & 255) as f32) < self.jitter_odds { (((hr >> 8) & 1023) as f32 / 1023.0 - 0.5) * self.jitter } else { 0.0 };
        let mut split = self.split;
        let mut swap = false;
        if ((hb & 255) as f32) < self.jump_odds {
            shift += (((hb >> 8) & 1023) as f32 / 1023.0 - 0.5) * self.jump;
            split *= 2.0;
            // A quarter of the blocks that jump show the other clip.
            swap = (hb >> 20) & 3 == 0;
        }
        (shift, split, self.use_b != swap)
    }
}

fn glitch_stage(strength: f32, p: f32, w: u32, h: u32) -> GlitchStage {
    // Strength now: 0 at both ends, highest at the cut.
    let g = strength * (1.0 - (2.0 * p - 1.0).abs());
    let step = (p * 24.0).floor() as u32;
    // The blocks change shape at each step.
    let s = hash_u32(step.wrapping_mul(0x27d4_eb2d) ^ 0x1656_67b1);
    let wf = w as f32;
    GlitchStage {
        step,
        band: (h / 40).max(1),
        block_w: (w / (4 + s % 9)).max(1),
        block_h: (h / (6 + (s >> 8) % 14)).max(1),
        jitter_odds: g * 160.0,
        jump_odds: g * 70.0,
        jitter: g * 0.06 * wf,
        jump: g * 0.3 * wf,
        split: g * 0.012 * wf,
        use_b: p >= 0.5,
    }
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

/// Value noise in [0, 1): smooth between random values on the integer grid (`value_noise` in
/// WGSL); `x`, `y` ≥ 0.
/// [`value_noise`] for the other modules (light leaks).
pub(crate) fn value_noise_2d(x: f32, y: f32, salt: u32) -> f32 {
    value_noise(x, y, salt)
}

fn value_noise(x: f32, y: f32, salt: u32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (ux, uy) = (smooth(x - xi), smooth(y - yi));
    let (ix, iy) = (xi as u32, yi as u32);
    let at = |i: u32, j: u32| (cell_noise(i, j, salt) >> 8) as f32 / 16_777_216.0;
    let (h00, h10, h01, h11) = (at(ix, iy), at(ix + 1, iy), at(ix, iy + 1), at(ix + 1, iy + 1));
    let top = h00 + (h10 - h00) * ux;
    let bottom = h01 + (h11 - h01) * ux;
    top + (bottom - top) * uy
}

/// [`fbm`] for the other modules (watercolor).
pub(crate) fn fbm_2d(x: f32, y: f32, salt: u32) -> f32 {
    fbm(x, y, salt)
}

/// Three octaves of value noise, in [0, 1) (`fbm` in WGSL).
fn fbm(x: f32, y: f32, salt: u32) -> f32 {
    (value_noise(x, y, salt)
        + 0.5 * value_noise(2.0 * x + 5.3, 2.0 * y + 1.7, salt.wrapping_add(1))
        + 0.25 * value_noise(4.0 * x + 11.1, 4.0 * y + 7.9, salt.wrapping_add(2)))
        / 1.75
}

/// Light added to `c`: each channel goes toward white by `k` (0 to 1), as a screen blend would.
pub(crate) fn expose(c: Rgba, k: [f32; 3]) -> Rgba {
    Rgba { r: c.r + k[0] * (c.a - c.r), g: c.g + k[1] * (c.a - c.g), b: c.b + k[2] * (c.a - c.b), a: c.a }
}

/// How much of a pixel centered at `v` lies between `from` and `to`: a ramp one pixel wide at
/// each end (`cover` in WGSL).
fn cover(v: f32, from: f32, to: f32) -> f32 {
    ((v - from).min(to - v) + 0.5).clamp(0.0, 1.0)
}

type V3 = [f32; 3];

fn add3(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn dot3(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn scale3(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

fn unit3(a: V3) -> V3 {
    scale3(a, 1.0 / dot3(a, a).sqrt())
}

/// The glint at point `q` of a face of normal `n` (unit), seen from the eye at `eye` in front of
/// the center, lit from `from` (unit; Blinn-Phong, `glint` in WGSL).
fn glint(n: V3, q: V3, eye: f32, from: V3) -> f32 {
    let v = unit3([-q[0], -q[1], -eye - q[2]]);
    let n = if dot3(n, v) < 0.0 { scale3(n, -1.0) } else { n };
    let h = unit3(add3(from, v));
    dot3(n, h).max(0.0).powf(SHINE)
}

/// `v` turned by `angle` (radians) around the axis across the motion: a positive angle brings
/// the end of the motion axis toward the viewer.
fn turn(angle: f32, v: V3) -> V3 {
    let (s, c) = angle.sin_cos();
    [v[0] * c + v[2] * s, v[1], -v[0] * s + v[2] * c]
}

/// The 3D transitions are seen from `CAMERA` × the longest side of the frame, in front of its
/// center.
const CAMERA: f32 = 2.2;
/// How far the camera pulls back at most (`Stage::pull`), × the longest side of the frame.
const PULL: f32 = 1.4;
/// The mirror floor: how much of a picture it reflects at most, and how far below the floor
/// (× the frame height) its reflection fades out.
const MIRROR: f32 = 0.55;
const MIRROR_FADE: f32 = 0.45;
/// Where the light of the 3D transitions comes from (to the left, a little above, in front), and
/// how tight the glint it leaves on the faces is.
const LIGHT_FROM: V3 = [-0.6, -0.3, -1.0];
const SHINE: f32 = 60.0;

/// No limit to the part of a picture a card shows.
const NO_CLIP: [f32; 2] = [-1e9, 1e9];

/// Inverse of a 3 × 3 matrix, row by row (None if it is singular).
fn invert3(m: [[f32; 3]; 3]) -> Option<[f32; 9]> {
    let m = m.map(|r| r.map(f64::from));
    let cof = [m[1][1] * m[2][2] - m[1][2] * m[2][1], m[1][2] * m[2][0] - m[1][0] * m[2][2], m[1][0] * m[2][1] - m[1][1] * m[2][0]];
    let det = m[0][0] * cof[0] + m[0][1] * cof[1] + m[0][2] * cof[2];
    let size = m.iter().flatten().fold(0.0f64, |s, v| s.max(v.abs()));
    if !det.is_finite() || det.abs() <= 1e-9 * size * size * size {
        return None;
    }
    let adj = [
        cof[0],
        m[0][2] * m[2][1] - m[0][1] * m[2][2],
        m[0][1] * m[1][2] - m[0][2] * m[1][1],
        cof[1],
        m[0][0] * m[2][2] - m[0][2] * m[2][0],
        m[0][2] * m[1][0] - m[0][0] * m[1][2],
        cof[2],
        m[0][1] * m[2][0] - m[0][0] * m[2][1],
        m[0][0] * m[1][1] - m[0][1] * m[1][0],
    ];
    Some(adj.map(|v| (v / det) as f32))
}

/// A picture placed in 3D (cube, flip, doors, swap): `card_pixel` in WGSL.
#[derive(Clone, Copy, Debug)]
struct Card {
    src: Side,
    /// Brightness: 1 when it faces the viewer.
    shade: f32,
    opacity: f32,
    /// The part of the picture it shows: x from, to, then y from, to (pixels).
    clip: [f32; 4],
    /// From the frame to the picture, row by row: (x', y', w) = H·(x, y, 1) for the pixel
    /// center (x, y), and the picture is read at (x'/w, y'/w).
    h: [f32; 9],
    /// In the frame's 3D space (from its center): pixel (0, 0) of the picture, then one pixel
    /// along x and along y, and the unit normal.
    o: V3,
    u: V3,
    v: V3,
    n: V3,
    /// A reflection in the floor: how much of the picture it shows at the floor (0: the card
    /// itself).
    fade: f32,
}

/// The light of the 3D transitions at one instant: the gloss of the faces, the floor (pixels
/// below the center), the eye's distance, how far below the floor a reflection fades out.
struct Light {
    gloss: f32,
    floor: f32,
    eye: f32,
    fade: f32,
    /// Where the light comes from (unit).
    from: V3,
}

impl Card {
    fn pixel(&self, src: &Frame, x: f32, y: f32, light: &Light) -> Rgba {
        let h = &self.h;
        let w = h[6] * x + h[7] * y + h[8];
        if w <= 1e-6 {
            return Rgba::TRANSPARENT;
        }
        let (px, py) = ((h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w);
        if !(px.abs() < 1e6 && py.abs() < 1e6) {
            return Rgba::TRANSPARENT;
        }
        let mut c = src.sample(px, py);
        let mut k = cover(px, self.clip[0], self.clip[1]) * cover(py, self.clip[2], self.clip[3]) * self.opacity;
        // The point of the card seen here.
        let q = add3(self.o, add3(scale3(self.u, px), scale3(self.v, py)));
        if self.fade > 0.0 {
            let f = (1.0 - (q[1] - light.floor) / light.fade).clamp(0.0, 1.0);
            k *= self.fade * f * f;
        } else if light.gloss > 0.0 {
            let g = light.gloss * glint(self.n, q, light.eye, light.from);
            c = expose(c, [g, g, g]);
        }
        let s = self.shade * k;
        Rgba { r: c.r * s, g: c.g * s, b: c.b * s, a: c.a * k }
    }
}

/// The pictures of a 3D transition at one instant.
struct Cards {
    /// From the farthest to the nearest.
    cards: Vec<Card>,
    /// Laid over each other, or added: faces that meet at an edge then leave no seam.
    over: bool,
    /// The picture under the cards, and its opacity.
    back: Option<(Side, f32)>,
    light: Light,
}

impl Cards {
    fn pixel(&self, a: &Frame, b: &Frame, x: u32, y: u32) -> Rgba {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let frame = |side: Side| if side == Side::A { a } else { b };
        // The reflections lie under the cards.
        let (mut acc, mut mirror) = (Rgba::TRANSPARENT, Rgba::TRANSPARENT);
        for card in &self.cards {
            let c = card.pixel(frame(card.src), px, py, &self.light);
            let layer = if card.fade > 0.0 { &mut mirror } else { &mut acc };
            *layer = if self.over { c.over(*layer) } else { *layer + c };
        }
        let acc = acc.over(mirror);
        match self.back {
            Some((side, k)) => acc.over(frame(side).get(x, y).scale(k)),
            None => acc,
        }
    }
}

/// Where a 3D transition is built: along its motion (the width of the frame, or its height when
/// `vertical`), across it, and in depth (away from the viewer), from the center of the frame, in
/// pixels.
struct Space {
    vertical: bool,
    w: f32,
    h: f32,
    /// Everything pushed away from the viewer by this much (the camera pulling back).
    push: f32,
}

impl Space {
    /// The space of a motion toward `direction`, and its sign: 1 when `a` leaves toward the left
    /// or the top.
    fn of(direction: Direction, w: f32, h: f32) -> (Space, f32) {
        let (vertical, sign) = match direction {
            Direction::Left | Direction::UpLeft | Direction::DownLeft => (false, 1.0),
            Direction::Right | Direction::UpRight | Direction::DownRight => (false, -1.0),
            Direction::Up => (true, 1.0),
            Direction::Down => (true, -1.0),
        };
        (Space { vertical, w, h, push: 0.0 }, sign)
    }

    /// Lengths along the motion and across it.
    fn sides(&self) -> (f32, f32) {
        if self.vertical { (self.h, self.w) } else { (self.w, self.h) }
    }

    /// From this space to the frame's (x, y, z).
    fn frame(&self, v: V3) -> V3 {
        if self.vertical { [v[1], v[0], v[2]] } else { v }
    }

    /// A picture in this space: its pixel (0, 0) at `o`, then `um` per pixel along the motion and
    /// `un` across it; it shows its pixels from `clip[0]` to `clip[1]` along the motion. None when
    /// it is seen edge-on or from behind.
    fn card(&self, src: Side, o: V3, um: V3, un: V3, clip: [f32; 2], opacity: f32) -> Option<Card> {
        let (o, um, un) = (add3(self.frame(o), [0.0, 0.0, self.push]), self.frame(um), self.frame(un));
        let (u, v, clip) = if self.vertical {
            (un, um, [NO_CLIP[0], NO_CLIP[1], clip[0], clip[1]])
        } else {
            (um, un, [clip[0], clip[1], NO_CLIP[0], NO_CLIP[1]])
        };
        self.place(src, o, u, v, clip, opacity, 0.0)
    }

    /// The reflection of `card` in the floor (the plane of the bottom edge of the frame), showing
    /// `strength` of it at the floor.
    fn reflect(&self, card: &Card, strength: f32) -> Option<Card> {
        let point = |p: V3| [p[0], self.h - p[1], p[2]];
        let vector = |p: V3| [p[0], -p[1], p[2]];
        self.place(card.src, point(card.o), vector(card.u), vector(card.v), card.clip, card.opacity, strength)
    }

    /// A card from its place in the frame's space: pixel (0, 0) at `o`, then `u` and `v` per
    /// pixel; `fade` > 0 for a reflection (mirrored, it is seen from its other side).
    #[allow(clippy::too_many_arguments)]
    fn place(&self, src: Side, o: V3, u: V3, v: V3, clip: [f32; 4], opacity: f32, fade: f32) -> Option<Card> {
        let d = CAMERA * self.w.max(self.h);
        let n = cross3(u, v);
        let to_eye = [-o[0], -o[1], -d - o[2]];
        let facing = -dot3(n, to_eye) / (dot3(n, n) * dot3(to_eye, to_eye)).sqrt();
        let facing = if fade > 0.0 { -facing } else { facing };
        if facing.is_nan() || facing <= 1e-3 {
            return None;
        }
        // Frame ← picture: (x·w, y·w, w) = M·(px, py, 1), w the depth from the eye.
        let (cx, cy) = (self.w / 2.0, self.h / 2.0);
        let depth = o[2] + d;
        let h = invert3([
            [d * u[0] + cx * u[2], d * v[0] + cx * v[2], d * o[0] + cx * depth],
            [d * u[1] + cy * u[2], d * v[1] + cy * v[2], d * o[1] + cy * depth],
            [u[2], v[2], depth],
        ])?;
        Some(Card { src, shade: 0.4 + 0.6 * n[2].abs() / dot3(n, n).sqrt(), opacity, clip, h, o, u, v, n: unit3(n), fade })
    }
}

/// Page curl at one instant: the direction the page goes (unit), where the fold is along it
/// (pixels from the center of the frame), the radius of the roll, and the strength of its shadow.
struct Curl {
    dx: f32,
    dy: f32,
    c: f32,
    r: f32,
    shadow: f32,
}

fn curl_stage(direction: Direction, radius: f32, p: f32, wf: f32, hf: f32) -> Curl {
    let (ox, oy) = direction.offset(wf, hf);
    let n = (ox * ox + oy * oy).sqrt();
    let (dx, dy) = (ox / n, oy / n);
    let reach = (dx.abs() * wf + dy.abs() * hf) / 2.0;
    let r = (radius * hf).max(1.0);
    // From the edge where the page starts to lift, until the roll has left the frame.
    let c = -reach + smooth(p) * (2.0 * reach + r);
    let shadow = ((c + reach) / r).clamp(0.0, 1.0) * ((reach + r - c) / r).clamp(0.0, 1.0);
    Curl { dx, dy, c, r, shadow }
}

impl Curl {
    /// The part of the page already lifted (before the fold) is rolled on a cylinder, then lies
    /// on top of the rest, face down.
    fn pixel(&self, a: &Frame, b: &Frame, x: u32, y: u32, wf: f32, hf: f32) -> Rgba {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let s = (px - wf / 2.0) * self.dx + (py - hf / 2.0) * self.dy;
        // The point of the page that lay at `u` along the motion before it lifted.
        let page = |u: f32| a.sample(px + (u - s) * self.dx, py + (u - s) * self.dy);
        if s >= self.c {
            return paper_back(page(2.0 * self.c - PI * self.r - s), 1.0).over(a.get(x, y));
        }
        let k = 1.0 - 0.5 * self.shadow * (-(self.c - self.r - s).max(0.0) / (0.5 * self.r)).exp();
        let under = b.get(x, y);
        let mut out = Rgba { r: under.r * k, g: under.g * k, b: under.b * k, a: under.a };
        // On the roll: the front of the page underneath, its back on top.
        let cov = (s - (self.c - self.r) + 0.5).clamp(0.0, 1.0);
        if cov > 0.0 {
            let t = ((self.c - s) / self.r).min(1.0).asin();
            let front = page(self.c - self.r * t);
            let k = (0.6 + 0.4 * t.cos()) * cov;
            out = Rgba { r: front.r * k, g: front.g * k, b: front.b * k, a: front.a * cov }.over(out);
            let t2 = PI - t;
            out = paper_back(page(self.c - self.r * t2), 0.6 - 0.4 * t2.cos()).scale(cov).over(out);
        }
        out
    }
}

/// The back of a page: its picture seen through white paper (`paper_back` in WGSL).
fn paper_back(c: Rgba, shade: f32) -> Rgba {
    let paper = |v: f32| (v * 0.35 + 0.6 * c.a) * shade;
    Rgba { r: paper(c.r), g: paper(c.g), b: paper(c.b), a: c.a }
}

/// Tiles: how long one takes to turn over or shrink, as a fraction of the transition.
const TILE_TIME: f32 = 0.4;
/// Turning tiles: the distance of the camera of each one, in tiles (`case 24` in WGSL).
const TILE_CAMERA: f32 = 2.0;

/// The squares of tile transitions.
struct TileGrid {
    cell: u32,
    cols: u32,
    rows: u32,
    order: TileOrder,
    flip: bool,
}

impl TileGrid {
    fn new(columns: u32, order: TileOrder, flip: bool, w: u32, h: u32) -> TileGrid {
        let cell = checker_cell(columns, w as f32);
        TileGrid { cell, cols: w.div_ceil(cell), rows: h.div_ceil(cell), order, flip }
    }

    /// When the tile (tx, ty) starts, from 0 to 1 (`tile_start` in WGSL).
    fn start(&self, tx: u32, ty: u32) -> f32 {
        match self.order {
            TileOrder::Random => (cell_noise(tx, ty, 0x2c1b_3c6d) >> 8) as f32 / 16_777_216.0,
            TileOrder::Diagonal => (tx + ty) as f32 / ((self.cols + self.rows).max(3) - 2) as f32,
            TileOrder::FromCenter => {
                let (u, v) = (tx as f32 + 0.5 - self.cols as f32 / 2.0, ty as f32 + 0.5 - self.rows as f32 / 2.0);
                let (fu, fv) = (self.cols as f32 / 2.0, self.rows as f32 / 2.0);
                ((u * u + v * v).sqrt() / (fu * fu + fv * fv).sqrt()).min(1.0)
            }
        }
    }

    fn pixel(&self, a: &Frame, b: &Frame, p: f32, x: u32, y: u32) -> Rgba {
        let (tx, ty) = (x / self.cell, y / self.cell);
        let q = ((p - self.start(tx, ty) * (1.0 - TILE_TIME)) / TILE_TIME).clamp(0.0, 1.0);
        let cell = self.cell as f32;
        let half = cell / 2.0;
        let (cx, cy) = ((tx as f32 + 0.5) * cell, (ty as f32 + 0.5) * cell);
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        if self.flip {
            // Turns around its vertical axis, seen in perspective from its own camera and pushed
            // back as it turns so that it never leaves its square: its left edge keeps its
            // height, the right one goes away; darker as it turns, then its other side.
            let th = PI * smooth(q);
            let (s, k) = (th.sin(), th.cos());
            let ak = k.abs();
            let d = TILE_CAMERA * cell;
            let (u, v) = (px - cx, py - cy);
            let den = k * d - u * s;
            if den.abs() < 1e-6 {
                return Rgba::TRANSPARENT;
            }
            // Where on the tile (from its center) the pixel lands, and the tile's edges on screen.
            let xs = u * (d + half * s) / den;
            let depth = d + half * s + xs.clamp(-half, half) * s;
            let ys = v * depth / d;
            let (e1, e2) = (-half * k, half * k * d / (d + 2.0 * half * s));
            let yh = half * d / depth;
            let cov = cover(u, e1.min(e2), e1.max(e2)) * cover(v, -yh, yh) * (ak * cell).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return Rgba::TRANSPARENT;
            }
            let c = if k >= 0.0 { a.sample(cx + xs, cy + ys) } else { b.sample(cx - xs, cy + ys) };
            let sh = (0.55 + 0.45 * ak) * cov;
            Rgba { r: c.r * sh, g: c.g * sh, b: c.b * sh, a: c.a * cov }
        } else {
            let k = 1.0 - smooth(q);
            let cov = (half * k - (px - cx).abs() + 0.5).clamp(0.0, 1.0) * (half * k - (py - cy).abs() + 0.5).clamp(0.0, 1.0) * (k * cell).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return b.get(x, y);
            }
            b.get(x, y).lerp(a.sample(cx + (px - cx) / k, cy + (py - cy) / k), cov)
        }
    }
}

/// Light leak at one instant: how much of `b`, the strength of the light, and three soft lights
/// (center x, y in pixels, 1 / radius², color).
struct LeakStage {
    m: f32,
    gain: f32,
    blobs: [[f32; 6]; 3],
}

fn leak_stage(color: Rgba, strength: f32, seed: u32, p: f32, wf: f32, hf: f32) -> LeakStage {
    let env = (p * PI).sin().max(0.0);
    let rnd = |k: u32| (cell_noise(seed, k, 0x6a09_e667) >> 8) as f32 / 16_777_216.0;
    let c = [color.r, color.g, color.b];
    // The color, a deeper shade of it, and a hot one close to white.
    let tints = [c, [c[0] * 0.8, c[1] * 0.48, c[2] * 0.36], c.map(|v| (v + 1.0) * 0.3)];
    let blobs = std::array::from_fn(|i| {
        let k = 4 * i as u32;
        // Each light drifts sideways.
        let x = wf * (0.15 + 0.7 * rnd(k)) + wf * 1.4 * (rnd(k + 1) - 0.5) * (p - 0.5);
        let y = hf * (0.15 + 0.7 * rnd(k + 2));
        let radius = hf * (0.3 + 0.35 * rnd(k + 3));
        let t = tints[i];
        [x, y, 1.0 / (radius * radius), t[0], t[1], t[2]]
    });
    LeakStage { m: smooth(((p - 0.5) * 2.5 + 0.5).clamp(0.0, 1.0)), gain: 2.5 * strength * env * env, blobs }
}

/// Film burn at one instant: (where the burning front is on the heat field, from below 0 to above
/// 1; how strong the glow is).
fn burn_stage(p: f32) -> (f32, f32) {
    (-0.2 + 1.4 * p, (p * PI).sin().max(0.0))
}

/// Light sweep at one instant, in the coordinates of a linear wipe (fractions of the height).
struct SweepStage {
    sin: f32,
    cos: f32,
    edge: f32,
    width: f32,
    feather: f32,
    env: f32,
}

fn sweep_stage(angle: f32, width: f32, p: f32, wf: f32, hf: f32) -> SweepStage {
    let (sin, cos) = angle.to_radians().sin_cos();
    let width = width.max(1e-3);
    let feather = 1.2 * width;
    let reach = 0.5 * (cos.abs() * wf / hf + sin.abs());
    // The glow starts and ends off the picture.
    let margin = (feather / 2.0).max(2.5 * width);
    SweepStage { sin, cos, edge: -reach - margin + p * 2.0 * (reach + margin), width, feather, env: (4.0 * (p * PI).sin()).clamp(0.0, 1.0) }
}

/// Dots at one instant: feather (fraction of a cell), center, cell and distance to the farthest
/// corner (pixels), spread, border (fraction of a cell), and how far the sweep has gone.
struct DotsGeometry {
    f: f32,
    cx: f32,
    cy: f32,
    cell: f32,
    reach: f32,
    spread: f32,
    bw: f32,
    sweep: f32,
}

/// The radius a dot reaches at the end, in cells: past the corners of its cell.
const DOT_FULL: f32 = 0.7072;

#[allow(clippy::too_many_arguments)]
fn dots_geometry(size: f32, spread: f32, center: Center, border: f32, feather: f32, p: f32, wf: f32, hf: f32) -> DotsGeometry {
    let (cx, cy) = center_px(center, wf, hf);
    let cell = (size * hf).max(2.0);
    let f = feather.max(1e-4);
    DotsGeometry { f, cx, cy, cell, reach: far_corner(cx, cy, wf, hf), spread: spread.clamp(0.0, 0.9), bw: (border * hf / cell).min(0.5), sweep: p }
}

impl DotsGeometry {
    /// How far inside the dots the pixel center (`x`, `y`) is, in cells (> 0: `b`); the dots of
    /// the neighboring cells overlap it as they grow (`dots_edge` in WGSL).
    fn edge(&self, x: f32, y: f32) -> f32 {
        let (u, v) = ((x - self.cx) / self.cell, (y - self.cy) / self.cell);
        let (gu, gv) = (u.round(), v.round());
        let mut best = f32::NEG_INFINITY;
        for j in -1..=1 {
            for i in -1..=1 {
                let (du, dv) = (gu + i as f32, gv + j as f32);
                let near = ((du * du + dv * dv).sqrt() * self.cell / self.reach).min(1.0);
                let local = ((self.sweep - self.spread * near) / (1.0 - self.spread)).clamp(0.0, 1.0);
                let radius = -(self.f + self.bw) / 2.0 + local * (DOT_FULL + self.f + self.bw);
                let d = ((u - du) * (u - du) + (v - dv) * (v - dv)).sqrt();
                best = best.max(radius - d);
            }
        }
        best
    }
}

/// A kaleidoscope at one instant: how much of it shows, the crossfade inside it, its center
/// (pixels), how far it has turned (radians), half a segment (radians), the zoom.
struct KaleidoscopeStage {
    k: f32,
    m: f32,
    cx: f32,
    cy: f32,
    turn: f32,
    half: f32,
    zoom: f32,
}

fn kaleidoscope_stage(segments: u32, spin: f32, center: Center, p: f32, wf: f32, hf: f32) -> KaleidoscopeStage {
    let (cx, cy) = center_px(center, wf, hf);
    let k = smooth(((0.5 - (p - 0.5).abs()) / 0.3).clamp(0.0, 1.0));
    KaleidoscopeStage {
        k,
        m: smooth(((p - 0.5) / 0.2 + 0.5).clamp(0.0, 1.0)),
        cx,
        cy,
        turn: spin * TAU * (p - 0.5),
        half: PI / segments.max(1) as f32,
        zoom: 1.0 - 0.35 * k,
    }
}

impl KaleidoscopeStage {
    /// Where the kaleidoscope reads the pictures for pixel center (`x`, `y`): each segment
    /// mirrors the one above the center (`kaleidoscope_source` in WGSL).
    fn source(&self, x: f32, y: f32) -> (f32, f32) {
        let (dx, dy) = (x - self.cx, y - self.cy);
        let r = (dx * dx + dy * dy).sqrt() * self.zoom;
        let w = 2.0 * self.half;
        let t = dy.atan2(dx) + self.turn;
        let mut a = t - w * (t / w).floor();
        if a > self.half {
            a = w - a;
        }
        let angle = a - self.half / 2.0 - FRAC_PI_2;
        (self.cx + r * angle.cos(), self.cy + r * angle.sin())
    }
}

/// How far down each column of a drip has fallen (pixels): the columns start one after the
/// other along a random walk, then fall faster and faster, out of the frame at the end.
fn drip_drops(columns: u32, irregularity: f32, seed: u32, p: f32, hf: f32) -> Vec<f32> {
    let late = 0.4 * irregularity.clamp(0.0, 1.0);
    let mut walk = 0.5f32;
    (0..columns.max(1))
        .map(|c| {
            let r = hash_u32(c ^ hash_u32(seed.wrapping_mul(0x9e37_79b9))) as f32 / u32::MAX as f32;
            walk = (walk + (r - 0.5) * 0.45).clamp(0.0, 1.0);
            let t = ((p - late * walk) / (1.0 - late)).clamp(0.0, 1.0);
            t * t * (hf + 2.0)
        })
        .collect()
}

/// The column of a drip at pixel center `x`.
fn drip_column(x: f32, wf: f32, columns: u32) -> usize {
    ((x / wf * columns as f32).floor() as usize).min(columns.max(1) as usize - 1)
}

/// The crossfade of each channel of a color phase: red, green, blue, then alpha.
fn color_phase(spread: f32, reverse: bool, p: f32) -> [f32; 4] {
    let spread = spread.clamp(0.0, 0.9);
    let at = |i: f32| smooth(((p - spread * i / 2.0) / (1.0 - spread)).clamp(0.0, 1.0));
    let (r, g, b) = if reverse { (at(2.0), at(1.0), at(0.0)) } else { (at(0.0), at(1.0), at(2.0)) };
    [r, g, b, (r + g + b) / 3.0]
}

/// The lens flare transition at one instant: the crossfade, hidden by the light that burns the
/// frame in, the most around itself, at (`sx`, `sy`) (pixels).
struct FloodStage {
    m: f32,
    sx: f32,
    sy: f32,
    burn: f32,
}

fn flood_stage(center: Center, travel: f32, burn: f32, p: f32, wf: f32, hf: f32) -> FloodStage {
    let env = flare_rise(p);
    FloodStage { m: smooth(((p - 0.5) / 0.16 + 0.5).clamp(0.0, 1.0)), sx: (0.5 + center[0] + travel * (p - 0.5)) * wf, sy: (0.5 + center[1]) * hf, burn: 1.4 * burn * env * env * env }
}

/// How lit the flare of the transition is: whole at the cut.
fn flare_rise(p: f32) -> f32 {
    smooth(1.0 - (2.0 * p - 1.0).abs())
}

/// The former lens flare effect (`optics::LensFlare`), in pixels.
pub(crate) struct FlareStage {
    pub(crate) sx: f32,
    pub(crate) sy: f32,
    /// The core, halo, ring and streak, per channel.
    pub(crate) tint: [f32; 3],
    /// x, y, radius (pixels) and color of each ghost.
    pub(crate) ghosts: Vec<[f32; 6]>,
}

/// The ghosts of a lens flare: where along the line from the light to the center of the frame
/// (1: the center, 2: the light's mirror image), radius (× the height), color.
const GHOSTS: [(f32, f32, [f32; 3]); 6] = [
    (0.45, 0.035, [1.0, 0.7, 0.35]),
    (0.8, 0.018, [0.55, 1.0, 0.6]),
    (1.3, 0.07, [0.45, 0.6, 1.0]),
    (1.55, 0.025, [1.0, 0.9, 0.5]),
    (1.9, 0.12, [0.6, 0.45, 1.0]),
    (2.4, 0.05, [1.0, 0.5, 0.4]),
];

pub(crate) fn still_flare(center: Center, color: Rgba, k: f32, wf: f32, hf: f32) -> FlareStage {
    let (sx, sy) = ((0.5 + center[0]) * wf, (0.5 + center[1]) * hf);
    let tint = [color.r, color.g, color.b].map(|c| c * k);
    let ghosts = GHOSTS
        .iter()
        .map(|&(t, radius, g)| {
            let (x, y) = (sx + (wf / 2.0 - sx) * t, sy + (hf / 2.0 - sy) * t);
            let [r, gg, b] = [0, 1, 2].map(|c| 0.6 * k * g[c] * (0.5 + 0.5 * [color.r, color.g, color.b][c]));
            [x, y, radius * hf, r, gg, b]
        })
        .collect();
    FlareStage { sx, sy, tint, ghosts }
}

impl FlareStage {
    /// The light added at pixel center (`x`, `y`), per channel (`flare_light` in WGSL).
    pub(crate) fn light(&self, x: f32, y: f32, hf: f32) -> [f32; 3] {
        let (dx, dy) = ((x - self.sx) / hf, (y - self.sy) / hf);
        let r = (dx * dx + dy * dy).sqrt();
        let core = 4.0 * (-(r / 0.04) * (r / 0.04)).exp();
        let halo = 0.9 * (-(r / 0.3) * (r / 0.3)).exp();
        let ring = 0.2 * (-((r - 0.35) / 0.015) * ((r - 0.35) / 0.015)).exp();
        let streak = 1.5 * (-(dy / 0.006) * (dy / 0.006)).exp() * (-dx.abs() / 0.7).exp();
        let glow = core + halo + ring + streak;
        let mut k = self.tint.map(|t| t * glow);
        for g in &self.ghosts {
            let d = ((x - g[0]) * (x - g[0]) + (y - g[1]) * (y - g[1])).sqrt();
            let disk = smooth(((g[2] - d) / (0.35 * g[2])).clamp(0.0, 1.0));
            for c in 0..3 {
                k[c] += g[3 + c] * disk;
            }
        }
        k
    }
}

/// Light rays: how many samples toward the light each pixel adds up.
const RAY_STEPS: u32 = 24;

/// Light rays at one instant: the crossfade, the light (pixels), how far toward it each pixel
/// gathers, from what brightness, and how strongly.
struct RaysStage {
    m: f32,
    sx: f32,
    sy: f32,
    reach: f32,
    threshold: f32,
    gain: f32,
}

fn rays_stage(center: Center, length: f32, strength: f32, p: f32, wf: f32, hf: f32) -> RaysStage {
    let env = smooth(1.0 - (2.0 * p - 1.0).abs());
    let threshold = 0.7 - 0.3 * env;
    RaysStage {
        m: smooth(((p - 0.5) / 0.3 + 0.5).clamp(0.0, 1.0)),
        sx: (0.5 + center[0]) * wf,
        sy: (0.5 + center[1]) * hf,
        reach: length * (0.25 + 0.75 * env),
        threshold,
        // The sum of the weights is about half the steps.
        gain: 5.0 * strength * env / (RAY_STEPS as f32 * 0.5 * (1.0 - threshold)),
    }
}

/// Strobe: the flashes fill the middle 60 % of the transition, one at each cut, and `b` shows
/// between every other pair of cuts.
fn strobe_stage(flashes: u32, strength: f32, p: f32) -> FlashStage {
    let segments = (2 * flashes.max(1) - 1) as f32;
    let t = (p - 0.2) / 0.6;
    if !(0.0..1.0).contains(&t) {
        return FlashStage { gain: 0.0, lift: 0.0, m: if t >= 1.0 { 1.0 } else { 0.0 } };
    }
    let k = (t * segments).floor();
    // Each cut flashes, then the light falls off.
    let fall = 1.0 - (t * segments - k);
    let f3 = fall * fall * fall;
    FlashStage { gain: (strength * 1.5 * f3).exp2() - 1.0, lift: 0.3 * strength * f3 * f3, m: if (k as u32) % 2 == 0 { 1.0 } else { 0.0 } }
}

/// Falls and bounces three times on the far edge: (position from 0 to 1, speed).
fn bounce(t: f32) -> (f32, f32) {
    const N: f32 = 7.5625;
    const D: f32 = 2.75;
    let (c, rest) = if t < 1.0 / D {
        (0.0, 0.0)
    } else if t < 2.0 / D {
        (1.5 / D, 0.75)
    } else if t < 2.5 / D {
        (2.25 / D, 0.9375)
    } else {
        (2.625 / D, 0.984_375)
    };
    let u = t - c;
    (N * u * u + rest, (2.0 * N * u).abs())
}

/// Swirl and lens: each pixel reads the pictures turned by `twist` × (1 − r/R)² and pulled toward
/// the center by `k` × (1 − (r/R)²), r being its distance from the center and R the farthest
/// corner's.
struct Warp {
    twist: f32,
    k: f32,
    radius: f32,
    m: f32,
    cx: f32,
    cy: f32,
}

impl Warp {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        let (u, v) = (x - self.cx, y - self.cy);
        let q = ((u * u + v * v).sqrt() / self.radius).min(1.0);
        let t = 1.0 - q;
        let angle = self.twist * t * t;
        let (sin, cos) = (angle.sin(), angle.cos());
        let g = 1.0 - self.k * (1.0 - q * q);
        (self.cx + g * (u * cos - v * sin), self.cy + g * (u * sin + v * cos))
    }
}

/// RGB split at one instant: the offset of red (blue goes the other way), its extra zoom, and how
/// much of `b`.
struct SplitStage {
    dx: f32,
    dy: f32,
    zoom: f32,
    m: f32,
}

fn split_stage(amount: f32, angle: f32, p: f32, wf: f32) -> SplitStage {
    let env = (p * PI).sin().max(0.0);
    let (sin, cos) = angle.to_radians().sin_cos();
    let d = amount * 0.05 * wf * env * env;
    SplitStage { dx: d * cos, dy: d * sin, zoom: amount * 0.04 * env, m: smooth(((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0)) }
}

/// Ink: blots that spread from the center, their edge set by noise.
struct InkGeometry {
    size: f32,
    salt: u32,
    cx: f32,
    cy: f32,
    inv_reach: f32,
    bw: f32,
}

impl InkGeometry {
    fn new(size: f32, center: Center, border: f32, seed: u32, wf: f32, hf: f32) -> InkGeometry {
        let (cx, cy) = center_px(center, wf, hf);
        let inv_reach = 1.0 / far_corner(cx, cy, wf, hf);
        InkGeometry { size, salt: seed.wrapping_mul(4), cx, cy, inv_reach, bw: border * hf * inv_reach * 0.6 }
    }

    /// When the pixel centered at (x, y) turns to `b`, from 0 to 1.
    fn threshold(&self, x: f32, y: f32, hf: f32) -> f32 {
        let (u, v) = (x - self.cx, y - self.cy);
        0.6 * (u * u + v * v).sqrt() * self.inv_reach + 0.4 * fbm(x / hf * self.size, y / hf * self.size, self.salt)
    }
}

/// Honeycomb: how long a cell takes to open, as a fraction of the transition.
const HEX_TIME: f32 = 0.35;

/// Hexagonal cells: each pixel belongs to the nearest center of a triangular grid. Everything
/// is counted in whole pixels, so that both engines find the same cell (`hex_cell` in WGSL).
struct HexGrid {
    dx: i32,
    dy: i32,
    from_center: bool,
    wf: f32,
    hf: f32,
    inv_far: f32,
    /// Border, in the unit of the distance from a center (1 on the edge of a cell).
    bw: f32,
}

impl HexGrid {
    fn new(size: f32, from_center: bool, border: f32, w: u32, h: u32) -> HexGrid {
        let (wf, hf) = (w as f32, h as f32);
        let dx = 2 * ((size * hf / 2.0).round() as i32).max(1);
        let dy = ((dx as f32 * 0.866).round() as i32).max(1);
        HexGrid { dx, dy, from_center, wf, hf, inv_far: 1.0 / (wf * wf / 4.0 + hf * hf / 4.0).sqrt(), bw: border * hf / (dx as f32 / 2.0) }
    }

    /// When the cell of pixel (x, y) opens (0 to 1), and how far the pixel is from its center
    /// (1 on its edge).
    fn at(&self, x: i32, y: i32) -> (f32, f32) {
        let (dx, dy) = (self.dx, self.dy);
        let mut best = (i32::MAX, 0, 0, 0, 0);
        let r0 = y / dy;
        for r in r0..=r0 + 1 {
            // Every other row is shifted by half a cell.
            let shift = (r & 1) * dx / 2;
            let c0 = (x - shift + dx) / dx - 1;
            for c in c0..=c0 + 1 {
                let (hx, hy) = (c * dx + shift, r * dy);
                let d2 = (x - hx) * (x - hx) + (y - hy) * (y - hy);
                if d2 < best.0 {
                    best = (d2, c, r, hx, hy);
                }
            }
        }
        let (_, c, r, hx, hy) = best;
        let t = if self.from_center {
            let (u, v) = (hx as f32 - self.wf / 2.0, hy as f32 - self.hf / 2.0);
            ((u * u + v * v).sqrt() * self.inv_far).min(1.0)
        } else {
            (cell_noise(c as u32, r as u32, 0x68e3_1da4) >> 8) as f32 / 16_777_216.0
        };
        // Distance to the three pairs of sides of the cell.
        let (u, v, fx, fy) = ((x - hx) as f32, (y - hy) as f32, dx as f32, dy as f32);
        let n = (fx * fx / 4.0 + fy * fy) / 2.0;
        let d = (2.0 * u.abs() / fx).max((u * fx / 2.0 + v * fy).abs().max((u * fx / 2.0 - v * fy).abs()) / n);
        (t, d)
    }
}

/// Smooth cut: where the motion does not explain the pictures (a face that turned), the dissolve
/// takes this part of the transition, around its middle, instead of all of it: a quick change
/// reads better than two faces superimposed.
pub(crate) const MISS_SHARP: f32 = 0.3;

/// The frame a fraction `p` of the way from `a` to `b`, two neighboring frames of a clip (same
/// size): the smooth cut's morph with the whole motion followed, whatever the flow's trust (a
/// thin hand that turns explains little of the picture, yet it is all the motion there is).
/// Where the motion explains nothing (what was hidden, a cut in the source), the nearest frame
/// takes over around the middle ([`MISS_SHARP`]) instead of a double image. On the GPU: the
/// `transition` kernel with [`interpolate_params`].
pub fn interpolate(a: &Frame, b: &Frame, p: f32) -> Frame {
    let (fw, fh) = flow_size(a.width(), a.height());
    interpolate_along(a, b, p, &Flow::between(&a.downscale(fw, fh), &b.downscale(fw, fh)))
}

/// [`interpolate`] along a flow already estimated between `a` and `b` (reduced to [`flow_size`]).
pub fn interpolate_along(a: &Frame, b: &Frame, p: f32, flow: &Flow) -> Frame {
    let (w, h) = a.size();
    morph(a, b, flow, &Morph::new(flow, 1.0, p, w as f32, h as f32))
}

/// Settings and table of the `transition` kernel for [`interpolate`], along `flow` (estimated
/// between both frames reduced to [`flow_size`]).
pub fn interpolate_params(p: f32, flow: &Flow) -> (Vec<f32>, Vec<f32>) {
    (vec![37.0, p, flow.width as f32, flow.height as f32, 1.0, MISS_SHARP], flow.table())
}

/// `a` and `b` each moved along `flow` to the instant of `g`, and dissolved (`case 37` in WGSL).
fn morph(a: &Frame, b: &Frame, flow: &Flow, g: &Morph) -> Frame {
    let (w, h) = a.size();
    par_frame(w, h, |x, y| g.pixel(a, b, flow, x as f32 + 0.5, y as f32 + 0.5))
}

/// Smooth cut at one instant: how the flow grid maps to the frame, and how much of the motion is
/// followed (`k`: the setting times the flow's trust; all of it between two frames of a clip).
pub(crate) struct Morph {
    sx: f32,
    sy: f32,
    k: f32,
    p: f32,
}

impl Morph {
    pub(crate) fn new(flow: &Flow, k: f32, p: f32, wf: f32, hf: f32) -> Morph {
        Morph { sx: wf / flow.width as f32, sy: hf / flow.height as f32, k, p }
    }

    /// The pixel centered at (`px`, `py`): `a` and `b` each moved to this instant, and dissolved
    /// (`morph_pixel` in WGSL).
    pub(crate) fn pixel(&self, a: &Frame, b: &Frame, flow: &Flow, px: f32, py: f32) -> Rgba {
        let p = self.p;
        let f = self.motion(flow, px, py);
        let weight = self.weight(flow, px, py, f);
        a.sample_mirror(px - p * f[0], py - p * f[1]).lerp(b.sample_mirror(px + (1.0 - p) * f[0], py + (1.0 - p) * f[1]), weight)
    }

    /// Motion in pixels of the point seen at (x, y) at this instant. The flow lives on the
    /// picture halfway: the point is looked up where it was then, by two fixed-point steps
    /// (`case 37` in WGSL, the same operations).
    fn motion(&self, flow: &Flow, x: f32, y: f32) -> [f32; 2] {
        let look = |x: f32, y: f32| {
            let g = flow.at(x / self.sx - 0.5, y / self.sy - 0.5);
            [g[0] * self.sx * self.k, g[1] * self.sy * self.k]
        };
        let mut f = look(x, y);
        for _ in 0..2 {
            f = look(x - (self.p - 0.5) * f[0], y - (self.p - 0.5) * f[1]);
        }
        f
    }

    /// How far the dissolve is at (x, y), which moves by `f`: the progress, sooner over where
    /// the motion leaves something unexplained ([`MISS_SHARP`]; WGSL `case 37`, the same
    /// operations).
    fn weight(&self, flow: &Flow, x: f32, y: f32, f: [f32; 2]) -> f32 {
        let miss = flow.miss_at((x - (self.p - 0.5) * f[0]) / self.sx - 0.5, (y - (self.p - 0.5) * f[1]) / self.sy - 0.5) * self.k;
        let q = ((self.p - 0.5) / MISS_SHARP + 0.5).clamp(0.0, 1.0);
        // Before `a` or past `b` (motion blur): that picture alone.
        let p = self.p.clamp(0.0, 1.0);
        p + (q * q * (3.0 - 2.0 * q) - p) * miss
    }
}

/// Liquid at one instant: (the largest displacement in pixels, how far the waves have flowed).
fn liquid_stage(amount: f32, p: f32, hf: f32) -> (f32, f32) {
    (amount * 0.06 * hf * (p * PI).sin().max(0.0), 2.0 * p)
}

/// Wind: the direction (unit, along an axis), the thickness of a band (pixels), how far apart
/// the bands leave, and how far they go (pixels).
struct WindStage {
    dx: f32,
    dy: f32,
    band: u32,
    spread: f32,
    travel: f32,
}

fn wind_stage(direction: Direction, spread: f32, wf: f32, hf: f32) -> WindStage {
    let (dx, dy) = match direction {
        Direction::Left | Direction::UpLeft | Direction::DownLeft => (-1.0, 0.0),
        Direction::Right | Direction::UpRight | Direction::DownRight => (1.0, 0.0),
        Direction::Up => (0.0, -1.0),
        Direction::Down => (0.0, 1.0),
    };
    WindStage { dx, dy, band: ((hf / 100.0).round() as u32).max(1), spread: spread.clamp(0.0, 0.8), travel: if dx == 0.0 { hf } else { wf } }
}

/// Wind: samples along the streak of each band (`case 34` in WGSL).
const WIND_TAPS: u32 = 16;

/// Slices: the last strip starts when the first one is halfway.
const SLICE_SPREAD: f32 = 0.5;

/// Star: its inner corners at half the radius of its points.
const STAR_INNER: f32 = 0.5;

/// Star or heart: the distance of a pixel from the center, in the unit of the shape (1 on the
/// shape of size 1); `u`, `v` from the center, y down (`shape_gauge` in WGSL).
fn shape_gauge(star: bool, points: f32, ratio: f32, u: f32, v: f32) -> f32 {
    if star {
        let sector = TAU / points;
        // A point up, then the angle folded on the nearest point.
        let th = u.atan2(-v);
        let ph = th - sector * (th / sector).floor();
        let fold = sector / 2.0 - (ph - sector / 2.0).abs();
        (u * u + v * v).sqrt() * (fold.cos() + fold.sin() * ratio)
    } else {
        // A square on its corner, with two disks on its upper sides (y up).
        let (x, y) = (u, -v);
        let diamond = (x - y).max(-x - y).max((2.5 * (x + y)).max(2.5 * (y - x)));
        diamond.min(disk_gauge(x, y, 0.35, 0.05).min(disk_gauge(x, y, -0.35, 0.05)))
    }
}

/// The disk of radius 0.495 around (cx, cy), seen from the origin (`disk_gauge` in WGSL).
fn disk_gauge(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    let qc = x * cx + y * cy;
    ((qc * qc + 0.120_025 * (x * x + y * y)).sqrt() - qc) / 0.120_025
}

/// A star or a heart wipe: its center, and the size at which it covers the frame.
struct ShapeGeometry {
    code: f32,
    points: f32,
    ratio: f32,
    cx: f32,
    cy: f32,
    inv_reach: f32,
    bw: f32,
}

impl ShapeGeometry {
    fn new(shape: Shape, center: Center, border: f32, wf: f32, hf: f32) -> ShapeGeometry {
        let (cx, cy) = center_px(center, wf, hf);
        let (code, points) = match shape {
            Shape::Star { points } => (0.0, points.max(3) as f32),
            Shape::Heart => (1.0, 5.0),
        };
        let (s, c) = (PI / points).sin_cos();
        let ratio = (1.0 - STAR_INNER * c) / (STAR_INNER * s);
        // The farthest point of the frame, in the unit of the shape: on one of its edges.
        let mut reach = 1e-3f32;
        for k in 0..=256 {
            let t = k as f32 / 256.0;
            for (x, y) in [(t * wf, 0.0), (t * wf, hf), (0.0, t * hf), (wf, t * hf)] {
                reach = reach.max(shape_gauge(code == 0.0, points, ratio, x - cx, y - cy));
            }
        }
        let inv_reach = 1.0 / (reach * 1.02);
        ShapeGeometry { code, points, ratio, cx, cy, inv_reach, bw: border * hf * inv_reach }
    }

    fn distance(&self, x: f32, y: f32) -> f32 {
        shape_gauge(self.code == 0.0, self.points, self.ratio, x - self.cx, y - self.cy) * self.inv_reach
    }
}

/// One of the two pictures of a transition.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Side {
    A,
    B,
}

/// A pass of motion blur after the first pass of a transition (`smear` in WGSL). Each sample
/// reads the previous pass through an affine map of the pixel center (x, y):
/// `x' = m[0]·x + m[1]·y + m[4]`, `y' = m[2]·x + m[3]·y + m[5]`; the samples are averaged.
#[derive(Clone, Debug, PartialEq)]
pub struct SmearPass {
    pub width: u32,
    pub height: u32,
    pub taps: Vec<[f32; 6]>,
    /// Outside the previous picture: its mirror image (true), or transparent.
    pub mirror: bool,
    /// Laid under the result: the picture that stays still during a slide (last pass only).
    pub under: Option<Side>,
}

impl SmearPass {
    /// Settings of the `smear` kernel (after `K`: samples, mirror, under) and its table.
    pub fn kernel_params(&self) -> (Vec<f32>, Vec<f32>) {
        let flag = |b: bool| if b { 1.0 } else { 0.0 };
        (vec![self.taps.len() as f32, flag(self.mirror), flag(self.under.is_some())], self.taps.iter().flatten().copied().collect())
    }

    /// The pass on the processor; `under`: the still picture, if [`SmearPass::under`] names one.
    pub fn apply(&self, src: &Frame, under: Option<&Frame>) -> Frame {
        let n = self.taps.len() as f32;
        par_frame(self.width, self.height, |x, y| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut acc = Rgba::TRANSPARENT;
            for m in &self.taps {
                let (sx, sy) = (m[0] * px + m[1] * py + m[4], m[2] * px + m[3] * py + m[5]);
                acc = acc + if self.mirror { src.sample_mirror(sx, sy) } else { src.sample(sx, sy) };
            }
            let c = acc.scale(1.0 / n);
            match under {
                Some(u) => c.over(u.get(x, y)),
                None => c,
            }
        })
    }
}

/// Frame computed pixel by pixel, on all the cores when it is large.
pub(crate) fn par_frame(w: u32, h: u32, f: impl Fn(u32, u32) -> Rgba + Sync) -> Frame {
    let mut out = Frame::new(w, h);
    if w == 0 {
        return out;
    }
    let row = w as usize;
    crate::secondary::par_chunks(out.pixels_mut(), row, |start, chunk| {
        for (k, px) in chunk.iter_mut().enumerate() {
            let i = start + k;
            *px = f((i % row) as u32, (i / row) as u32);
        }
    });
    out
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
    /// What the GPU engine then lays over the picture of [`TransitionFx::builtin`].
    fn over(&self, _p: &Params, _ctx: &FxContext, _progress: f32, _w: u32, _h: u32) -> Option<FxKernel> {
        None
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

/// The lens flare transition: a flare of Open Flare lights up, goes across and burns the frame in,
/// which hides the cut. Its values hold which one ([`flare::carried`]): one of the library, or the
/// elements of one of the user's.
#[derive(Debug)]
struct FlareTransition;

impl FlareTransition {
    fn flare(p: &Params, ctx: &FxContext, progress: f32, w: u32, h: u32) -> Option<flare::Flare> {
        let q = progress.clamp(0.0, 1.0);
        let lit = flare_rise(q) * p.float("strength", ctx.time);
        if lit <= 1e-3 {
            return None;
        }
        let mut v = flare::carried(p.values());
        let c = center(p, ctx);
        let x = c[0] + p.float("travel", ctx.time) / 100.0 * (q - 0.5);
        for (id, value) in [("center_x", x * 100.0), ("center_y", c[1] * 100.0), ("lens_x", 0.0), ("lens_y", 0.0), ("intensity", lit * 100.0), ("size", p.float("size", ctx.time))] {
            v.insert(id.to_owned(), value.into());
        }
        v.insert("blend".to_owned(), ParamValue::Choice(0));
        let color = p.color("color");
        if let Some(ParamValue::Color(t)) = v.get_mut("tint") {
            (0..3).for_each(|i| t[i] *= color[i]);
        } else {
            v.insert("tint".to_owned(), ParamValue::Color(color));
        }
        let f = flare::layout(&Params::new(flare::OpenFlare::INFO.params, &v), ctx, w, h);
        (!f.shapes.is_empty()).then_some(f)
    }
}

impl TransitionFx for FlareTransition {
    fn info(&self) -> &'static PluginInfo {
        &LENS_FLARE
    }
    fn apply(&self, a: &Frame, b: &Frame, progress: f32, p: &Params, ctx: &FxContext) -> Frame {
        let out = self.builtin(p, ctx).expect("a dissolve").apply(a, b, progress);
        match Self::flare(p, ctx, progress, out.width(), out.height()) {
            Some(f) => flare::draw(&out, &f),
            None => out,
        }
    }
    fn builtin(&self, p: &Params, ctx: &FxContext) -> Option<Transition> {
        let (c, own) = (p.color("color"), flare::hue_of(&flare::carried(p.values())));
        let burn = p.float("burn", ctx.time) / 100.0 * p.float("strength", ctx.time).min(1.5);
        Some(Transition::LensFlare { center: center(p, ctx), travel: p.float("travel", ctx.time) / 100.0, color: Rgba::rgb(c[0] * own[0], c[1] * own[1], c[2] * own[2]), burn })
    }
    fn over(&self, p: &Params, ctx: &FxContext, progress: f32, w: u32, h: u32) -> Option<FxKernel> {
        Self::flare(p, ctx, progress, w, h).map(|f| flare::kernel(&f, w, h))
    }
}

/// Id of the default transition of an overlap.
pub const CROSSFADE_ID: &str = "rveg.crossfade";
pub const SMOOTH_CUT_ID: &str = "rveg.smooth_cut";

const DISSOLVE: &str = n_("Dissolve");
const WIPE: &str = n_("Wipe");
const MOTION: &str = n_("Motion");
const STYLIZED: &str = n_("Stylize");
const THREE_D: &str = n_("3D");
const LIGHT: &str = n_("Light");

const fn feather(default: f32) -> ParamSpec {
    ParamSpec::float("feather", n_("Feather"), "", 0.0, 1.0, default)
}

/// Settings shared by several transitions.
const CENTER_X: ParamSpec = ParamSpec::float("center_x", n_("Center X"), "%", -50.0, 50.0, 0.0);
const CENTER_Y: ParamSpec = ParamSpec::float("center_y", n_("Center Y"), "%", -50.0, 50.0, 0.0);
const BORDER: ParamSpec = ParamSpec::float("border", n_("Border"), "%", 0.0, 5.0, 0.0);
const BORDER_COLOR: ParamSpec = ParamSpec::color("border_color", n_("Border color"), [1.0, 1.0, 1.0, 1.0]);
const REVERSE: ParamSpec = ParamSpec::toggle("reverse", n_("Reverse"), false);
const PULL_BACK: ParamSpec = ParamSpec::float("pull_back", n_("Pull back"), "%", 0.0, 100.0, 0.0);
const REFLECTION: ParamSpec = ParamSpec::float("reflection", n_("Reflection"), "%", 0.0, 100.0, 0.0);
const GLOSS: ParamSpec = ParamSpec::float("gloss", n_("Gloss"), "%", 0.0, 100.0, 0.0);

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
static SMOOTH_CUT: PluginInfo = PluginInfo {
    id: SMOOTH_CUT_ID,
    name: n_("Smooth cut"),
    category: DISSOLVE,
    params: &[ParamSpec::float("amount", n_("Morph"), "%", 0.0, 100.0, 100.0)],
};
static FLASH: PluginInfo = PluginInfo {
    id: "rveg.flash",
    name: n_("Flash"),
    category: LIGHT,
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
    params: &[
        ParamSpec::count("blades", n_("Blades"), 1.0, 12.0, 1.0),
        ParamSpec::float("feather", n_("Feather"), "", 0.0, 0.5, 0.02),
        CENTER_X,
        CENTER_Y,
        BORDER,
        BORDER_COLOR,
        REVERSE,
    ],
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
/// Motion blur of a push, slide or whip pan: 0 (none) to 1. Always smooth, whatever its length:
/// there is no quality setting.
const fn motion_blur(default: f32) -> ParamSpec {
    ParamSpec::float("blur", n_("Motion blur"), "", 0.0, 1.0, default)
}
static PUSH: PluginInfo = PluginInfo {
    id: "rveg.push",
    name: n_("Push"),
    category: MOTION,
    params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0), motion_blur(0.5)],
};
const SLIDES: &[&str] = &[n_("The new clip slides in"), n_("The old clip slides out")];
static SLIDE: PluginInfo = PluginInfo {
    id: "rveg.slide",
    name: n_("Slide"),
    category: MOTION,
    params: &[ParamSpec::choice("direction", n_("Direction"), SLIDE_DIRECTIONS, 0), ParamSpec::choice("motion", n_("Motion"), SLIDES, 0), motion_blur(0.5)],
};
static WHIP: PluginInfo = PluginInfo {
    id: "rveg.whip_pan",
    name: n_("Whip pan"),
    category: MOTION,
    params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0), motion_blur(0.6)],
};
static ZOOM: PluginInfo = PluginInfo {
    id: "rveg.zoom",
    name: n_("Zoom"),
    category: MOTION,
    params: &[ParamSpec::float("amount", n_("Intensity"), "", 0.0, 4.0, 1.4), CENTER_X, CENTER_Y, REVERSE],
};
static SPIN: PluginInfo = PluginInfo {
    id: "rveg.spin",
    name: n_("Spin"),
    category: MOTION,
    params: &[ParamSpec::float("turns", n_("Turns"), "", -3.0, 3.0, 1.0), ParamSpec::float("zoom", n_("Zoom"), "", 0.0, 3.0, 1.0), CENTER_X, CENTER_Y],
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
/// Places the lights, the patches, the blots: another value, another pattern.
const VARIATION: ParamSpec = ParamSpec::count("variation", n_("Variation"), 1.0, 50.0, 1.0);
static LIGHT_LEAK: PluginInfo = PluginInfo {
    id: "rveg.light_leak",
    name: n_("Light leak"),
    category: LIGHT,
    params: &[ParamSpec::color("color", n_("Color"), [1.0, 0.55, 0.2, 1.0]), ParamSpec::float("strength", n_("Intensity"), "", 0.0, 2.0, 1.0), VARIATION],
};
static FILM_BURN: PluginInfo = PluginInfo {
    id: "rveg.film_burn",
    name: n_("Film burn"),
    category: LIGHT,
    params: &[
        ParamSpec::color("color", n_("Color"), [1.0, 0.45, 0.1, 1.0]),
        ParamSpec::float("strength", n_("Intensity"), "", 0.0, 2.0, 1.0),
        ParamSpec::float("detail", n_("Detail"), "", 1.0, 10.0, 3.0),
        VARIATION,
    ],
};
static LIGHT_SWEEP: PluginInfo = PluginInfo {
    id: "rveg.light_sweep",
    name: n_("Light sweep"),
    category: LIGHT,
    params: &[
        ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 20.0),
        ParamSpec::float("width", n_("Width"), "%", 2.0, 60.0, 15.0),
        ParamSpec::color("color", n_("Color"), [1.0, 0.95, 0.85, 1.0]),
        ParamSpec::float("strength", n_("Intensity"), "", 0.0, 3.0, 1.2),
    ],
};
static STROBE: PluginInfo = PluginInfo {
    id: "rveg.strobe",
    name: n_("Strobe"),
    category: LIGHT,
    params: &[
        ParamSpec::count("flashes", n_("Flashes"), 1.0, 12.0, 3.0),
        ParamSpec::float("strength", n_("Strength"), "", 0.0, 4.0, 1.5),
        ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0]),
    ],
};
static DOTS: PluginInfo = PluginInfo {
    id: "rveg.dots",
    name: n_("Dots"),
    category: WIPE,
    params: &[
        ParamSpec::float("size", n_("Dot size"), "%", 2.0, 30.0, 9.0),
        ParamSpec::float("spread", n_("Spread"), "%", 0.0, 90.0, 60.0),
        ParamSpec::float("feather", n_("Feather"), "", 0.0, 0.5, 0.1),
        CENTER_X,
        CENTER_Y,
        BORDER,
        BORDER_COLOR,
        REVERSE,
    ],
};
static KALEIDOSCOPE: PluginInfo = PluginInfo {
    id: "rveg.kaleidoscope",
    name: n_("Kaleidoscope"),
    category: STYLIZED,
    params: &[ParamSpec::count("segments", n_("Segments"), 2.0, 16.0, 6.0), ParamSpec::float("spin", n_("Turns"), "", -2.0, 2.0, 0.25), CENTER_X, CENTER_Y],
};
static DRIP: PluginInfo = PluginInfo {
    id: "rveg.drip",
    name: n_("Drip"),
    category: MOTION,
    params: &[
        ParamSpec::count("columns", n_("Columns"), 4.0, 200.0, 48.0),
        ParamSpec::float("irregularity", n_("Irregularity"), "%", 0.0, 100.0, 60.0),
        ParamSpec::count("variation", n_("Variation"), 1.0, 99.0, 1.0),
        REVERSE,
    ],
};
const PHASE_ORDERS: &[&str] = &[n_("Red first"), n_("Blue first")];
static COLOR_PHASE: PluginInfo = PluginInfo {
    id: "rveg.color_phase",
    name: n_("Color phase"),
    category: STYLIZED,
    params: &[ParamSpec::float("spread", n_("Spread"), "%", 0.0, 90.0, 35.0), ParamSpec::choice("order", n_("Order"), PHASE_ORDERS, 0)],
};
/// Id of the transition that Open Flare lights ([`FlareTransition`]).
pub const FLARE_ID: &str = "rveg.lens_flare";
static LENS_FLARE: PluginInfo = PluginInfo {
    id: FLARE_ID,
    name: n_("Lens flare"),
    category: LIGHT,
    params: &[
        ParamSpec::float(CENTER_X.id, CENTER_X.label, "%", -50.0, 50.0, -25.0),
        ParamSpec::float(CENTER_Y.id, CENTER_Y.label, "%", -50.0, 50.0, -25.0),
        ParamSpec::float("travel", n_("Travel"), "%", -200.0, 200.0, 20.0),
        ParamSpec::float("size", n_("Size"), "%", 10.0, 400.0, 100.0),
        ParamSpec::color("color", n_("Tint"), [1.0; 4]),
        ParamSpec::float("strength", n_("Intensity"), "", 0.0, 3.0, 1.0),
        ParamSpec::float("burn", n_("Burn"), "%", 0.0, 200.0, 100.0),
    ],
};
static LIGHT_RAYS: PluginInfo = PluginInfo {
    id: "rveg.light_rays",
    name: n_("Light rays"),
    category: LIGHT,
    params: &[
        ParamSpec::float("length", n_("Length"), "%", 10.0, 100.0, 60.0),
        CENTER_X,
        ParamSpec::float(CENTER_Y.id, CENTER_Y.label, "%", -50.0, 50.0, -20.0),
        ParamSpec::color("color", n_("Color"), [1.0, 0.95, 0.85, 1.0]),
        ParamSpec::float("strength", n_("Intensity"), "", 0.0, 3.0, 1.2),
    ],
};
static WAVE_WIPE: PluginInfo = PluginInfo {
    id: "rveg.wave_wipe",
    name: n_("Wave wipe"),
    category: WIPE,
    params: &[
        ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 0.0),
        ParamSpec::float("waves", n_("Waves"), "", 1.0, 20.0, 5.0),
        ParamSpec::float("amplitude", n_("Amplitude"), "%", 0.0, 20.0, 4.0),
        feather(0.05),
        BORDER,
        BORDER_COLOR,
    ],
};
static STAR: PluginInfo = PluginInfo {
    id: "rveg.star",
    name: n_("Star"),
    category: WIPE,
    params: &[ParamSpec::count("points", n_("Points"), 3.0, 12.0, 5.0), feather(0.03), CENTER_X, CENTER_Y, BORDER, BORDER_COLOR, REVERSE],
};
static HEART: PluginInfo = PluginInfo { id: "rveg.heart", name: n_("Heart"), category: WIPE, params: &[feather(0.03), CENTER_X, CENTER_Y, BORDER, BORDER_COLOR, REVERSE] };
static SLICES: PluginInfo = PluginInfo {
    id: "rveg.slices",
    name: n_("Slices"),
    category: WIPE,
    params: &[ParamSpec::choice("orientation", n_("Orientation"), ORIENTATIONS, 0), ParamSpec::count("count", n_("Slices"), 2.0, 40.0, 8.0)],
};
const TILE_ORDERS: &[&str] = &[n_("Random"), n_("Diagonal"), n_("From the center")];
static TILES: PluginInfo = PluginInfo {
    id: "rveg.tiles",
    name: n_("Tiles"),
    category: WIPE,
    params: &[ParamSpec::count("columns", n_("Columns"), 2.0, 32.0, 8.0), ParamSpec::choice("order", n_("Order"), TILE_ORDERS, 0)],
};
const HEX_ORDERS: &[&str] = &[n_("Random"), n_("From the center")];
static HONEYCOMB: PluginInfo = PluginInfo {
    id: "rveg.honeycomb",
    name: n_("Honeycomb"),
    category: WIPE,
    params: &[ParamSpec::float("size", n_("Cell size"), "%", 2.0, 30.0, 9.0), ParamSpec::choice("order", n_("Order"), HEX_ORDERS, 0), feather(0.15), BORDER, BORDER_COLOR],
};
static INK: PluginInfo = PluginInfo {
    id: "rveg.ink",
    name: n_("Ink"),
    category: WIPE,
    params: &[
        ParamSpec::float("detail", n_("Detail"), "", 1.0, 12.0, 4.0),
        feather(0.05),
        CENTER_X,
        CENTER_Y,
        BORDER,
        ParamSpec::color("border_color", n_("Border color"), [0.0, 0.0, 0.0, 1.0]),
        VARIATION,
    ],
};
static BOUNCE: PluginInfo = PluginInfo {
    id: "rveg.bounce",
    name: n_("Bounce"),
    category: MOTION,
    params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 3), motion_blur(0.4)],
};
static STRETCH: PluginInfo = PluginInfo {
    id: "rveg.stretch",
    name: n_("Stretch"),
    category: MOTION,
    params: &[ParamSpec::choice("orientation", n_("Orientation"), ORIENTATIONS, 0), ParamSpec::float("amount", n_("Intensity"), "", 0.0, 6.0, 3.0)],
};
static SHAKE: PluginInfo = PluginInfo { id: "rveg.quake", name: n_("Shake"), category: MOTION, params: &[ParamSpec::float("strength", n_("Strength"), "", 0.0, 1.0, 0.6)] };
static CUBE: PluginInfo = PluginInfo { id: "rveg.cube", name: n_("Cube"), category: THREE_D, params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0), PULL_BACK, REFLECTION, GLOSS] };
static FLIP: PluginInfo = PluginInfo { id: "rveg.flip", name: n_("Flip"), category: THREE_D, params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0), PULL_BACK, REFLECTION, GLOSS] };
static DOORS: PluginInfo = PluginInfo { id: "rveg.doors", name: n_("Doors"), category: THREE_D, params: &[ParamSpec::choice("opening", n_("Opening"), OPENINGS, 0), GLOSS, REVERSE] };
static SWAP: PluginInfo = PluginInfo { id: "rveg.swap", name: n_("Swap"), category: THREE_D, params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 0), PULL_BACK, REFLECTION, GLOSS] };
static PAGE_CURL: PluginInfo = PluginInfo {
    id: "rveg.page_curl",
    name: n_("Page curl"),
    category: THREE_D,
    params: &[ParamSpec::choice("direction", n_("Direction"), SLIDE_DIRECTIONS, 4), ParamSpec::float("radius", n_("Radius"), "%", 2.0, 40.0, 12.0), REVERSE],
};
static TILE_FLIP: PluginInfo = PluginInfo {
    id: "rveg.tile_flip",
    name: n_("Tile flip"),
    category: THREE_D,
    params: &[ParamSpec::count("columns", n_("Columns"), 2.0, 32.0, 8.0), ParamSpec::choice("order", n_("Order"), TILE_ORDERS, 1)],
};
static SWIRL: PluginInfo = PluginInfo {
    id: "rveg.swirl",
    name: n_("Swirl"),
    category: STYLIZED,
    params: &[ParamSpec::float("turns", n_("Turns"), "", -3.0, 3.0, 1.0), CENTER_X, CENTER_Y],
};
static LENS: PluginInfo = PluginInfo {
    id: "rveg.lens",
    name: n_("Lens"),
    category: STYLIZED,
    params: &[ParamSpec::float("amount", n_("Intensity"), "", -1.0, 1.0, 0.6), CENTER_X, CENTER_Y],
};
static RGB_SPLIT: PluginInfo = PluginInfo {
    id: "rveg.rgb_split",
    name: n_("RGB split"),
    category: STYLIZED,
    params: &[ParamSpec::float("amount", n_("Intensity"), "", 0.0, 1.0, 0.5), ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 0.0)],
};
static LIQUID: PluginInfo = PluginInfo {
    id: "rveg.liquid",
    name: n_("Liquid"),
    category: STYLIZED,
    params: &[ParamSpec::float("amount", n_("Intensity"), "", 0.0, 1.0, 0.5), ParamSpec::float("detail", n_("Detail"), "", 1.0, 10.0, 3.0)],
};
static WIND: PluginInfo = PluginInfo {
    id: "rveg.wind",
    name: n_("Wind"),
    category: STYLIZED,
    params: &[ParamSpec::choice("direction", n_("Direction"), DIRECTIONS, 1), ParamSpec::float("spread", n_("Spread"), "", 0.0, 0.8, 0.5)],
};

fn rgba(p: &Params, id: &str) -> Rgba {
    let c = p.color(id);
    Rgba::with_alpha(c[0], c[1], c[2], c[3])
}

/// The order of [`TILE_ORDERS`].
fn tile_order(p: &Params) -> TileOrder {
    [TileOrder::Random, TileOrder::Diagonal, TileOrder::FromCenter][p.choice("order").min(2) as usize]
}

fn direction(p: &Params) -> Direction {
    use Direction::*;
    [Left, Right, Up, Down, UpLeft, UpRight, DownLeft, DownRight][p.choice("direction").min(7) as usize]
}

/// The stage of a 3D transition (settings absent from a transition: none).
fn stage(p: &Params, ctx: &FxContext) -> Stage {
    let get = |id: &str| if p.declares(id) { p.float(id, ctx.time) / 100.0 } else { 0.0 };
    Stage { pull: get(PULL_BACK.id), mirror: get(REFLECTION.id), gloss: get(GLOSS.id) }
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
        t(&DIP, |p, _| Transition::DipToColor { color: rgba(p, "color") }),
        t(&ADDITIVE, |_, _| Transition::AdditiveDissolve),
        t(&BLUR_DISSOLVE, |p, ctx| Transition::BlurDissolve { amount: p.float("amount", ctx.time) / 100.0 }),
        t(&NOISE, |p, ctx| Transition::NoiseDissolve { grain: p.float("grain", ctx.time) / 100.0, feather: p.float("feather", ctx.time) }),
        t(&SMOOTH_CUT, |p, ctx| Transition::SmoothCut { amount: p.float("amount", ctx.time) / 100.0 }),
        t(&FLASH, |p, ctx| Transition::Flash { strength: p.float("strength", ctx.time), color: rgba(p, "color") }),
        t(&LIGHT_LEAK, |p, ctx| Transition::LightLeak { color: rgba(p, "color"), strength: p.float("strength", ctx.time), seed: count(p, "variation", ctx) }),
        t(&FILM_BURN, |p, ctx| Transition::FilmBurn {
            color: rgba(p, "color"),
            strength: p.float("strength", ctx.time),
            size: p.float("detail", ctx.time),
            seed: count(p, "variation", ctx),
        }),
        t(&LIGHT_SWEEP, |p, ctx| Transition::LightSweep {
            angle: p.float("angle", ctx.time),
            width: p.float("width", ctx.time) / 100.0,
            color: rgba(p, "color"),
            strength: p.float("strength", ctx.time),
        }),
        t(&STROBE, |p, ctx| Transition::Strobe { flashes: count(p, "flashes", ctx), strength: p.float("strength", ctx.time), color: rgba(p, "color") }),
        t(&DOTS, |p, ctx| Transition::Dots {
            size: p.float("size", ctx.time) / 100.0,
            spread: p.float("spread", ctx.time) / 100.0,
            feather: p.float("feather", ctx.time),
            center: center(p, ctx),
            border: border(p, ctx),
        }),
        t(&KALEIDOSCOPE, |p, ctx| Transition::Kaleidoscope { segments: count(p, "segments", ctx), spin: p.float("spin", ctx.time), center: center(p, ctx) }),
        t(&DRIP, |p, ctx| Transition::Drip {
            columns: count(p, "columns", ctx),
            irregularity: p.float("irregularity", ctx.time) / 100.0,
            seed: count(p, "variation", ctx),
        }),
        t(&COLOR_PHASE, |p, ctx| Transition::ColorPhase { spread: p.float("spread", ctx.time) / 100.0, reverse: p.choice("order") == 1 }),
        Arc::new(FlareTransition),
        t(&LIGHT_RAYS, |p, ctx| Transition::LightRays {
            center: center(p, ctx),
            length: p.float("length", ctx.time) / 100.0,
            color: rgba(p, "color"),
            strength: p.float("strength", ctx.time),
        }),
        t(&LINEAR_WIPE, |p, ctx| Transition::LinearWipe { angle: p.float("angle", ctx.time), feather: p.float("feather", ctx.time), border: border(p, ctx) }),
        t(&WAVE_WIPE, |p, ctx| Transition::WaveWipe {
            angle: p.float("angle", ctx.time),
            feather: p.float("feather", ctx.time),
            border: border(p, ctx),
            amplitude: p.float("amplitude", ctx.time) / 100.0,
            waves: p.float("waves", ctx.time),
        }),
        t(&IRIS, |p, ctx| Transition::Iris { feather: p.float("feather", ctx.time), center: center(p, ctx), border: border(p, ctx) }),
        t(&CLOCK, |p, ctx| Transition::ClockWipe {
            feather: p.float("feather", ctx.time),
            center: center(p, ctx),
            border: border(p, ctx),
            blades: count(p, "blades", ctx),
        }),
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
        t(&STAR, |p, ctx| Transition::ShapeWipe {
            shape: Shape::Star { points: count(p, "points", ctx) },
            feather: p.float("feather", ctx.time),
            center: center(p, ctx),
            border: border(p, ctx),
        }),
        t(&HEART, |p, ctx| Transition::ShapeWipe { shape: Shape::Heart, feather: p.float("feather", ctx.time), center: center(p, ctx), border: border(p, ctx) }),
        t(&BLINDS, |p, ctx| Transition::Blinds {
            vertical: p.choice("orientation") == 1,
            count: count(p, "count", ctx),
            feather: p.float("feather", ctx.time),
            border: border(p, ctx),
        }),
        t(&SLICES, |p, ctx| Transition::Slices { vertical: p.choice("orientation") == 1, count: count(p, "count", ctx) }),
        t(&CHECKER, |p, ctx| Transition::Checkerboard { columns: count(p, "columns", ctx), feather: p.float("feather", ctx.time), border: border(p, ctx) }),
        t(&TILES, |p, ctx| Transition::Tiles { columns: count(p, "columns", ctx), order: tile_order(p), flip: false }),
        t(&HONEYCOMB, |p, ctx| Transition::Honeycomb {
            size: p.float("size", ctx.time) / 100.0,
            from_center: p.choice("order") == 1,
            feather: p.float("feather", ctx.time),
            border: border(p, ctx),
        }),
        t(&INK, |p, ctx| Transition::Ink {
            size: p.float("detail", ctx.time),
            feather: p.float("feather", ctx.time),
            center: center(p, ctx),
            border: border(p, ctx),
            seed: count(p, "variation", ctx),
        }),
        t(&LUMA, |p, ctx| Transition::LumaWipe { bright_first: p.choice("order") == 1, feather: p.float("feather", ctx.time) }),
        t(&PUSH, |p, ctx| Transition::Push { direction: direction(p), blur: p.float("blur", ctx.time) }),
        t(&SLIDE, |p, ctx| Transition::Slide { direction: direction(p), uncover: p.choice("motion") == 1, blur: p.float("blur", ctx.time) }),
        t(&BOUNCE, |p, ctx| Transition::Bounce { direction: direction(p), blur: p.float("blur", ctx.time) }),
        t(&WHIP, |p, ctx| Transition::WhipPan { direction: direction(p), blur: p.float("blur", ctx.time) }),
        t(&ZOOM, |p, ctx| Transition::Zoom { amount: p.float("amount", ctx.time), center: center(p, ctx) }),
        t(&SPIN, |p, ctx| Transition::Spin { turns: p.float("turns", ctx.time), zoom: p.float("zoom", ctx.time), center: center(p, ctx) }),
        t(&STRETCH, |p, ctx| Transition::Stretch { vertical: p.choice("orientation") == 1, amount: p.float("amount", ctx.time) }),
        t(&SHAKE, |p, ctx| Transition::Shake { strength: p.float("strength", ctx.time) }),
        t(&CUBE, |p, ctx| Transition::Cube { direction: direction(p), stage: stage(p, ctx) }),
        t(&FLIP, |p, ctx| Transition::Flip { direction: direction(p), stage: stage(p, ctx) }),
        t(&DOORS, |p, ctx| Transition::Doors { vertical: p.choice("opening") == 1, stage: stage(p, ctx) }),
        t(&SWAP, |p, ctx| Transition::Swap { direction: direction(p), stage: stage(p, ctx) }),
        t(&PAGE_CURL, |p, ctx| Transition::PageCurl { direction: direction(p), radius: p.float("radius", ctx.time) / 100.0 }),
        t(&TILE_FLIP, |p, ctx| Transition::Tiles { columns: count(p, "columns", ctx), order: tile_order(p), flip: true }),
        t(&GLITCH, |p, ctx| Transition::Glitch { strength: p.float("strength", ctx.time) }),
        t(&PIXELATE, |p, ctx| Transition::Pixelate { size: p.float("size", ctx.time) / 100.0 }),
        t(&RIPPLE, |p, ctx| Transition::Ripple { amount: p.float("amount", ctx.time), waves: p.float("waves", ctx.time), center: center(p, ctx) }),
        t(&SWIRL, |p, ctx| Transition::Swirl { turns: p.float("turns", ctx.time), center: center(p, ctx) }),
        t(&LENS, |p, ctx| Transition::Lens { amount: p.float("amount", ctx.time), center: center(p, ctx) }),
        t(&RGB_SPLIT, |p, ctx| Transition::RgbSplit { amount: p.float("amount", ctx.time), angle: p.float("angle", ctx.time) }),
        t(&LIQUID, |p, ctx| Transition::Liquid { amount: p.float("amount", ctx.time), size: p.float("detail", ctx.time) }),
        t(&WIND, |p, ctx| Transition::Wind { direction: direction(p), spread: p.float("spread", ctx.time) }),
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
    /// A text, or a font's name; in English, translated when the preset is used (a title's
    /// words).
    Text(&'static str),
}

impl From<PresetValue> for ParamValue {
    fn from(v: PresetValue) -> ParamValue {
        match v {
            PresetValue::Float(x) => x.into(),
            PresetValue::Choice(c) => ParamValue::Choice(c),
            PresetValue::Color(c) => ParamValue::Color(c),
            PresetValue::Toggle(b) => ParamValue::Toggle(b),
            PresetValue::Text(s) => ParamValue::Text(rveg_core::i18n::tr(s).to_owned()),
        }
    }
}

use PresetValue::{Choice, Color, Float, Text, Toggle};

/// Built-in presets.
pub const PRESETS: &[Preset] = &[
    Preset { id: "preset.dip_to_white", name: n_("Dip to white"), transition: "rveg.dip_to_color", values: &[("color", Color([1.0, 1.0, 1.0, 1.0]))] },
    Preset { id: "preset.dreamy_blur", name: n_("Dreamy blur"), transition: "rveg.blur_dissolve", values: &[("amount", Float(6.0))] },
    Preset { id: "preset.overexposed", name: n_("Overexposed"), transition: "rveg.flash", values: &[("strength", Float(3.5))] },
    Preset { id: "preset.golden_leak", name: n_("Golden leak"), transition: "rveg.light_leak", values: &[("color", Color([1.0, 0.8, 0.3, 1.0]))] },
    Preset { id: "preset.rose_leak", name: n_("Rose leak"), transition: "rveg.light_leak", values: &[("color", Color([1.0, 0.35, 0.5, 1.0])), ("variation", Float(2.0))] },
    Preset { id: "preset.cool_leak", name: n_("Cool leak"), transition: "rveg.light_leak", values: &[("color", Color([0.35, 0.7, 1.0, 1.0])), ("variation", Float(3.0))] },
    Preset { id: "preset.blue_burn", name: n_("Blue burn"), transition: "rveg.film_burn", values: &[("color", Color([0.3, 0.6, 1.0, 1.0]))] },
    Preset { id: "preset.intense_burn", name: n_("Intense burn"), transition: "rveg.film_burn", values: &[("strength", Float(2.0)), ("detail", Float(6.0))] },
    Preset { id: "preset.vertical_sweep", name: n_("Vertical sweep"), transition: "rveg.light_sweep", values: &[("angle", Float(90.0))] },
    Preset { id: "preset.fast_strobe", name: n_("Fast strobe"), transition: "rveg.strobe", values: &[("flashes", Float(7.0))] },
    Preset { id: "preset.pinwheel", name: n_("Pinwheel"), transition: "rveg.clock_wipe", values: &[("blades", Float(4.0)), ("feather", Float(0.08))] },
    Preset { id: "preset.dots_all_at_once", name: n_("Dots all at once"), transition: "rveg.dots", values: &[("spread", Float(0.0)), ("size", Float(6.0))] },
    Preset { id: "preset.big_dots", name: n_("Big dots"), transition: "rveg.dots", values: &[("size", Float(22.0)), ("feather", Float(0.02))] },
    Preset { id: "preset.spinning_kaleidoscope", name: n_("Spinning kaleidoscope"), transition: "rveg.kaleidoscope", values: &[("segments", Float(8.0)), ("spin", Float(1.0))] },
    Preset { id: "preset.even_drip", name: n_("Even drip"), transition: "rveg.drip", values: &[("irregularity", Float(10.0)), ("columns", Float(120.0))] },
    Preset {
        id: "preset.sun_flare",
        name: n_("Sun flare"),
        transition: "rveg.lens_flare",
        values: &[("center_x", Float(30.0)), ("center_y", Float(-35.0)), ("look", Text("flare.golden_hour")), ("strength", Float(1.4))],
    },
    Preset { id: "preset.blue_flare", name: n_("Blue anamorphic flare"), transition: "rveg.lens_flare", values: &[("center_x", Float(0.0)), ("center_y", Float(-5.0)), ("travel", Float(120.0)), ("look", Text("flare.blue_line")), ("strength", Float(1.3))] },
    Preset { id: "preset.film_flare", name: n_("Flare across the lens"), transition: "rveg.lens_flare", values: &[("center_x", Float(0.0)), ("center_y", Float(-20.0)), ("travel", Float(-150.0)), ("look", Text("flare.widescreen")), ("size", Float(130.0)), ("strength", Float(1.5))] },
    Preset { id: "preset.flashbang", name: n_("Flashbang"), transition: "rveg.lens_flare", values: &[("center_x", Float(0.0)), ("center_y", Float(0.0)), ("travel", Float(0.0)), ("look", Text("flare.flashbang")), ("burn", Float(200.0)), ("strength", Float(1.4))] },
    Preset { id: "preset.electric_flare", name: n_("Electric discharge"), transition: "rveg.lens_flare", values: &[("center_x", Float(0.0)), ("center_y", Float(0.0)), ("travel", Float(0.0)), ("look", Text("flare.electric")), ("size", Float(160.0)), ("burn", Float(60.0)), ("strength", Float(1.5))] },
    Preset { id: "preset.rays_from_above", name: n_("Rays from above"), transition: "rveg.light_rays", values: &[("center_y", Float(-50.0)), ("length", Float(90.0))] },
    Preset { id: "preset.burst_of_rays", name: n_("Burst of rays"), transition: "rveg.light_rays", values: &[("center_y", Float(0.0)), ("strength", Float(2.2)), ("color", Color([1.0, 0.85, 0.6, 1.0]))] },
    Preset { id: "preset.wipe_down", name: n_("Wipe down"), transition: "rveg.linear_wipe", values: &[("angle", Float(90.0)), ("feather", Float(0.05))] },
    Preset { id: "preset.soft_wipe", name: n_("Soft wipe"), transition: "rveg.linear_wipe", values: &[("angle", Float(-30.0)), ("feather", Float(0.6))] },
    Preset { id: "preset.bordered_wipe", name: n_("Bordered wipe"), transition: "rveg.linear_wipe", values: &[("feather", Float(0.0)), ("border", Float(0.8))] },
    Preset { id: "preset.wavy_wipe_down", name: n_("Wavy wipe down"), transition: "rveg.wave_wipe", values: &[("angle", Float(90.0))] },
    Preset { id: "preset.choppy_wipe", name: n_("Choppy wipe"), transition: "rveg.wave_wipe", values: &[("waves", Float(14.0)), ("amplitude", Float(1.5))] },
    Preset { id: "preset.soft_iris", name: n_("Soft iris"), transition: "rveg.iris", values: &[("feather", Float(0.5))] },
    Preset { id: "preset.closing_iris", name: n_("Closing iris"), transition: "rveg.iris", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.diamond", name: n_("Diamond"), transition: "rveg.shape_iris", values: &[("shape", Choice(1))] },
    Preset { id: "preset.six_point_star", name: n_("Six-pointed star"), transition: "rveg.star", values: &[("points", Float(6.0))] },
    Preset { id: "preset.closing_star", name: n_("Closing star"), transition: "rveg.star", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.closing_heart", name: n_("Closing heart"), transition: "rveg.heart", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.vertical_blinds", name: n_("Vertical blinds"), transition: "rveg.blinds", values: &[("orientation", Choice(1)), ("count", Float(16.0))] },
    Preset { id: "preset.vertical_slices", name: n_("Vertical slices"), transition: "rveg.slices", values: &[("orientation", Choice(1))] },
    Preset { id: "preset.diagonal_tiles", name: n_("Diagonal tiles"), transition: "rveg.tiles", values: &[("order", Choice(1))] },
    Preset { id: "preset.tiles_from_center", name: n_("Tiles from the center"), transition: "rveg.tiles", values: &[("order", Choice(2))] },
    Preset { id: "preset.honeycomb_from_center", name: n_("Honeycomb from the center"), transition: "rveg.honeycomb", values: &[("order", Choice(1))] },
    Preset { id: "preset.ink_outline", name: n_("Ink with outline"), transition: "rveg.ink", values: &[("border", Float(0.6))] },
    Preset { id: "preset.push_up", name: n_("Push up"), transition: "rveg.push", values: &[("direction", Choice(2))] },
    Preset { id: "preset.diagonal_slide", name: n_("Diagonal slide"), transition: "rveg.slide", values: &[("direction", Choice(7))] },
    Preset { id: "preset.bounce_from_left", name: n_("Bounce from the left"), transition: "rveg.bounce", values: &[("direction", Choice(1))] },
    Preset { id: "preset.bounce_from_below", name: n_("Bounce from below"), transition: "rveg.bounce", values: &[("direction", Choice(2))] },
    Preset { id: "preset.whip_right", name: n_("Whip pan right"), transition: "rveg.whip_pan", values: &[("direction", Choice(1))] },
    Preset { id: "preset.whip_up", name: n_("Whip pan up"), transition: "rveg.whip_pan", values: &[("direction", Choice(2))] },
    Preset { id: "preset.punch_zoom", name: n_("Punch zoom"), transition: "rveg.zoom", values: &[("amount", Float(3.0))] },
    Preset { id: "preset.reverse_zoom", name: n_("Reverse zoom"), transition: "rveg.zoom", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.spin_back", name: n_("Counterclockwise spin"), transition: "rveg.spin", values: &[("turns", Float(-1.0))] },
    Preset { id: "preset.vertical_stretch", name: n_("Vertical stretch"), transition: "rveg.stretch", values: &[("orientation", Choice(1))] },
    Preset { id: "preset.earthquake", name: n_("Earthquake"), transition: "rveg.quake", values: &[("strength", Float(1.0))] },
    Preset { id: "preset.cube_up", name: n_("Cube up"), transition: "rveg.cube", values: &[("direction", Choice(2))] },
    Preset { id: "preset.cube_right", name: n_("Cube right"), transition: "rveg.cube", values: &[("direction", Choice(1))] },
    Preset { id: "preset.flip_up", name: n_("Flip up"), transition: "rveg.flip", values: &[("direction", Choice(2))] },
    Preset { id: "preset.vertical_doors", name: n_("Doors up and down"), transition: "rveg.doors", values: &[("opening", Choice(1))] },
    Preset { id: "preset.closing_doors", name: n_("Closing doors"), transition: "rveg.doors", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.swap_up", name: n_("Swap up"), transition: "rveg.swap", values: &[("direction", Choice(2))] },
    Preset { id: "preset.showroom_cube", name: n_("Showroom cube"), transition: "rveg.cube", values: &[("pull_back", Float(45.0)), ("reflection", Float(45.0)), ("gloss", Float(60.0))] },
    Preset { id: "preset.glossy_flip", name: n_("Glossy flip"), transition: "rveg.flip", values: &[("reflection", Float(35.0)), ("gloss", Float(80.0))] },
    Preset { id: "preset.cover_flow", name: n_("Cover flow"), transition: "rveg.swap", values: &[("pull_back", Float(40.0)), ("reflection", Float(50.0)), ("gloss", Float(40.0))] },
    Preset { id: "preset.page_turn", name: n_("Page turn"), transition: "rveg.page_curl", values: &[("direction", Choice(0)), ("radius", Float(20.0))] },
    Preset { id: "preset.curl_from_top_left", name: n_("Curl from the top left"), transition: "rveg.page_curl", values: &[("direction", Choice(7))] },
    Preset { id: "preset.tight_curl", name: n_("Tight curl"), transition: "rveg.page_curl", values: &[("radius", Float(5.0))] },
    Preset { id: "preset.page_laid_down", name: n_("Page laid down"), transition: "rveg.page_curl", values: &[("reverse", Toggle(true))] },
    Preset { id: "preset.random_tile_flip", name: n_("Random tile flip"), transition: "rveg.tile_flip", values: &[("order", Choice(0))] },
    Preset { id: "preset.big_tile_flip", name: n_("Big tile flip"), transition: "rveg.tile_flip", values: &[("columns", Float(4.0))] },
    Preset { id: "preset.heavy_glitch", name: n_("Heavy glitch"), transition: "rveg.glitch", values: &[("strength", Float(1.0))] },
    Preset { id: "preset.big_pixels", name: n_("Big pixels"), transition: "rveg.mosaic", values: &[("size", Float(15.0))] },
    Preset { id: "preset.swirl_back", name: n_("Counterclockwise swirl"), transition: "rveg.swirl", values: &[("turns", Float(-1.0))] },
    Preset { id: "preset.tornado", name: n_("Tornado"), transition: "rveg.swirl", values: &[("turns", Float(3.0))] },
    Preset { id: "preset.pinch", name: n_("Pinch"), transition: "rveg.lens", values: &[("amount", Float(-0.8))] },
    Preset { id: "preset.vertical_rgb_split", name: n_("Vertical RGB split"), transition: "rveg.rgb_split", values: &[("angle", Float(90.0))] },
    Preset { id: "preset.heavy_rgb_split", name: n_("Heavy RGB split"), transition: "rveg.rgb_split", values: &[("amount", Float(1.0))] },
    Preset { id: "preset.melt", name: n_("Melt"), transition: "rveg.liquid", values: &[("amount", Float(1.0)), ("detail", Float(2.0))] },
    Preset { id: "preset.wind_left", name: n_("Wind to the left"), transition: "rveg.wind", values: &[("direction", Choice(0))] },
    Preset { id: "preset.wind_up", name: n_("Wind upward"), transition: "rveg.wind", values: &[("direction", Choice(2))] },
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

    const ALL: [Transition; 81] = [
        Transition::CrossFade,
        Transition::DipToColor { color: Rgba::BLACK },
        Transition::LinearWipe { angle: 30.0, feather: 0.1, border: Border::NONE },
        Transition::LinearWipe { angle: -120.0, feather: 0.0, border: WHITE_LINE },
        Transition::Iris { feather: 0.05, center: [0.0, 0.0], border: Border::NONE },
        Transition::Iris { feather: 0.05, center: [-0.3, 0.2], border: WHITE_LINE },
        Transition::ClockWipe { feather: 0.02, center: [0.0, 0.0], border: Border::NONE, blades: 1 },
        Transition::ClockWipe { feather: 0.02, center: [0.25, -0.1], border: WHITE_LINE, blades: 1 },
        Transition::ClockWipe { feather: 0.05, center: [-0.1, 0.2], border: WHITE_LINE, blades: 4 },
        Transition::Dots { size: 0.09, spread: 0.6, feather: 0.1, center: [0.0, 0.0], border: Border::NONE },
        Transition::Dots { size: 0.15, spread: 0.0, feather: 0.0, center: [0.3, -0.2], border: WHITE_LINE },
        Transition::Kaleidoscope { segments: 6, spin: 0.25, center: [0.0, 0.0] },
        Transition::Kaleidoscope { segments: 3, spin: -1.0, center: [0.2, 0.1] },
        Transition::Drip { columns: 12, irregularity: 0.6, seed: 1 },
        Transition::Drip { columns: 40, irregularity: 0.0, seed: 2 },
        Transition::ColorPhase { spread: 0.5, reverse: false },
        Transition::ColorPhase { spread: 0.9, reverse: true },
        Transition::Push { direction: Direction::Left, blur: 0.5 },
        Transition::Push { direction: Direction::Down, blur: 0.0 },
        Transition::Slide { direction: Direction::UpRight, uncover: true, blur: 0.5 },
        Transition::Zoom { amount: 1.0, center: [0.0, 0.0] },
        Transition::Zoom { amount: 1.0, center: [0.2, 0.3] },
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
        Transition::Slide { direction: Direction::Right, uncover: false, blur: 0.0 },
        Transition::Slide { direction: Direction::Up, uncover: true, blur: 1.0 },
        Transition::WhipPan { direction: Direction::Left, blur: 1.0 },
        Transition::Spin { turns: -1.0, zoom: 1.0, center: [0.0, 0.0] },
        Transition::Glitch { strength: 1.0 },
        Transition::Pixelate { size: 0.2 },
        Transition::Ripple { amount: 1.0, waves: 6.0, center: [0.0, 0.0] },
        Transition::Ripple { amount: 1.0, waves: 6.0, center: [0.3, -0.2] },
        Transition::Cube { direction: Direction::Left, stage: Stage::NONE },
        Transition::Cube { direction: Direction::Down, stage: Stage { pull: 0.6, mirror: 0.8, gloss: 0.7 } },
        Transition::Flip { direction: Direction::Right, stage: Stage::NONE },
        Transition::Flip { direction: Direction::Up, stage: Stage { pull: 0.4, mirror: 1.0, gloss: 1.0 } },
        Transition::Doors { vertical: false, stage: Stage::NONE },
        Transition::Doors { vertical: true, stage: Stage { pull: 0.0, mirror: 0.0, gloss: 0.8 } },
        Transition::Swap { direction: Direction::Up, stage: Stage::NONE },
        Transition::Swap { direction: Direction::Left, stage: Stage { pull: 0.5, mirror: 0.7, gloss: 0.5 } },
        Transition::PageCurl { direction: Direction::UpLeft, radius: 0.12 },
        Transition::PageCurl { direction: Direction::Left, radius: 0.3 },
        Transition::Tiles { columns: 4, order: TileOrder::Diagonal, flip: true },
        Transition::Tiles { columns: 6, order: TileOrder::Random, flip: false },
        Transition::Tiles { columns: 5, order: TileOrder::FromCenter, flip: true },
        Transition::LightLeak { color: Rgba::rgb(1.0, 0.55, 0.2), strength: 1.0, seed: 3 },
        Transition::FilmBurn { color: Rgba::rgb(1.0, 0.45, 0.1), strength: 1.0, size: 3.0, seed: 1 },
        Transition::LightSweep { angle: 20.0, width: 0.15, color: Rgba::WHITE, strength: 1.2 },
        Transition::Strobe { flashes: 3, strength: 1.5, color: Rgba::WHITE },
        Transition::LensFlare { center: [-0.25, -0.25], travel: 0.2, color: Rgba::WHITE, burn: 1.0 },
        Transition::LensFlare { center: [0.3, 0.1], travel: -1.0, color: Rgba::rgb(0.4, 0.7, 1.0), burn: 2.0 },
        Transition::LightRays { center: [0.0, -0.2], length: 0.6, color: Rgba::WHITE, strength: 1.2 },
        Transition::LightRays { center: [0.4, 0.4], length: 1.0, color: Rgba::rgb(1.0, 0.8, 0.5), strength: 2.5 },
        Transition::Bounce { direction: Direction::Down, blur: 0.4 },
        Transition::Stretch { vertical: false, amount: 3.0 },
        Transition::Shake { strength: 0.6 },
        Transition::Swirl { turns: 1.0, center: [0.0, 0.0] },
        Transition::Lens { amount: -0.8, center: [0.2, 0.1] },
        Transition::RgbSplit { amount: 0.5, angle: 30.0 },
        Transition::Ink { size: 4.0, feather: 0.05, center: [0.0, 0.0], border: WHITE_LINE, seed: 1 },
        Transition::Honeycomb { size: 0.2, from_center: false, feather: 0.15, border: Border::NONE },
        Transition::Honeycomb { size: 0.3, from_center: true, feather: 0.0, border: WHITE_LINE },
        Transition::Liquid { amount: 0.5, size: 3.0 },
        Transition::Wind { direction: Direction::Right, spread: 0.5 },
        Transition::Slices { vertical: false, count: 6 },
        Transition::Slices { vertical: true, count: 5 },
        Transition::ShapeWipe { shape: Shape::Star { points: 5 }, feather: 0.03, center: [0.0, 0.0], border: Border::NONE },
        Transition::ShapeWipe { shape: Shape::Heart, feather: 0.03, center: [0.1, -0.1], border: WHITE_LINE },
        Transition::WaveWipe { angle: 0.0, feather: 0.05, border: Border::NONE, amplitude: 0.04, waves: 5.0 },
        Transition::SmoothCut { amount: 1.0 },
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
            for (id, v) in preset.values {
                // The flare that the transition carries is not one of its settings.
                if let ("look", Text(look)) = (*id, v) {
                    assert_eq!(preset.transition, FLARE_ID);
                    assert!(flare::LOOKS.iter().any(|l| l.id == *look), "{}: {look}", preset.id);
                    continue;
                }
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
        let mid = Transition::Slide { direction: Direction::DownRight, uncover: false, blur: 0.0 }.apply(&a, &b, 0.5);
        assert!(mid.get(5, 2).b > 0.99, "b comes from the top left");
        assert!(mid.get(35, 18).r > 0.99 && mid.get(35, 2).r > 0.99, "a stays under it");
    }

    #[test]
    fn motion_blur_is_a_smooth_trail_not_copies() {
        // A thin white line on black: in the middle of the trail, every pixel gets about the
        // same share of it (spread samples would leave a row of copies).
        let a = Frame::from_fn(400, 8, |x, _| if (100..102).contains(&x) { Rgba::WHITE } else { Rgba::BLACK });
        let b = Frame::filled(400, 8, Rgba::BLACK);
        let check = |t: Transition, p: f32, center: i64, half: i64| {
            let out = t.apply(&a, &b, p);
            let row: Vec<f32> = (center - half..center + half).map(|x| out.get(x as u32, 4).r).collect();
            let mean = row.iter().sum::<f32>() / row.len() as f32;
            assert!(mean > 0.003, "{t:?}: no trail ({mean})");
            for (k, v) in row.iter().enumerate() {
                assert!((v - mean).abs() < mean * 0.25, "{t:?}: pixel {} is {v}, the trail {mean}", center - half + k as i64);
            }
        };
        // Whip pan at the middle: the line is at 100 + 0.5 × 400, the trail 140 pixels long.
        check(Transition::WhipPan { direction: Direction::Right, blur: 1.0 }, 0.5, 301, 50);
        // Push: 60 pixels at full blur.
        check(Transition::Push { direction: Direction::Right, blur: 1.0 }, 0.5, 301, 20);
        // Early in a push: a short trail, the first level alone, still smooth.
        let p = 0.07;
        let push = Transition::Push { direction: Direction::Right, blur: 1.0 };
        assert_eq!(push.smear(p, 400, 8).1.len(), 0, "a single level");
        check(push, p, (101.0 + smooth(p) * 400.0) as i64, 3);
    }

    #[test]
    fn moving_pictures_leave_no_hole_and_no_black_edge() {
        let a = Frame::filled(64, 36, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(64, 36, Rgba::rgb(0.0, 0.0, 1.0));
        for t in [
            Transition::Push { direction: Direction::Left, blur: 1.0 },
            Transition::WhipPan { direction: Direction::Down, blur: 1.0 },
            Transition::Slide { direction: Direction::DownLeft, uncover: false, blur: 1.0 },
            Transition::Slide { direction: Direction::Up, uncover: true, blur: 1.0 },
            Transition::Zoom { amount: 4.0, center: [0.3, -0.2] },
            Transition::Spin { turns: 1.0, zoom: 0.0, center: [0.2, 0.1] },
            Transition::Spin { turns: -3.0, zoom: 1.0, center: [0.0, 0.0] },
            Transition::Glitch { strength: 1.0 },
            Transition::Ripple { amount: 1.0, waves: 6.0, center: [0.4, 0.4] },
            Transition::Bounce { direction: Direction::Down, blur: 1.0 },
            Transition::Stretch { vertical: true, amount: 6.0 },
            Transition::Shake { strength: 1.0 },
            Transition::Swirl { turns: -3.0, center: [0.3, 0.2] },
            Transition::Lens { amount: -1.0, center: [0.0, 0.0] },
            Transition::RgbSplit { amount: 1.0, angle: 45.0 },
            Transition::Liquid { amount: 1.0, size: 2.0 },
            Transition::Wind { direction: Direction::Up, spread: 0.8 },
            Transition::Slices { vertical: true, count: 7 },
        ] {
            for p in [0.1, 0.3, 0.5, 0.7, 0.9] {
                let out = t.apply(&a, &b, p);
                assert_eq!(out.size(), (64, 36), "{t:?}");
                for (i, c) in out.pixels().iter().enumerate() {
                    assert!(c.a > 0.999 && c.r + c.b > 0.999, "{t:?} at {p}: pixel {i} is {c:?}");
                }
            }
        }
    }

    #[test]
    fn the_first_pass_draws_what_the_smear_passes_expect() {
        let a = Frame::filled(48, 27, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(48, 27, Rgba::rgb(0.0, 0.0, 1.0));
        for t in ALL {
            for p in [0.0, 0.2, 0.5, 0.8] {
                let (size, passes) = t.smear(p, 48, 27);
                assert_eq!(t.first_pass(&a, &b, p).size(), size, "{t:?}");
                if let Some(last) = passes.last() {
                    assert_eq!((last.width, last.height), (48, 27), "{t:?}: the last pass draws the frame");
                }
                assert!(passes.iter().all(|s| !s.taps.is_empty()), "{t:?}");
            }
        }
        // A long trail takes a few passes, each with a few samples.
        let (_, passes) = Transition::WhipPan { direction: Direction::Left, blur: 1.0 }.smear(0.5, 1920, 1080);
        assert!((1..=3).contains(&passes.len()), "{} passes", passes.len());
        assert!(passes.iter().all(|s| s.taps.len() <= 16));
    }

    #[test]
    fn the_smooth_cut_follows_the_motion_where_a_crossfade_doubles_it() {
        // The same textured shot, moved by (8, 4) pixels: halfway, the smooth cut shows it moved
        // by half, where a crossfade shows two copies.
        let shot = |d: [f32; 2]| {
            Frame::from_fn(160, 90, |x, y| {
                let (x, y) = (x as f32 + 0.5 - d[0], y as f32 + 0.5 - d[1]);
                let v = 0.5 + 0.12 * (0.05 * x + 0.03 * y).sin() + 0.1 * (0.031 * x - 0.07 * y + 1.0).sin() + 0.08 * (0.13 * x + 0.09 * y + 2.0).sin() + 0.06 * (0.31 * x - 0.17 * y + 3.0).sin();
                Rgba::rgb(v, 0.8 * v, 0.6 * v)
            })
        };
        let (a, b, half) = (shot([0.0, 0.0]), shot([8.0, 4.0]), shot([4.0, 2.0]));
        let error = |f: &Frame| {
            let mut sum = 0.0;
            for y in 12..78 {
                for x in 16..144 {
                    sum += (f.get(x, y).r - half.get(x, y).r).abs();
                }
            }
            sum / (66.0 * 128.0)
        };
        let smooth = error(&Transition::SmoothCut { amount: 1.0 }.apply(&a, &b, 0.5));
        let crossfade = error(&Transition::CrossFade.apply(&a, &b, 0.5));
        assert!(smooth < 0.1 * crossfade, "smooth cut {smooth}, crossfade {crossfade}");
        // With no motion followed, it is a crossfade.
        let none = Transition::SmoothCut { amount: 0.0 }.apply(&a, &b, 0.5);
        assert!((error(&none) - crossfade).abs() < 1e-6);
    }

    #[test]
    fn the_smooth_cut_changes_quickly_what_no_motion_explains() {
        // The shot moves by (6, 3) and a bright disk appears in it: the disk cannot be followed,
        // so it does not fade in over the whole transition but around its middle.
        let shot = |d: [f32; 2], disk: bool| {
            Frame::from_fn(240, 136, |x, y| {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                if disk && (px - 170.0).hypot(py - 60.0) < 18.0 {
                    return Rgba::rgb(1.0, 1.0, 1.0);
                }
                let (x, y) = (px - d[0], py - d[1]);
                let v = 0.45 + 0.12 * (0.05 * x + 0.03 * y).sin() + 0.1 * (0.031 * x - 0.07 * y + 1.0).sin() + 0.08 * (0.13 * x + 0.09 * y + 2.0).sin() + 0.06 * (0.31 * x - 0.17 * y + 3.0).sin();
                Rgba::rgb(v, 0.8 * v, 0.6 * v)
            })
        };
        let (a, b) = (shot([0.0, 0.0], false), shot([6.0, 3.0], true));
        let disk = |f: &Frame| f.get(170, 60).g;
        let cut = Transition::SmoothCut { amount: 1.0 };
        let (early, late) = (cut.apply(&a, &b, 0.25), cut.apply(&a, &b, 0.75));
        let (fade_early, fade_late) = (Transition::CrossFade.apply(&a, &b, 0.25), Transition::CrossFade.apply(&a, &b, 0.75));
        assert!(disk(&early) < disk(&fade_early) - 0.08, "a quarter in, barely there: {} (crossfade {})", disk(&early), disk(&fade_early));
        assert!(disk(&late) > disk(&fade_late) + 0.04, "three quarters in, nearly all there: {} (crossfade {})", disk(&late), disk(&fade_late));
        // Elsewhere the shot is followed as before: halfway, moved by half.
        let half = shot([3.0, 3.0 / 2.0], false);
        let mid = cut.apply(&a, &b, 0.5);
        let mut e = 0.0;
        for y in 20..116 {
            for x in 20..120 {
                e += (mid.get(x, y).r - half.get(x, y).r).abs();
            }
        }
        assert!(e / (96.0 * 100.0) < 0.01, "followed: {}", e / 9600.0);
    }

    #[test]
    fn the_page_curl_uncovers_b_from_its_corner() {
        let a = Frame::filled(100, 50, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(100, 50, Rgba::rgb(0.0, 0.0, 1.0));
        let mid = Transition::PageCurl { direction: Direction::UpLeft, radius: 0.12 }.apply(&a, &b, 0.4);
        assert!(mid.get(98, 48).b > 0.99, "the bottom right corner has lifted");
        assert!(mid.get(2, 2).r > 0.99, "the top left one has not");
        // Somewhere in between, the back of the page: light, opaque.
        assert!(mid.pixels().iter().any(|c| c.g > 0.5 && c.a > 0.99));
    }

    #[test]
    fn cube_faces_meet_without_a_seam() {
        let red = Frame::filled(100, 50, Rgba::rgb(1.0, 0.0, 0.0));
        let mid = Transition::Cube { direction: Direction::Left, stage: Stage::NONE }.apply(&red, &red, 0.5);
        for x in 40..60 {
            assert!(mid.get(x, 25).a > 0.99, "pixel {x} is {:?}", mid.get(x, 25));
        }
        // Turned away from the viewer, the faces are darker.
        assert!(mid.get(45, 25).r < 0.95 && mid.get(55, 25).r < 0.95);
    }

    #[test]
    fn the_stage_pulls_back_reflects_and_glints_only_while_turning() {
        let a = Frame::filled(160, 90, Rgba::rgb(0.5, 0.2, 0.1));
        let b = Frame::filled(160, 90, Rgba::rgb(0.1, 0.2, 0.5));
        let bare = Transition::Cube { direction: Direction::Left, stage: Stage::NONE };
        let staged = Transition::Cube { direction: Direction::Left, stage: Stage { pull: 0.6, mirror: 1.0, gloss: 1.0 } };
        // At both ends, the stage changes nothing.
        for p in [0.0, 1.0] {
            assert_eq!(staged.apply(&a, &b, p).pixels(), bare.apply(&a, &b, p).pixels());
        }
        let (plain, lit) = (bare.apply(&a, &b, 0.5), staged.apply(&a, &b, 0.5));
        // Pulled back, the cube leaves the top of the frame empty, and its reflection shows
        // below it, fainter than the picture.
        assert!(plain.get(80, 3).a > 0.99 && lit.get(80, 3).a < 0.01);
        let floor = (0..90).rev().find(|&y| lit.get(60, y).a > 0.99).expect("the cube");
        let mirror = lit.get(60, (floor + 4).min(89));
        assert!(mirror.a > 0.05 && mirror.a < 0.7, "{mirror:?} under the floor at {floor}");
        // As `a` turns away, its face catches the light: brighter than the bare cube ever is.
        let brightest = |t: &Transition| {
            [0.15, 0.25, 0.35].iter().flat_map(|&p| t.apply(&a, &b, p).pixels().iter().map(|c| c.r + c.g + c.b).collect::<Vec<_>>()).fold(0.0, f32::max)
        };
        assert!(brightest(&staged) > brightest(&bare) + 0.2, "{} {}", brightest(&staged), brightest(&bare));
    }

    #[test]
    fn the_lens_flare_burns_in_at_its_light_and_hides_the_cut() {
        let a = Frame::filled(160, 90, Rgba::rgb(0.2, 0.2, 0.2));
        let b = Frame::filled(160, 90, Rgba::rgb(0.1, 0.1, 0.3));
        let ctx = FxContext::at(rveg_core::Time::ZERO);
        let run = |set: &[(&str, ParamValue)], at: f32| {
            let v: rveg_core::ParamValues = set.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
            FlareTransition.apply(&a, &b, at, &Params::new(LENS_FLARE.params, &v), &ctx)
        };
        assert_eq!(run(&[], 0.0).pixels(), a.pixels());
        assert_eq!(run(&[], 1.0).pixels(), b.pixels());
        let mid = run(&[], 0.5);
        // The light, at a quarter of the frame from the top left corner (sliding a little).
        let core = mid.get(40, 22);
        assert!(core.r > 0.95 && core.g > 0.95, "{core:?}");
        // Burned in everywhere, the most near the light.
        let far = mid.get(150, 85);
        assert!(far.g > 0.3 && far.g < core.g, "{far:?}");
        // Along the line through the center, the ghosts tint the far side.
        let line = (0..60).map(|t| mid.get(80 + t, 45 + t * 45 / 80)).map(|c| (c.r - c.b).abs()).fold(0.0, f32::max);
        assert!(line > 0.02, "ghosts: {line}");
        // Another flare of the library is another picture; across the frame, the light starts on the
        // left and ends on the right.
        assert_ne!(run(&[("look", "flare.electric".into())], 0.5).pixels(), mid.pixels());
        let across = [("center_x", 0.0.into()), ("center_y", 0.0.into()), ("travel", 120.0.into()), ("burn", 0.0.into())];
        let side = |f: &Frame| (0..80).map(|x| f.get(x, 45).g - f.get(159 - x, 45).g).sum::<f32>();
        assert!(side(&run(&across, 0.3)) > 1.0 && side(&run(&across, 0.7)) < -1.0, "{} {}", side(&run(&across, 0.3)), side(&run(&across, 0.7)));
        // One of the user's: its elements are in the values.
        let mut own = rveg_core::params::values([("look", "user:Mine".into())]);
        flare::set_elements(&mut own, &[flare::Element { values: rveg_core::params::values([("color", ParamValue::Color([0.0, 1.0, 0.0, 1.0])), ("color_2", ParamValue::Color([0.0, 1.0, 0.0, 1.0]))]), ..flare::Element::new(flare::Kind::Glow) }]);
        let set: Vec<(&str, ParamValue)> = own.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let green = run(&set, 0.5).get(70, 30);
        assert!(green.g > green.r + 0.1, "{green:?}");
    }

    #[test]
    fn light_rays_stream_from_the_bright_parts_away_from_the_light() {
        // A bright window in a dark room; the light above it.
        let a = Frame::from_fn(160, 90, |x, y| if (70..90).contains(&x) && (20..40).contains(&y) { Rgba::WHITE } else { Rgba::rgb(0.05, 0.05, 0.05) });
        let rays = Transition::LightRays { center: [0.0, -0.5], length: 1.0, color: Rgba::WHITE, strength: 1.5 };
        assert_eq!(rays.apply(&a, &a, 0.0).pixels(), a.pixels());
        let mid = rays.apply(&a, &a, 0.5);
        // Below the window, away from the light: lit.
        assert!(mid.get(80, 60).g > 0.25, "{:?}", mid.get(80, 60));
        // Beside it, out of its rays: still dark.
        assert!(mid.get(20, 60).g < 0.1, "{:?}", mid.get(20, 60));
    }

    #[test]
    fn a_pinwheel_turns_its_blades_together() {
        let a = Frame::filled(100, 100, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(100, 100, Rgba::rgb(0.0, 0.0, 1.0));
        let pinwheel = Transition::ClockWipe { feather: 0.01, center: [0.0, 0.0], border: Border::NONE, blades: 4 };
        let mid = pinwheel.apply(&a, &b, 0.5);
        // Just past twelve, three, six and nine o'clock: b; just before: still a.
        for (after, before) in [((55, 20), (45, 20)), ((80, 55), (80, 45)), ((45, 80), (55, 80)), ((20, 45), (20, 55))] {
            assert!(mid.get(after.0, after.1).b > 0.99, "{after:?}");
            assert!(mid.get(before.0, before.1).r > 0.99, "{before:?}");
        }
        // With one blade, the clock wipe is the one it always was.
        let one = Transition::ClockWipe { feather: 0.02, center: [0.1, 0.0], border: Border::NONE, blades: 1 };
        assert!(one.apply(&a, &b, 0.3).get(20, 45).r > 0.99);
    }

    #[test]
    fn dots_start_at_the_center_and_cover_everything() {
        let a = Frame::filled(160, 90, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(160, 90, Rgba::rgb(0.0, 0.0, 1.0));
        let dots = Transition::Dots { size: 0.1, spread: 0.6, feather: 0.05, center: [0.0, 0.0], border: Border::NONE };
        let early = dots.apply(&a, &b, 0.3);
        assert!(early.get(80, 45).b > 0.99, "the dot at the center has grown");
        assert!(early.get(84, 45).r < 0.5, "into a dot");
        assert!(early.get(5, 5).r > 0.99, "the corners have not started");
        let late = dots.apply(&a, &b, 0.97);
        assert!(late.pixels().iter().all(|c| c.b > 0.99), "the dots have merged");
    }

    #[test]
    fn the_drip_uncovers_b_from_the_top() {
        let a = Frame::filled(64, 36, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(64, 36, Rgba::rgb(0.0, 0.0, 1.0));
        let drip = Transition::Drip { columns: 16, irregularity: 0.0, seed: 1 };
        let mid = drip.apply(&a, &b, 0.5);
        for x in [2, 30, 61] {
            assert!(mid.get(x, 2).b > 0.99 && mid.get(x, 33).r > 0.99, "column at {x}");
        }
        // Irregular, the columns fall at their own pace.
        let ragged = Transition::Drip { columns: 16, irregularity: 1.0, seed: 3 }.apply(&a, &b, 0.4);
        let tops: Vec<u32> = (0..16).map(|c| (0..36).find(|&y| ragged.get(c * 4 + 2, y).r > 0.5).unwrap_or(36)).collect();
        assert!(tops.iter().max() > tops.iter().min(), "{tops:?}");
    }

    #[test]
    fn doors_open_from_the_middle() {
        let a = Frame::filled(100, 50, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(100, 50, Rgba::rgb(0.0, 0.0, 1.0));
        let doors = Transition::Doors { vertical: false, stage: Stage::NONE };
        let early = doors.apply(&a, &b, 0.3);
        assert!(early.get(50, 25).b > 0.99, "b between the doors");
        assert!(early.get(10, 25).r > 0.5 && early.get(90, 25).r > 0.5, "the doors on both sides");
    }

    #[test]
    fn the_strobe_alternates_between_the_clips() {
        let a = Frame::filled(8, 8, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(8, 8, Rgba::rgb(0.0, 0.0, 1.0));
        let strobe = Transition::Strobe { flashes: 2, strength: 1.5, color: Rgba::WHITE };
        let shows_b = |p: f32| {
            let c = strobe.apply(&a, &b, p).get(4, 4);
            c.b > c.r
        };
        assert!(!shows_b(0.1) && shows_b(0.3) && !shows_b(0.45) && shows_b(0.7) && shows_b(0.95));
    }

    #[test]
    fn the_flash_burns_out_around_the_cut_only() {
        let grey = Frame::filled(8, 8, Rgba::rgb(0.18, 0.18, 0.18));
        let flash = Transition::Flash { strength: 1.5, color: Rgba::WHITE };
        assert!(flash.apply(&grey, &grey, 0.25).get(4, 4).r < 0.25, "still the picture a quarter in");
        assert!(flash.apply(&grey, &grey, 0.5).get(4, 4).r > 1.0, "white at the cut");
        assert!(flash.apply(&grey, &grey, 0.75).get(4, 4).r < 0.25, "the picture again");
    }
}
