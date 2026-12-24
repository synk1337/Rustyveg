//! Effects of time: they read the clip at other instants, which an effect alone cannot do (it
//! sees one frame). They declare what they need ([`VideoFx::temporal`]) and the engine plans the
//! clip at those instants, its effects before them included, then combines the pictures:
//!
//! - **echo**: the picture and its echoes a little in the past, fading (trails behind a moving
//!   subject, light trails, ghosts), as Premiere Pro's and After Effects' Echo;
//! - **choppy frame rate**: the clip held at a lower frame rate (stop motion, a jerky action
//!   scene), Premiere Pro's Posterize Time;
//! - **strobe**: flashes of a color at a steady pace, now and then skipped at random.
//!
//! [`echo`] is the computation of the CPU engine; `echo_acc` and `echo_end` its GPU port.

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;
use crate::{Frame, Rgba};

const TIME: &str = n_("Time");

/// What an effect of time reads: the picture entering it at other instants of the clip.
#[derive(Clone, Debug, PartialEq)]
pub enum Temporal {
    /// The picture now, then at each offset (seconds, negative: the past) with its weight,
    /// combined by `mode`.
    Echo { taps: Vec<(f64, f32)>, mode: EchoMode },
    /// The picture at this local time (seconds) instead of now.
    Hold { at: f64 },
    /// A video wall whose first screen shows the picture now, and each next one the picture at
    /// its offset (seconds, negative: the past), painted screen by screen
    /// ([`crate::transform::Wall::paint`]).
    Screens { offsets: Vec<f64>, wall: crate::transform::Wall },
    /// The picture now repaired with the frames around it (in frames: −1 the one before), within
    /// the clip ([`crate::repair::repair`]).
    Repair { frames: Vec<i32>, repair: crate::repair::Repair },
    /// The picture blurred by its motion, around now, for `open` of the time from one frame to the
    /// next ([`crate::exposure`]).
    Expose { open: f32 },
}

/// How the echoes combine with the picture.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum EchoMode {
    /// Weighted average: the trails smear behind the subject.
    Blend,
    /// Screened over one another: bright trails that never burn out (lights, sparks, a dancer
    /// in the dark).
    Screen,
    /// Each echo laid behind the pictures before it: ghosts of a cut-out subject.
    Behind,
}

impl EchoMode {
    /// Its index on the GPU (`echo_acc`).
    pub fn gpu(self) -> f32 {
        match self {
            EchoMode::Blend => 0.0,
            EchoMode::Screen => 1.0,
            EchoMode::Behind => 2.0,
        }
    }
}

/// One echo added to the accumulated picture `acc` with weight `w` (`echo_acc`).
pub fn echo_step(acc: Rgba, p: Rgba, w: f32, mode: EchoMode) -> Rgba {
    match mode {
        EchoMode::Blend => acc + p.scale(w),
        EchoMode::Screen => Rgba { r: acc.r + p.r * w * (1.0 - acc.r), g: acc.g + p.g * w * (1.0 - acc.g), b: acc.b + p.b * w * (1.0 - acc.b), a: acc.a + p.a * w * (1.0 - acc.a) },
        EchoMode::Behind => acc + p.scale(w * (1.0 - acc.a)),
    }
}

/// The accumulated picture once every echo is in (`echo_end`): the average divided by the sum
/// of the weights.
pub fn echo_end(p: Rgba, total: f32, mode: EchoMode) -> Rgba {
    match mode {
        EchoMode::Blend => p.scale(1.0 / total.max(1e-6)),
        EchoMode::Screen | EchoMode::Behind => p,
    }
}

/// The picture (the first, weight 1) and its echoes, combined.
pub fn echo(layers: Vec<(Frame, f32)>, mode: EchoMode) -> Frame {
    let mut it = layers.into_iter();
    let Some((mut acc, w0)) = it.next() else { return Frame::new(2, 2) };
    if w0 != 1.0 {
        acc.map_in_place(|p| p.scale(w0));
    }
    let mut total = w0;
    for (f, w) in it {
        if f.size() != acc.size() {
            continue;
        }
        total += w;
        for (a, p) in acc.pixels_mut().iter_mut().zip(f.pixels()) {
            *a = echo_step(*a, *p, w, mode);
        }
    }
    acc.map_in_place(|p| echo_end(p, total, mode));
    acc
}

