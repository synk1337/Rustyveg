//! Dense optical flow between two pictures: the motion that the Smooth cut transition (§ 4.4)
//! follows to turn one shot into the other instead of dissolving them.
//!
//! The flow is **symmetric**: it lives on the picture halfway between `a` and `b`, the point `x`
//! of that picture being `a(x − f/2)` and `b(x + f/2)`; so a morph at any instant reads both
//! pictures without holes (nothing is pushed forward). It is estimated on the luminance reduced to
//! [`WORK`] pixels on the longest side (the same for the preview at ½ and for the export), coarse
//! to fine on a pyramid of halvings. At each level, a few warping steps each solve a linearized
//! Horn-Schunck problem by successive over-relaxation, with:
//! - a **robust data term** (Charbonnier, reweighted as it goes): what is hidden in one picture
//!   (the background behind a head that moved) pulls less;
//! - **edge-aware smoothness**: neighbors across a strong edge of the picture pull less on each
//!   other, so a head that moved does not drag the background along;
//! - a 5 × 5 **median filter** of the flow after each warp (Sun, Roth and Black, 2010), which
//!   removes the outliers that the quadratic smoothness would spread (the median of the medians
//!   of its columns: as good here, and a tenth of the cost).
//!
//! Where the motion cannot explain the change (a face that turned, a mouth that opened, what was
//! hidden), the flow says so point by point ([`Flow::miss`]): the morph then cuts faster there
//! instead of superimposing two different things.
//!
//! Both render engines compute it on the CPU from the same reduced pictures (the GPU reduces
//! them first), then warp at full resolution: the flow is a smooth function of the pictures
//! (no choice that can flip), so tiny differences in the reduced pictures stay tiny.

use crate::Frame;

/// Longest side of the pictures the flow is estimated on.
pub const WORK: u32 = 320;

/// Smallest side of the coarsest level of the pyramid.
const COARSEST: usize = 12;
/// Warping steps per level, and relaxation sweeps per step (more on the small levels, cheap).
const WARPS: usize = 3;
const SWEEPS: usize = 14;
const SWEEPS_SMALL: usize = 40;
/// Over-relaxation factor.
const OMEGA: f32 = 1.8;
/// Weight of the smoothness (squared), against the luminance gradients.
const ALPHA2: f32 = 4e-4;
/// Charbonnier threshold of the data term, in luminance.
const EPS: f32 = 0.01;
/// Edges of the picture that loosen the smoothness: difference of luminance between neighbors.
const EDGE: f32 = 0.06;
/// What the motion leaves unexplained (difference of luminance once both pictures are moved):
/// nothing below the first value (noise, compression), everything above the second.
const MISS_LOW: f32 = 0.03;
const MISS_HIGH: f32 = 0.12;
/// Softenings of that difference, so the faster cut covers areas, not scattered pixels.
const MISS_SOFTEN: usize = 3;

/// Size of the flow grid for frames of `w × h`: reduced to [`WORK`] on the longest side, never
/// enlarged.
pub fn flow_size(w: u32, h: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= WORK {
        return (w.max(1), h.max(1));
    }
    let k = WORK as f32 / long as f32;
    (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1))
}

/// Motion of each point of the picture halfway between `a` and `b`, in pixels of its grid.
#[derive(Clone, Debug)]
pub struct Flow {
    pub width: usize,
    pub height: usize,
    /// (dx, dy) of each pixel, row after row.
    pub data: Vec<[f32; 2]>,
    /// How well the motion explains the change from `a` to `b`, from 0 (not at all: two different
    /// shots, the morph becomes a dissolve) to 1.
    pub trust: f32,
    /// What the motion leaves unexplained at each pixel, from 0 (both pictures agree once moved)
    /// to 1 (they differ there), row after row.
    pub miss: Vec<f32>,
}

