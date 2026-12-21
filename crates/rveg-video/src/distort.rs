//! Distortions: lens, twirl, bulge, waves, mirror, kaleidoscope. Each one moves where every pixel
//! takes its color from (a [`Warp`]), sampled between pixels; the `fx_warp` kernel computes the
//! same warps on the GPU. Outside the frame, the picture continues as its mirror image, so a
//! distortion never opens a hole at the edges (except the lens distortion when it is not asked
//! to fill the frame, as a real lens would show).

use std::f32::consts::TAU;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::Frame;
use crate::fx::{FxContext, VideoFx, plugin};
use crate::gpu::FxKernel;
use crate::transition::par_frame;

const DISTORT: &str = n_("Distort");

pub(crate) const CENTER_X: ParamSpec = ParamSpec::float("center_x", n_("Center X"), "%", -50.0, 50.0, 0.0);
pub(crate) const CENTER_Y: ParamSpec = ParamSpec::float("center_y", n_("Center Y"), "%", -50.0, 50.0, 0.0);

/// Where each pixel of the result takes its color from (`fx_warp`). Positions in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Warp {
    /// Barrel (`k` > 0) or pincushion (`k` < 0) distortion about the center: a pixel at distance
    /// `d` looks at `d · s · (1 + k · (d / R)²)`, `inv_r` = 1 / R.
    Lens { cx: f32, cy: f32, k: f32, s: f32, inv_r: f32, fill: bool },
    /// Turned by `angle` (radians) at the center, less and less out to `radius`.
    Twirl { cx: f32, cy: f32, angle: f32, radius: f32 },
    /// Magnified (`a` > 0) or shrunk (`a` < 0) around the center, out to `radius`.
    Bulge { cx: f32, cy: f32, a: f32, radius: f32 },
    /// Straight waves travelling along (`cos`, `sin`), pushing pixels across their path by up
    /// to `amp`; `k` = 2π / wavelength, `phase` in radians.
    Waves { cx: f32, cy: f32, amp: f32, k: f32, phase: f32, cos: f32, sin: f32 },
    /// Circular ripples from the center, pushing pixels toward or away from it.
    Ripples { cx: f32, cy: f32, amp: f32, k: f32, phase: f32 },
    /// The side the normal (`nx`, `ny`) points to shows the other side, reflected.
    Mirror { cx: f32, cy: f32, nx: f32, ny: f32 },
    /// `n` mirrored wedges around the center, turned by `rot` (radians).
    Kaleidoscope { cx: f32, cy: f32, n: f32, rot: f32 },
}

