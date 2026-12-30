//! Velocity envelope: time remapping of a video event (priority #1).
//!
//! As in Vegas, the envelope gives the instantaneous playback speed `v(t)` as a function of the
//! event's local time: `1.0` = 100 %, `0.0` = freeze frame, `-1.0` = reverse playback.
//! The range is Vegas's: −100 % to +1000 %.
//!
//! The position in the media is the **integral** of the speed:
//!
//! ```text
//! source(t) = take offset + rate × ∫₀ᵗ v(τ) dτ
//! ```
//!
//! Every [`Curve`] shape is a polynomial of degree ≤ 3, so Simpson's rule over a single interval
//! gives the **exact** integral of each segment. The cumulative integral is precomputed at each
//! key: an evaluation costs one binary search + 3 curve evaluations, and the position stays exact
//! even after hours of media (no error accumulation).
//!
//! A speed is seen by how many times faster it is, not by its number: from 50 % to 400 %, a straight
//! line of numbers has done two thirds of the way for the eye when it is half way. The curves are
//! therefore those of the line drawn on the clip ([`Keyframe::even`], [`speed_height`]): even up to
//! 100 %, then tighter and tighter. Above 100 %, the integral is that of an exponential, by Gauss's
//! rule, exact to a billionth. So is that of a curve drawn by hand ([`Curve::Free`]), taken along the
//! curve and not along the time. A speed never goes past those of its two points.

use crate::{Curve, Envelope, Handles, Keyframe, Time};

/// Minimum speed (−100 %, reverse playback).
pub const MIN_VELOCITY: f64 = -1.0;
/// Maximum speed (+1000 %).
pub const MAX_VELOCITY: f64 = 10.0;

/// How soon the heights tighten above 100 %. With this value they leave 100 % at the very pace they
/// reached it (`k · ln(1 + 9 / k) = 2`): a curve that crosses 100 % has no corner there.
const BEND: f64 = 0.797_217_252_124_989_2;

/// How high a speed is on the line drawn on a clip: 0 for −100 %, one half for 100 %, 1 for 1000 %.
/// Even up to 100 % (a freeze and a rewind have their place there), then by ratios: twice and four times
/// as fast are about as far from one another as four and eight times.
pub fn speed_height(v: f64) -> f64 {
    if v <= 1.0 { (v + 1.0) / 4.0 } else { 0.5 + 0.5 * ((v - 1.0) / BEND).ln_1p() / (9.0 / BEND).ln_1p() }
}

/// The speed drawn at a height: the inverse of [`speed_height`].
pub fn speed_at_height(h: f64) -> f64 {
    if h <= 0.5 { h * 4.0 - 1.0 } else { 1.0 + BEND * ((h - 0.5) * 2.0 * (9.0 / BEND).ln_1p()).exp_m1() }
}

/// The curve `env` is not the one its points say, seen or drawn: a project made before, or another
/// program's, that goes above 100 %.
pub fn looks_uneven(env: &Envelope<f64>) -> bool {
    env.keys().windows(2).any(|k| !k[0].even && !matches!(k[0].curve, Curve::Hold | Curve::Free(_)) && k[0].value != k[1].value && k[0].value.max(k[1].value) > 1.0)
}

