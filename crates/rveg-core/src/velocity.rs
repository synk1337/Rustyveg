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

use crate::{Curve, Envelope, Keyframe, Time};

/// Minimum speed (−100 %, reverse playback).
pub const MIN_VELOCITY: f64 = -1.0;
/// Maximum speed (+1000 %).
pub const MAX_VELOCITY: f64 = 10.0;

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
    let v = |dt: f64| a.value + (b.value - a.value) * a.curve.shape(dt / span);
    // Simpson: exact for a polynomial of degree ≤ 3.
    h / 6.0 * (v(0.0) + 4.0 * v(h / 2.0) + v(h))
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
        for curve in Curve::ALL {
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
