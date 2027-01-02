//! Closed paths: the free shapes of the windows ([`crate::window`]). A path is a ring of points,
//! each a corner or a smooth point with two handles (cubic Bézier curves, as in every drawing
//! program). It can be animated point by point, drawn freehand ([`Path::from_stroke`]) or taken
//! ready-made ([`READY_SHAPES`]).

use serde::{Deserialize, Serialize};

use crate::Lerp;
use crate::i18n::n_;
use crate::plane::Warp;

type P = [f32; 2];

fn add(a: P, b: P) -> P {
    [a[0] + b[0], a[1] + b[1]]
}
fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}
fn mul(a: P, k: f32) -> P {
    [a[0] * k, a[1] * k]
}
fn dot(a: P, b: P) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}
fn len(a: P) -> f32 {
    a[0].hypot(a[1])
}
fn unit(a: P) -> P {
    let l = len(a);
    if l > 1e-9 { mul(a, 1.0 / l) } else { [0.0, 0.0] }
}
fn mix(a: P, b: P, t: f32) -> P {
    add(a, mul(sub(b, a), t))
}

/// A point of a path and its two handles, relative to it: the curve arrives along `before` and
/// leaves along `after`. Without handles, a corner. In a file: `[x, y]`, or `[x, y, before x,
/// before y, after x, after y]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Vec<f32>", into = "Vec<f32>")]
pub struct PathPoint {
    pub at: P,
    pub before: P,
    pub after: P,
}

impl From<Vec<f32>> for PathPoint {
    fn from(v: Vec<f32>) -> PathPoint {
        let g = |i: usize| v.get(i).copied().unwrap_or(0.0);
        PathPoint { at: [g(0), g(1)], before: [g(2), g(3)], after: [g(4), g(5)] }
    }
}

impl From<PathPoint> for Vec<f32> {
    fn from(p: PathPoint) -> Vec<f32> {
        let mut v = p.at.to_vec();
        if !p.is_corner() {
            v.extend(p.before.iter().chain(&p.after));
        }
        v
    }
}

impl PathPoint {
    pub const fn corner(at: P) -> PathPoint {
        PathPoint { at, before: [0.0, 0.0], after: [0.0, 0.0] }
    }

    /// A smooth point: its handles opposite each other.
    pub fn smooth(at: P, after: P) -> PathPoint {
        PathPoint { at, before: mul(after, -1.0), after }
    }

    /// Without handles.
    pub fn is_corner(&self) -> bool {
        self.before == [0.0, 0.0] && self.after == [0.0, 0.0]
    }

    /// Its two handles go opposite ways: the curve passes without a break, and moving one handle
    /// turns the other.
    pub fn is_smooth(&self) -> bool {
        let (a, b) = (unit(self.before), unit(self.after));
        self.before != [0.0, 0.0] && self.after != [0.0, 0.0] && dot(a, b) < -0.999
    }

    /// The same point with its positions multiplied across and down.
    pub fn scaled(&self, x: f32, y: f32) -> PathPoint {
        let k = |p: P| [p[0] * x, p[1] * y];
        PathPoint { at: k(self.at), before: k(self.before), after: k(self.after) }
    }
}

/// A closed path, its points in order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Path {
    pub points: Vec<PathPoint>,
}

impl Lerp for Path {
    /// Point by point. Two paths that do not have as many points: the first one stays.
    fn lerp(a: Path, b: Path, t: f64) -> Path {
        if a.points.len() != b.points.len() {
            return a;
        }
        let t = t as f32;
        let points = a.points.iter().zip(&b.points).map(|(a, b)| PathPoint { at: mix(a.at, b.at, t), before: mix(a.before, b.before, t), after: mix(a.after, b.after, t) }).collect();
        Path { points }
    }
}

/// Most straight pieces a curve is drawn with.
const MOST_PIECES: usize = 48;

impl Path {
    pub fn new(points: Vec<PathPoint>) -> Path {
        Path { points }
    }

