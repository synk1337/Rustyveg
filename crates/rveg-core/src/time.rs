//! Exact time in "flicks" (1/705,600,000 s).
//!
//! A flick divides exactly the duration of a frame at 23.976 / 24 / 25 / 29.97 / 30 / 48 / 50 /
//! 59.94 / 60 / 120 / 240 fps and the period of a sample at 44.1 / 48 / 96 / 192 kHz.
//! Event positions are therefore integers: cutting, moving or pasting an event never creates a
//! one-frame offset, unlike a time stored in floating-point seconds.

use std::fmt;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use serde::{Deserialize, Serialize};

/// Number of flicks in one second.
pub const FLICKS_PER_SECOND: i64 = 705_600_000;
const F: i128 = FLICKS_PER_SECOND as i128;

/// Instant or duration, in flicks. May be negative (reverse playback, offsets).
/// Serialized as an integer number of flicks: exact, no rounding.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Time(pub i64);

impl Time {
    pub const ZERO: Time = Time(0);
    pub const MAX: Time = Time(i64::MAX);

    pub fn from_seconds(seconds: f64) -> Self {
        Time((seconds * FLICKS_PER_SECOND as f64).round() as i64)
    }

    pub const fn from_millis(ms: i64) -> Self {
        Time(ms * (FLICKS_PER_SECOND / 1000))
    }

    pub fn seconds(self) -> f64 {
        self.0 as f64 / FLICKS_PER_SECOND as f64
    }

    /// Instant of sample `n` at the `sample_rate` frequency.
    pub fn from_samples(n: i64, sample_rate: u32) -> Self {
        Time((n as i128 * F / sample_rate as i128) as i64)
    }

    /// Index of the sample that contains this instant (rounded toward −∞).
    pub fn to_samples(self, sample_rate: u32) -> i64 {
        (self.0 as i128 * sample_rate as i128).div_euclid(F) as i64
    }

    /// Multiplies a duration by a real factor (rounded to the nearest flick).
    ///
    /// No further than three years: a hidden point of a curve that is stretched again and again stops
    /// there, where shifting it cannot overflow.
    pub fn scale(self, factor: f64) -> Self {
        let far = (100_000_000 * FLICKS_PER_SECOND).max(self.0.saturating_abs());
        Time(((self.0 as f64 * factor).round() as i64).clamp(-far, far))
    }
}

impl Add for Time {
    type Output = Time;
    fn add(self, rhs: Time) -> Time {
        Time(self.0 + rhs.0)
    }
}
impl Sub for Time {
    type Output = Time;
    fn sub(self, rhs: Time) -> Time {
        Time(self.0 - rhs.0)
    }
}
impl AddAssign for Time {
    fn add_assign(&mut self, rhs: Time) {
        self.0 += rhs.0;
    }
}
impl SubAssign for Time {
    fn sub_assign(&mut self, rhs: Time) {
        self.0 -= rhs.0;
    }
}
impl Neg for Time {
    type Output = Time;
    fn neg(self) -> Time {
        Time(-self.0)
    }
}

impl fmt::Display for Time {
    /// `HH:MM:SS.mmm` format (the `-` sign is kept).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let ms = (self.0.unsigned_abs() as u128 * 1000 / FLICKS_PER_SECOND as u128) as u64;
        let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
        write!(f, "{sign}{h:02}:{m:02}:{s:02}.{ms:03}")
    }
}

/// Rational frame rate (`num / den` frames per second).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

impl FrameRate {
    pub const FPS_23_976: FrameRate = FrameRate::new(24_000, 1001);
    pub const FPS_24: FrameRate = FrameRate::new(24, 1);
    pub const FPS_25: FrameRate = FrameRate::new(25, 1);
    pub const FPS_29_97: FrameRate = FrameRate::new(30_000, 1001);
    pub const FPS_30: FrameRate = FrameRate::new(30, 1);
    pub const FPS_50: FrameRate = FrameRate::new(50, 1);
    pub const FPS_59_94: FrameRate = FrameRate::new(60_000, 1001);
    pub const FPS_60: FrameRate = FrameRate::new(60, 1);
    pub const FPS_120: FrameRate = FrameRate::new(120, 1);
    pub const FPS_240: FrameRate = FrameRate::new(240, 1);

    /// Maximum rate of a project or media (beyond that: outlier or typo).
    pub const MAX_FPS: u32 = 1000;

    pub const fn new(num: u32, den: u32) -> Self {
        assert!(num > 0 && den > 0, "zero frame rate");
        FrameRate { num, den }
    }