impl Warp {
    /// Where the pixel centered at (`x`, `y`) takes its color from.
    pub fn source(&self, x: f32, y: f32) -> (f32, f32) {
        match *self {
            Warp::Lens { cx, cy, k, s, inv_r, .. } => {
                let (dx, dy) = (x - cx, y - cy);
                let r2 = (dx * dx + dy * dy) * (inv_r * inv_r);
                let f = s * (1.0 + k * r2);
                (cx + dx * f, cy + dy * f)
            }
            Warp::Twirl { cx, cy, angle, radius } => {
                let (dx, dy) = (x - cx, y - cy);
                let r = (dx * dx + dy * dy).sqrt();
                if r >= radius {
                    return (x, y);
                }
                let t = 1.0 - r / radius;
                let (sin, cos) = (angle * t * t).sin_cos();
                (cx + dx * cos + dy * sin, cy - dx * sin + dy * cos)
            }
            Warp::Bulge { cx, cy, a, radius } => {
                let (dx, dy) = (x - cx, y - cy);
                let u = (dx * dx + dy * dy) / (radius * radius);
                if u >= 1.0 {
                    return (x, y);
                }
                let f = 1.0 - a * (1.0 - u) * (1.0 - u);
                (cx + dx * f, cy + dy * f)
            }
            Warp::Waves { cx, cy, amp, k, phase, cos, sin } => {
                let along = (x - cx) * cos + (y - cy) * sin;
                let push = amp * (k * along - phase).sin();
                (x - sin * push, y + cos * push)
            }
            Warp::Ripples { cx, cy, amp, k, phase } => {
                let (dx, dy) = (x - cx, y - cy);
                let r2 = dx * dx + dy * dy;
                let r = r2.sqrt();
                // Along the radius; fading in over the first quarter wave so the center holds.
                let push = amp * (k * r - phase).sin() * r / (r2 + 1.0 / (k * k));
                (x + dx * push, y + dy * push)
            }
            Warp::Mirror { cx, cy, nx, ny } => {
                let side = (x - cx) * nx + (y - cy) * ny;
                if side <= 0.0 {
                    return (x, y);
                }
                (x - 2.0 * side * nx, y - 2.0 * side * ny)
            }
            Warp::Kaleidoscope { cx, cy, n, rot } => {
                let (dx, dy) = (x - cx, y - cy);
                let r = (dx * dx + dy * dy).sqrt();
                let wedge = TAU / n;
                let theta = dy.atan2(dx) - rot;
                let mut a = theta - wedge * (theta / wedge).floor();
                if a > wedge / 2.0 {
                    a = wedge - a;
                }
                let (sin, cos) = (a + rot).sin_cos();
                (cx + r * cos, cy + r * sin)
            }
        }
    }

    /// Whether the outside of the frame is its mirror image (otherwise transparent).
    fn mirrored(&self) -> bool {
        !matches!(self, Warp::Lens { fill: false, .. })
    }

    /// Parameters of `fx_warp`: mode, mirror, center x, y, then up to 5 values.
    pub fn params(&self) -> Vec<f32> {
        let (mode, cx, cy, rest): (f32, f32, f32, Vec<f32>) = match *self {
            Warp::Lens { cx, cy, k, s, inv_r, .. } => (0.0, cx, cy, vec![k, s, inv_r]),
            Warp::Twirl { cx, cy, angle, radius } => (1.0, cx, cy, vec![angle, radius]),
            Warp::Bulge { cx, cy, a, radius } => (2.0, cx, cy, vec![a, radius]),
            Warp::Waves { cx, cy, amp, k, phase, cos, sin } => (3.0, cx, cy, vec![amp, k, phase, cos, sin]),
            Warp::Ripples { cx, cy, amp, k, phase } => (4.0, cx, cy, vec![amp, k, phase]),
            Warp::Mirror { cx, cy, nx, ny } => (5.0, cx, cy, vec![nx, ny]),
            Warp::Kaleidoscope { cx, cy, n, rot } => (6.0, cx, cy, vec![n, rot]),
        };
        [mode, if self.mirrored() { 1.0 } else { 0.0 }, cx, cy].into_iter().chain(rest).collect()
    }

    pub fn apply(&self, src: &Frame) -> Frame {
        let mirrored = self.mirrored();
        par_frame(src.width(), src.height(), |x, y| {
            let (sx, sy) = self.source(x as f32 + 0.5, y as f32 + 0.5);
            if mirrored { src.sample_mirror(sx, sy) } else { src.sample(sx, sy) }
        })
    }

    pub fn kernel(&self) -> FxKernel {
        FxKernel::Map { entry: "fx_warp", params: self.params(), table: Vec::new() }
    }
}

/// The center of an effect, in pixels of a `w` × `h` frame.
fn center(p: &Params, ctx: &FxContext, w: u32, h: u32) -> (f32, f32) {
    ((0.5 + p.float("center_x", ctx.time) / 100.0) * w as f32, (0.5 + p.float("center_y", ctx.time) / 100.0) * h as f32)
}