plugin!(Echo, "rveg.echo", n_("Echo"), TIME, [
    ParamSpec::float("count", n_("Echoes"), "", 1.0, 30.0, 6.0),
    ParamSpec::float("delay", n_("Delay"), "s", 0.01, 1.0, 0.05),
    ParamSpec::float("intensity", n_("Intensity"), "%", 0.0, 100.0, 80.0),
    ParamSpec::float("decay", n_("Decay"), "%", 0.0, 100.0, 70.0),
    ParamSpec::choice("mode", n_("Mode"), &[n_("Blend"), n_("Light trails"), n_("Ghosts behind")], 0),
]);

impl VideoFx for Echo {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    /// Alone (a still, the library), it changes nothing: the engine does the work.
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        let n = p.float("count", ctx.time).round().clamp(1.0, 30.0) as usize;
        let delay = p.float("delay", ctx.time).max(0.001) as f64;
        let (first, decay) = (p.float("intensity", ctx.time) / 100.0, p.float("decay", ctx.time) / 100.0);
        let mode = [EchoMode::Blend, EchoMode::Screen, EchoMode::Behind][p.choice("mode").min(2) as usize];
        let taps = (1..=n).map(|k| (-(k as f64) * delay, first * decay.powi(k as i32 - 1))).filter(|(_, w)| *w > 1e-3).collect();
        Some(Temporal::Echo { taps, mode })
    }
}

plugin!(ChoppyFrameRate, "rveg.choppy", n_("Choppy frame rate"), TIME, [
    ParamSpec::float("rate", n_("Frame rate"), "fps", 1.0, 60.0, 8.0),
]);

impl VideoFx for ChoppyFrameRate {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, _frame: &mut Frame, _p: &Params, _ctx: &FxContext) {}
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        Some(FxKernel::Identity)
    }
    /// The start of the frame of the lower rate the instant falls in; nothing at the project's
    /// rate or above.
    fn temporal(&self, p: &Params, ctx: &FxContext) -> Option<Temporal> {
        let rate = p.float("rate", ctx.time).max(0.1) as f64;
        if rate >= ctx.frame_rate.fps() - 1e-6 {
            return None;
        }
        // A hair past the boundary, so that a frame of the project on it lands in its own frame.
        let at = ((ctx.time.seconds() + 1e-9) * rate).floor() / rate;
        Some(Temporal::Hold { at })
    }
}

plugin!(Strobe, "rveg.strobe_light", n_("Strobe light"), TIME, [
    ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::float("period", n_("Period"), "s", 0.05, 4.0, 0.5),
    ParamSpec::float("duration", n_("Flash length"), "%", 1.0, 100.0, 20.0),
    ParamSpec::float("strength", n_("Strength"), "%", 0.0, 100.0, 85.0),
    ParamSpec::float("chance", n_("Randomness"), "%", 0.0, 100.0, 0.0),
]);

impl Strobe {
    /// How much of the color now (0 between flashes).
    fn flash(p: &Params, ctx: &FxContext) -> f32 {
        let period = p.float("period", ctx.time).max(0.01) as f64;
        let x = ctx.time.seconds() / period;
        let (index, phase) = (x.floor(), x.fract());
        if phase >= (p.float("duration", ctx.time) / 100.0) as f64 {
            return 0.0;
        }
        // Skipped at random: a hash of the flash's number, the same at every render.
        let skip = p.float("chance", ctx.time) / 100.0;
        let h = crate::stylize::hash3(index as i64 as u32, 0xf1a5, 7) as f32 / u32::MAX as f32;
        if skip > 0.0 && h < skip {
            return 0.0;
        }
        p.float("strength", ctx.time) / 100.0
    }
}

/// The picture `s` toward the color `c` (straight) by `k`, within its alpha (`fx_flash`).
pub fn flash(s: Rgba, c: [f32; 4], k: f32) -> Rgba {
    let k = k * c[3];
    Rgba { r: s.r + (c[0] * s.a - s.r) * k, g: s.g + (c[1] * s.a - s.g) * k, b: s.b + (c[2] * s.a - s.b) * k, a: s.a }
}