impl Flow {
    /// The flow from `a` to `b` (same size; already reduced with [`flow_size`]).
    pub fn between(a: &Frame, b: &Frame) -> Flow {
        assert_eq!(a.size(), b.size(), "the flow compares pictures of the same size");
        let (w, h) = a.size();
        let luma = |f: &Frame| Map { w: w as usize, h: h as usize, v: f.pixels().iter().map(|p| p.luma()).collect() };
        let (pa, pb) = (pyramid(luma(a)), pyramid(luma(b)));
        let coarsest = &pa[pa.len() - 1];
        let mut flow = vec![[0.0f32; 2]; coarsest.img.w * coarsest.img.h];
        let (mut fw, mut fh) = (coarsest.img.w, coarsest.img.h);
        for (la, lb) in pa.iter().zip(&pb).rev() {
            let (w, h) = (la.img.w, la.img.h);
            if (w, h) != (fw, fh) {
                flow = upsample(&flow, fw, fh, w, h);
                (fw, fh) = (w, h);
            }
            let sweeps = if w * h < 4000 { SWEEPS_SMALL } else { SWEEPS };
            for _ in 0..WARPS {
                refine(la, lb, &mut flow, sweeps);
                flow = median(&flow, w, h);
            }
        }
        let trust = trust(&pa[0], &pb[0], &flow);
        let miss = miss(&pa[0], &pb[0], &flow);
        Flow { width: fw, height: fh, data: flow, trust, miss }
    }

    /// The flow at a point of its grid (pixel centers on whole numbers), bilinear, the edges
    /// extended (`flow_at` in WGSL: the same operations, in the same order).
    pub fn at(&self, x: f32, y: f32) -> [f32; 2] {
        let (w, h) = (self.width, self.height);
        let x = x.clamp(0.0, (w - 1) as f32);
        let y = y.clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (x - x0 as f32, y - y0 as f32);
        let f = |i: usize, j: usize| self.data[j * w + i];
        let (f00, f10, f01, f11) = (f(x0, y0), f(x1, y0), f(x0, y1), f(x1, y1));
        let top = [f00[0] * (1.0 - tx) + f10[0] * tx, f00[1] * (1.0 - tx) + f10[1] * tx];
        let bottom = [f01[0] * (1.0 - tx) + f11[0] * tx, f01[1] * (1.0 - tx) + f11[1] * tx];
        [top[0] * (1.0 - ty) + bottom[0] * ty, top[1] * (1.0 - ty) + bottom[1] * ty]
    }

    /// [`Flow::miss`] at a point of its grid, bilinear like [`Flow::at`] (`miss_at` in WGSL).
    pub fn miss_at(&self, x: f32, y: f32) -> f32 {
        let (w, h) = (self.width, self.height);
        let x = x.clamp(0.0, (w - 1) as f32);
        let y = y.clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (x - x0 as f32, y - y0 as f32);
        let m = |i: usize, j: usize| self.miss[j * w + i];
        let top = m(x0, y0) * (1.0 - tx) + m(x1, y0) * tx;
        let bottom = m(x0, y1) * (1.0 - tx) + m(x1, y1) * tx;
        top * (1.0 - ty) + bottom * ty
    }

    /// The flow as the GPU reads it: dx, dy of each pixel, row after row, then the miss of each
    /// pixel.
    pub fn table(&self) -> Vec<f32> {
        self.data.iter().flat_map(|f| *f).chain(self.miss.iter().copied()).collect()
    }
}

/// A map of values (luminance), row after row.
#[derive(Clone)]
struct Map {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Map {
    fn at(&self, x: i64, y: i64) -> f32 {
        self.v[y.clamp(0, self.h as i64 - 1) as usize * self.w + x.clamp(0, self.w as i64 - 1) as usize]
    }

    /// Bilinear, at a point of the grid (pixel centers on whole numbers), the edges extended.
    fn sample(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, (self.w - 1) as f32);
        let y = y.clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (tx, ty) = (x - x0 as f32, y - y0 as f32);
        let v = |i: usize, j: usize| self.v[j * self.w + i];
        let top = v(x0, y0) + (v(x1, y0) - v(x0, y0)) * tx;
        let bottom = v(x0, y1) + (v(x1, y1) - v(x0, y1)) * tx;
        top + (bottom - top) * ty
    }