/// The effects of this module: a warp computed from the settings, or none when it changes
/// nothing.
macro_rules! warp_fx {
    ($name:ident) => {
        impl VideoFx for $name {
            fn info(&self) -> &'static PluginInfo {
                &Self::INFO
            }
            fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
                if let Some(warp) = Self::warp(p, ctx, frame.width(), frame.height()) {
                    *frame = warp.apply(frame);
                }
            }
            fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
                Some(Self::warp(p, ctx, w, h).map_or(FxKernel::Identity, |warp| warp.kernel()))
            }
        }
    };
}

plugin!(LensDistortion, "rveg.lens_distortion", n_("Lens distortion"), DISTORT, [
    ParamSpec::float("amount", n_("Amount"), "%", -100.0, 100.0, 40.0),
    ParamSpec::toggle("fill", n_("Fill the frame"), true),
]);

impl LensDistortion {
    fn warp(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Warp> {
        let amount = p.float("amount", ctx.time) / 100.0;
        if amount.abs() < 1e-4 {
            return None;
        }
        // Barrel up to a fisheye; pincushion stops before the picture folds over itself.
        let k = if amount > 0.0 { amount } else { 0.3 * amount };
        let fill = p.toggle("fill");
        // Filling: the corners of the frame show the corners of the picture.
        let s = if fill { 1.0 / (1.0 + k.max(0.0)) } else { 1.0 };
        let (wf, hf) = (w as f32, h as f32);
        Some(Warp::Lens { cx: wf / 2.0, cy: hf / 2.0, k, s, inv_r: 2.0 / (wf * wf + hf * hf).sqrt(), fill })
    }
}

warp_fx!(LensDistortion);

plugin!(Twirl, "rveg.twirl", n_("Twirl"), DISTORT, [
    ParamSpec::float("angle", n_("Angle"), "°", -720.0, 720.0, 180.0),
    ParamSpec::float("radius", n_("Radius"), "%", 1.0, 200.0, 60.0),
    CENTER_X,
    CENTER_Y,
]);

impl Twirl {
    fn warp(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Warp> {
        let angle = p.float("angle", ctx.time).to_radians();
        if angle.abs() < 1e-4 {
            return None;
        }
        let (cx, cy) = center(p, ctx, w, h);
        Some(Warp::Twirl { cx, cy, angle, radius: p.float("radius", ctx.time) / 100.0 * h as f32 })
    }
}

warp_fx!(Twirl);

plugin!(Bulge, "rveg.bulge", n_("Bulge"), DISTORT, [
    ParamSpec::float("amount", n_("Amount"), "%", -100.0, 100.0, 50.0),
    ParamSpec::float("radius", n_("Radius"), "%", 1.0, 200.0, 45.0),
    CENTER_X,
    CENTER_Y,
]);

impl Bulge {
    fn warp(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Warp> {
        let amount = p.float("amount", ctx.time) / 100.0;
        if amount.abs() < 1e-4 {
            return None;
        }
        let (cx, cy) = center(p, ctx, w, h);
        // At 100 %, the center is magnified ten times; the map never folds over.
        let a = if amount > 0.0 { 0.9 * amount } else { amount };
        Some(Warp::Bulge { cx, cy, a, radius: p.float("radius", ctx.time) / 100.0 * h as f32 })
    }
}

warp_fx!(Bulge);

const WAVE_SHAPES: &[&str] = &[n_("Lines"), n_("Ripples")];

plugin!(Wave, "rveg.wave", n_("Waves"), DISTORT, [
    ParamSpec::choice("shape", n_("Shape"), WAVE_SHAPES, 0),
    ParamSpec::float("amplitude", n_("Amplitude"), n_("px"), 0.0, 200.0, 12.0),
    ParamSpec::float("wavelength", n_("Wavelength"), n_("px"), 4.0, 2000.0, 160.0),
    ParamSpec::float("speed", n_("Speed"), n_("Hz"), -10.0, 10.0, 1.0),
    ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 90.0),
    CENTER_X,
    CENTER_Y,
]);

impl Wave {
    fn warp(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Warp> {
        let t = ctx.time;
        let amp = p.float("amplitude", t) * ctx.scale;
        if amp < 1e-3 {
            return None;
        }
        let k = TAU / (p.float("wavelength", t) * ctx.scale).max(1.0);
        // Whole turns taken out: the phase stays precise however long the clip.
        let phase = TAU * (p.float("speed", t) as f64 * t.seconds()).rem_euclid(1.0) as f32;
        let (cx, cy) = center(p, ctx, w, h);
        Some(match p.choice("shape") {
            0 => {
                let (sin, cos) = p.float("angle", t).to_radians().sin_cos();
                Warp::Waves { cx, cy, amp, k, phase, cos, sin }
            }
            _ => Warp::Ripples { cx, cy, amp, k, phase },
        })
    }
}

warp_fx!(Wave);

plugin!(Mirror, "rveg.mirror", n_("Mirror"), DISTORT, [
    ParamSpec::float("angle", n_("Angle"), "°", -180.0, 180.0, 0.0),
    CENTER_X,
    CENTER_Y,
]);

impl Mirror {
    fn warp(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Warp> {
        let (cx, cy) = center(p, ctx, w, h);
        let (ny, nx) = p.float("angle", ctx.time).to_radians().sin_cos();
        Some(Warp::Mirror { cx, cy, nx, ny })
    }
}

warp_fx!(Mirror);

plugin!(Kaleidoscope, "rveg.fx_kaleidoscope", n_("Kaleidoscope"), DISTORT, [
    ParamSpec::count("segments", n_("Segments"), 2.0, 32.0, 6.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
    CENTER_X,
    CENTER_Y,
]);

impl Kaleidoscope {
    fn warp(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<Warp> {
        let (cx, cy) = center(p, ctx, w, h);
        let n = p.float("segments", ctx.time).round().max(2.0);
        Some(Warp::Kaleidoscope { cx, cy, n, rot: p.float("rotation", ctx.time).to_radians() })
    }
}

warp_fx!(Kaleidoscope);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgba;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn run(fx: &dyn VideoFx, frame: &mut Frame, v: &ParamValues) {
        fx.apply(frame, &Params::new(fx.info().params, v), &FxContext::at(Time::ZERO));
    }

    /// Left half red, right half blue, a green dot right of the center.
    fn halves() -> Frame {
        Frame::from_fn(64, 36, |x, y| match (x, y) {
            (40..=42, 17..=19) => Rgba::rgb(0.0, 1.0, 0.0),
            (0..32, _) => Rgba::rgb(1.0, 0.0, 0.0),
            _ => Rgba::rgb(0.0, 0.0, 1.0),
        })
    }

    #[test]
    fn neutral_settings_leave_the_picture_alone() {
        let src = halves();
        for (fx, v) in [
            (&LensDistortion as &dyn VideoFx, values([("amount", 0.0.into())])),
            (&Twirl, values([("angle", 0.0.into())])),
            (&Bulge, values([("amount", 0.0.into())])),
            (&Wave, values([("amplitude", 0.0.into())])),
        ] {
            let mut f = src.clone();
            run(fx, &mut f, &v);
            assert_eq!(f, src, "{}", fx.info().id);
        }
    }

    #[test]
    fn the_mirror_reflects_one_half_onto_the_other() {
        let mut f = halves();
        run(&Mirror, &mut f, &ParamValues::new());
        // The right half is now the left one, reflected: red everywhere, no green dot.
        assert!(f.pixels().iter().all(|p| p.r > 0.99 && p.g < 0.01), "right half reflected");
        let mut f = halves();
        run(&Mirror, &mut f, &values([("angle", 180.0.into())]));
        assert!(f.get(5, 5).b > 0.99 && f.get(23, 18).g > 0.99, "the other way: the dot shows on the left too");
    }

    #[test]
    fn the_lens_distortion_fills_the_frame_or_shows_its_edges() {
        let src = Frame::filled(64, 36, Rgba::WHITE);
        let mut f = src.clone();
        run(&LensDistortion, &mut f, &values([("amount", 80.0.into())]));
        assert!(f.pixels().iter().all(|p| p.a > 0.999), "filled: no hole");
        let mut f = src.clone();
        run(&LensDistortion, &mut f, &values([("amount", 80.0.into()), ("fill", false.into())]));
        assert!(f.get(0, 0).a < 0.1 && f.get(32, 18).a > 0.999, "barrel: the corners come from outside");
        // Barrel pulls what is near the edges toward the center.
        let line = Frame::from_fn(64, 36, |x, _| if (56..58).contains(&x) { Rgba::WHITE } else { Rgba::BLACK });
        let mut f = line.clone();
        run(&LensDistortion, &mut f, &values([("amount", 100.0.into()), ("fill", false.into())]));
        let x = (32..64).find(|&x| f.get(x, 18).r > 0.5).unwrap();
        assert!(x < 55, "line at {x}");
    }

    #[test]
    fn twirl_bulge_and_kaleidoscope_keep_their_center_and_move_the_rest() {
        let src = Frame::from_fn(64, 64, |x, y| Rgba::rgb(x as f32 / 63.0, y as f32 / 63.0, 0.5));
        for (fx, v) in [
            (&Twirl as &dyn VideoFx, values([("angle", 90.0.into())])),
            (&Bulge, values([("amount", 80.0.into())])),
            (&Kaleidoscope, values([("segments", 5.0.into())])),
        ] {
            let mut f = src.clone();
            run(fx, &mut f, &v);
            let (c, s) = (f.get(32, 32), src.get(32, 32));
            assert!((c.r - s.r).abs() < 0.03 && (c.g - s.g).abs() < 0.03, "{}: center {c:?}", fx.info().id);
            let moved = f.pixels().iter().zip(src.pixels()).filter(|(a, b)| (a.r - b.r).abs() + (a.g - b.g).abs() > 0.05).count();
            assert!(moved > 300, "{}: {moved} pixels moved", fx.info().id);
            assert!(f.pixels().iter().all(|p| p.a > 0.999), "{}: no hole", fx.info().id);
        }
    }

    #[test]
    fn waves_move_with_time_and_ripples_leave_the_center_still() {
        let src = Frame::from_fn(64, 64, |x, _| if (x / 4) % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE });
        let at = |v: &ParamValues, s: f64| {
            let mut f = src.clone();
            Wave.apply(&mut f, &Params::new(Wave::INFO.params, v), &FxContext::at(Time::from_seconds(s)));
            f
        };
        let lines = values([("amplitude", 3.0.into()), ("wavelength", 20.0.into())]);
        assert_ne!(at(&lines, 0.0), src);
        assert_ne!(at(&lines, 0.0), at(&lines, 0.25), "the waves travel");
        assert_eq!(at(&lines, 0.0), at(&lines, 1.0), "one wave per second");
        // Ripples on a gradient: the center barely moves, the rest does.
        let ramp = Frame::from_fn(64, 64, |x, _| Rgba::rgb(x as f32 / 63.0, 0.0, 0.0));
        let ripples = values([("shape", ParamValue::Choice(1)), ("amplitude", 3.0.into()), ("wavelength", 20.0.into())]);
        let mut f = ramp.clone();
        Wave.apply(&mut f, &Params::new(Wave::INFO.params, &ripples), &FxContext::at(Time::from_seconds(0.3)));
        let moved = |x: u32, y: u32| (f.get(x, y).r - ramp.get(x, y).r).abs() * 63.0;
        assert!(moved(32, 32) < 0.3, "center moved {} px", moved(32, 32));
        assert!((0..64).any(|x| moved(x, 32) > 1.5), "the ripples push");
    }
}