    /// `num / den` simplified, if it lies between 1 and [`FrameRate::MAX_FPS`] fps.
    pub fn reduced(num: u64, den: u64) -> Option<FrameRate> {
        if num == 0 || den == 0 || num < den || num > den * Self::MAX_FPS as u64 {
            return None;
        }
        let g = gcd(num, den);
        Some(FrameRate { num: u32::try_from(num / g).ok()?, den: u32::try_from(den / g).ok()? })
    }

    /// Parses a hand-typed rate: "25", "29,97", "59.94", "1000", "12,5" or "30000/1001". NTSC rates
    /// (23.976 · 29.97 · 59.94 · 119.88…) become exact (n × 1000/1001). `None` if the value is
    /// unreadable or outside 1..=1000 fps.
    pub fn parse(text: &str) -> Option<FrameRate> {
        let mut s = text.trim().to_lowercase();
        for unit in ["im/s", "i/s", "fps", "ips"] {
            if let Some(rest) = s.strip_suffix(unit) {
                s = rest.trim().to_owned();
            }
        }
        let s = s.replace(',', ".");
        if let Some((n, d)) = s.split_once('/') {
            return FrameRate::reduced(n.trim().parse().ok()?, d.trim().parse().ok()?);
        }
        let v: f64 = s.parse().ok()?;
        if !v.is_finite() || v <= 0.0 || v > Self::MAX_FPS as f64 + 1e-9 {
            return None;
        }
        if (v - v.round()).abs() < 1e-9 {
            return FrameRate::reduced(v.round() as u64, 1);
        }
        let ntsc = (v * 1.001).round();
        if ntsc >= 1.0 && (v - ntsc / 1.001).abs() < 0.006 {
            return FrameRate::reduced(ntsc as u64 * 1000, 1001);
        }
        FrameRate::reduced((v * 1000.0).round() as u64, 1000)
    }