    /// Softened by a 3 × 3 binomial kernel (more linear for the flow).
    fn soften(&self) -> Map {
        let pass = |m: &Map, dx: i64, dy: i64| {
            let v = (0..m.h as i64)
                .flat_map(|y| (0..m.w as i64).map(move |x| (x, y)))
                .map(|(x, y)| 0.25 * m.at(x - dx, y - dy) + 0.5 * m.at(x, y) + 0.25 * m.at(x + dx, y + dy))
                .collect();
            Map { w: m.w, h: m.h, v }
        };
        pass(&pass(self, 1, 0), 0, 1)
    }

    /// Halved (average of 2 × 2).
    fn half(&self) -> Map {
        let (w, h) = (self.w / 2, self.h / 2);
        let v = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = 2 * y * self.w + 2 * x;
                0.25 * (self.v[i] + self.v[i + 1] + self.v[i + self.w] + self.v[i + self.w + 1])
            })
            .collect();
        Map { w, h, v }
    }
}

/// A level of the pyramid: the softened picture and its gradients.
struct Level {
    img: Map,
    gx: Map,
    gy: Map,
}

fn level(img: Map) -> Level {
    let grad = |dx: i64, dy: i64| {
        let v = (0..img.h as i64)
            .flat_map(|y| (0..img.w as i64).map(move |x| (x, y)))
            .map(|(x, y)| 0.5 * (img.at(x + dx, y + dy) - img.at(x - dx, y - dy)))
            .collect();
        Map { w: img.w, h: img.h, v }
    };
    let (gx, gy) = (grad(1, 0), grad(0, 1));
    Level { img, gx, gy }
}

/// From the full size (first) to the coarsest level (last).
fn pyramid(base: Map) -> Vec<Level> {
    let mut levels = Vec::new();
    let mut img = base;
    loop {
        let soft = img.soften();
        let next = (soft.w.min(soft.h) / 2 >= COARSEST).then(|| soft.half());
        levels.push(level(soft));
        match next {
            Some(n) => img = n,
            None => return levels,
        }
    }
}

/// The flow of a `cw × ch` grid brought to `w × h` (its values scaled with the grid).
fn upsample(flow: &[[f32; 2]], cw: usize, ch: usize, w: usize, h: usize) -> Vec<[f32; 2]> {
    let coarse = Flow { width: cw, height: ch, data: flow.to_vec(), trust: 1.0, miss: Vec::new() };
    let (kx, ky) = (w as f32 / cw as f32, h as f32 / ch as f32);
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let f = coarse.at((x as f32 + 0.5) / kx - 0.5, (y as f32 + 0.5) / ky - 0.5);
            [f[0] * kx, f[1] * ky]
        })
        .collect()
}

