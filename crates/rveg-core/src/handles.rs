//! The shape a segment takes when it is drawn by hand: a Bézier curve, with a handle at each end.
//!
//! Along the time, a handle is at a part of the segment (0, the keyframe it leaves; 1, the next one):
//! nothing changes when the clip is stretched. Along the values, it is so much above or below its own
//! keyframe, in the unit of the value: a keyframe that goes up takes its handles with it, and what goes
//! smoothly through it still does. What is not a number (a frame, a window) has the way done instead, from 0,
//! the first keyframe, to 1, the next one ([`crate::Lerp::height`]).
//!
//! The curve never goes back in time: a handle stays between the two keyframes ([`forward`] has more to
//! say about it). It may go past their values: what moves then goes a little too far and comes back, or
//! takes a run-up; between two keyframes of the same value, it makes a bump.

use serde::{Deserialize, Serialize};

/// The two handles of a segment, from the keyframe it leaves to the one it reaches: when, and how far
/// above its keyframe.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 4]", into = "[f32; 4]")]
pub struct Handles {
    leave: [f32; 2],
    arrive: [f32; 2],
}

// No number here is a NaN, or a negative zero ([`Handles::new`]).
impl Eq for Handles {}

impl std::hash::Hash for Handles {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        <[f32; 4]>::from(*self).map(f32::to_bits).hash(h);
    }
}

impl From<[f32; 4]> for Handles {
    fn from([a, b, c, d]: [f32; 4]) -> Handles {
        Handles::new([a.into(), b.into()], [c.into(), d.into()])
    }
}

impl From<Handles> for [f32; 4] {
    fn from(h: Handles) -> [f32; 4] {
        [h.leave[0], h.leave[1], h.arrive[0], h.arrive[1]]
    }
}

impl Handles {
    /// `leave`: the handle of the keyframe the segment starts from; `arrive`: that of the next one.
    /// Each has the part of the time gone by, and how far it is above its keyframe. A handle out of its
    /// keyframes' time is brought back.
    pub fn new(leave: [f64; 2], arrive: [f64; 2]) -> Handles {
        // As flat as can be, if it says nothing.
        let real = |v: f64, usual: f64| if v.is_finite() { v } else { usual };
        let (a, b) = forward(real(leave[0], 1.0 / 3.0), real(arrive[0], 2.0 / 3.0));
        // Without negative zeros.
        let kept = |x: f64, y: f64| [x as f32 + 0.0, real(y, 0.0).clamp(-1e9, 1e9) as f32 + 0.0];
        Handles { leave: kept(a, leave[1]), arrive: kept(b, arrive[1]) }
    }

    pub fn leave(&self) -> [f64; 2] {
        self.leave.map(f64::from)
    }

    pub fn arrive(&self) -> [f64; 2] {
        self.arrive.map(f64::from)
    }

    /// The same, in a unit `k` times as small.
    pub fn scaled(self, k: f64) -> Handles {
        let of = |[x, y]: [f64; 2]| [x, y * k];
        Handles::new(of(self.leave()), of(self.arrive()))
    }

    /// The same between the heights `low` and `high`, never past them.
    pub fn within(self, low: f64, high: f64) -> Handles {
        let way = high - low;
        let (a, b) = if way == 0.0 { (0.0, 1.0) } else { forward(self.leave()[1] / way, 1.0 + self.arrive()[1] / way) };
        Handles { leave: [self.leave[0], (a * way) as f32 + 0.0], arrive: [self.arrive[0], ((b - 1.0) * way) as f32 + 0.0] }
    }

    /// The height reached once the part `x` of the time has gone by, from `low` to `high`.
    pub fn at(&self, low: f64, high: f64, x: f64) -> f64 {
        if x <= 0.0 {
            low
        } else if x >= 1.0 {
            high
        } else {
            self.height(low, high, self.when(x))
        }
    }

    /// The height at `s` along the curve (0 to 1), from `low` to `high`.
    pub fn height(&self, low: f64, high: f64, s: f64) -> f64 {
        // From each of its ends: what does not move is not rounded.
        let r = 1.0 - s;
        let part = s * s * (3.0 - 2.0 * s);
        low + (high - low) * part + 3.0 * r * s * (r * f64::from(self.leave[1]) + s * f64::from(self.arrive[1]))
    }

    /// The part of the time gone by at `s` along the curve.
    pub fn time(&self, s: f64) -> f64 {
        cubic(self.leave[0].into(), self.arrive[0].into(), s)
    }

