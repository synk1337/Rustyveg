//! Flat surfaces seen in perspective: the four corners of one ([`Quad`]), and what brings a picture onto
//! it ([`Warp`]).

/// Four corners, clockwise from the top left.
pub type Quad = [[f64; 2]; 4];

/// The corners of a surface on itself.
pub const SQUARE: Quad = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

/// A projective map (a homography), by rows: what a flat surface does between two pictures, or from itself
/// to a picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Warp(pub [f64; 9]);

impl Warp {
    pub const IDENTITY: Warp = Warp([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    /// Brings the unit square onto `q` (Heckbert). `None`: it is flat, or not that of a surface.
    pub fn onto(q: &Quad) -> Option<Warp> {
        let w = Warp::spread(q);
        (w.0.iter().all(|v| v.is_finite()) && w.inverse().is_some()).then_some(w)
    }

    /// The same, whatever the corners: one that folds the square has no inverse.
    pub fn spread(q: &Quad) -> Warp {
        let [[x0, y0], [x1, y1], [x2, y2], [x3, y3]] = *q;
        let (sx, sy) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
        let (dx1, dx2, dy1, dy2) = (x1 - x2, x3 - x2, y1 - y2, y3 - y2);
        let den = dx1 * dy2 - dx2 * dy1;
        let (g, h) = if den.abs() < 1e-12 { (0.0, 0.0) } else { ((sx * dy2 - dx2 * sy) / den, (dx1 * sy - sx * dy1) / den) };
        Warp([x1 - x0 + g * x1, x3 - x0 + h * x3, x0, y1 - y0 + g * y1, y3 - y0 + h * y3, y0, g, h, 1.0])
    }

    /// Brings the corners `a` onto `b`.
    pub fn between(a: &Quad, b: &Quad) -> Option<Warp> {
        Some(Warp::onto(a)?.inverse()?.then(&Warp::onto(b)?))
    }

    /// Makes `k` times larger, one way and the other, then moves by `by`.
    pub fn placed(k: [f64; 2], by: [f64; 2]) -> Warp {
        Warp([k[0], 0.0, by[0], 0.0, k[1], by[1], 0.0, 0.0, 1.0])
    }

    /// Where it brings `p`. `None`: behind the eye.
    pub fn apply(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        let h = &self.0;
        let w = h[6] * p[0] + h[7] * p[1] + h[8];
        (w > 1e-9).then(|| [(h[0] * p[0] + h[1] * p[1] + h[2]) / w, (h[3] * p[0] + h[4] * p[1] + h[5]) / w])
    }

    /// Where it brings four corners, if all of them are seen.
    pub fn quad(&self, q: &Quad) -> Option<Quad> {
        let [a, b, c, d] = q.map(|p| self.apply(p));
        Some([a?, b?, c?, d?])
    }

    /// This one, then `next`.
    pub fn then(&self, next: &Warp) -> Warp {
        let (a, b) = (&next.0, &self.0);
        Warp(std::array::from_fn(|i| (0..3).map(|k| a[i / 3 * 3 + k] * b[k * 3 + i % 3]).sum())).even()
    }

    /// The same map, its numbers about 1. Their sign stays: it says what is behind the eye.
    fn even(self) -> Warp {
        let k = if self.0[8].abs() > 1e-12 { self.0[8].abs() } else { 1.0 };
        Warp(self.0.map(|v| v / k))
    }

    /// The way back, if there is one.
    pub fn inverse(&self) -> Option<Warp> {
        let [a, b, c, d, e, f, g, h, i] = self.0;
        let (ca, cb, cc) = (e * i - f * h, f * g - d * i, d * h - e * g);
        let det = a * ca + b * cb + c * cc;
        let size = self.0.iter().fold(0f64, |s, v| s.max(v.abs()));
        if !det.is_finite() || det.abs() <= 1e-12 * size.powi(3) {
            return None;
        }
        // Its sign matters: what is behind the eye stays there.
        let k = 1.0 / det;
        Some(Warp([ca * k, (c * h - b * i) * k, (b * f - c * e) * k, cb * k, (a * i - c * g) * k, (c * d - a * f) * k, cc * k, (b * g - a * h) * k, (a * e - b * d) * k]))
    }

    /// What it does right around `p`: how much x and y move (rows) for a step across and a step down.
    pub fn slopes(&self, p: [f64; 2]) -> Option<[[f64; 2]; 2]> {
        let [x, y] = self.apply(p)?;
        let h = &self.0;
        let w = h[6] * p[0] + h[7] * p[1] + h[8];
        Some([[(h[0] - h[6] * x) / w, (h[1] - h[7] * x) / w], [(h[3] - h[6] * y) / w, (h[4] - h[7] * y) / w]])
    }

    /// How many times larger it makes what is around `p`, on the whole.
    pub fn growth(&self, p: [f64; 2]) -> Option<f64> {
        let [[a, b], [c, d]] = self.slopes(p)?;
        Some((a * d - b * c).abs().sqrt())
    }
}

/// Twice the surface of a quad: above 0 when its corners go clockwise (on a picture, y down).
pub fn area(q: &Quad) -> f64 {
    (0..4).map(|i| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1]).sum::<f64>()
}

/// Whether these corners are those of a flat surface seen from its front or its back: none goes inwards.
pub fn is_flat(q: &Quad) -> bool {
    let turn = |i: usize| {
        let (a, b, c) = (q[i], q[(i + 1) % 4], q[(i + 2) % 4]);
        (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
    };
    let turns = [0, 1, 2, 3].map(turn);
    let least = 1e-4 * area(q).abs();
    turns.iter().all(|t| *t > least) || turns.iter().all(|t| *t < -least)
}

/// A rectangle as it is in reality, and the lens it is filmed through, as the perspective tells (Zhang, "Whiteboard
/// scanning"): in all the pictures it is seen in, its sides stay at a right angle, and as long.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Solid {
    /// How many times wider than high it is.
    pub wide: f64,
    /// The lens, in heights of the picture.
    pub lens: f64,
    /// The same with the shortest and the longest lens that would do.
    short: (f64, f64),
    long: (f64, f64),
    /// By how much its pictures do not agree: it is no rectangle, or the lens zooms.
    off: f64,
}

/// A side across and a side down of a rectangle, from the eye: (x, y, how far).
pub type Sides = [[f64; 3]; 2];

impl Solid {
    /// The usual lens, and how far from it others are (log): only matters when the perspective is too faint to tell.
    const LENS: (f64, f64) = (1.5, 0.45);
    /// By how much the corners are off, usually, as angles.
    const NOISE: f64 = 0.003;
    /// The same from a picture to the next: most of what is off, a lens that is not quite right first, is off in all of
    /// them alike, and does not tremble.
    const STEADY: f64 = 0.0005;
    const LENS_COUNTS: f64 = 0.1;