/// One warping step: both pictures brought halfway along the current flow, then the change of
/// flow that best explains what still differs (linearized), by over-relaxation.
fn refine(a: &Level, b: &Level, flow: &mut [[f32; 2]], sweeps: usize) {
    let (w, h) = (a.img.w, a.img.h);
    let n = w * h;
    // The terms of the linearized data term, and the halfway picture for the edges.
    let (mut ix, mut iy, mut it, mut mid) = (vec![0.0f32; n], vec![0.0f32; n], vec![0.0f32; n], vec![0.0f32; n]);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let [u, v] = flow[i];
            let (xa, ya, xb, yb) = (x as f32 - 0.5 * u, y as f32 - 0.5 * v, x as f32 + 0.5 * u, y as f32 + 0.5 * v);
            let (va, vb) = (a.img.sample(xa, ya), b.img.sample(xb, yb));
            ix[i] = 0.5 * (a.gx.sample(xa, ya) + b.gx.sample(xb, yb));
            iy[i] = 0.5 * (a.gy.sample(xa, ya) + b.gy.sample(xb, yb));
            // Constant part of the residual: It + Ix (U − u) + Iy (V − v) = Ix U + Iy V + c.
            it[i] = vb - va - ix[i] * u - iy[i] * v;
            mid[i] = 0.5 * (va + vb);
        }
    }
    // Smoothness between a pixel and its right (r) and lower (d) neighbors.
    let pull = |p: f32, q: f32| {
        let d = (p - q) / EDGE;
        0.1 + 0.9 * (-d * d).exp()
    };
    let r: Vec<f32> = (0..n).map(|i| if i % w + 1 < w { pull(mid[i], mid[i + 1]) } else { 0.0 }).collect();
    let d: Vec<f32> = (0..n).map(|i| if i + w < n { pull(mid[i], mid[i + w]) } else { 0.0 }).collect();
    for _ in 0..sweeps {
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let (mut wsum, mut su, mut sv) = (0.0f32, 0.0f32, 0.0f32);
                let mut add = |k: f32, j: usize| {
                    wsum += k;
                    su += k * flow[j][0];
                    sv += k * flow[j][1];
                };
                if x > 0 {
                    add(r[i - 1], i - 1);
                }
                if x + 1 < w {
                    add(r[i], i + 1);
                }
                if y > 0 {
                    add(d[i - w], i - w);
                }
                if y + 1 < h {
                    add(d[i], i + w);
                }
                let [u, v] = flow[i];
                let (gx, gy, c) = (ix[i], iy[i], it[i]);
                let res = gx * u + gy * v + c;
                let phi = EPS / (res * res + EPS * EPS).sqrt();
                let lambda = ALPHA2 * wsum;
                let (a11, a12, a22) = (phi * gx * gx + lambda, phi * gx * gy, phi * gy * gy + lambda);
                let (b1, b2) = (ALPHA2 * su - phi * gx * c, ALPHA2 * sv - phi * gy * c);
                let det = a11 * a22 - a12 * a12;
                if det <= 1e-12 {
                    continue;
                }
                let nu = (b1 * a22 - a12 * b2) / det;
                let nv = (a11 * b2 - a12 * b1) / det;
                flow[i] = [u + OMEGA * (nu - u), v + OMEGA * (nv - v)];
            }
        }
    }
}

/// 5 × 5 median of each component (the edges extended): the median of the medians of its five
/// columns, a close and much cheaper stand-in for the median of the 25 values, which removes
/// isolated outliers and keeps the edges just as well.
fn median(flow: &[[f32; 2]], w: usize, h: usize) -> Vec<[f32; 2]> {
    let mut out = vec![[0.0f32; 2]; flow.len()];
    let mut cols = vec![[0.0f32; 2]; w];
    for y in 0..h {
        let rows = [-2i64, -1, 0, 1, 2].map(|d| (y as i64 + d).clamp(0, h as i64 - 1) as usize * w);
        for (x, c) in cols.iter_mut().enumerate() {
            for k in 0..2 {
                c[k] = median5(rows.map(|r| flow[r + x][k]));
            }
        }
        for x in 0..w {
            let at = [-2i64, -1, 0, 1, 2].map(|d| (x as i64 + d).clamp(0, w as i64 - 1) as usize);
            for k in 0..2 {
                out[y * w + x][k] = median5(at.map(|i| cols[i][k]));
            }
        }
    }
    out
}

/// Median of five values, by a sorting network (no branches).
fn median5(mut v: [f32; 5]) -> f32 {
    for (i, j) in [(0, 1), (3, 4), (2, 4), (2, 3), (1, 4), (0, 3), (0, 2), (1, 3), (1, 2)] {
        let (a, b) = (v[i], v[j]);
        (v[i], v[j]) = (a.min(b), a.max(b));
    }
    v[2]
}

