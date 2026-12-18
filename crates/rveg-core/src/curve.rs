//! Formes d'interpolation entre deux points d'enveloppe ou deux images clés.
//!
//! Ce sont les six types proposés par Vegas (clic droit sur un point d'enveloppe).
//! Les formules sont celles mesurées sur les rendus de Vegas Pro 2026 (décembre 2026, fondus
//! audio en flottant 32 bits : écart < 1e-4 ; fondus vidéo et enveloppe de vélocité concordants,
//! voir ARCHITECTURE.md § 7) : rapide et lente sont des paraboles, douce et nette des cubiques.
//! Le degré ≤ 3 rend l'intégrale de la vélocité exacte (règle de Simpson).

/// Type d'interpolation d'un segment, porté par le point de **départ** du segment.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Curve {
    /// Droite.
    #[default]
    Linear,
    /// Rapide : change vite au début puis ralentit (« Fast »).
    Fast,
    /// Lente : démarre doucement puis accélère (« Slow »).
    Slow,
    /// Douce : départ et arrivée en douceur (« Smooth »).
    Smooth,
    /// Nette : rapide aux extrémités, plate au milieu (« Sharp »).
    Sharp,
    /// Maintien : garde la valeur jusqu'au point suivant (« Hold »).
    Hold,
}

impl Curve {
    pub const ALL: [Curve; 6] = [
        Curve::Linear,
        Curve::Fast,
        Curve::Slow,
        Curve::Smooth,
        Curve::Sharp,
        Curve::Hold,
    ];

    /// Progression façonnée : `x ∈ [0, 1]` (fraction du segment) → `[0, 1]`.
    pub fn shape(self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Curve::Linear => x,
            Curve::Fast => 1.0 - (1.0 - x) * (1.0 - x),
            Curve::Slow => x * x,
            Curve::Smooth => x * x * (3.0 - 2.0 * x),
            Curve::Sharp => 0.5 + 4.0 * (x - 0.5).powi(3),
            Curve::Hold => {
                if x >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    /// Version `f32`, pratique pour les fondus et transitions.
    pub fn shape_f32(self, x: f32) -> f32 {
        self.shape(x as f64) as f32
    }

    /// Courbe réciproque, celle du plan qui sort d'un fondu enchaîné audio : rapide ↔ lente,
    /// les autres sont leur propre réciproque. `1 − réciproque(x) = courbe(1 − x)` : le son qui
    /// sort suit la courbe de celui qui entre, retournée dans le temps (comme Vegas).
    pub fn reciprocal(self) -> Curve {
        match self {
            Curve::Fast => Curve::Slow,
            Curve::Slow => Curve::Fast,
            c => c,
        }
    }

    /// Nom affiché dans les menus.
    pub fn label(self) -> &'static str {
        match self {
            Curve::Linear => "Linéaire",
            Curve::Fast => "Rapide",
            Curve::Slow => "Lente",
            Curve::Smooth => "Douce",
            Curve::Sharp => "Nette",
            Curve::Hold => "Maintien",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_monotony() {
        for c in Curve::ALL {
            assert_eq!(c.shape(1.0), 1.0, "{c:?}");
            assert_eq!(c.shape(0.0), 0.0, "{c:?}");
            let mut prev = 0.0;
            for i in 0..=100 {
                let y = c.shape(i as f64 / 100.0);
                assert!(y >= prev - 1e-12, "{c:?} n'est pas monotone");
                prev = y;
            }
        }
    }

    #[test]
    fn shapes_have_expected_character() {
        assert!(Curve::Fast.shape(0.25) > 0.25);
        assert!(Curve::Slow.shape(0.25) < 0.25);
        assert_eq!(Curve::Smooth.shape(0.5), 0.5);
        assert_eq!(Curve::Sharp.shape(0.5), 0.5);
        assert!(Curve::Sharp.shape(0.1) > Curve::Smooth.shape(0.1));
        assert_eq!(Curve::Hold.shape(0.999), 0.0);
    }

    /// Valeurs relevées sur des fondus audio rendus par Vegas Pro 2026 (source constante,
    /// WAV 32 bits flottant, fondu d'une seconde lu tous les dixièmes).
    #[test]
    fn shapes_match_vegas_2026_renders() {
        let measured: [(Curve, [f64; 11]); 5] = [
            (Curve::Linear, [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]),
            (Curve::Fast, [0.0, 0.19, 0.36, 0.51, 0.64, 0.75, 0.84, 0.91, 0.96, 0.99, 1.0]),
            (Curve::Slow, [0.0, 0.01, 0.04, 0.09, 0.16, 0.25, 0.36, 0.49, 0.64, 0.81, 1.0]),
            (Curve::Smooth, [0.0, 0.028, 0.104, 0.216, 0.352, 0.5, 0.648, 0.784, 0.896, 0.972, 1.0]),
            (Curve::Sharp, [0.0, 0.244, 0.392, 0.468, 0.496, 0.5, 0.504, 0.532, 0.608, 0.756, 1.0]),
        ];
        for (c, values) in measured {
            for (i, v) in values.iter().enumerate() {
                let x = i as f64 / 10.0;
                assert!((c.shape(x) - v).abs() < 1e-4, "{c:?} à {x} : {} au lieu de {v}", c.shape(x));
            }
        }
    }

    #[test]
    fn reciprocal_mirrors_in_time() {
        for c in Curve::ALL.into_iter().filter(|c| *c != Curve::Hold) {
            assert_eq!(c.reciprocal().reciprocal(), c);
            for i in 0..=20 {
                let x = i as f64 / 20.0;
                assert!((1.0 - c.reciprocal().shape(x) - c.shape(1.0 - x)).abs() < 1e-12, "{c:?} à {x}");
            }
        }
    }
}