    /// The sides of the rectangle whose corners are seen at `q` (heights of the picture, from its center).
    pub fn sides(q: &Quad) -> Option<Sides> {
        let w = Warp::onto(q)?.0;
        Some([[w[0], w[3], w[6]], [w[1], w[4], w[7]]])
    }

    /// Which way a surface with these sides looks, from the eye.
    pub fn normal(&self, [a, b]: Sides) -> Option<[f64; 3]> {
        let f = self.lens;
        let n = [(a[1] * b[2] - a[2] * b[1]) / f, (a[2] * b[0] - a[0] * b[2]) / f, (a[0] * b[1] - a[1] * b[0]) / (f * f)];
        let long = n.iter().map(|v| v * v).sum::<f64>().sqrt();
        (long > 1e-12).then(|| n.map(|v| v / long))
    }

    /// Two sides multiplied, seen through this lens.
    pub fn dot(lens: f64, a: [f64; 3], b: [f64; 3]) -> f64 {
        (a[0] * b[0] + a[1] * b[1]) / (lens * lens) + a[2] * b[2]
    }

    /// How far from a right angle they are (its cosine), and how many times wider than high (its log).
    fn told([a, b]: Sides, lens: f64) -> [f64; 2] {
        let (aa, bb) = (Solid::dot(lens, a, a), Solid::dot(lens, b, b));
        [Solid::dot(lens, a, b) / (aa * bb).sqrt(), 0.5 * (aa / bb).ln()]
    }