/// How much of the difference between the pictures the flow explains: 1 when it removes three
/// quarters of it or more (the same shot, moved: usually more than 95 %), 0 when it removes half
/// of it or less (two shots that do not match: a little under half).
fn trust(a: &Level, b: &Level, flow: &[[f32; 2]]) -> f32 {
    let (w, h) = (a.img.w, a.img.h);
    let (mut before, mut after) = (0.0f64, 0.0f64);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let [u, v] = flow[i];
            before += (b.img.v[i] - a.img.v[i]).abs() as f64;
            let (xf, yf) = (x as f32, y as f32);
            after += (b.img.sample(xf + 0.5 * u, yf + 0.5 * v) - a.img.sample(xf - 0.5 * u, yf - 0.5 * v)).abs() as f64;
        }
    }
    if before <= 1e-4 * (w * h) as f64 {
        // Nearly the same picture: nothing to follow.
        return 0.0;
    }
    let gain = (1.0 - after / before) as f32;
    ((gain - 0.5) / 0.25).clamp(0.0, 1.0)
}

/// [`Flow::miss`]: the difference left once both pictures are moved, softened, then ramped.
fn miss(a: &Level, b: &Level, flow: &[[f32; 2]]) -> Vec<f32> {
    let (w, h) = (a.img.w, a.img.h);
    let v = (0..w * h)
        .map(|i| {
            let [u, v] = flow[i];
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            (b.img.sample(x + 0.5 * u, y + 0.5 * v) - a.img.sample(x - 0.5 * u, y - 0.5 * v)).abs()
        })
        .collect();
    let soft = (0..MISS_SOFTEN).fold(Map { w, h, v }, |m, _| m.soften());
    soft.v.iter().map(|d| ((d - MISS_LOW) / (MISS_HIGH - MISS_LOW)).clamp(0.0, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgba;

    /// A textured picture (sum of waves), its content moved by `d`.
    fn waves(w: u32, h: u32, d: [f32; 2]) -> Frame {
        Frame::from_fn(w, h, |x, y| {
            let (x, y) = (x as f32 + 0.5 - d[0], y as f32 + 0.5 - d[1]);
            // Broad shapes and finer detail, as in a real picture.
            let v = 0.5
                + 0.12 * (0.05 * x + 0.03 * y).sin()
                + 0.1 * (0.031 * x - 0.07 * y + 1.0).sin()
                + 0.08 * (0.13 * x + 0.09 * y + 2.0).sin()
                + 0.06 * (0.31 * x - 0.17 * y + 3.0).sin()
                + 0.04 * (0.57 * x + 0.29 * y).sin();
            Rgba::rgb(v, v, v)
        })
    }

    /// Mean error of the flow against `d`, away from the edges.
    fn error(f: &Flow, d: [f32; 2], margin: usize) -> f32 {
        let mut sum = 0.0;
        let mut n = 0;
        for y in margin..f.height - margin {
            for x in margin..f.width - margin {
                let g = f.data[y * f.width + x];
                sum += (g[0] - d[0]).hypot(g[1] - d[1]);
                n += 1;
            }
        }
        sum / n as f32
    }

    #[test]
    fn a_small_motion_is_found_to_a_fraction_of_a_pixel() {
        let d = [2.5, -1.5];
        let f = Flow::between(&waves(160, 90, [0.0, 0.0]), &waves(160, 90, d));
        let e = error(&f, d, 8);
        assert!(e < 0.15, "mean error {e}");
        assert!(f.trust > 0.99, "trust {}", f.trust);
        // A motion explains everything: nothing is left over.
        let left = f.miss.iter().sum::<f32>() / f.miss.len() as f32;
        assert!(left < 0.01, "miss {left}");
    }

    #[test]
    fn a_large_motion_is_found_coarse_to_fine() {
        let d = [11.0, 5.0];
        let f = Flow::between(&waves(240, 136, [0.0, 0.0]), &waves(240, 136, d));
        let e = error(&f, d, 20);
        assert!(e < 0.3, "mean error {e}");
    }

    #[test]
    fn a_moving_object_does_not_drag_the_background() {
        // A bright textured square moves by (6, 3) over a still background.
        let d = [6.0, 3.0];
        let picture = |shift: [f32; 2]| {
            let back = waves(200, 120, [0.0, 0.0]);
            Frame::from_fn(200, 120, |x, y| {
                let (u, v) = (x as f32 + 0.5 - shift[0], y as f32 + 0.5 - shift[1]);
                if (70.0..120.0).contains(&u) && (35.0..80.0).contains(&v) {
                    let k = 0.8 + 0.15 * (0.5 * u).sin() * (0.45 * v).cos();
                    Rgba::rgb(k, k, k)
                } else {
                    back.get(x, y)
                }
            })
        };
        let f = Flow::between(&picture([0.0, 0.0]), &picture(d));
        let at = |x: usize, y: usize| f.data[y * f.width + x];
        // Inside the square, its motion.
        let c = at(98, 60);
        assert!((c[0] - d[0]).hypot(c[1] - d[1]) < 0.5, "square {c:?}");
        // Well around it, the background stays.
        for (x, y) in [(40, 60), (160, 60), (98, 15), (98, 105), (30, 20), (175, 100)] {
            let g = at(x, y);
            assert!(g[0].hypot(g[1]) < 0.5, "background at {x}, {y}: {g:?}");
        }
    }

    #[test]
    fn what_no_motion_explains_is_marked() {
        // The shot moves by (4, 2) and a bright disk appears in it (a hand comes into view).
        let d = [4.0, 2.0];
        let a = waves(200, 120, [0.0, 0.0]);
        let moved = waves(200, 120, d);
        let b = Frame::from_fn(200, 120, |x, y| {
            let r = (x as f32 + 0.5 - 140.0).hypot(y as f32 + 0.5 - 50.0);
            if r < 14.0 { Rgba::rgb(0.95, 0.9, 0.85) } else { moved.get(x, y) }
        });
        let f = Flow::between(&a, &b);
        let miss = |x: f32, y: f32| f.miss_at(x - 0.5, y - 0.5);
        assert!(miss(140.0, 50.0) > 0.9, "on the disk {}", miss(140.0, 50.0));
        for (x, y) in [(40.0, 60.0), (100.0, 100.0), (60.0, 20.0), (180.0, 105.0)] {
            assert!(miss(x, y) < 0.05, "({x}, {y}): {}", miss(x, y));
        }
        assert!(f.trust > 0.9, "the rest still moves: trust {}", f.trust);
        // The GPU table: the flow, then the miss.
        let t = f.table();
        assert_eq!(t.len(), 3 * f.width * f.height);
        assert_eq!(t[2 * f.width * f.height + 7], f.miss[7]);
    }

    #[test]
    fn two_different_shots_are_not_trusted() {
        let a = waves(160, 90, [0.0, 0.0]);
        let b = Frame::from_fn(160, 90, |x, y| {
            let v = 0.5 + 0.3 * ((x as f32 * 0.9).sin() * (y as f32 * 0.7).cos());
            Rgba::rgb(v, 0.5 * v, 0.2)
        });
        let f = Flow::between(&a, &b);
        assert!(f.trust < 0.5, "trust {}", f.trust);
        // The same picture: nothing to follow either.
        assert_eq!(Flow::between(&a, &a).trust, 0.0);
    }

    #[test]
    fn the_median_network_sorts() {
        // A sorting network that sorts every input of 0s and 1s sorts everything (0-1 principle):
        // the middle value is then the median.
        for bits in 0u32..32 {
            let v: [f32; 5] = std::array::from_fn(|i| ((bits >> i) & 1) as f32);
            let ones = bits.count_ones();
            assert_eq!(median5(v), if ones >= 3 { 1.0 } else { 0.0 }, "{v:?}");
        }
        assert_eq!(median5([4.0, -1.0, 9.0, 2.5, 3.0]), 3.0);
    }

    #[test]
    fn the_grid_is_reduced_only_when_larger() {
        assert_eq!(flow_size(1920, 1080), (320, 180));
        assert_eq!(flow_size(1080, 1920), (180, 320));
        assert_eq!(flow_size(200, 100), (200, 100));
    }
}
