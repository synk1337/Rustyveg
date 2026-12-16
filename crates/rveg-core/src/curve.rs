//! Formes d'interpolation entre deux points d'enveloppe ou deux images clés.
//!
//! Ce sont les six types proposés par Vegas (clic droit sur un point d'enveloppe).
//! Les formules ci-dessous sont des approximations polynomiales de degré ≤ 3 ; elles devront
//! être calibrées en mesurant les rendus de Vegas Pro 16 (voir ARCHITECTURE.md). Le degré ≤ 3
//! est voulu : il rend l'intégrale de la vélocité exacte (règle de Simpson).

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
            Curve::Fast => 1.0 - (1.0 - x).powi(3),
            Curve::Slow => x * x * x,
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
}
