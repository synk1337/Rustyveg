//! Animations of a clip without a single keyframe: how it comes in, how it goes out, how it moves
//! in between. What CapCut's In, Out and Combo animations do, and what After Effects' animation
//! presets or Premiere Pro's motion presets give a clip, here as three effects that know their
//! clip's length ([`FxContext::length`]): the entrance plays over its first moments, the exit over
//! its last ones, the loop all along.
//!
//! An animation is a [`Pose`] of the picture as placed in the frame (moved, scaled, turned in its
//! plane or in 3D about a pivot, faded) at each instant, a projective map like the 3D transform's
//! ([`Homography`]). Its **motion blur** is real: the poses over the shutter (a fraction of a
//! frame) are averaged, up to 16 of them, as many as the picture moves (a sample per pixel and a
//! half), so a slide across the frame streaks and a still picture costs one sample (`fx_animate`).
//! A wipe reveals the picture from a side over a soft edge; a blur brings it into focus.

use std::f64::consts::{PI, TAU};

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo, Time};

use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;
use crate::optics::{to_display, to_linear};
use crate::transform::{Homography, MIN_SIGMA, softened, with_blur};
use crate::transition::par_frame;
use crate::{Frame, Rgba};

const ANIMATE: &str = n_("Animate");

/// The identifiers of the animations: the library puts one on each clip of a track, and replaces
/// the one a clip already has.
pub const ANIMATIONS: [&str; 3] = ["rveg.anim_in", "rveg.anim_out", "rveg.anim_loop"];

/// Whether the effect `id` is an animation ([`ANIMATIONS`]).
pub fn is_animation(id: &str) -> bool {
    ANIMATIONS.contains(&id)
}

/// What an animation does over its clip (the library's tiles and preview, the timeline's bands).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// Comes in over its first so many seconds.
    In(f64),
    /// Goes out over its last so many seconds.
    Out(f64),
    /// Moves all along, a cycle every so many seconds.
    Loop(f64),
}

/// How the picture comes in or goes out.
pub const KINDS: &[&str] = &[n_("Fade"), n_("Slide"), n_("Zoom"), n_("Spin"), n_("Swing"), n_("Flip"), n_("Stretch"), n_("Wipe"), n_("Blur")];
/// The side it comes from or goes to.
pub const SIDES: &[&str] = &[n_("Left"), n_("Right"), n_("Top"), n_("Bottom")];
/// How its progress goes ([`ease`]).
pub const EASINGS: &[&str] = &[n_("Smooth"), n_("Ease in and out"), n_("Linear"), n_("Overshoot"), n_("Bounce"), n_("Elastic")];
/// How it moves all along.
pub const LOOPS: &[&str] = &[n_("Pulse"), n_("Heartbeat"), n_("Rock"), n_("Float"), n_("Shake"), n_("Pendulum"), n_("Spin"), n_("Jelly"), n_("Sway in 3D"), n_("Orbit")];

/// The progress `p` (0 to 1, clamped) of an entrance through the curve `easing` ([`EASINGS`]): 0
/// away, 1 in place, beyond it for a moment when it overshoots. An exit runs it backward.
pub fn ease(easing: u32, p: f64) -> f64 {
    let p = p.clamp(0.0, 1.0);
    match easing {
        1 => {
            if p < 0.5 {
                4.0 * p * p * p
            } else {
                1.0 - (2.0 - 2.0 * p).powi(3) / 2.0
            }
        }
        2 => p,
        3 => {
            let (c1, c3) = (1.70158, 2.70158);
            1.0 + c3 * (p - 1.0).powi(3) + c1 * (p - 1.0).powi(2)
        }
        4 => bounce(p),
        5 if p > 0.0 && p < 1.0 => 1.0 + 2f64.powf(-10.0 * p) * ((10.0 * p - 0.75) * TAU / 3.0).sin(),
        5 => p,
        _ => 1.0 - (1.0 - p).powi(3),
    }
}

/// A ball dropped on the ground, bouncing three times lower (Penner's bounce).
fn bounce(p: f64) -> f64 {
    let (n, d) = (7.5625, 2.75);
    let q = |at: f64| p - at / d;
    if p < 1.0 / d {
        n * p * p
    } else if p < 2.0 / d {
        n * q(1.5).powi(2) + 0.75
    } else if p < 2.5 / d {
        n * q(2.25).powi(2) + 0.9375
    } else {
        n * q(2.625).powi(2) + 0.984375
    }
}