impl VideoFx for Strobe {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = Self::flash(p, ctx);
        if k > 0.0 {
            let c = p.color("color");
            frame.map_in_place(|s| flash(s, c, k));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let k = Self::flash(p, ctx);
        let c = p.color("color");
        Some(if k > 0.0 { FxKernel::Map { entry: "fx_flash", params: vec![c[0], c[1], c[2], c[3], k], table: vec![] } } else { FxKernel::Identity })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{FrameRate, ParamValues, Time};

    fn at(seconds: f64) -> Time {
        Time::from_seconds(seconds)
    }

    fn params(fx: &dyn VideoFx, v: &ParamValues) -> Params<'static> {
        Params::new(fx.info().params, Box::leak(Box::new(v.clone())))
    }

    #[test]
    fn echoes_fade_into_the_past_and_combine() {
        let ctx = FxContext::at(at(2.0));
        let v = values([("count", 3.0.into()), ("delay", 0.1.into()), ("intensity", 50.0.into()), ("decay", 50.0.into())]);
        let Some(Temporal::Echo { taps, mode }) = Echo.temporal(&params(&Echo, &v), &ctx) else { panic!() };
        assert_eq!(mode, EchoMode::Blend);
        let expect = [(-0.1, 0.5), (-0.2, 0.25), (-0.3, 0.125)];
        for ((t, w), (et, ew)) in taps.iter().zip(expect) {
            assert!((t - et).abs() < 1e-6 && (w - ew).abs() < 1e-6, "{taps:?}");
        }
        // Blend: the average; screen: brighter, never past white; behind: an opaque picture
        // hides its echoes.
        let white = Frame::filled(2, 1, Rgba::WHITE);
        let black = Frame::filled(2, 1, Rgba::BLACK);
        let f = echo(vec![(white.clone(), 1.0), (black.clone(), 1.0)], EchoMode::Blend);
        assert!((f.get(0, 0).r - 0.5).abs() < 1e-6 && (f.get(0, 0).a - 1.0).abs() < 1e-6);
        let gray = Frame::filled(2, 1, Rgba::rgb(0.5, 0.5, 0.5));
        let f = echo(vec![(gray.clone(), 1.0), (gray, 0.5)], EchoMode::Screen);
        assert!((f.get(0, 0).r - 0.625).abs() < 1e-6 && f.get(0, 0).a == 1.0, "{:?}", f.get(0, 0));
        assert_eq!(echo(vec![(white.clone(), 1.0), (black, 1.0)], EchoMode::Behind).get(0, 0), Rgba::WHITE);
        let clear = Frame::filled(2, 1, Rgba::TRANSPARENT);
        let f = echo(vec![(clear, 1.0), (white, 0.5)], EchoMode::Behind);
        assert!((f.get(0, 0).a - 0.5).abs() < 1e-6, "a ghost where the subject is not");
    }

    #[test]
    fn a_choppy_frame_rate_holds_each_frame_and_strobe_flashes_on_its_beat() {
        let v = values([("rate", 10.0.into())]);
        let p = params(&ChoppyFrameRate, &v);
        let hold = |t: f64| match ChoppyFrameRate.temporal(&p, &FxContext { time: at(t), scale: 1.0, frame_rate: FrameRate::FPS_30, length: None }) {
            Some(Temporal::Hold { at }) => at,
            other => panic!("{other:?}"),
        };
        assert!((hold(0.25) - 0.2).abs() < 1e-9 && (hold(0.3) - 0.3).abs() < 1e-9 && (hold(0.39) - 0.3).abs() < 1e-9);
        let fast = values([("rate", 60.0.into())]);
        assert_eq!(ChoppyFrameRate.temporal(&params(&ChoppyFrameRate, &fast), &FxContext::at(at(0.5))), None, "nothing at the project's rate or above");
        let v = values([("period", 0.5.into()), ("duration", 20.0.into()), ("strength", 100.0.into())]);
        let p = params(&Strobe, &v);
        let lit = |t: f64| {
            let mut f = Frame::filled(1, 1, Rgba::BLACK);
            Strobe.apply(&mut f, &p, &FxContext::at(at(t)));
            f.get(0, 0).r
        };
        assert_eq!((lit(0.02), lit(0.3), lit(0.55), lit(0.8)), (1.0, 0.0, 1.0, 0.0));
        // Half the flashes skipped at random: some, not all.
        let v = values([("period", 0.5.into()), ("duration", 20.0.into()), ("chance", 50.0.into())]);
        let p = params(&Strobe, &v);
        let on = (0..40).filter(|k| Strobe::flash(&p, &FxContext::at(at(*k as f64 * 0.5 + 0.01))) > 0.0).count();
        assert!((8..32).contains(&on), "{on} flashes of 40");
    }
}