    /// Where along the curve the part `x` of the time has gone by.
    pub(crate) fn when(&self, x: f64) -> f64 {
        solve(self.leave[0].into(), self.arrive[0].into(), x)
    }

    /// Where along the curve from `low` to `high` the height is `h`; the handles are
    /// [`within`](Handles::within) them, and `h` too.
    pub(crate) fn reached(&self, low: f64, high: f64, h: f64) -> f64 {
        let way = high - low;
        solve(self.leave()[1] / way, 1.0 + self.arrive()[1] / way, (h - low) / way)
    }

    /// How fast the time goes by along the curve.
    pub(crate) fn pace(&self, s: f64) -> f64 {
        slope(self.leave[0].into(), self.arrive[0].into(), s)
    }

    /// The handles of both sides of a point put on the curve from `low` to `high`, once the part `x` of the
    /// time has gone by: together, they draw the same curve.
    pub fn cut(&self, x: f64, low: f64, high: f64) -> (Handles, Handles) {
        let s = self.when(x.clamp(0.0, 1.0));
        let mix = |a: [f64; 2], b: [f64; 2]| [a[0] + (b[0] - a[0]) * s, a[1] + (b[1] - a[1]) * s];
        let up = |p: [f64; 2], by: f64| [p[0], p[1] + by];
        let (start, leave, arrive, end) = ([0.0, low], up(self.leave(), low), up(self.arrive(), high), [1.0, high]);
        let (a, b, c) = (mix(start, leave), mix(leave, arrive), mix(arrive, end));
        let (d, e) = (mix(a, b), mix(b, c));
        let [at, middle] = mix(d, e);
        let left = |p: [f64; 2], key: f64, usual: f64| [if at > 1e-9 { p[0] / at } else { usual }, p[1] - key];
        let right = |p: [f64; 2], key: f64, usual: f64| [if at < 1.0 - 1e-9 { (p[0] - at) / (1.0 - at) } else { usual }, p[1] - key];
        (Handles::new(left(a, low, 1.0 / 3.0), left(d, middle, 2.0 / 3.0)), Handles::new(right(e, middle, 1.0 / 3.0), right(c, high, 2.0 / 3.0)))
    }

    /// The curve from 0 to 1 seen from its other end: `1 − reversed(x) = curve(1 − x)`.
    pub fn reversed(self) -> Handles {
        let of = |[x, y]: [f64; 2]| [1.0 - x, -y];
        Handles::new(of(self.arrive()), of(self.leave()))
    }
}

/// The handles `a` and `b` of a coordinate that goes from 0 to 1 without ever going back: as they are if
/// it does not, else brought between 0 and 1, where it cannot. (A piece of such a curve may have one of
/// them a little outside: up to a third.)
fn forward(a: f64, b: f64) -> (f64, f64) {
    let (x, y) = (a.max(0.0), b.min(1.0));
    // The slope is a polynomial of degree 2, above 0 at both ends.
    let fine = x <= 4.0 / 3.0 + 1e-6 && y >= -1.0 / 3.0 - 1e-6 && y - x >= -(x * (1.0 - y)).sqrt() - 1e-6;
    if fine { (x, y) } else { (x.min(1.0), y.max(0.0)) }
}

/// A coordinate of the curve that goes from 0 to 1 with handles at `a` and `b`, at `s` along it.
fn cubic(a: f64, b: f64, s: f64) -> f64 {
    let r = 1.0 - s;
    3.0 * r * r * s * a + 3.0 * r * s * s * b + s * s * s
}

fn slope(a: f64, b: f64, s: f64) -> f64 {
    let r = 1.0 - s;
    3.0 * (r * r * a + 2.0 * r * s * (b - a) + s * s * (1.0 - b))
}