/// `x` − ⌊`x`⌋: the fraction of a cycle, precise however long the clip.
fn turns(x: f64) -> f64 {
    x.rem_euclid(1.0)
}

/// The picture in the frame at an instant: moved by (`x`, `y`) pixels, scaled by `sx` × `sy`,
/// turned in its plane (`roll`), about the horizontal axis (`tilt`: the top goes away) and the
/// vertical one (`swivel`: the right side goes away), in radians, about `pivot` (0 to 1 across
/// the frame); with an opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub x: f64,
    pub y: f64,
    pub sx: f64,
    pub sy: f64,
    pub roll: f64,
    pub tilt: f64,
    pub swivel: f64,
    pub pivot: [f64; 2],
    pub opacity: f64,
}

impl Pose {
    /// In place.
    pub const REST: Pose = Pose { x: 0.0, y: 0.0, sx: 1.0, sy: 1.0, roll: 0.0, tilt: 0.0, swivel: 0.0, pivot: [0.5, 0.5], opacity: 1.0 };

    /// Whether the picture is where it belongs (its opacity aside).
    fn still(&self) -> bool {
        [self.x, self.y, self.roll, self.tilt, self.swivel, self.sx - 1.0, self.sy - 1.0].iter().all(|v| v.abs() < 1e-9)
    }

    /// The map of the frame (0 to 1 across it) to the pixels of a `w` × `h` result, seen in
    /// perspective (a 40° field of view) when turned in 3D.
    pub fn forward(&self, w: f64, h: f64) -> [f64; 9] {
        let k = 20f64.to_radians().tan() / (h / 2.0);
        let (sr, cr) = self.roll.sin_cos();
        let (st, ct) = self.tilt.sin_cos();
        let (ss, cs) = self.swivel.sin_cos();
        // A point of the frame (pixels from the pivot) in front of the eye; z goes away.
        let turned = |x: f64, y: f64| {
            let (x, y) = (x * self.sx, y * self.sy);
            let (x1, y1) = (x * cr - y * sr, x * sr + y * cr);
            let (y2, z2) = (y1 * ct, -y1 * st);
            (x1 * cs - z2 * ss, y2, x1 * ss + z2 * cs)
        };
        let (eu, ev) = (turned(w, 0.0), turned(0.0, h));
        let (px, py) = (self.pivot[0] * w, self.pivot[1] * h);
        let (cx, cy) = (w / 2.0, h / 2.0);
        let o = turned(-px, -py);
        // From the middle of the frame.
        let o = (o.0 + px - cx + self.x, o.1 + py - cy + self.y, o.2);
        [
            eu.0 + cx * k * eu.2,
            ev.0 + cx * k * ev.2,
            o.0 + cx * (1.0 + k * o.2),
            eu.1 + cy * k * eu.2,
            ev.1 + cy * k * ev.2,
            o.1 + cy * (1.0 + k * o.2),
            k * eu.2,
            k * ev.2,
            1.0 + k * o.2,
        ]
    }
}

/// Where the forward map `m` puts the point (`u`, `v`) of the frame (far away behind the eye).
fn project(m: &[f64; 9], u: f64, v: f64) -> [f64; 2] {
    let w = m[6] * u + m[7] * v + m[8];
    if w <= 1e-9 {
        return [1e9, 1e9];
    }
    [(m[0] * u + m[1] * v + m[2]) / w, (m[3] * u + m[4] * v + m[5]) / w]
}

/// The most samples of the shutter.
pub const MAX_SAMPLES: usize = 16;

/// What an animation draws at an instant: the poses over the shutter (maps from the result to the
/// picture, opacities), a wipe (coverage = a·x + b·y + c, clamped) and a blur first.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub samples: Vec<(Homography, f32)>,
    pub wipe: [f32; 3],
    pub sigma: f32,
}

/// No wipe: covered everywhere.
const UNWIPED: [f32; 3] = [0.0, 0.0, 1.0];

