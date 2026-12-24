//! Motion blur of a video: what a camera lets in while its shutter is open.
//!
//! A video only keeps instants. Between two neighboring frames, the optical flow ([`crate::flow`])
//! says where everything goes; the picture is moved along it, to as many positions as the fastest
//! point crosses pixels, and those are averaged. The trail is therefore one, never a row of copies,
//! and there is no number of samples to choose. The average is made in **linear light**, as on a
//! sensor: a lamp that passes leaves a bright streak, where an average of display values leaves a
//! grey one.
//!
//! Two users: the motion blur of the project (every video, over the shutter of a frame), and the
//! **Motion blur** effect of a clip ([`MotionBlur`]), an effect of time ([`Temporal::Expose`]) that
//! blurs both ways around the frame, as far as you like.
//!
//! [`expose`] is the computation of the CPU engine; the `motion_trail` kernel its GPU port.

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::color::display_encode;
use crate::flow::Flow;
use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;
use crate::time::Temporal;
use crate::transition::{MISS_SHARP, Morph, par_frame};
use crate::{Frame, Rgba};

/// Part of the way between two neighboring frames that is seen while the shutter is open: 0 is the
/// first, 1 the second. It may go backward (a clip played in reverse), and past either (the motion
/// is then taken to go on).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Exposure {
    pub from: f32,
    pub to: f32,
}

/// What an [`Exposure`] shows once the motion is known.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The first frame as it is, or the second: nothing moves, or nothing says how (two different
    /// shots).
    First,
    Second,
    /// The average of so many positions along the motion.
    Trail(u32),
}

/// Pixels between two positions of a trail.
const STEP: f32 = 1.5;
/// Most positions averaged: the fastest ones are then a little further apart.
const MOST: f32 = 96.0;
/// Motion that does not show (pixels).
const STILL: f32 = 0.05;
/// Share of the picture that the motion leaves unexplained when there is nothing to follow: another
/// shot, a flash, a move too fast for the flow. On real shots, under 3 % up to 250 pixels per frame
/// in Full HD; from 14 % on a cut.
const LOST: f32 = 0.1;

impl Exposure {
    pub fn new(from: f32, to: f32) -> Exposure {
        Exposure { from, to }
    }

    /// What it shows of two frames of `w × h` pixels that move by `flow`.
    pub fn seen(&self, flow: &Flow, w: u32, h: u32) -> Seen {
        let (sx, sy) = (w as f32 / flow.width as f32, h as f32 / flow.height as f32);
        let far = flow.data.iter().map(|f| (f[0] * sx).hypot(f[1] * sy)).fold(0.0, f32::max);
        if far < STILL || lost(flow) > LOST {
            return if (self.from + self.to) / 2.0 <= 0.5 { Seen::First } else { Seen::Second };
        }
        Seen::Trail((far * (self.to - self.from).abs() / STEP).ceil().clamp(1.0, MOST) as u32)
    }

    /// Settings and table of the `motion_trail` kernel, for `taps` positions along `flow`.
    pub fn params(&self, taps: u32, flow: &Flow) -> (Vec<f32>, Vec<f32>) {
        (vec![self.from, self.to, taps as f32, flow.width as f32, flow.height as f32, MISS_SHARP], flow.table())
    }
}

/// Share of the picture that the motion leaves unexplained, apart from what enters or leaves the
/// frame: a fast pan has a good reason for that.
fn lost(flow: &Flow) -> f32 {
    let (right, bottom) = ((flow.width - 1) as f32, (flow.height - 1) as f32);
    let inside = |x: f32, y: f32| (0.0..=right).contains(&x) && (0.0..=bottom).contains(&y);
    let (mut sum, mut count) = (0.0, 0.0f32);
    for (i, (f, miss)) in flow.data.iter().zip(&flow.miss).enumerate() {
        let (x, y) = ((i % flow.width) as f32, (i / flow.width) as f32);
        if inside(x - f[0] / 2.0, y - f[1] / 2.0) && inside(x + f[0] / 2.0, y + f[1] / 2.0) {
            sum += miss;
            count += 1.0;
        }
    }
    // Everything leaves the frame: nothing to see in both.
    if count == 0.0 { 1.0 } else { sum / count }
}

/// The average of `taps` positions between `a` and `b` along `flow`. Both come in linear light
/// ([`crate::optics::to_linear`]), the result is back on the display curve.
pub fn expose(a: &Frame, b: &Frame, flow: &Flow, exposure: Exposure, taps: u32) -> Frame {
    let (w, h) = a.size();
    let positions: Vec<Morph> = (0..taps)
        .map(|k| {
            let u = (k as f32 + 0.5) / taps as f32;
            Morph::new(flow, 1.0, exposure.from + (exposure.to - exposure.from) * u, w as f32, h as f32)
        })
        .collect();
    let share = 1.0 / taps.max(1) as f32;
    par_frame(w, h, |x, y| {
        let mut acc = Rgba::TRANSPARENT;
        for m in &positions {
            acc = acc + m.pixel(a, b, flow, x as f32 + 0.5, y as f32 + 0.5);
        }
        let p = acc.scale(share);
        if p.a <= 1e-6 { p } else { Rgba::from_straight(p.straight().map(display_encode), p.a) }
    })
}

