//! Interpolation shapes between two envelope points or two keyframes.
//!
//! These are the six types Vegas offers (right-click on an envelope point).
//! The formulas are the ones measured on Vegas Pro 2026 renders (December 2026, 32-bit float
//! audio fades: deviation < 1e-4; video fades and velocity envelope match, see
//! ARCHITECTURE.md § 7): fast and slow are parabolas, smooth and sharp are cubics.
//! A degree ≤ 3 makes the velocity integral exact (Simpson's rule).

use crate::i18n::{n_, tr};

/// Interpolation type of a segment, carried by the **start** point of the segment.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Curve {
    /// Straight line.
    #[default]
    Linear,
    /// Fast: changes quickly at first, then slows down ("Fast").
    Fast,
    /// Slow: starts gently, then accelerates ("Slow").
    Slow,
    /// Smooth: eases in and out ("Smooth").
    Smooth,
    /// Sharp: fast at the ends, flat in the middle ("Sharp").
    Sharp,
    /// Hold: keeps the value until the next point ("Hold").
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

    /// Shaped progress: `x ∈ [0, 1]` (fraction of the segment) → `[0, 1]`.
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

    /// Where the shaped progress reaches `y`: the inverse of [`Curve::shape`] (`Hold` jumps at the end).
    pub fn reaches(self, y: f64) -> f64 {
        let y = y.clamp(0.0, 1.0);
        match self {
            Curve::Linear => y,
            Curve::Fast => 1.0 - (1.0 - y).sqrt(),
            Curve::Slow => y.sqrt(),
            Curve::Smooth => 0.5 - ((1.0 - 2.0 * y).asin() / 3.0).sin(),
            Curve::Sharp => 0.5 + ((y - 0.5) / 4.0).cbrt(),
            Curve::Hold => 1.0,
        }
    }

    /// `f32` version, handy for fades and transitions.
    pub fn shape_f32(self, x: f32) -> f32 {
        self.shape(x as f64) as f32
    }

    /// Reciprocal curve, used by the clip that leaves an audio crossfade: fast ↔ slow, the others
    /// are their own reciprocal. `1 − reciprocal(x) = curve(1 − x)`: the outgoing sound follows the
    /// curve of the incoming one, reversed in time (like Vegas).
    pub fn reciprocal(self) -> Curve {
        match self {
            Curve::Fast => Curve::Slow,
            Curve::Slow => Curve::Fast,
            c => c,
        }
    }

    /// Name shown in menus.
    pub fn label(self) -> &'static str {
        tr(match self {
            Curve::Linear => n_("Linear"),
            Curve::Fast => n_("Fast"),
            Curve::Slow => n_("Slow"),
            Curve::Smooth => n_("Smooth"),
            Curve::Sharp => n_("Sharp"),
            Curve::Hold => n_("Hold"),
        })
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
                assert!(y >= prev - 1e-12, "{c:?} is not monotonic");
                prev = y;
            }
        }
    }

    #[test]
    fn a_shape_can_be_read_backward() {
        for c in Curve::ALL.into_iter().filter(|c| *c != Curve::Hold) {
            for i in 0..=200 {
                let y = i as f64 / 200.0;
                assert!((c.shape(c.reaches(y)) - y).abs() < 1e-12, "{c:?} at {y}");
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

    /// Values measured on audio fades rendered by Vegas Pro 2026 (constant source,
    /// 32-bit float WAV, one-second fade sampled every tenth).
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
                assert!((c.shape(x) - v).abs() < 1e-4, "{c:?} at {x}: {} instead of {v}", c.shape(x));
            }
        }
    }

    #[test]
    fn reciprocal_mirrors_in_time() {
        for c in Curve::ALL.into_iter().filter(|c| *c != Curve::Hold) {
            assert_eq!(c.reciprocal().reciprocal(), c);
            for i in 0..=20 {
                let x = i as f64 / 20.0;
                assert!((1.0 - c.reciprocal().shape(x) - c.shape(1.0 - x)).abs() < 1e-12, "{c:?} at {x}");
            }
        }
    }
}