impl Plan {
    /// The plan of `pose_at` (the pose at a local time, in seconds) at `ctx` on a `w` × `h` frame,
    /// over a shutter of `shutter` frames; `None` when the picture stays as it is.
    fn new(ctx: &FxContext, w: u32, h: u32, shutter: f64, wipe: [f32; 3], sigma: f32, pose_at: impl Fn(f64) -> Pose) -> Option<Plan> {
        let (wf, hf) = (w as f64, h as f64);
        let t = ctx.time.seconds();
        let span = shutter.max(0.0) * ctx.frame_rate.frame_duration().seconds();
        // As many samples as the picture moves over the shutter, a sample per pixel and a half.
        // The shutter closes at the frame's instant: the first frame of an entrance is still
        // empty, the frame after its end is in place.
        let n = if span > 0.0 {
            let (a, b) = (pose_at(t - span).forward(wf, hf), pose_at(t).forward(wf, hf));
            let moved = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.5, 0.5]]
                .iter()
                .map(|[u, v]| {
                    let (p, q) = (project(&a, *u, *v), project(&b, *u, *v));
                    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt()
                })
                .fold(0f64, f64::max);
            ((moved / 1.5).ceil() as usize).clamp(1, MAX_SAMPLES)
        } else {
            1
        };
        let poses: Vec<Pose> = (0..n).map(|i| pose_at(t - span * (n - 1 - i) as f64 / n as f64)).collect();
        let at_rest = poses.iter().all(|p| p.still() && p.opacity >= 1.0);
        if at_rest && wipe == UNWIPED && sigma < MIN_SIGMA {
            return None;
        }
        let samples = poses.iter().map(|p| (Homography::inverse_of(p.forward(wf, hf), true), p.opacity.clamp(0.0, 1.0) as f32)).collect();
        Some(Plan { samples, wipe, sigma: if sigma < MIN_SIGMA { 0.0 } else { sigma } })
    }

    /// The pixel centered at (`x`, `y`) (`fx_animate`).
    fn pixel(&self, src: &Frame, x: f32, y: f32) -> Rgba {
        let mut acc = Rgba::TRANSPARENT;
        for (map, opacity) in &self.samples {
            acc = acc + map.pixel(src, x, y) * *opacity;
        }
        let cover = (self.wipe[0] * x + self.wipe[1] * y + self.wipe[2]).clamp(0.0, 1.0);
        acc * (1.0 / self.samples.len() as f32 * cover)
    }

    /// Whether it leaves a trail: averaged in linear light, so that lights stay bright.
    fn trails(&self) -> bool {
        self.samples.len() > 1
    }

    pub fn apply(&self, frame: &mut Frame) {
        let mut src = softened(frame, self.sigma).into_owned();
        if self.trails() {
            to_linear(&mut src);
        }
        *frame = par_frame(frame.width(), frame.height(), |x, y| self.pixel(&src, x as f32 + 0.5, y as f32 + 0.5));
        if self.trails() {
            to_display(frame);
        }
    }

    /// K: samples, wipe (3), then for each sample its map (9) and opacity.
    pub fn kernel(&self) -> FxKernel {
        let mut params = vec![self.samples.len() as f32];
        params.extend(self.wipe);
        for (map, opacity) in &self.samples {
            params.extend(map.h);
            params.push(*opacity);
        }
        let map = FxKernel::Map { entry: "fx_animate", params, table: Vec::new() };
        with_blur(self.sigma, if self.trails() { FxKernel::Seq(vec![FxKernel::Linear(true), map, FxKernel::Linear(false)]) } else { map })
    }
}

// ---------------------------------------------------------------------------------------------
// Entrance and exit

/// The settings an entrance and an exit share.
macro_rules! in_out {
    ($name:ident, $id:literal, $label:expr, $kind:expr) => {
        plugin!($name, $id, $label, ANIMATE, [
            ParamSpec::choice("kind", n_("Animation"), KINDS, $kind),
            ParamSpec::choice("side", n_("Side"), SIDES, 0),
            ParamSpec::float("duration", n_("Duration"), "s", 0.05, 10.0, 0.5),
            ParamSpec::choice("easing", n_("Easing"), EASINGS, 0),
            ParamSpec::float("strength", n_("Strength"), "%", -300.0, 300.0, 100.0),
            ParamSpec::toggle("fade", n_("Fade as well"), false),
            ParamSpec::float("motion_blur", n_("Motion blur"), "%", 0.0, 100.0, 50.0),
        ]);
    };
}