plugin!(MotionBlur, "rveg.motion_blur", n_("Motion blur"), n_("Blur"), [
    ParamSpec::float("strength", n_("Strength"), "%", 0.0, 300.0, 100.0),
]);

impl VideoFx for MotionBlur {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Alone (a still, the library), it changes nothing: the engine does the work.
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    /// In the frame: the moves of the Pan/Crop leave a trail too.
    fn framed(&self) -> bool {
        true
    }
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        let open = p.float("strength", ctx.time) / 100.0;
        (open > 0.0).then_some(Temporal::Expose { open })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::optics::to_linear;

    /// A light of `r` pixels at (`x`, `y`) on a dark, slightly textured wall.
    fn lamp(x: f32, y: f32, r: f32) -> Frame {
        Frame::from_fn(160, 90, |i, j| {
            let (u, v) = (i as f32 + 0.5, j as f32 + 0.5);
            let k = (r - (u - x).hypot(v - y) + 0.5).clamp(0.0, 1.0);
            let wall = 0.1 + 0.03 * (0.2 * u).sin() * (0.17 * v).cos();
            let c = wall + (1.0 - wall) * k;
            Rgba::rgb(c, c, c)
        })
    }

    fn blurred(a: &Frame, b: &Frame, e: Exposure) -> (Frame, Seen) {
        let flow = Flow::between(a, b);
        let seen = e.seen(&flow, a.width(), a.height());
        let (mut a, mut b) = (a.clone(), b.clone());
        to_linear(&mut a);
        to_linear(&mut b);
        let Seen::Trail(taps) = seen else { return (a, seen) };
        (expose(&a, &b, &flow, e, taps), seen)
    }

    /// The exact picture of the shutter: the lamp drawn at many instants, averaged as light.
    fn exact(from: f32, to: f32, at: impl Fn(f32) -> Frame) -> Frame {
        let n = 64;
        let mut sum = Frame::filled(160, 90, Rgba::TRANSPARENT);
        for k in 0..n {
            let mut f = at(from + (to - from) * (k as f32 + 0.5) / n as f32);
            to_linear(&mut f);
            sum.pixels_mut().iter_mut().zip(f.pixels()).for_each(|(s, p)| *s = *s + p.scale(1.0 / n as f32));
        }
        crate::optics::to_display(&mut sum);
        sum
    }

    fn error(a: &Frame, b: &Frame) -> f32 {
        a.pixels().iter().zip(b.pixels()).map(|(p, q)| (p.g - q.g).abs()).sum::<f32>() / a.pixels().len() as f32
    }

    #[test]
    fn a_light_that_passes_leaves_a_streak_as_bright_as_a_camera_sees_it() {
        let at = |p: f32| lamp(60.0 + 14.0 * p, 45.0, 9.0);
        let (trail, seen) = blurred(&at(0.0), &at(1.0), Exposure::new(0.0, 1.0));
        assert!(matches!(seen, Seen::Trail(n) if (8..=13).contains(&n)), "a position every pixel and a half: {seen:?}");
        let truth = exact(0.0, 1.0, at);
        assert!(error(&trail, &truth) < 0.012, "{}", error(&trail, &truth));
        // The start of the streak, lit a third of the time: far brighter than a third.
        let (got, want) = (trail.get(55, 45).g, truth.get(55, 45).g);
        assert!((got - want).abs() < 0.08 && got > 0.5, "{got} for {want}");
    }

    #[test]
    fn the_shutter_opens_half_a_frame_goes_backward_or_beyond() {
        let at = |p: f32| lamp(70.0 + 12.0 * p, 45.0, 9.0);
        let (a, b) = (at(0.0), at(1.0));
        for (from, to) in [(0.0, 0.5), (0.8, 0.3), (0.5, 1.5), (-0.5, 0.5)] {
            let (trail, _) = blurred(&a, &b, Exposure::new(from, to));
            let truth = exact(from, to, at);
            assert!(error(&trail, &truth) < 0.012, "{from} to {to}: {}", error(&trail, &truth));
        }
    }

    #[test]
    fn a_still_picture_and_a_cut_stay_sharp() {
        let a = lamp(50.0, 40.0, 12.0);
        assert_eq!(blurred(&a, &a.clone(), Exposure::new(0.0, 1.0)).1, Seen::First);
        assert_eq!(blurred(&a, &a.clone(), Exposure::new(0.6, 1.0)).1, Seen::Second);
        // Another shot: never half of each.
        let other = Frame::from_fn(160, 90, |x, y| if (x / 13 + y / 11) % 2 == 0 { Rgba::rgb(0.9, 0.8, 0.7) } else { Rgba::rgb(0.5, 0.6, 0.7) });
        assert_eq!(blurred(&a, &other, Exposure::new(0.0, 0.5)).1, Seen::First);
        assert_eq!(blurred(&a, &other, Exposure::new(0.5, 1.0)).1, Seen::Second);
    }
}