    /// From what is seen of it in some pictures. `None`: nothing that is a rectangle.
    pub fn of(seen: impl IntoIterator<Item = Quad>) -> Option<Solid> {
        /// Lenses tried: from the shortest to the longest.
        const TRIED: usize = 61;
        let sides: Vec<Sides> = seen.into_iter().filter_map(|q| Solid::sides(&q)).filter(|s| s.iter().flatten().all(|v| v.is_finite())).collect();
        if sides.is_empty() {
            return None;
        }
        let middle = |all: &mut Vec<f64>| { all.sort_by(f64::total_cmp); all[all.len() / 2] };
        // How badly a lens does, and how wide the surface is through it.
        let tried = |log: f64| {
            let told: Vec<[f64; 2]> = sides.iter().map(|s| Solid::told(*s, log.exp())).collect();
            let wide = middle(&mut told.iter().map(|t| t[1]).collect());
            // The few that are far off do not decide.
            let cost = |v: f64| (1.0 + (v / Solid::NOISE).powi(2)).ln();
            let sum: f64 = told.iter().map(|t| cost(t[0]) + cost(t[1] - wide)).sum();
            (sum + ((log - Solid::LENS.0.ln()) / Solid::LENS.1).powi(2), wide, told)
        };
        let (from, to) = (0.55f64.ln(), 8f64.ln());
        let step = (to - from) / (TRIED - 1) as f64;
        let all: Vec<f64> = (0..TRIED).map(|k| tried(from + k as f64 * step).0).collect();
        let best = (0..TRIED).min_by(|a, b| all[*a].total_cmp(&all[*b]))?;
        // Closer and closer around it.
        let (mut log, mut by) = (from + best as f64 * step, 0.5 * step);
        let mut least = all[best];
        while by > 1e-4 {
            match [log - by, log + by].map(|l| (tried(l).0, l)).into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).filter(|t| t.0 < least) {
                Some(t) => (least, log) = t,
                None => by *= 0.5,
            }
        }
        // As far on each side as it does about as well.
        let edge = |way: f64| {
            let mut far = 0.002;
            while far < 1.2 && tried(log + way * far).0 < least + 1.0 {
                far *= 1.5;
            }
            log + way * far
        };
        let end = |log: f64| (log.exp(), tried(log).1);
        let (_, wide, told) = tried(log);
        let off = middle(&mut told.iter().map(|t| t[0].abs().max((t[1] - wide).abs())).collect());
        Some(Solid { wide: wide.exp().clamp(0.05, 20.0), lens: log.exp(), short: end(edge(-1.0)), long: end(edge(1.0)), off })
    }

