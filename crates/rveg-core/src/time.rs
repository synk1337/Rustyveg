//! Temps exact en « flicks » (1/705 600 000 s).
//!
//! Un flick divise exactement la durée d'une image à 23,976 / 24 / 25 / 29,97 / 30 / 48 / 50 /
//! 59,94 / 60 / 120 / 240 i/s et la période d'un échantillon à 44,1 / 48 / 96 / 192 kHz.
//! Les positions des événements sont donc des entiers : couper, déplacer ou coller un événement
//! ne crée jamais de décalage d'une image, contrairement à un temps stocké en secondes flottantes.

use std::fmt;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use serde::{Deserialize, Serialize};

/// Nombre de flicks dans une seconde.
pub const FLICKS_PER_SECOND: i64 = 705_600_000;
const F: i128 = FLICKS_PER_SECOND as i128;

/// Instant ou durée, en flicks. Peut être négatif (lecture inverse, décalages).
/// Sérialisé comme un entier de flicks : exact, sans arrondi.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Time(pub i64);

impl Time {
    pub const ZERO: Time = Time(0);
    pub const MAX: Time = Time(i64::MAX);

    pub fn from_seconds(seconds: f64) -> Self {
        Time((seconds * FLICKS_PER_SECOND as f64).round() as i64)
    }

    pub fn from_millis(ms: i64) -> Self {
        Time(ms * (FLICKS_PER_SECOND / 1000))
    }

    pub fn seconds(self) -> f64 {
        self.0 as f64 / FLICKS_PER_SECOND as f64
    }

    /// Instant de l'échantillon `n` à la fréquence `sample_rate`.
    pub fn from_samples(n: i64, sample_rate: u32) -> Self {
        Time((n as i128 * F / sample_rate as i128) as i64)
    }

    /// Index de l'échantillon qui contient cet instant (arrondi vers −∞).
    pub fn to_samples(self, sample_rate: u32) -> i64 {
        (self.0 as i128 * sample_rate as i128).div_euclid(F) as i64
    }

    /// Multiplie une durée par un facteur réel (arrondi au flick le plus proche).
    pub fn scale(self, factor: f64) -> Self {
        Time((self.0 as f64 * factor).round() as i64)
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
    /// Format `HH:MM:SS.mmm` (le signe `-` est conservé).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let ms = (self.0.unsigned_abs() as u128 * 1000 / FLICKS_PER_SECOND as u128) as u64;
        let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
        write!(f, "{sign}{h:02}:{m:02}:{s:02}.{ms:03}")
    }
}

/// Cadence d'images rationnelle (`num / den` images par seconde).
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

    /// Cadence maximale d'un projet ou d'un média (au-delà : valeur aberrante ou faute de frappe).
    pub const MAX_FPS: u32 = 1000;

    pub const fn new(num: u32, den: u32) -> Self {
        assert!(num > 0 && den > 0, "cadence nulle");
        FrameRate { num, den }
    }

    /// `num / den` simplifiée, si elle est comprise entre 1 et [`FrameRate::MAX_FPS`] im/s.
    pub fn reduced(num: u64, den: u64) -> Option<FrameRate> {
        if num == 0 || den == 0 || num < den || num > den * Self::MAX_FPS as u64 {
            return None;
        }
        let g = gcd(num, den);
        Some(FrameRate { num: u32::try_from(num / g).ok()?, den: u32::try_from(den / g).ok()? })
    }

    /// Lit une cadence tapée à la main : « 25 », « 29,97 », « 59.94 », « 1000 », « 12,5 » ou
    /// « 30000/1001 ». Les cadences NTSC (23,976 · 29,97 · 59,94 · 119,88…) deviennent exactes
    /// (n × 1000/1001). `None` si la valeur est illisible ou hors de 1..=1000 im/s.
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

    /// Instant de début de l'image `frame` : le premier instant qui lui appartient. Exact pour
    /// les cadences usuelles ; pour les autres (999, 165 im/s…), arrondi au flick supérieur
    /// pour que `frame_at(time_of_frame(n)) == n` reste vrai.
    pub fn time_of_frame(self, frame: i64) -> Time {
        let a = frame as i128 * self.den as i128 * F;
        let n = self.num as i128;
        let q = a.div_euclid(n);
        Time((if a.rem_euclid(n) != 0 { q + 1 } else { q }) as i64)
    }

    /// Image affichée à l'instant `t` (arrondi vers −∞).
    pub fn frame_at(self, t: Time) -> i64 {
        (t.0 as i128 * self.num as i128).div_euclid(self.den as i128 * F) as i64
    }

    /// Durée d'une image (exacte pour toutes les cadences usuelles).
    pub fn frame_duration(self) -> Time {
        self.time_of_frame(1)
    }

    /// Code temporel `HH:MM:SS:FF` sans saut d'images (drop-frame : à faire). Au-delà de
    /// 100 im/s, le numéro d'image prend 3 chiffres (`00:00:01:005` à 1000 im/s).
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
            assert_eq!(flicks % rate.num as i128, 0, "{rate:?} n'est pas exacte");
        }
        for sr in [22_050u32, 32_000, 44_100, 48_000, 88_200, 96_000, 192_000] {
            assert_eq!(FLICKS_PER_SECOND % sr as i64, 0, "{sr} Hz n'est pas exact");
        }
    }

    #[test]
    fn frame_round_trip_never_drifts() {
        for rate in RATES {
            for frame in [-1001, -1, 0, 1, 2, 29, 1000, 107_892, 2_589_407] {
                let t = rate.time_of_frame(frame);
                assert_eq!(rate.frame_at(t), frame, "{rate:?} image {frame}");
                // Juste avant le début de l'image, on est encore sur la précédente.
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
        // 999 et 165 im/s ne tombent pas juste en flicks : l'image doit quand même revenir.
        for rate in [FrameRate::new(999, 1), FrameRate::new(165, 1), FrameRate::new(1000, 1), FrameRate::new(144, 1), FrameRate::new(25, 2), FrameRate::new(1000, 3)] {
            for frame in [-1001, -1, 0, 1, 2, 29, 997, 1000, 107_892, 2_589_407] {
                let t = rate.time_of_frame(frame);
                assert_eq!(rate.frame_at(t), frame, "{rate:?} image {frame}");
                assert_eq!(rate.frame_at(t - Time(1)), frame - 1, "{rate:?} avant l'image {frame}");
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
            assert_eq!(p(bad), None, "« {bad} » aurait dû être refusé");
        }
    }
}