/// The same speeds with plain curves only, for what knows no other: where they are even or drawn by hand,
/// straight lines short enough.
pub fn in_plain_curves(env: &Envelope<f64>) -> Envelope<f64> {
    const PARTS: i64 = 128;
    let keys = env.keys();
    let mut out = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        let next = keys.get(i + 1).filter(|n| k.value != n.value && (matches!(k.curve, Curve::Free(_)) || k.even && k.curve != Curve::Hold && k.value.max(n.value) > 1.0));
        out.push(Keyframe { even: false, curve: if next.is_some() { Curve::Linear } else { k.curve }, ..k.clone() });
        let Some(next) = next else { continue };
        let span = next.time - k.time;
        // Along a curve drawn by hand: closer together where it is steep.
        let at = |n: i64| if let Curve::Free(h) = k.curve { span.scale(h.time(n as f64 / PARTS as f64)) } else { Time(span.0 * n / PARTS) };
        out.extend((1..PARTS).map(|n| k.time + at(n)).filter(|t| *t > k.time && *t < next.time).map(|t| Keyframe::new(t, env.value_at(t), Curve::Linear)));
    }
    Envelope::from_keys(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct VelocityMap {
    envelope: Envelope<f64>,
    /// `cumulative[i]` = ∫ v from key 0 to key `i`, in seconds of media.
    cumulative: Vec<f64>,
}

impl VelocityMap {
    /// Builds the map; speeds outside the range are clamped into [−100 %, +1000 %].
    pub fn new(envelope: Envelope<f64>) -> Self {
        let envelope = Envelope::from_keys(envelope.keys().iter().map(|k| Keyframe {
            value: k.value.clamp(MIN_VELOCITY, MAX_VELOCITY),
            ..k.clone()
        }));
        let mut cumulative = vec![0.0];
        for pair in envelope.keys().windows(2) {
            let last = cumulative[cumulative.len() - 1];
            cumulative.push(last + segment_integral(&pair[0], &pair[1], pair[1].time));
        }
        VelocityMap { envelope, cumulative }
    }

    pub fn constant(velocity: f64) -> Self {
        VelocityMap::new(Envelope::constant(velocity))
    }

    pub fn envelope(&self) -> &Envelope<f64> {
        &self.envelope
    }

    /// Instantaneous speed (1.0 = 100 %).
    pub fn velocity_at(&self, t: Time) -> f64 {
        self.envelope.value_at(t)
    }

    /// Advance in the media, in seconds, between the start of the event and local instant `t`.
    pub fn source_offset(&self, t: Time) -> f64 {
        self.antiderivative(t) - self.antiderivative(Time::ZERO)
    }

    /// When the media is at each of `offsets` (seconds of media since the start, sorted), between
    /// the start and `length`: index in `offsets` and local instant, in order of time. A position
    /// crossed several times (rewind) comes back; one never reached does not come.
    pub fn crossings(&self, offsets: &[f64], length: Time) -> Vec<(usize, Time)> {
        // Between two instants of this list, the position goes one way (or barely turns).
        const PARTS: i64 = 24;
        let mut instants = vec![Time::ZERO, length];
        let keys = self.envelope.keys();
        for pair in keys.windows(2) {
            let span = pair[1].time - pair[0].time;
            instants.extend((0..PARTS).map(|k| pair[0].time + Time(span.0 * k / PARTS)));
        }
        instants.push(keys[keys.len() - 1].time);
        instants.retain(|t| (Time::ZERO..=length).contains(t));
        instants.sort();
        instants.dedup();
        let mut found = Vec::new();
        for pair in instants.windows(2) {
            let (a, b) = (self.source_offset(pair[0]), self.source_offset(pair[1]));
            let forward = b >= a;
            let first = offsets.partition_point(|x| if forward { *x < a } else { *x <= b });
            let last = offsets.partition_point(|x| if forward { *x < b } else { *x <= a });
            let mut inside: Vec<(usize, Time)> = (first..last)
                .map(|i| {
                    let (mut low, mut high) = (pair[0], pair[1]);
                    while high.0 - low.0 > 1 {
                        let mid = Time((low.0 + high.0) / 2);
                        if (self.source_offset(mid) < offsets[i]) == forward { low = mid } else { high = mid }
                    }
                    (i, if (self.source_offset(low) - offsets[i]).abs() <= (self.source_offset(high) - offsets[i]).abs() { low } else { high })
                })
                .collect();
            if !forward {
                inside.reverse();
            }
            found.extend(inside);
        }
        found
    }

    /// Primitive `F(t) = ∫ v` from the first key.
    fn antiderivative(&self, t: Time) -> f64 {
        let keys = self.envelope.keys();
        let first = &keys[0];
        if t <= first.time {
            return (t - first.time).seconds() * first.value;
        }
        let i = keys.partition_point(|k| k.time <= t) - 1;
        let key = &keys[i];
        match keys.get(i + 1) {
            Some(next) => self.cumulative[i] + segment_integral(key, next, t),
            None => self.cumulative[i] + (t - key.time).seconds() * key.value,
        }
    }
}

/// ∫ from `a.time` to `t` (with `a.time ≤ t ≤ b.time`) of the speed interpolated between `a` and `b`.
fn segment_integral(a: &Keyframe<f64>, b: &Keyframe<f64>, t: Time) -> f64 {
    let span = (b.time - a.time).seconds();
    let h = (t - a.time).seconds();
    if h <= 0.0 {
        return 0.0;
    }
    if a.curve == Curve::Hold {
        return a.value * h;
    }
    if let Curve::Free(handles) = a.curve {
        return span * free_integral(a.value, b.value, handles, h / span);
    }
    if a.even && a.value != b.value && a.value.max(b.value) > 1.0 {
        return span * even_integral(a, b.value, h / span);
    }
    let v = |dt: f64| a.value + (b.value - a.value) * a.curve.shape(dt / span);
    // Simpson: exact for a polynomial of degree ≤ 3.
    h / 6.0 * (v(0.0) + 4.0 * v(h / 2.0) + v(h))
}

/// ∫ from 0 to `x` (a part of the segment) of the speed that goes from `a` to `to` as drawn.
fn even_integral(a: &Keyframe<f64>, to: f64, x: f64) -> f64 {
    let (low, high) = (speed_height(a.value), speed_height(to));
    let speed = |x: f64| speed_at_height(low + (high - low) * a.curve.shape(x));
    // On either side of 100 %, two smooth functions.
    let bend = if (low < 0.5) != (high < 0.5) { a.curve.reaches((0.5 - low) / (high - low)) } else { 0.0 };
    [(0.0, bend.min(x)), (bend.min(x), x)].into_iter().filter(|(p, q)| q > p).map(|(p, q)| gauss(speed, p, q)).sum()
}

/// ∫ from 0 to `x` (a part of the segment) of the speed that goes from `from` to `to` as its `handles`
/// say: always the curve drawn, whether the points are [`even`](Keyframe::even) or not.
fn free_integral(from: f64, to: f64, handles: Handles, x: f64) -> f64 {
    let (low, high) = (speed_height(from), speed_height(to));
    let handles = handles.within(low, high);
    let end = handles.when(x);
    // Up to 100 %, a polynomial of degree 5.
    let speed = |s: f64| speed_at_height(handles.height(low, high, s)) * handles.pace(s);
    let bend = if (low < 0.5) != (high < 0.5) { handles.reached(low, high, 0.5) } else { 0.0 };
    [(0.0, bend.min(end)), (bend.min(end), end)].into_iter().filter(|(p, q)| q > p).map(|(p, q)| gauss(speed, p, q)).sum()
}

/// ∫ of `f` from `p` to `q`, by Gauss's rule with ten points.
fn gauss(f: impl Fn(f64) -> f64, p: f64, q: f64) -> f64 {
    const POINTS: [(f64, f64); 5] = [
        (0.148_874_338_981_631_22, 0.295_524_224_714_752_87),
        (0.433_395_394_129_247_2, 0.269_266_719_309_996_35),
        (0.679_409_568_299_024_4, 0.219_086_362_515_982_04),
        (0.865_063_366_688_984_5, 0.149_451_349_150_580_6),
        (0.973_906_528_517_171_7, 0.066_671_344_308_688_14),
    ];
    let (mid, half) = ((p + q) / 2.0, (q - p) / 2.0);
    half * POINTS.iter().map(|(x, w)| w * (f(mid - half * x) + f(mid + half * x))).sum::<f64>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// The ready-made curves, and some drawn by hand; the last one asks for more than its points have.
    fn curves() -> impl Iterator<Item = Curve> {
        let drawn = [([0.8, 0.0], [0.2, 0.0]), ([0.0, 0.1], [0.3, 0.0]), ([0.1, -0.06], [0.9, 0.1]), ([0.3, -0.5], [0.5, 0.5])];
        Curve::ALL.into_iter().chain(drawn.map(|(a, b)| Curve::Free(Handles::new(a, b))))
    }

    #[test]
    fn constant_speeds() {
        assert!(close(VelocityMap::constant(1.0).source_offset(s(2.0)), 2.0));
        assert!(close(VelocityMap::constant(0.5).source_offset(s(2.0)), 1.0));
        assert!(close(VelocityMap::constant(0.0).source_offset(s(2.0)), 0.0));
        assert!(close(VelocityMap::constant(-1.0).source_offset(s(1.5)), -1.5));
    }

    #[test]
    fn crossings_are_the_instants_of_a_position() {
        // Forward 1 s, back 0.5 s, forward again.
        let map = VelocityMap::new(Envelope::from_keys([Keyframe::at(0.0, 1.0, Curve::Hold), Keyframe::at(1.0, -1.0, Curve::Hold), Keyframe::at(1.5, 2.0, Curve::Linear)]));
        let near = |found: Vec<(usize, Time)>, expected: &[(usize, f64)]| {
            assert_eq!(found.len(), expected.len(), "{found:?}");
            assert!(found.iter().zip(expected).all(|((i, t), (j, e))| i == j && (t.seconds() - e).abs() < 1e-6), "{found:?}");
        };
        near(map.crossings(&[0.25, 0.75, 2.0, 9.0], s(3.0)), &[(0, 0.25), (1, 0.75), (1, 1.25), (1, 1.625), (2, 2.25)]);
        near(VelocityMap::constant(0.5).crossings(&[0.0, 1.0, 1.6], s(3.0)), &[(0, 0.0), (1, 2.0)]);
        assert!(VelocityMap::constant(0.0).crossings(&[0.0, 1.0], s(3.0)).is_empty(), "a freeze goes nowhere");
    }

    #[test]
    fn linear_ramp_is_trapezoid() {
        // 100 % → 300 % over 2 s: v(t) = 1 + t.
        let map = VelocityMap::new(Envelope::ramp(s(0.0), 1.0, s(2.0), 3.0, Curve::Linear));
        assert!(close(map.source_offset(s(1.0)), 1.5));
        assert!(close(map.source_offset(s(2.0)), 4.0));
        // After the last key: constant 300 %.
        assert!(close(map.source_offset(s(3.0)), 7.0));
    }

    #[test]
    fn every_curve_matches_numeric_integration() {
        for curve in curves() {
            let env = Envelope::from_keys([
                Keyframe::at(0.0, 1.0, curve),
                Keyframe::at(0.7, 0.2, curve),
                Keyframe::at(1.3, 4.0, curve),
                Keyframe::at(2.0, -1.0, Curve::Linear),
            ]);
            let map = VelocityMap::new(env.clone());
            let (end, steps) = (2.5, 250_000);
            let dt = end / steps as f64;
            let mut acc = 0.0;
            for i in 0..steps {
                acc += env.value_at(s((i as f64 + 0.5) * dt)) * dt;
            }
            let exact = map.source_offset(s(end));
            assert!((exact - acc).abs() < 1e-4, "{curve:?}: {exact} vs {acc}");
        }
    }

    #[test]
    fn an_even_speed_is_the_curve_drawn() {
        // The heights are those of the plain numbers up to 100 %, without a corner there.
        assert_eq!([-1.0, 0.0, 1.0, 10.0].map(speed_height), [0.0, 0.25, 0.5, 1.0]);
        assert!((speed_height(1.0 + 1e-6) - 0.5 - 0.25e-6).abs() < 1e-12);
        for v in [-1.0, -0.3, 0.0, 0.8, 1.0, 1.7, 4.0, 10.0] {
            assert!(close(speed_at_height(speed_height(v)), v), "{v}");
        }
        for curve in curves() {
            for (a, b) in [(0.5, 4.0), (4.0, 0.25), (1.0, 8.0), (-1.0, 10.0), (2.0, 6.0), (0.2, 1.0)] {
                let env = Envelope::ramp(s(0.0), a, s(1.0), b, curve).even();
                for i in 1..20 {
                    let x = i as f64 / 20.0;
                    let (low, high) = (speed_height(a), speed_height(b));
                    let drawn = if let Curve::Free(h) = curve { h.within(low, high).at(low, high, x) } else { low + (high - low) * curve.shape(x) };
                    assert!((speed_height(env.value_at(s(x))) - drawn).abs() < 1e-9, "{curve:?} {a} {b} at {x}");
                }
                assert_eq!((env.value_at(s(0.0)), env.value_at(s(1.0))), (a, b));
                // Up to 100 %, nothing changes.
                if a.max(b) <= 1.0 {
                    let plain = Envelope::ramp(s(0.0), a, s(1.0), b, curve);
                    assert!((0..40).all(|i| plain.value_at(s(i as f64 / 40.0)) == env.value_at(s(i as f64 / 40.0))));
                }
            }
        }
        // Half way from half speed to four times as fast, about as far from both.
        let half = Envelope::ramp(s(0.0), 0.5, s(1.0), 4.0, Curve::Smooth).even().value_at(s(0.5));
        assert!((1.3..1.6).contains(&half), "{half}");
    }

    #[test]
    fn the_place_in_the_media_of_an_even_speed_is_exact() {
        for curve in curves() {
            let env = Envelope::from_keys([Keyframe::at(0.0, 1.0, curve), Keyframe::at(0.7, 0.2, curve), Keyframe::at(1.3, 4.0, curve), Keyframe::at(1.5, 10.0, curve), Keyframe::at(2.0, -1.0, Curve::Linear)]).even();
            let map = VelocityMap::new(env.clone());
            // Simpson's rule on short steps, between the points.
            let mut sum = 0.0;
            for pair in [0.0, 0.7, 1.3, 1.5, 2.0].windows(2) {
                let steps = 20_000;
                let dt = (pair[1] - pair[0]) / steps as f64;
                for i in 0..steps {
                    let t = pair[0] + i as f64 * dt;
                    let end = if curve == Curve::Hold { t } else { t + dt };
                    sum += dt / 6.0 * (env.value_at(s(t)) + 4.0 * env.value_at(s(t + dt / 2.0)) + env.value_at(s(end.min(pair[1]))));
                    if i % 1999 == 0 {
                        assert!((map.source_offset(s(t + dt)) - sum).abs() < 1e-6, "{curve:?} at {t}: {} for {sum}", map.source_offset(s(t + dt)));
                    }
                }
            }
            assert!((map.source_offset(s(2.0)) - sum).abs() < 1e-6, "{curve:?}: {} for {sum}", map.source_offset(s(2.0)));
            // Told in plain curves, the same place to less than a thousandth of a second.
            let plain = in_plain_curves(&env);
            assert!(plain.keys().iter().all(|k| !k.even) && !looks_uneven(&env));
            let told = VelocityMap::new(plain);
            assert!((0..=40).all(|i| (told.source_offset(s(i as f64 / 20.0)) - map.source_offset(s(i as f64 / 20.0))).abs() < 1e-3), "{curve:?}");
        }
        // Cut in two, each part goes on as before.
        let env = Envelope::ramp(s(0.0), 0.5, s(1.0), 6.0, Curve::Smooth).even();
        let (whole, (a, b)) = (VelocityMap::new(env.clone()), env.split_at(s(0.4)));
        let (a, b) = (VelocityMap::new(a), VelocityMap::new(b));
        assert!((a.source_offset(s(0.4)) + b.source_offset(s(0.6)) - whole.source_offset(s(1.0))).abs() < 1e-9);
    }

    /// Source frames shown by Vegas Pro 2026 (30 fps, resampling disabled) for a speed that goes
    /// from 100 % to 300 % in 1 s along each curve, then stays at 300 %. Vegas takes the source
    /// frame that covers the instant (integer part), like `Resample::Nearest`.
    #[test]
    fn frames_match_vegas_2026_renders() {
        let measured: [(Curve, [i64; 41]); 5] = [
            (Curve::Linear, [0, 1, 2, 3, 4, 5, 7, 8, 10, 11, 13, 15, 16, 18, 20, 22, 24, 26, 28, 31, 33, 35, 38, 40, 43, 45, 48, 51, 54, 57, 60, 63, 66, 69, 72, 75, 78, 81, 84, 87, 90]),
            (Curve::Fast, [0, 1, 2, 3, 5, 6, 8, 10, 11, 13, 15, 18, 20, 22, 25, 27, 30, 32, 35, 37, 40, 43, 46, 49, 52, 55, 58, 61, 64, 67, 70, 73, 76, 79, 82, 85, 88, 91, 94, 97, 100]),
            (Curve::Slow, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 16, 17, 19, 20, 22, 24, 25, 27, 29, 32, 34, 36, 39, 41, 44, 47, 50, 53, 56, 59, 62, 65, 68, 71, 74, 77, 80]),
            (Curve::Smooth, [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 13, 15, 16, 18, 20, 22, 24, 27, 29, 31, 34, 36, 39, 42, 45, 48, 51, 54, 57, 60, 63, 66, 69, 72, 75, 78, 81, 84, 87, 90]),
            (Curve::Sharp, [0, 1, 2, 3, 5, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30, 32, 34, 36, 38, 40, 42, 44, 46, 49, 51, 54, 57, 60, 63, 66, 69, 72, 75, 78, 81, 84, 87, 90]),
        ];
        for (curve, frames) in measured {
            let map = VelocityMap::new(Envelope::ramp(s(0.0), 1.0, s(1.0), 3.0, curve));
            for (n, want) in frames.iter().enumerate() {
                let got = (map.source_offset(s(n as f64 / 30.0)) * 30.0 + 1e-6).floor() as i64;
                assert_eq!(got, *want, "{curve:?}, frame {n}");
            }
        }
    }

    #[test]
    fn keys_after_event_start() {
        // Before the first key, the speed equals that of the first key.
        let map = VelocityMap::new(Envelope::constant(2.0).key(s(1.0), 2.0, Curve::Linear));
        assert!(close(map.source_offset(s(0.5)), 1.0));
        assert!(close(map.source_offset(s(1.5)), 3.0));
    }

    #[test]
    fn freeze_then_reverse() {
        let map = VelocityMap::new(Envelope::from_keys([
            Keyframe::at(0.0, 1.0, Curve::Hold),
            Keyframe::at(1.0, 0.0, Curve::Hold),
            Keyframe::at(2.0, -1.0, Curve::Hold),
        ]));
        // 1 s of playback, 1 s frozen, then backwards.
        assert!(close(map.source_offset(s(1.0)), 1.0));
        assert!(close(map.source_offset(s(2.0)), 1.0));
        assert!(close(map.source_offset(s(2.5)), 0.5));
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let map = VelocityMap::new(Envelope::constant(50.0).key(s(1.0), -9.0, Curve::Hold));
        assert_eq!(map.velocity_at(s(0.0)), MAX_VELOCITY);
        assert_eq!(map.velocity_at(s(1.0)), MIN_VELOCITY);
    }
}