    /// By how much `sides` are not its own: from a right angle, and from its proportions (log). Then how unsure that
    /// is, seen from there.
    pub fn amiss(&self, sides: Sides) -> [[f64; 2]; 2] {
        let wide = self.wide.ln();
        let here = Solid::told(sides, self.lens);
        let now = [here[0], here[1] - wide];
        let ends = [self.short, self.long].map(|(lens, wide)| { let t = Solid::told(sides, lens); [t[0], t[1] - wide] });
        let unsure = [0, 1].map(|k| (Solid::STEADY.powi(2) + self.off.powi(2) + (Solid::LENS_COUNTS * ends.iter().map(|e| (e[k] - now[k]).abs()).fold(0.0, f64::max)).powi(2)).sqrt());
        [now, unsure]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEN: Quad = [[-0.4, -0.2], [0.5, -0.35], [0.45, 0.4], [-0.35, 0.2]];

    fn near(a: [f64; 2], b: [f64; 2]) -> bool {
        (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-9
    }

    #[test]
    fn a_warp_brings_corners_onto_corners_and_back() {
        let w = Warp::onto(&SEEN).unwrap();
        assert!((0..4).all(|i| near(w.apply(SQUARE[i]).unwrap(), SEEN[i])));
        let back = w.inverse().unwrap();
        assert!((0..4).all(|i| near(back.apply(SEEN[i]).unwrap(), SQUARE[i])));
        let same = w.then(&back);
        assert!(near(same.apply([0.3, 0.8]).unwrap(), [0.3, 0.8]));
        let other: Quad = [[0.0, 0.0], [2.0, 0.1], [1.9, 1.0], [0.1, 1.1]];
        let go = Warp::between(&SEEN, &other).unwrap();
        assert!((0..4).all(|i| near(go.apply(SEEN[i]).unwrap(), other[i])));
    }

    #[test]
    fn what_is_around_a_point_grows_as_the_warp_says() {
        let w = Warp::onto(&SEEN).unwrap();
        let (p, d) = ([0.3, 0.6], 1e-6);
        let at = |p: [f64; 2]| w.apply(p).unwrap();
        let [[a, b], [c, e]] = w.slopes(p).unwrap();
        let (o, x, y) = (at(p), at([p[0] + d, p[1]]), at([p[0], p[1] + d]));
        for (found, true_one) in [(a, x[0] - o[0]), (c, x[1] - o[1]), (b, y[0] - o[0]), (e, y[1] - o[1])] {
            assert!((found - true_one / d).abs() < 1e-4, "{found} {}", true_one / d);
        }
    }

    #[test]
    fn corners_that_are_no_surface_are_told() {
        assert!(is_flat(&SEEN));
        // Seen from behind.
        assert!(is_flat(&[SEEN[1], SEEN[0], SEEN[3], SEEN[2]]));
        // Crossed, a corner that goes inwards, all on a line.
        assert!(!is_flat(&[SEEN[0], SEEN[2], SEEN[1], SEEN[3]]));
        assert!(!is_flat(&[[0.0, 0.0], [1.0, 0.0], [0.2, 0.2], [0.0, 1.0]]));
        assert!(!is_flat(&[[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [3.0, 0.0]]));
        assert_eq!(Warp::onto(&[[0.5, 0.5]; 4]), None);
    }

    /// A rectangle `w` wide and 1 high, turned (degrees), `far` away, through a lens of `lens` heights.
    fn seen(w: f64, [tilt, swivel]: [f64; 2], far: f64, lens: f64, at: [f64; 2]) -> Quad {
        let ((st, ct), (ss, cs)) = (tilt.to_radians().sin_cos(), swivel.to_radians().sin_cos());
        [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]].map(|[x, y]| {
            let (x, y) = (x * w, y);
            let (y, z) = (y * ct, y * st);
            let (x, z) = (x * cs + z * ss, z * cs - x * ss);
            let (x, y, z) = (x + at[0], y + at[1], z + far);
            [lens * x / z, lens * y / z]
        })
    }

    #[test]
    fn the_proportions_of_a_surface_are_found_through_the_perspective() {
        for (w, turned, lens) in [(16.0 / 9.0, [0.0, 0.0], 1.5), (16.0 / 9.0, [20.0, 35.0], 1.2), (0.5, [-25.0, 30.0], 1.8), (4.0 / 3.0, [10.0, -50.0], 1.5), (16.0 / 9.0, [0.0, 45.0], 1.5)] {
            let found = Solid::of([seen(w, turned, 3.0, lens, [0.4, -0.2])]).unwrap();
            assert!((found.wide / w - 1.0).abs() < 0.02, "{w} {turned:?}: {found:?}");
        }
    }

    #[test]
    fn several_pictures_tell_the_lens_and_what_is_not_seen() {
        // Corners a little off, and the surface hardly turned in each picture.
        let noise = |k: usize| ((k * 7919 % 101) as f64 / 101.0 - 0.5) * 0.0008;
        let film = |lens: f64| (0..40).map(move |i| {
            let t = i as f64 / 40.0;
            let q = seen(1.7, [6.0 - 9.0 * t, 22.0 * t], 2.6, lens, [0.3 * t, 0.1]);
            std::array::from_fn(|c| [q[c][0] + noise(8 * i + 2 * c), q[c][1] + noise(8 * i + 2 * c + 1)])
        });
        for lens in [0.9, 1.5, 2.4] {
            let s = Solid::of(film(lens)).unwrap();
            assert!((s.wide / 1.7 - 1.0).abs() < 0.01 && (s.lens / lens - 1.0).abs() < 0.1, "{lens}: {s:?}");
            // Turned more than it ever was, it is still the same; squeezed by a tenth, it is not, by what the
            // true lens says.
            let on = seen(1.7, [5.0, 40.0], 2.2, lens, [0.5, 0.0]);
            let [off, unsure] = s.amiss(Solid::sides(&on).unwrap());
            assert!((0..2).all(|k| off[k].abs() < 0.02 && unsure[k] < 0.006), "{lens}: {off:?} {unsure:?}");
            let squeezed = on.map(|[x, y]| [0.9 * x, y]);
            let [off, unsure] = s.amiss(Solid::sides(&squeezed).unwrap());
            assert!((off[1] + 0.0588).abs() < 0.01 && off[1].abs() > 10.0 * unsure[1], "{lens}: {off:?} {unsure:?}");
        }
        // What is no rectangle is not sure of anything.
        let odd = film(1.5).map(|q| { let w = Warp::onto(&q).unwrap(); [[0.0, 0.0], [1.0, 0.0], [0.7, 1.0], [0.0, 0.8]].map(|p| w.apply(p).unwrap()) });
        let s = Solid::of(odd).unwrap();
        assert!(s.off > 0.002, "{s:?}");
    }
}
