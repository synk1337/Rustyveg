//! Enveloppe de vélocité : remappage temporel d'un événement vidéo (priorité n°1).
//!
//! Comme dans Vegas, l'enveloppe donne la vitesse de lecture instantanée `v(t)` en fonction du
//! temps local de l'événement : `1.0` = 100 %, `0.0` = arrêt sur image, `-1.0` = lecture inverse.
//! La plage est celle de Vegas : −100 % à +1000 %.
//!
//! La position dans le média est l'**intégrale** de la vitesse :
//!
//! ```text
//! source(t) = décalage de prise + débit × ∫₀ᵗ v(τ) dτ
//! ```
//!
//! Chaque forme de [`Curve`] est un polynôme de degré ≤ 3, donc la règle de Simpson sur un seul
//! intervalle donne l'intégrale **exacte** de chaque segment. On précalcule l'intégrale cumulée à
//! chaque clé : une évaluation coûte une recherche dichotomique + 3 évaluations de courbe, et la
//! position reste exacte même après des heures de média (pas d'accumulation d'erreurs).

use crate::{Curve, Envelope, Keyframe, Time};

/// Vitesse minimale (−100 %, lecture inverse).
pub const MIN_VELOCITY: f64 = -1.0;
/// Vitesse maximale (+1000 %).
pub const MAX_VELOCITY: f64 = 10.0;

#[derive(Clone, Debug, PartialEq)]
pub struct VelocityMap {
    envelope: Envelope<f64>,
    /// `cumulative[i]` = ∫ v de la clé 0 à la clé `i`, en secondes de média.
    cumulative: Vec<f64>,
}

impl VelocityMap {
    /// Construit la carte ; les vitesses hors plage sont ramenées dans [−100 %, +1000 %].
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

    /// Vitesse instantanée (1.0 = 100 %).
    pub fn velocity_at(&self, t: Time) -> f64 {
        self.envelope.value_at(t)
    }

    /// Avance dans le média, en secondes, entre le début de l'événement et l'instant local `t`.
    pub fn source_offset(&self, t: Time) -> f64 {
        self.antiderivative(t) - self.antiderivative(Time::ZERO)
    }

    /// Primitive `F(t) = ∫ v` depuis la première clé.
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

/// ∫ de `a.time` à `t` (avec `a.time ≤ t ≤ b.time`) de la vitesse interpolée entre `a` et `b`.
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
    // Simpson : exact pour un polynôme de degré ≤ 3.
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
    fn linear_ramp_is_trapezoid() {
        // 100 % → 300 % sur 2 s : v(t) = 1 + t.
        let map = VelocityMap::new(Envelope::ramp(s(0.0), 1.0, s(2.0), 3.0, Curve::Linear));
        assert!(close(map.source_offset(s(1.0)), 1.5));
        assert!(close(map.source_offset(s(2.0)), 4.0));
        // Après la dernière clé : 300 % constant.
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

    /// Images source montrées par Vegas Pro 2026 (30 im/s, rééchantillonnage désactivé) pour une
    /// vitesse qui passe de 100 % à 300 % en 1 s selon chaque courbe, puis reste à 300 %. Vegas
    /// prend l'image source qui couvre l'instant (partie entière), comme `Resample::Nearest`.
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
                assert_eq!(got, *want, "{curve:?}, image {n}");
            }
        }
    }

    #[test]
    fn keys_after_event_start() {
        // Avant la première clé, la vitesse vaut celle de la première clé.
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
        // 1 s de lecture, 1 s figée, puis recul.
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