/// Where along the curve this coordinate, that never goes back, is `v`.
fn solve(a: f64, b: f64, v: f64) -> f64 {
    let (mut low, mut high, mut s) = (0.0, 1.0, v);
    for _ in 0..80 {
        let away = cubic(a, b, s) - v;
        if away.abs() < 1e-15 || high - low < 1e-15 {
            break;
        }
        if away > 0.0 { high = s } else { low = s }
        // Straight to it by the slope, unless that leads out of what is left.
        let next = s - away / slope(a, b, s);
        s = if next > low && next < high { next } else { (low + high) / 2.0 };
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Between 0 and 1: gentle, strong, upright, too far and back, with a run-up, all at the start, late.
    const SOME: [([f64; 2], [f64; 2]); 8] = [
        ([1.0 / 3.0, 0.0], [2.0 / 3.0, 0.0]),
        ([0.8, 0.0], [0.2, 0.0]),
        ([0.0, 0.0], [1.0, 0.0]),
        ([1.0, 0.0], [0.0, 0.0]),
        ([0.34, 1.56], [0.64, 0.0]),
        ([0.36, 0.0], [0.66, -1.56]),
        ([0.0, 1.0], [0.0, 0.0]),
        ([1.0, 0.2], [1.0, -0.6]),
    ];

    fn some() -> impl Iterator<Item = Handles> {
        SOME.into_iter().map(|(a, b)| Handles::new(a, b))
    }

    #[test]
    fn the_curve_goes_through_both_keyframes_and_never_back_in_time() {
        for h in some() {
            assert_eq!([0.0, 1.0, -1.0, 2.0].map(|x| h.at(-3.0, 5.0, x)), [-3.0, 5.0, -3.0, 5.0], "{h:?}");
            let times: Vec<f64> = (0..=1000).map(|i| h.time(i as f64 / 1000.0)).collect();
            assert!(times.windows(2).all(|w| w[1] >= w[0] - 1e-12), "{h:?}");
            for i in 0..=1000 {
                let x = i as f64 / 1000.0;
                assert!((h.time(h.when(x)) - x).abs() < 1e-12, "{h:?} at {x}");
            }
        }
    }

    #[test]
    fn handles_within_the_values_never_go_back() {
        for (low, high) in [(0.0, 1.0), (0.7, 0.2), (0.4, 0.4)] {
            for h in some().chain([Handles::new([0.3, 4.0 / 3.0], [0.6, -1.0 / 3.0])]) {
                let h = h.within(low, high);
                let way: Vec<f64> = (0..=1000).map(|i| h.at(low, high, i as f64 / 1000.0)).collect();
                let (floor, top) = (low.min(high) - 1e-7, low.max(high) + 1e-7);
                assert!(way.windows(2).all(|w| (w[1] - w[0]) * (high - low) >= -1e-9) && way.iter().all(|y| (floor..=top).contains(y)), "{h:?} from {low} to {high}");
            }
        }
    }

    #[test]
    fn a_curve_cut_in_two_is_the_same_curve() {
        for h in some() {
            for (low, high) in [(0.0, 1.0), (-4.0, 1.5), (2.0, 2.0)] {
                for cut in [0.1, 0.37, 0.5, 0.9] {
                    let (left, right) = h.cut(cut, low, high);
                    let middle = h.at(low, high, cut);
                    for i in 0..=100 {
                        let u = i as f64 / 100.0;
                        let (a, b) = (left.at(low, middle, u), right.at(middle, high, u));
                        // Upright, a hair of time is a long way.
                        let there = |x: f64| h.at(low, high, x);
                        let near = |v: f64, x: f64| [-1e-5, 0.0, 1e-5].iter().any(|d| (v - there(x + d)).abs() < 1e-4) || (there(x - 1e-5) - v) * (there(x + 1e-5) - v) < 0.0;
                        assert!(near(a, cut * u) && near(b, cut + (1.0 - cut) * u), "{h:?} from {low} to {high} cut at {cut}, {u} along: {a} and {b}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_curve_reversed_is_the_same_from_the_other_end() {
        for h in some() {
            for i in 0..=50 {
                let x = i as f64 / 50.0;
                assert!((1.0 - h.reversed().at(0.0, 1.0, x) - h.at(0.0, 1.0, 1.0 - x)).abs() < 1e-5, "{h:?} at {x}");
            }
        }
    }

    #[test]
    fn odd_numbers_come_back_within_bounds() {
        let h = Handles::new([f64::NAN, -1e12], [7.0, f64::INFINITY]);
        assert_eq!(<[f32; 4]>::from(h), [1.0 / 3.0, -1e9, 1.0, 0.0]);
        let read: Handles = serde_json::from_str("[-3.0, 0.5, 0.5, 99.0]").unwrap();
        assert_eq!(<[f32; 4]>::from(read), [0.0, 0.5, 0.5, 99.0]);
        assert_eq!(serde_json::to_string(&Handles::new([0.25, -0.0], [0.5, 1.5])).unwrap(), "[0.25,0.0,0.5,1.5]");
    }
}