in_out!(AnimateIn, "rveg.anim_in", n_("Entrance animation"), 1);
in_out!(AnimateOut, "rveg.anim_out", n_("Exit animation"), 1);

/// An entrance or an exit, read at an instant.
struct InOut {
    kind: u32,
    side: u32,
    duration: f64,
    easing: u32,
    a: f64,
    fade: bool,
}

impl InOut {
    fn read(p: &Params, t: Time) -> InOut {
        InOut {
            kind: p.choice("kind"),
            side: p.choice("side"),
            duration: (p.float("duration", t) as f64).max(0.01),
            easing: p.choice("easing"),
            a: p.float("strength", t) as f64 / 100.0,
            fade: p.toggle("fade"),
        }
    }

    /// The pose at `e`, the eased progress (0 away, 1 in place), on a `w` × `h` frame.
    fn pose(&self, e: f64, w: f64, h: f64) -> Pose {
        let (away, a) = (1.0 - e, self.a);
        let mut pose = Pose::REST;
        // Left and top: toward negative x or y.
        let sign = if self.side % 2 == 0 { -1.0 } else { 1.0 };
        let across = self.side < 2;
        // The middle of the side.
        let edge = [[0.0, 0.5], [1.0, 0.5], [0.5, 0.0], [0.5, 1.0]][self.side.min(3) as usize];
        let grown = |from: f64| (from + (1.0 - from) * e).max(0.0);
        match self.kind {
            0 => pose.opacity = e,
            1 if across => pose.x = sign * away * a * w,
            1 => pose.y = sign * away * a * h,
            2 => {
                let s = grown((1.0 - a).max(0.0));
                (pose.sx, pose.sy) = (s, s);
            }
            3 => {
                pose.roll = sign * away * a * TAU;
                (pose.sx, pose.sy) = (e.max(0.0), e.max(0.0));
            }
            4 => {
                // A door on its hinges, the far side swinging in from behind.
                let angle = away * a * PI / 2.0;
                pose.pivot = edge;
                match self.side {
                    0 => pose.swivel = angle,
                    1 => pose.swivel = -angle,
                    2 => pose.tilt = -angle,
                    _ => pose.tilt = angle,
                }
            }
            5 if across => pose.swivel = sign * away * a * PI / 2.0,
            5 => pose.tilt = -sign * away * a * PI / 2.0,
            6 => {
                pose.pivot = edge;
                let s = grown((1.0 - a).max(0.0));
                if across { pose.sx = s } else { pose.sy = s }
            }
            _ => {}
        }
        if self.fade && self.kind != 0 {
            pose.opacity = e;
        }
        pose
    }

    /// The wipe at `e` on a `w` × `h` frame: the picture revealed from its side over a soft edge.
    fn wipe(&self, e: f64, w: f64, h: f64) -> [f32; 3] {
        // Once it has come all the way, nothing left to wipe.
        if self.kind != 7 || e >= 1.0 {
            return UNWIPED;
        }
        let across = self.side < 2;
        let length = if across { w } else { h };
        let soft = (self.a.abs() * 0.1 * length).max(1.0);
        let reach = -soft / 2.0 + e * (length + soft);
        // The distance from the side: s = dx·x + dy·y + s0.
        let (dx, dy, s0) = match self.side {
            0 => (1.0, 0.0, 0.0),
            1 => (-1.0, 0.0, w),
            2 => (0.0, 1.0, 0.0),
            _ => (0.0, -1.0, h),
        };
        [(-dx / soft) as f32, (-dy / soft) as f32, ((reach - s0) / soft + 0.5) as f32]
    }

    /// The blur at `e` (render pixels) on a frame `h` pixels high.
    fn sigma(&self, e: f64, h: f64) -> f32 {
        if self.kind == 8 { ((1.0 - e) * self.a * 0.025 * h).max(0.0) as f32 } else { 0.0 }
    }
}