    pub fn fps(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Start instant of frame `frame`: the first instant that belongs to it. Exact for the usual
    /// rates; for the others (999, 165 fps…), rounded up to the next flick so that
    /// `frame_at(time_of_frame(n)) == n` stays true.
    pub fn time_of_frame(self, frame: i64) -> Time {
        let a = frame as i128 * self.den as i128 * F;
        let n = self.num as i128;
        let q = a.div_euclid(n);
        Time((if a.rem_euclid(n) != 0 { q + 1 } else { q }) as i64)
    }

    /// Frame displayed at instant `t` (rounded toward −∞).
    pub fn frame_at(self, t: Time) -> i64 {
        (t.0 as i128 * self.num as i128).div_euclid(self.den as i128 * F) as i64
    }

    /// Duration of a frame (exact for all the usual rates).
    pub fn frame_duration(self) -> Time {
        self.time_of_frame(1)
    }

    /// Timecode `HH:MM:SS:FF` without frame dropping (drop-frame: to do). Beyond 100 fps, the frame
    /// number takes 3 digits (`00:00:01:005` at 1000 fps).
    pub fn timecode(self, t: Time) -> String {
        let nominal = self.fps().round().max(1.0) as i64;
        let width = (nominal - 1).max(1).to_string().len().max(2);
        let frame = self.frame_at(t);
        let sign = if frame < 0 { "-" } else { "" };
        let frame = frame.abs();
        let (ff, secs) = (frame % nominal, frame / nominal);
        format!("{sign}{:02}:{:02}:{:02}:{ff:0width$}", secs / 3600, secs / 60 % 60, secs % 60)
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_stops_before_it_overflows() {
        let t = Time::from_seconds(3.0);
        assert_eq!((t.scale(2.0), t.scale(-0.5)), (Time::from_seconds(6.0), Time::from_seconds(-1.5)));
        let far = t.scale(-1e30);
        assert_eq!((far, far.scale(20.0), t.scale(f64::INFINITY)), (Time::from_seconds(-1e8), far, Time::from_seconds(1e8)));
        assert!(far - Time::from_seconds(1e8) < far);
    }

    const RATES: [FrameRate; 10] = [
        FrameRate::FPS_23_976,
        FrameRate::FPS_24,
        FrameRate::FPS_25,
        FrameRate::FPS_29_97,
        FrameRate::FPS_30,
        FrameRate::FPS_50,
        FrameRate::FPS_59_94,
        FrameRate::FPS_60,
        FrameRate::FPS_120,
        FrameRate::FPS_240,
    ];

    #[test]
    fn frame_durations_are_exact_integers() {
        for rate in RATES {
            let flicks = FLICKS_PER_SECOND as i128 * rate.den as i128;
            assert_eq!(flicks % rate.num as i128, 0, "{rate:?} is not exact");
        }
        for sr in [22_050u32, 32_000, 44_100, 48_000, 88_200, 96_000, 192_000] {
            assert_eq!(FLICKS_PER_SECOND % sr as i64, 0, "{sr} Hz is not exact");
        }
    }

    #[test]
    fn frame_round_trip_never_drifts() {
        for rate in RATES {
            for frame in [-1001, -1, 0, 1, 2, 29, 1000, 107_892, 2_589_407] {
                let t = rate.time_of_frame(frame);
                assert_eq!(rate.frame_at(t), frame, "{rate:?} frame {frame}");
                // Just before the start of the frame, we are still on the previous one.
                assert_eq!(rate.frame_at(t - Time(1)), frame - 1);
            }
        }
    }

    #[test]
    fn samples_round_trip() {
        for n in [-48_000i64, -1, 0, 1, 47_999, 48_000, 10_000_000] {
            assert_eq!(Time::from_samples(n, 48_000).to_samples(48_000), n);
        }
        assert_eq!(Time::from_seconds(1.0).to_samples(44_100), 44_100);
    }

    #[test]
    fn timecode_formatting() {
        let r = FrameRate::FPS_30;
        assert_eq!(r.timecode(r.time_of_frame(0)), "00:00:00:00");
        assert_eq!(r.timecode(r.time_of_frame(95)), "00:00:03:05");
        assert_eq!(r.timecode(Time::from_seconds(3_661.5)), "01:01:01:15");
        assert_eq!(Time::from_seconds(83.25).to_string(), "00:01:23.250");
        assert_eq!(Time::from_seconds(-1.5).to_string(), "-00:00:01.500");
        let r = FrameRate::new(1000, 1);
        assert_eq!(r.timecode(r.time_of_frame(1005)), "00:00:01:005");
        assert_eq!(r.timecode(r.time_of_frame(999)), "00:00:00:999");
        let r = FrameRate::new(120, 1);
        assert_eq!(r.timecode(r.time_of_frame(125)), "00:00:01:005");
    }

    #[test]
    fn unusual_rates_round_trip_too() {
        // 999 and 165 fps do not land exactly on flicks: the frame must still round-trip.
        for rate in [FrameRate::new(999, 1), FrameRate::new(165, 1), FrameRate::new(1000, 1), FrameRate::new(144, 1), FrameRate::new(25, 2), FrameRate::new(1000, 3)] {
            for frame in [-1001, -1, 0, 1, 2, 29, 997, 1000, 107_892, 2_589_407] {
                let t = rate.time_of_frame(frame);
                assert_eq!(rate.frame_at(t), frame, "{rate:?} frame {frame}");
                assert_eq!(rate.frame_at(t - Time(1)), frame - 1, "{rate:?} before frame {frame}");
            }
        }
    }

    #[test]
    fn typed_frame_rates() {
        let p = |s: &str| FrameRate::parse(s);
        assert_eq!(p("25"), Some(FrameRate::FPS_25));
        assert_eq!(p(" 1000 "), Some(FrameRate::new(1000, 1)));
        assert_eq!(p("1000 im/s"), Some(FrameRate::new(1000, 1)));
        assert_eq!(p("144fps"), Some(FrameRate::new(144, 1)));
        assert_eq!(p("29,97"), Some(FrameRate::FPS_29_97));
        assert_eq!(p("29.97"), Some(FrameRate::FPS_29_97));
        assert_eq!(p("23,976"), Some(FrameRate::FPS_23_976));
        assert_eq!(p("23,98"), Some(FrameRate::FPS_23_976));
        assert_eq!(p("59,94"), Some(FrameRate::FPS_59_94));
        assert_eq!(p("119,88"), Some(FrameRate::new(120_000, 1001)));
        assert_eq!(p("12,5"), Some(FrameRate::new(25, 2)));
        assert_eq!(p("30000/1001"), Some(FrameRate::FPS_29_97));
        assert_eq!(p("60/2"), Some(FrameRate::FPS_30));
        for bad in ["", "abc", "0", "-30", "1001", "5000", "0,5", "30/0", "nan", "inf"] {
            assert_eq!(p(bad), None, "“{bad}” should have been rejected");
        }
    }
}