    pub fn corners(points: impl IntoIterator<Item = P>) -> Path {
        Path { points: points.into_iter().map(PathPoint::corner).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// The four points of the curve that leaves point `k`.
    fn curve(&self, k: usize) -> [P; 4] {
        let (a, b) = (self.points[k], self.points[(k + 1) % self.points.len()]);
        [a.at, add(a.at, a.after), add(b.at, b.before), b.at]
    }

    /// The place at `s` (0 to 1) of the curve that leaves point `k`.
    pub fn on_curve(&self, k: usize, s: f32) -> P {
        bezier(&self.curve(k), s)
    }

    /// The unit square as the face of a surface `wide` times wider than high, its corners round over `r` (of its height).
    pub fn rounded(r: f32, wide: f32) -> Path {
        const SQUARE: [P; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        if r < 1e-3 {
            return Path::corners(SQUARE);
        }
        // A quarter of a circle, within 1/4,000 of it.
        const HANDLE: f32 = 0.5523;
        let (x, y) = (r / wide.max(1e-3), r);
        let points = (0..4).flat_map(|k| {
            let (at, next, before) = (SQUARE[k], SQUARE[(k + 1) % 4], SQUARE[(k + 3) % 4]);
            let along = |to: P| [(to[0] - at[0]) * x, (to[1] - at[1]) * y];
            let (from, to) = (along(before), along(next));
            // From the side before this corner, around it, to the side after.
            [
                PathPoint { at: add(at, from), before: [0.0, 0.0], after: mul(from, -HANDLE) },
                PathPoint { at: add(at, to), before: mul(to, -HANDLE), after: [0.0, 0.0] },
            ]
        });
        Path { points: points.collect() }
    }

    /// The same path, each of its curves in two.
    pub fn halved(&self) -> Path {
        let mut out = self.clone();
        for k in (0..self.len()).rev() {
            let c = self.curve(k);
            if c[1] != c[0] || c[2] != c[3] {
                out.insert_on(k, 0.5);
            }
        }
        out
    }

    /// The path as it is seen through `warp`: each curve leaves and arrives the same way, and goes through the same
    /// middle.
    pub fn warped(&self, warp: &Warp) -> Path {
        let n = self.points.len();
        let seen = |p: P| warp.apply(p.map(f64::from)).map(|q| q.map(|v| v as f32));
        let depth = |p: P| (warp.0[6] * f64::from(p[0]) + warp.0[7] * f64::from(p[1]) + warp.0[8]) as f32;
        let mut out = self.clone();
        for (p, own) in out.points.iter_mut().zip(&self.points) {
            p.at = seen(own.at).unwrap_or(own.at);
        }
        for k in 0..n {
            let c = self.curve(k);
            if c[1] == c[0] && c[2] == c[3] {
                continue;
            }
            let [Some(a), Some(b), Some(d), Some(e)] = c.map(seen) else { continue };
            // Seen in perspective, a curve goes at another pace: as fast at both its ends, here.
            let w = c.map(depth);
            let pace = (w[3] / w[0]).cbrt();
            let (x, y) = (mul(sub(b, a), w[1] / (w[0] * pace)), mul(sub(d, e), w[2] * pace / w[3]));
            let (mut more, mut less) = (1.0, 1.0);
            if let Some(middle) = seen(bezier(&c, 1.0 / (1.0 + pace))) {
                // a + 3 (a + more x) + 3 (e + less y) + e = 8 middle.
                let to = mul(sub(mul(middle, 2.0), add(a, e)), 4.0 / 3.0);
                let cross = |p: P, q: P| p[0] * q[1] - p[1] * q[0];
                let det = cross(x, y);
                let (i, j) = if x == [0.0, 0.0] {
                    (1.0, dot(to, y) / dot(y, y))
                } else if y == [0.0, 0.0] {
                    (dot(to, x) / dot(x, x), 1.0)
                } else if det.abs() > 0.05 * len(x) * len(y) {
                    (cross(to, y) / det, cross(x, to) / det)
                } else {
                    (1.0, 1.0)
                };
                if (0.4..2.5).contains(&i) && (0.4..2.5).contains(&j) {
                    (more, less) = (i, j);
                }
            }
            out.points[k].after = mul(x, more);
            out.points[(k + 1) % n].before = mul(y, less);
        }
        out
    }

    /// The path as a polygon, within `tolerance` of its curves.
    pub fn flatten(&self, tolerance: f32) -> Vec<P> {
        let mut out = Vec::with_capacity(self.points.len() * 4);
        for k in 0..self.points.len() {
            let c = self.curve(k);
            out.push(c[0]);
            if c[1] == c[0] && c[2] == c[3] {
                continue;
            }
            // How far a curve goes from its chords, by its second differences.
            let bend = len(add(sub(c[0], mul(c[1], 2.0)), c[2])).max(len(add(sub(c[1], mul(c[2], 2.0)), c[3])));
            let n = ((0.75 * bend / tolerance.max(1e-6)).sqrt().ceil() as usize).clamp(1, MOST_PIECES);
            out.extend((1..n).map(|i| bezier(&c, i as f32 / n as f32)));
        }
        out
    }

    /// The rectangle around the path: its smallest and largest coordinates.
    pub fn bounds(&self) -> Option<(P, P)> {
        self.flatten(1e-3).into_iter().fold(None, |b, p| {
            let (lo, hi) = b.unwrap_or((p, p));
            Some(([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])]))
        })
    }

    /// Adds a point at `s` of the curve that leaves point `k`, which keeps its shape. Returns the
    /// index of the new point.
    pub fn insert_on(&mut self, k: usize, s: f32) -> usize {
        let n = self.points.len();
        let c = self.curve(k);
        let straight = c[1] == c[0] && c[2] == c[3];
        if straight {
            self.points.insert(k + 1, PathPoint::corner(mix(c[0], c[3], s)));
            return k + 1;
        }
        let (a, b, d) = (mix(c[0], c[1], s), mix(c[1], c[2], s), mix(c[2], c[3], s));
        let (e, f) = (mix(a, b, s), mix(b, d, s));
        let at = mix(e, f, s);
        self.points[k].after = sub(a, c[0]);
        self.points[(k + 1) % n].before = sub(d, c[3]);
        self.points.insert(k + 1, PathPoint { at, before: sub(e, at), after: sub(f, at) });
        k + 1
    }

    /// Makes point `k` smooth: its handles follow the direction from its previous point to its
    /// next one, each a third of the way to its neighbor.
    pub fn smooth_out(&mut self, k: usize) {
        let n = self.points.len();
        if n < 3 || k >= n {
            return;
        }
        let (prev, next, at) = (self.points[(k + n - 1) % n].at, self.points[(k + 1) % n].at, self.points[k].at);
        let along = unit(sub(next, prev));
        self.points[k].before = mul(along, -len(sub(at, prev)) / 3.0);
        self.points[k].after = mul(along, len(sub(next, at)) / 3.0);
    }

    /// Makes point `k` a corner.
    pub fn sharpen(&mut self, k: usize) {
        if let Some(p) = self.points.get_mut(k) {
            *p = PathPoint::corner(p.at);
        }
    }

    /// A path drawn freehand: a closed `stroke` (the positions of the mouse) as few smooth
    /// points, within `tolerance` of it; its sharp turns become corners. `None` for a stroke too
    /// small to be a shape.
    pub fn from_stroke(stroke: &[P], tolerance: f32) -> Option<Path> {
        let mut pts: Vec<P> = Vec::with_capacity(stroke.len());
        for p in stroke {
            if pts.last().is_none_or(|q| len(sub(*p, *q)) > tolerance * 0.5) {
                pts.push(*p);
            }
        }
        while pts.len() > 3 && len(sub(pts[0], pts[pts.len() - 1])) < tolerance * 2.0 {
            pts.pop();
        }
        let n = pts.len();
        if n < 4 {
            return None;
        }
        // Even steps along the stroke, so that a turn is measured the same way everywhere.
        let total: f32 = (0..n).map(|i| len(sub(pts[(i + 1) % n], pts[i]))).sum();
        if total < tolerance * 8.0 {
            return None;
        }
        let count = ((total / (tolerance * 1.5)) as usize).clamp(12, 1500);
        let pts = resampled(&pts, count);
        // The tremble of the hand.
        let pts: Vec<P> = (0..count).map(|i| add(mul(pts[i], 0.5), mul(add(pts[(i + count - 1) % count], pts[(i + 1) % count]), 0.25))).collect();
        // Corners: where the direction turns by more than 60° within a few steps.
        let reach = 5.min(count / 4);
        let turn = |i: usize| {
            let (a, b) = (unit(sub(pts[i], pts[(i + count - reach) % count])), unit(sub(pts[(i + reach) % count], pts[i])));
            dot(a, b)
        };
        let turns: Vec<f32> = (0..count).map(turn).collect();
        let mut breaks: Vec<usize> = (0..count).filter(|&i| turns[i] < 0.5 && (1..=reach).all(|d| turns[i] <= turns[(i + d) % count] && turns[i] < turns[(i + count - d) % count])).collect();
        let sharp = !breaks.is_empty();
        if !sharp {
            breaks.push(0);
        }
        let mut curves: Vec<[P; 4]> = Vec::new();
        for (j, &a) in breaks.iter().enumerate() {
            let b = breaks[(j + 1) % breaks.len()];
            let b = if b <= a { b + count } else { b };
            let piece: Vec<P> = (a..=b).map(|i| pts[i % count]).collect();
            let m = piece.len();
            let (t0, t1) = if sharp {
                let r = 3.min(m - 1);
                (unit(sub(piece[r], piece[0])), unit(sub(piece[m - 1 - r], piece[m - 1])))
            } else {
                // One smooth ring: the same direction on both sides of its start.
                let t = unit(sub(pts[1], pts[count - 1]));
                (t, mul(t, -1.0))
            };
            fit(&piece, t0, t1, tolerance, &mut curves);
        }
        let m = curves.len();
        let points = (0..m).map(|i| PathPoint { at: curves[i][0], before: sub(curves[(i + m - 1) % m][2], curves[i][0]), after: sub(curves[i][1], curves[i][0]) }).collect();
        Some(Path { points })
    }
}

fn bezier(c: &[P; 4], s: f32) -> P {
    let (a, b, d) = (mix(c[0], c[1], s), mix(c[1], c[2], s), mix(c[2], c[3], s));
    mix(mix(a, b, s), mix(b, d, s), s)
}

/// `count` points at even steps along a closed polygon.
fn resampled(pts: &[P], count: usize) -> Vec<P> {
    let n = pts.len();
    let steps: Vec<f32> = (0..n).map(|i| len(sub(pts[(i + 1) % n], pts[i]))).collect();
    let step = steps.iter().sum::<f32>() / count as f32;
    let (mut i, mut done) = (0, 0.0);
    (0..count)
        .map(|k| {
            let at = k as f32 * step;
            while i + 1 < n && done + steps[i] < at {
                done += steps[i];
                i += 1;
            }
            mix(pts[i], pts[(i + 1) % n], ((at - done) / steps[i].max(1e-9)).clamp(0.0, 1.0))
        })
        .collect()
}

/// Fits cubic curves to `pts`, leaving along `t0` and arriving against `t1`, within `tolerance`:
/// one curve if it is enough, otherwise two, cut where it is farthest (Schneider's method).
fn fit(pts: &[P], t0: P, t1: P, tolerance: f32, out: &mut Vec<[P; 4]>) {
    let n = pts.len();
    let (first, last) = (pts[0], pts[n - 1]);
    if n < 4 {
        let d = len(sub(last, first)) / 3.0;
        out.push([first, add(first, mul(t0, d)), add(last, mul(t1, d)), last]);
        return;
    }
    let mut u = vec![0.0f32; n];
    for i in 1..n {
        u[i] = u[i - 1] + len(sub(pts[i], pts[i - 1]));
    }
    let total = u[n - 1].max(1e-9);
    u.iter_mut().for_each(|x| *x /= total);
    let mut cut = n / 2;
    for round in 0..5 {
        let c = best_curve(pts, &u, t0, t1);
        let (worst, at) = (1..n - 1).map(|i| (len(sub(bezier(&c, u[i]), pts[i])), i)).fold((0.0, n / 2), |m, x| if x.0 > m.0 { x } else { m });
        if worst <= tolerance {
            out.push(c);
            return;
        }
        cut = at;
        if worst > tolerance * 6.0 || round == 4 {
            break;
        }
        // Each point brought to the nearest place of the curve (one Newton step).
        for i in 1..n - 1 {
            let s = u[i];
            let d1: Vec<P> = (0..3).map(|k| mul(sub(c[k + 1], c[k]), 3.0)).collect();
            let v = mix(mix(d1[0], d1[1], s), mix(d1[1], d1[2], s), s);
            let a = mix(mul(sub(d1[1], d1[0]), 2.0), mul(sub(d1[2], d1[1]), 2.0), s);
            let e = sub(bezier(&c, s), pts[i]);
            let slope = dot(v, v) + dot(e, a);
            if slope.abs() > 1e-9 {
                u[i] = (s - dot(e, v) / slope).clamp(0.0, 1.0);
            }
        }
    }
    let r = 2.min(cut).min(n - 1 - cut).max(1);
    let t = unit(sub(pts[cut - r], pts[cut + r]));
    fit(&pts[..=cut], t0, t, tolerance, out);
    fit(&pts[cut..], mul(t, -1.0), t1, tolerance, out);
}

/// The curve with these directions at its ends that passes closest to `pts` at the places `u`
/// (least squares on the lengths of its two handles).
fn best_curve(pts: &[P], u: &[f32], t0: P, t1: P) -> [P; 4] {
    let (first, last) = (pts[0], pts[pts.len() - 1]);
    let (mut c00, mut c01, mut c11, mut x0, mut x1) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for (p, &s) in pts.iter().zip(u) {
        let r = 1.0 - s;
        let (b0, b1, b2, b3) = (r * r * r, 3.0 * s * r * r, 3.0 * s * s * r, s * s * s);
        let (a0, a1) = (mul(t0, b1), mul(t1, b2));
        c00 += dot(a0, a0);
        c01 += dot(a0, a1);
        c11 += dot(a1, a1);
        let rest = sub(*p, add(mul(first, b0 + b1), mul(last, b2 + b3)));
        x0 += dot(a0, rest);
        x1 += dot(a1, rest);
    }
    let det = c00 * c11 - c01 * c01;
    let chord = len(sub(last, first));
    let (mut a, mut b) = if det.abs() > 1e-12 { ((x0 * c11 - x1 * c01) / det, (c00 * x1 - c01 * x0) / det) } else { (0.0, 0.0) };
    // Handles that go backward, or far too long: the usual third of the chord.
    let limits = chord * 1e-3..=chord * 3.0;
    if !limits.contains(&a) || !limits.contains(&b) {
        (a, b) = (chord / 3.0, chord / 3.0);
    }
    [first, add(first, mul(t0, a)), add(last, mul(t1, b)), last]
}

/// A ready-made free shape, in a square from −0.5 to 0.5.
pub struct ReadyShape {
    pub id: &'static str,
    pub name: &'static str,
    /// Its width relative to its height.
    pub wide: f32,
    pub points: &'static [[f32; 6]],
}

impl ReadyShape {
    pub fn path(&self) -> Path {
        Path { points: self.points.iter().map(|p| PathPoint { at: [p[0], p[1]], before: [p[2], p[3]], after: [p[4], p[5]] }).collect() }
    }
}

/// A corner of a ready-made shape.
const fn c(x: f32, y: f32) -> [f32; 6] {
    [x, y, 0.0, 0.0, 0.0, 0.0]
}

/// A smooth point of a ready-made shape, leaving along (x, y).
const fn s(at: [f32; 2], x: f32, y: f32) -> [f32; 6] {
    [at[0], at[1], -x, -y, x, y]
}

pub const READY_SHAPES: &[ReadyShape] = &[
    ReadyShape { id: "triangle", name: n_("Triangle"), wide: 1.15, points: &[c(0.0, -0.5), c(0.5, 0.5), c(-0.5, 0.5)] },
    ReadyShape { id: "diamond", name: n_("Diamond"), wide: 1.0, points: &[c(0.0, -0.5), c(0.5, 0.0), c(0.0, 0.5), c(-0.5, 0.0)] },
    ReadyShape { id: "hexagon", name: n_("Hexagon"), wide: 1.1547, points: &[c(-0.25, -0.5), c(0.25, -0.5), c(0.5, 0.0), c(0.25, 0.5), c(-0.25, 0.5), c(-0.5, 0.0)] },
    ReadyShape {
        id: "star",
        name: n_("Star"),
        wide: 1.0515,
        points: &[
            c(0.0, -0.5),
            c(0.118, -0.118),
            c(0.5, -0.118),
            c(0.191, 0.118),
            c(0.309, 0.5),
            c(0.0, 0.264),
            c(-0.309, 0.5),
            c(-0.191, 0.118),
            c(-0.5, -0.118),
            c(-0.118, -0.118),
        ],
    },
    ReadyShape {
        id: "heart",
        name: n_("Heart"),
        wide: 1.08,
        points: &[
            [0.0, -0.28, -0.05, -0.13, 0.05, -0.13],
            s([0.27, -0.5], 0.13, 0.0),
            s([0.5, -0.22], 0.0, 0.14),
            [0.0, 0.5, 0.17, -0.17, -0.17, -0.17],
            s([-0.5, -0.22], 0.0, -0.14),
            s([-0.27, -0.5], 0.13, 0.0),
        ],
    },
    ReadyShape { id: "arrow", name: n_("Arrow"), wide: 1.4, points: &[c(-0.5, -0.2), c(0.1, -0.2), c(0.1, -0.5), c(0.5, 0.0), c(0.1, 0.5), c(0.1, 0.2), c(-0.5, 0.2)] },
    ReadyShape {
        id: "bubble",
        name: n_("Speech bubble"),
        wide: 1.35,
        points: &[
            [-0.38, -0.5, -0.066, 0.0, 0.0, 0.0],
            [0.38, -0.5, 0.0, 0.0, 0.066, 0.0],
            [0.5, -0.34, 0.0, -0.088, 0.0, 0.0],
            [0.5, 0.1, 0.0, 0.0, 0.0, 0.088],
            [0.38, 0.26, 0.066, 0.0, 0.0, 0.0],
            c(-0.05, 0.26),
            c(-0.3, 0.5),
            c(-0.24, 0.26),
            [-0.38, 0.26, 0.0, 0.0, -0.066, 0.0],
            [-0.5, 0.1, 0.0, 0.088, 0.0, 0.0],
            [-0.5, -0.34, 0.0, 0.0, 0.0, -0.088],
        ],
    },
    ReadyShape { id: "slant", name: n_("Slanted band"), wide: 1.5, points: &[c(-0.1, -0.5), c(0.5, -0.5), c(0.1, 0.5), c(-0.5, 0.5)] },
    ReadyShape {
        id: "blob",
        name: n_("Blob"),
        wide: 1.1,
        points: &[
            s([-0.08, -0.5], 0.16, 0.0),
            s([0.43, -0.3], 0.07, 0.13),
            s([0.47, 0.2], -0.03, 0.16),
            s([0.1, 0.5], -0.13, 0.0),
            s([-0.3, 0.33], -0.1, -0.05),
            s([-0.5, -0.08], 0.0, -0.18),
        ],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn circle(n: usize, r: f32) -> Vec<P> {
        (0..n).map(|k| (k as f32 / n as f32 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| [c * r, s * r]).collect()
    }

    #[test]
    fn a_point_added_on_a_curve_keeps_its_shape() {
        let mut p = READY_SHAPES.iter().find(|s| s.id == "blob").unwrap().path();
        let before = p.flatten(1e-4);
        let n = p.len();
        let at = p.on_curve(2, 0.3);
        assert_eq!(p.insert_on(2, 0.3), 3);
        assert_eq!(p.len(), n + 1);
        assert!(len(sub(p.points[3].at, at)) < 1e-6 && p.points[3].is_smooth());
        for q in p.flatten(1e-4) {
            let near = before.iter().map(|b| len(sub(*b, q))).fold(f32::MAX, f32::min);
            assert!(near < 0.02, "{q:?} left the curve by {near}");
        }
        // On a straight side, a corner; on the last side, at the end.
        let mut square = Path::corners([[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]]);
        assert_eq!(square.insert_on(3, 0.5), 4);
        assert_eq!(square.points[4], PathPoint::corner([-0.5, 0.0]));
    }

    #[test]
    fn a_curve_is_drawn_within_its_tolerance() {
        // A circle made of four smooth points.
        let k = 0.5523 * 0.4;
        let ring = Path::new(vec![PathPoint::smooth([0.0, -0.4], [k, 0.0]), PathPoint::smooth([0.4, 0.0], [0.0, k]), PathPoint::smooth([0.0, 0.4], [-k, 0.0]), PathPoint::smooth([-0.4, 0.0], [0.0, -k])]);
        for tolerance in [1e-3, 2e-4] {
            let poly = ring.flatten(tolerance);
            for i in 0..poly.len() {
                let middle = mix(poly[i], poly[(i + 1) % poly.len()], 0.5);
                assert!((len(middle) - 0.4).abs() < tolerance + 2e-4, "{}", len(middle));
            }
        }
        let (lo, hi) = ring.bounds().unwrap();
        assert!((lo[0] + 0.4).abs() < 1e-3 && (hi[1] - 0.4).abs() < 1e-3);
    }

    #[test]
    fn a_freehand_stroke_becomes_a_few_points() {
        // A round stroke that trembles: a few smooth points, close to the circle.
        let shaky: Vec<P> = circle(300, 0.3).into_iter().enumerate().map(|(i, p)| mul(p, 1.0 + 0.004 * ((i * 7919 % 13) as f32 / 6.0 - 1.0))).collect();
        let p = Path::from_stroke(&shaky, 0.004).unwrap();
        assert!((3..=12).contains(&p.len()), "{} points", p.len());
        for q in p.flatten(1e-3) {
            assert!((len(q) - 0.3).abs() < 0.012, "{}", len(q));
        }
        assert!(p.points.iter().all(PathPoint::is_smooth));
        // A square: its four corners stay corners.
        let side = |a: P, b: P| (0..60).map(move |k| mix(a, b, k as f32 / 60.0));
        let (a, b, c, d) = ([-0.3, -0.3], [0.3, -0.3], [0.3, 0.3], [-0.3, 0.3]);
        let square: Vec<P> = side(a, b).chain(side(b, c)).chain(side(c, d)).chain(side(d, a)).collect();
        let p = Path::from_stroke(&square, 0.004).unwrap();
        assert!(p.len() <= 8, "{} points", p.len());
        for corner in [a, b, c, d] {
            let q = p.points.iter().min_by(|x, y| len(sub(x.at, corner)).total_cmp(&len(sub(y.at, corner)))).unwrap();
            assert!(len(sub(q.at, corner)) < 0.01 && !q.is_smooth(), "{corner:?}: {q:?}");
        }
        // A click, or nothing.
        assert!(Path::from_stroke(&[[0.0, 0.0], [0.001, 0.0], [0.001, 0.001]], 0.004).is_none());
        assert!(Path::from_stroke(&[], 0.004).is_none());
    }

    #[test]
    fn the_ready_shapes_fill_their_square() {
        for s in READY_SHAPES {
            let (lo, hi) = s.path().bounds().unwrap();
            for (v, want) in [(lo[0], -0.5), (lo[1], -0.5), (hi[0], 0.5), (hi[1], 0.5)] {
                assert!((v - want).abs() < 0.03, "{}: {lo:?} {hi:?}", s.id);
            }
        }
    }
}