/// The plan of an entrance (`exit`: of an exit) at `ctx` on a `w` × `h` frame.
fn in_out_plan(p: &Params, ctx: &FxContext, w: u32, h: u32, exit: bool) -> Option<Plan> {
    let anim = InOut::read(p, ctx.time);
    let length = ctx.length.map(|l| l.seconds());
    // The eased progress at a local time: an exit is an entrance backward from the end; without a
    // clip (a track, the output without an end), none.
    let progress = |s: f64| match (exit, length) {
        (false, _) => ease(anim.easing, s / anim.duration),
        (true, Some(l)) => ease(anim.easing, (l - s) / anim.duration),
        (true, None) => 1.0,
    };
    let (wf, hf) = (w as f64, h as f64);
    let e = progress(ctx.time.seconds());
    let shutter = p.float("motion_blur", ctx.time) as f64 / 100.0;
    Plan::new(ctx, w, h, shutter, anim.wipe(e, wf, hf), anim.sigma(e, hf), |s| anim.pose(progress(s), wf, hf))
}

impl VideoFx for AnimateIn {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(plan) = in_out_plan(p, ctx, frame.width(), frame.height(), false) {
            plan.apply(frame);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(in_out_plan(p, ctx, w, h, false).map_or(FxKernel::Identity, |plan| plan.kernel()))
    }
    fn framed(&self) -> bool {
        true
    }
    fn motion(&self, p: &Params) -> Option<Motion> {
        Some(Motion::In(p.float("duration", Time::ZERO) as f64))
    }
}

impl VideoFx for AnimateOut {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(plan) = in_out_plan(p, ctx, frame.width(), frame.height(), true) {
            plan.apply(frame);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(in_out_plan(p, ctx, w, h, true).map_or(FxKernel::Identity, |plan| plan.kernel()))
    }
    fn framed(&self) -> bool {
        true
    }
    fn motion(&self, p: &Params) -> Option<Motion> {
        Some(Motion::Out(p.float("duration", Time::ZERO) as f64))
    }
}

// ---------------------------------------------------------------------------------------------
// Loop

plugin!(AnimateLoop, "rveg.anim_loop", n_("Looping animation"), ANIMATE, [
    ParamSpec::choice("kind", n_("Animation"), LOOPS, 0),
    ParamSpec::float("cycle", n_("Cycle"), "s", 0.1, 20.0, 1.5),
    ParamSpec::float("strength", n_("Strength"), "%", -400.0, 400.0, 100.0),
    ParamSpec::float("motion_blur", n_("Motion blur"), "%", 0.0, 100.0, 50.0),
]);

/// The pose of the loop `kind` ([`LOOPS`]) `s` seconds into its clip, a cycle every `cycle`
/// seconds, at strength `a` (1 = 100 %), on a `w` × `h` frame. Each one starts in place.
fn loop_pose(kind: u32, s: f64, cycle: f64, a: f64, w: f64, h: f64) -> Pose {
    let f = 1.0 / cycle.max(0.01);
    let phase = turns(s * f);
    let wave = (TAU * phase).sin();
    let deg = |d: f64| (d * a).to_radians();
    let mut pose = Pose::REST;
    match kind {
        0 => {
            let k = 1.0 + 0.06 * a * (0.5 - 0.5 * (TAU * phase).cos());
            (pose.sx, pose.sy) = (k, k);
        }
        1 => {
            // Two beats, the second one softer.
            let bump = |at: f64| {
                let d = turns(phase - at + 0.5) - 0.5;
                (-(d / 0.045).powi(2)).exp()
            };
            let k = 1.0 + 0.08 * a * (bump(0.1) + 0.7 * bump(0.3));
            (pose.sx, pose.sy) = (k, k);
        }
        2 => pose.roll = deg(6.0) * wave,
        3 => {
            pose.y = -0.02 * h * a * wave;
            pose.roll = deg(1.2) * wave;
        }
        4 => {
            // Unrelated frequencies: never twice the same way.
            let th = TAU * s * f;
            pose.x = 0.01 * w * a * (0.6 * (3.0 * th).sin() + 0.4 * (4.7 * th).sin());
            pose.y = 0.012 * h * a * (0.6 * (3.3 * th).sin() + 0.4 * (5.1 * th).sin());
            pose.roll = deg(0.8) * (3.9 * th).sin();
        }
        5 => {
            pose.pivot = [0.5, 0.0];
            pose.roll = deg(10.0) * wave;
        }
        6 => pose.roll = TAU * turns(a * s * f),
        7 => {
            pose.pivot = [0.5, 1.0];
            (pose.sx, pose.sy) = (1.0 + 0.07 * a * wave, 1.0 - 0.07 * a * wave);
        }
        8 => {
            pose.swivel = deg(18.0) * wave;
            pose.tilt = deg(7.0) * (2.0 * TAU * phase).sin();
        }
        _ => {
            let r = 0.012 * h * a;
            (pose.x, pose.y) = (r * wave, r * ((TAU * phase).cos() - 1.0));
        }
    }
    pose
}

