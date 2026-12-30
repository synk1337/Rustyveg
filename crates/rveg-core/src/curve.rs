//! Interpolation shapes between two envelope points or two keyframes.
//!
//! These are the six types Vegas offers (right-click on an envelope point).
//! The formulas are the ones measured on Vegas Pro 2026 renders (December 2026, 32-bit float
//! audio fades: deviation < 1e-4; video fades and velocity envelope match, see
//! ARCHITECTURE.md § 7): fast and slow are parabolas, smooth and sharp are cubics.
//! A degree ≤ 3 makes the velocity integral exact (Simpson's rule).
//!
//! The seventh one is drawn by hand, with a handle at each end ([`Handles`]). The six others are such
//! curves too, exactly ([`Curve::handles`]): taking one of their handles starts from what is there.

use crate::Handles;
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
    /// Drawn by hand.
    Free(Handles),
}

impl Curve {
    /// The ready-made ones.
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
            Curve::Free(h) => h.at(0.0, 1.0, x),
        }
    }

    /// Where the shaped progress reaches `y`: the inverse of [`Curve::shape`] (`Hold` jumps at the end; one
    /// drawn by hand is taken [`within`](Curve::within) its values).
    pub fn reaches(self, y: f64) -> f64 {
        let y = y.clamp(0.0, 1.0);
        match self {
            Curve::Linear => y,
            Curve::Fast => 1.0 - (1.0 - y).sqrt(),
            Curve::Slow => y.sqrt(),
            Curve::Smooth => 0.5 - ((1.0 - 2.0 * y).asin() / 3.0).sin(),
            Curve::Sharp => 0.5 + ((y - 0.5) / 4.0).cbrt(),
            Curve::Hold => 1.0,
            Curve::Free(h) => {
                let h = h.within(0.0, 1.0);
                h.time(h.reached(0.0, 1.0, y))
            }
        }
    }

    /// Its two handles between the heights `low` and `high` of its points; `None`: nothing to hold on to
    /// ([`Curve::Hold`]).
    pub fn handles(self, low: f64, high: f64) -> Option<Handles> {
        // A curve that is a polynomial of the time has its handles at a third and two thirds of it, on its
        // slopes at both ends.
        let third = (high - low) / 3.0;
        let thirds = |start: f64, end: f64| Some(Handles::new([1.0 / 3.0, start * third], [2.0 / 3.0, -end * third]));
        match self {
            Curve::Linear => thirds(1.0, 1.0),
            Curve::Fast => thirds(2.0, 0.0),
            Curve::Slow => thirds(0.0, 2.0),
            Curve::Smooth => thirds(0.0, 0.0),
            Curve::Sharp => thirds(3.0, 3.0),
            Curve::Hold => None,
            Curve::Free(h) => Some(h),
        }
    }

    /// The same between the heights `low` and `high` of its points, never past them.
    pub fn within(self, low: f64, high: f64) -> Curve {
        if let Curve::Free(h) = self { Curve::Free(h.within(low, high)) } else { self }
    }

    /// The curves of both sides of a point put on this one, at the part `x` of its time: together, they
    /// are the curve it was.
    pub fn cut(self, x: f64, low: f64, high: f64) -> (Curve, Curve) {
        match (self, self.handles(low, high)) {
            (Curve::Linear | Curve::Hold, _) | (_, None) => (self, self),
            (_, Some(h)) => {
                let (a, b) = h.cut(x, low, high);
                (Curve::Free(a), Curve::Free(b))
            }
        }
    }

    /// A number that is not the same for two curves, to tell whether something changed.
    pub fn mark(self) -> u64 {
        match self {
            Curve::Linear => 0,
            Curve::Fast => 1,
            Curve::Slow => 2,
            Curve::Smooth => 3,
            Curve::Sharp => 4,
            Curve::Hold => 5,
            Curve::Free(h) => <[f32; 4]>::from(h).iter().fold(6, |m: u64, v| m.rotate_left(17).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(v.to_bits())),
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
            Curve::Free(h) => Curve::Free(h.reversed()),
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
            Curve::Free(_) => n_("Custom"),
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

    /// Drawn by hand: gentle, then too far and back.
    fn back() -> Curve {
        Curve::Free(Handles::new([0.5, 0.0], [0.4, 0.4]))
    }

    #[test]
    fn the_handles_of_a_ready_made_curve_draw_it() {
        for c in Curve::ALL.into_iter().filter(|c| *c != Curve::Hold) {
            for (low, high) in [(0.0, 1.0), (3.0, -2.0), (1.0, 1.0)] {
                let drawn = c.handles(low, high).unwrap();
                for i in 0..=200 {
                    let x = i as f64 / 200.0;
                    assert!((drawn.at(low, high, x) - low - (high - low) * c.shape(x)).abs() < 1e-6, "{c:?} at {x}");
                }
            }
        }
        assert_eq!(Curve::Hold.handles(0.0, 1.0), None);
    }

    #[test]
    fn a_curve_cut_by_a_point_stays_what_it_was() {
        for c in Curve::ALL.into_iter().chain([back()]) {
            let (a, b) = c.cut(0.3, 0.0, 1.0);
            let y = c.shape(0.3);
            let (Some(a), Some(b)) = (a.handles(0.0, y), b.handles(y, 1.0)) else { continue };
            for i in 1..100 {
                let u = i as f64 / 100.0;
                assert!((a.at(0.0, y, u) - c.shape(0.3 * u)).abs() < 1e-5 && (b.at(y, 1.0, u) - c.shape(0.3 + 0.7 * u)).abs() < 1e-5, "{c:?}, {u} along");
            }
        }
        assert_eq!([Curve::Linear, Curve::Hold].map(|c| c.cut(0.5, 0.0, 1.0)), [(Curve::Linear, Curve::Linear), (Curve::Hold, Curve::Hold)]);
    }

    #[test]
    fn a_curve_drawn_by_hand_is_read_back_and_told_apart() {
        let text = serde_json::to_string(&back()).unwrap();
        assert_eq!(text, r#"{"free":[0.5,0.0,0.4,0.4]}"#);
        assert_eq!(serde_json::from_str::<Curve>(&text).unwrap(), back());
        assert_eq!(serde_json::to_string(&Curve::Smooth).unwrap(), r#""smooth""#, "the others are written as before");
        let all: Vec<u64> = Curve::ALL.into_iter().chain([back(), back().reciprocal(), back().within(0.0, 1.0)]).map(Curve::mark).collect();
        assert!((0..all.len()).all(|i| !all[..i].contains(&all[i])), "{all:?}");
        assert!(back().shape(0.8) > 1.0 && back().within(0.0, 1.0).shape(0.8) <= 1.0);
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