fn loop_plan(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Plan> {
    let t = ctx.time;
    let (kind, cycle, a) = (p.choice("kind"), p.float("cycle", t) as f64, p.float("strength", t) as f64 / 100.0);
    let shutter = p.float("motion_blur", t) as f64 / 100.0;
    let (wf, hf) = (w as f64, h as f64);
    Plan::new(ctx, w, h, shutter, UNWIPED, 0.0, |s| loop_pose(kind, s.max(0.0), cycle, a, wf, hf))
}

impl VideoFx for AnimateLoop {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        if let Some(plan) = loop_plan(p, ctx, frame.width(), frame.height()) {
            plan.apply(frame);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(loop_plan(p, ctx, w, h).map_or(FxKernel::Identity, |plan| plan.kernel()))
    }
    fn framed(&self) -> bool {
        true
    }
    fn motion(&self, p: &Params) -> Option<Motion> {
        Some(Motion::Loop(p.float("cycle", Time::ZERO) as f64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{FrameRate, ParamValue, ParamValues};

    fn values(pairs: &[(&str, ParamValue)]) -> ParamValues {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    /// A frame with a bright square in its middle, on a dark ground.
    fn picture() -> Frame {
        Frame::from_fn(64, 36, |x, y| if (24..40).contains(&x) && (10..26).contains(&y) { Rgba::rgb(1.0, 0.9, 0.2) } else { Rgba::rgb(0.1, 0.2, 0.4) })
    }

    fn at(t: f64, length: f64) -> FxContext {
        FxContext { time: Time::from_seconds(t), scale: 1.0, frame_rate: FrameRate::FPS_30, length: Some(Time::from_seconds(length)) }
    }

    fn render(fx: &dyn VideoFx, v: &ParamValues, ctx: &FxContext) -> Frame {
        let mut f = picture();
        fx.apply(&mut f, &Params::new(fx.info().params, v), ctx);
        f
    }

    /// The middle of the bright square's columns (weighted by brightness).
    fn bright_x(f: &Frame) -> f32 {
        let (mut sum, mut weight) = (0.0, 0.0);
        for y in 0..f.height() {
            for x in 0..f.width() {
                let v = f.get(x, y).g;
                if v > 0.5 {
                    sum += x as f32 * v;
                    weight += v;
                }
            }
        }
        if weight > 0.0 { sum / weight } else { -1.0 }
    }

    #[test]
    fn easings_go_from_away_to_in_place() {
        for easing in 0..EASINGS.len() as u32 {
            assert!(ease(easing, 0.0).abs() < 1e-9, "{easing}");
            assert!((ease(easing, 1.0) - 1.0).abs() < 1e-9, "{easing}");
            assert!((ease(easing, 2.0) - 1.0).abs() < 1e-9, "{easing}");
        }
        // Smooth slows down at the end, overshoot goes beyond, bounce touches 1 before the end.
        assert!(ease(0, 0.5) > 0.8);
        assert!((0..100).any(|i| ease(3, i as f64 / 100.0) > 1.05));
        assert!((ease(4, 1.0 / 2.75) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_slide_comes_in_from_its_side_and_ends_in_place() {
        let fx = AnimateIn;
        let v = values(&[("kind", ParamValue::Choice(1)), ("side", ParamValue::Choice(0)), ("duration", ParamValue::from(1.0_f32)), ("motion_blur", ParamValue::from(0.0_f32))]);
        // At its start, the picture is outside the frame on the left: nothing shows.
        let first = render(&fx, &v, &at(0.0, 4.0));
        assert!(first.pixels().iter().all(|p| p.a < 1e-3));
        // Halfway, the square is on its way, left of its place.
        let half = bright_x(&render(&fx, &v, &at(0.3, 4.0)));
        assert!(half > 0.0 && half < 31.0, "{half}");
        // After it, the picture is as it was.
        let done = render(&fx, &v, &at(1.5, 4.0));
        assert_eq!(done.pixels(), picture().pixels());
    }

    #[test]
    fn an_exit_plays_backward_over_the_end_of_its_clip() {
        let fx = AnimateOut;
        let v = values(&[("kind", ParamValue::Choice(2)), ("duration", ParamValue::from(0.5_f32)), ("motion_blur", ParamValue::from(0.0_f32))]);
        assert_eq!(render(&fx, &v, &at(1.0, 4.0)).pixels(), picture().pixels());
        // At the end, shrunk to nothing.
        let end = render(&fx, &v, &at(4.0, 4.0));
        assert!(end.pixels().iter().all(|p| p.a < 1e-3));
        // In between, smaller: less of the frame covered.
        let mid = render(&fx, &v, &at(3.75, 4.0));
        let covered = mid.pixels().iter().filter(|p| p.a > 0.5).count();
        assert!(covered > 64 * 36 / 2 && covered < 64 * 36 * 9 / 10, "{covered}");
        // Without a clip's end (a track), no exit.
        let ctx = FxContext { length: None, ..at(4.0, 4.0) };
        assert_eq!(render(&fx, &v, &ctx).pixels(), picture().pixels());
    }

    #[test]
    fn motion_blur_streaks_a_fast_slide_and_costs_nothing_at_rest() {
        let v = |blur: f32| values(&[("kind", ParamValue::Choice(1)), ("duration", ParamValue::from(0.4_f32)), ("easing", ParamValue::Choice(2)), ("motion_blur", ParamValue::from(blur))]);
        let plan = |blur, t| in_out_plan(&Params::new(AnimateIn::INFO.params, &v(blur)), &at(t, 4.0), 640, 360, false);
        assert_eq!(plan(0.0, 0.2).unwrap().samples.len(), 1);
        // 640 px in 0.4 s at 30 fps, half a frame of shutter: about 27 px, 16 samples.
        assert_eq!(plan(50.0, 0.2).unwrap().samples.len(), MAX_SAMPLES);
        assert!(plan(50.0, 2.0).is_none());
        // The streak: a sharp edge becomes a ramp.
        let sharp = render(&AnimateIn, &v(0.0), &at(0.2, 4.0));
        let blurred = render(&AnimateIn, &v(50.0), &at(0.2, 4.0));
        let partial = |f: &Frame| f.pixels().iter().filter(|p| p.a > 0.05 && p.a < 0.95).count();
        assert!(partial(&blurred) > partial(&sharp) + 36, "{} {}", partial(&blurred), partial(&sharp));
    }

    #[test]
    fn every_kind_comes_in_and_settles() {
        for kind in 0..KINDS.len() as u32 {
            for side in 0..4 {
                let v = values(&[("kind", ParamValue::Choice(kind)), ("side", ParamValue::Choice(side)), ("duration", ParamValue::from(0.5_f32)), ("fade", ParamValue::Toggle(true))]);
                let start = render(&AnimateIn, &v, &at(0.0, 3.0));
                // Faded out at the start (every kind fades as well here).
                assert!(start.pixels().iter().all(|p| p.a < 1e-3), "{kind} {side}");
                let mid = render(&AnimateIn, &v, &at(0.2, 3.0));
                assert!(mid.pixels().iter().any(|p| p.a > 0.05), "{kind} {side}");
                assert_eq!(render(&AnimateIn, &v, &at(0.6, 3.0)).pixels(), picture().pixels(), "{kind} {side}");
            }
        }
    }

    #[test]
    fn loops_start_in_place_and_move() {
        for kind in 0..LOOPS.len() as u32 {
            let v = values(&[("kind", ParamValue::Choice(kind)), ("cycle", ParamValue::from(1.0_f32)), ("motion_blur", ParamValue::from(0.0_f32))]);
            let p = Params::new(AnimateLoop::INFO.params, &v);
            let rest = loop_pose(kind, 0.0, 1.0, 1.0, 64.0, 36.0);
            let fwd = rest.forward(64.0, 36.0);
            let corner = project(&fwd, 1.0, 1.0);
            assert!((corner[0] - 64.0).abs() < 0.1 && (corner[1] - 36.0).abs() < 0.1, "{kind}: {corner:?}");
            let moving = (1..10).any(|i| loop_plan(&p, &at(i as f64 * 0.1, 5.0), 640, 360).is_some());
            assert!(moving, "{kind}");
        }
    }
}
