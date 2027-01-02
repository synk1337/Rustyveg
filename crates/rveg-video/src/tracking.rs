//! Motion of the camera from frame to frame, for stabilization ([`crate::stabilize`]). What follows
//! an object is in [`crate::pinpoint`].
//!
//! - corners (Shi-Tomasi) are chosen over the whole frame;
//! - each one is found again in the next frame by pyramidal Lucas-Kanade, then verified by going
//!   back: a point that does not return to its place is discarded;
//! - the overall motion (position, size and rotation) is estimated by RANSAC, then refined by least
//!   squares on the points that agree;
//! - the frame-to-frame motions are chained.
//!
//! It reads the luminance of the source reduced to [`WORK`] pixels on a side. A frame costs a few
//! milliseconds on top of its decoding.

use crate::Frame;

/// Maximum side of the analyzed frame.
pub const WORK: u32 = 960;
/// Half-width of the Lucas-Kanade window (15 × 15 pixels).
const HALF: i32 = 7;
/// Pyramid levels above the frame (each half the size of the previous).
const LEVELS: usize = 3;
/// Maximum number of tracked points.
const MAX_POINTS: usize = 160;
/// Maximum deviation (pixels) of a point from the overall motion.
const INLIER: f32 = 1.5;
/// Maximum deviation (pixels) of a round trip.
const ROUND_TRIP: f32 = 1.0;
/// Below this number of agreeing points, the motion is not measured.
const MIN_INLIERS: usize = 5;

// ---------------------------------------------------------------------------------------------
// Motion

pub use rveg_core::window::Motion;

/// The same motion expressed in pixels of a `w` × `h` frame (center of pixel `i` at `i`).
#[cfg(test)]
fn window_to_pixels(m: Motion, w: usize, h: usize) -> Motion {
    let (c, k) = (center(w, h), h as f32);
    let linear = Motion { x: 0.0, y: 0.0, ..m };
    let r = linear.apply(c);
    Motion { x: m.x * k + c[0] - r[0], y: m.y * k + c[1] - r[1], ..m }
}

/// Motion in pixels → windows' frame of reference.
fn pixels_to_window(m: Motion, w: usize, h: usize) -> Motion {
    let (c, k) = (center(w, h), h as f32);
    let p = m.apply(c);
    Motion { x: (p[0] - c[0]) / k, y: (p[1] - c[1]) / k, ..m }
}

/// Center of the frame in pixel coordinates.
fn center(w: usize, h: usize) -> [f32; 2] {
    [w as f32 * 0.5 - 0.5, h as f32 * 0.5 - 0.5]
}

// ---------------------------------------------------------------------------------------------
// Frames

/// Grayscale (luminance) frame.
#[derive(Clone, Debug)]
pub struct Gray {
    pub width: usize,
    pub height: usize,
    pub data: Vec<f32>,
}

impl Gray {
    pub fn from_frame(f: &Frame) -> Gray {
        let (w, h) = f.size();
        Gray { width: w as usize, height: h as usize, data: f.pixels().iter().map(|p| p.luma()).collect() }
    }

    /// Halved (average of 2 × 2).
    pub(crate) fn half(&self) -> Gray {
        let (w, h) = (self.width / 2, self.height / 2);
        let mut data = Vec::with_capacity(w * h);
        for y in 0..h {
            let row = 2 * y * self.width;
            for x in 0..w {
                let i = row + 2 * x;
                data.push(0.25 * (self.data[i] + self.data[i + 1] + self.data[i + self.width] + self.data[i + self.width + 1]));
            }
        }
        Gray { width: w, height: h, data }
    }

    /// The same, smoothed on the way: an average over 4 × 4, those in the middle counting three times.
    pub(crate) fn smoothly_halved(&self) -> Gray {
        let (w, h) = (self.width / 2, self.height / 2);
        let mut rows = vec![0.0f32; w * self.height];
        for (from, to) in self.data.chunks_exact(self.width).zip(rows.chunks_exact_mut(w)) {
            for (x, v) in to.iter_mut().enumerate() {
                let (a, b) = ((2 * x).max(1) - 1, (2 * x + 2).min(self.width - 1));
                *v = 0.125 * (from[a] + from[b]) + 0.375 * (from[2 * x] + from[2 * x + 1]);
            }
        }
        let mut data = vec![0.0f32; w * h];
        for (y, to) in data.chunks_exact_mut(w).enumerate() {
            let row = |j: usize| &rows[j * w..(j + 1) * w];
            let (a, b, c, d) = (row((2 * y).max(1) - 1), row(2 * y), row(2 * y + 1), row((2 * y + 2).min(self.height - 1)));
            for (x, v) in to.iter_mut().enumerate() {
                *v = 0.125 * (a[x] + d[x]) + 0.375 * (b[x] + c[x]);
            }
        }
        Gray { width: w, height: h, data }
    }

    pub(crate) fn at(&self, x: i32, y: i32) -> f32 {
        let x = x.clamp(0, self.width as i32 - 1) as usize;
        let y = y.clamp(0, self.height as i32 - 1) as usize;
        self.data[y * self.width + x]
    }
}

/// Interpolated value (bilinear, extended edges) of a `w` × `h` map.
pub(crate) fn sample(map: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let top = map[y0 * w + x0] * (1.0 - fx) + map[y0 * w + x1] * fx;
    let bottom = map[y1 * w + x0] * (1.0 - fx) + map[y1 * w + x1] * fx;
    top * (1.0 - fy) + bottom * fy
}

/// A pyramid level and its derivatives (Scharr).
pub(crate) struct Level {
    pub(crate) img: Gray,
    gx: Vec<f32>,
    gy: Vec<f32>,
}

impl Level {
    fn new(img: Gray) -> Level {
        let (w, h) = (img.width, img.height);
        let mut gx = vec![0.0; w * h];
        let mut gy = vec![0.0; w * h];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let p = |dx: i32, dy: i32| img.at(x + dx, y + dy);
                let i = y as usize * w + x as usize;
                gx[i] = (3.0 * (p(1, -1) - p(-1, -1)) + 10.0 * (p(1, 0) - p(-1, 0)) + 3.0 * (p(1, 1) - p(-1, 1))) / 32.0;
                gy[i] = (3.0 * (p(-1, 1) - p(-1, -1)) + 10.0 * (p(0, 1) - p(0, -1)) + 3.0 * (p(1, 1) - p(1, -1))) / 32.0;
            }
        }
        Level { img, gx, gy }
    }
}

/// Pyramid of a frame: the frame, then successive halvings.
pub struct Pyramid {
    pub(crate) levels: Vec<Level>,
}

impl Pyramid {
    pub fn new(base: Gray) -> Pyramid {
        let mut levels = Vec::new();
        let mut img = base;
        loop {
            let next = (levels.len() < LEVELS && img.width.min(img.height) >= 64).then(|| img.half());
            levels.push(Level::new(img));
            match next {
                Some(n) => img = n,
                None => break,
            }
        }
        Pyramid { levels }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.levels[0].img.width, self.levels[0].img.height)
    }
}

// ---------------------------------------------------------------------------------------------
// Points

/// Shi-Tomasi corners of rectangle `bbox` (x0, y0, x1, y1 inclusive) where `inside` is true,
/// strongest first, at least `spacing` pixels apart. `least`: how strong, of the strongest one.
pub(crate) fn corners(lv: &Level, bbox: [i32; 4], inside: &dyn Fn(f32, f32) -> bool, max: usize, spacing: f32, least: f32) -> Vec<[f32; 2]> {
    let (w, h) = (lv.img.width as i32, lv.img.height as i32);
    const R: i32 = 2;
    let m = HALF + 2;
    let (x0, y0, x1, y1) = (m.max(bbox[0]), m.max(bbox[1]), (w - 1 - m).min(bbox[2]), (h - 1 - m).min(bbox[3]));
    if x1 - x0 < 4 || y1 - y0 < 4 {
        return Vec::new();
    }
    // Structure tensor summed over 5 × 5, by separable sums.
    let (bw, bh) = ((x1 - x0 + 1 + 2 * R) as usize, (y1 - y0 + 1 + 2 * R) as usize);
    let mut prod = vec![[0.0f32; 3]; bw * bh];
    for j in 0..bh {
        for i in 0..bw {
            let (x, y) = (x0 - R + i as i32, y0 - R + j as i32);
            let k = y as usize * w as usize + x as usize;
            let (a, b) = (lv.gx[k], lv.gy[k]);
            prod[j * bw + i] = [a * a, a * b, b * b];
        }
    }
    let n = (2 * R + 1) as usize;
    let mut rows = vec![[0.0f32; 3]; (bw - n + 1) * bh];
    let rw = bw - n + 1;
    for j in 0..bh {
        for i in 0..rw {
            let mut s = [0.0f32; 3];
            for d in 0..n {
                let p = prod[j * bw + i + d];
                (s[0], s[1], s[2]) = (s[0] + p[0], s[1] + p[1], s[2] + p[2]);
            }
            rows[j * rw + i] = s;
        }
    }
    let rh = bh - n + 1;
    let mut score = vec![0.0f32; rw * rh];
    let mut best = 0.0f32;
    for j in 0..rh {
        for i in 0..rw {
            let mut s = [0.0f32; 3];
            for d in 0..n {
                let p = rows[(j + d) * rw + i];
                (s[0], s[1], s[2]) = (s[0] + p[0], s[1] + p[1], s[2] + p[2]);
            }
            let (x, y) = ((x0 + i as i32) as f32, (y0 + j as i32) as f32);
            if !inside(x, y) {
                continue;
            }
            // Smallest eigenvalue.
            let l = 0.5 * (s[0] + s[2]) - (0.25 * (s[0] - s[2]).powi(2) + s[1] * s[1]).sqrt();
            score[j * rw + i] = l;
            best = best.max(l);
        }
    }
    let threshold = (best * least).max(2e-5);
    let mut cand = Vec::new();
    for j in 1..rh.saturating_sub(1) {
        for i in 1..rw - 1 {
            let v = score[j * rw + i];
            if v < threshold {
                continue;
            }
            let local_max = [(-1i32, -1i32), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]
                .iter()
                .all(|(dx, dy)| score[(j as i32 + dy) as usize * rw + (i as i32 + dx) as usize] <= v);
            if local_max {
                cand.push((v, [(x0 + i as i32) as f32, (y0 + j as i32) as f32]));
            }
        }
    }
    cand.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Spacing: a grid of cells of `spacing` pixels.
    let cell = spacing.max(1.0);
    let (gw, gh) = (((x1 - x0) as f32 / cell) as usize + 1, ((y1 - y0) as f32 / cell) as usize + 1);
    let mut grid: Vec<Vec<[f32; 2]>> = vec![Vec::new(); gw * gh];
    let mut out = Vec::new();
    for (_, p) in cand {
        let (cx, cy) = (((p[0] - x0 as f32) / cell) as usize, ((p[1] - y0 as f32) / cell) as usize);
        let near = (cy.saturating_sub(1)..=(cy + 1).min(gh - 1)).any(|yy| {
            (cx.saturating_sub(1)..=(cx + 1).min(gw - 1)).any(|xx| grid[yy * gw + xx].iter().any(|q| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) < spacing * spacing))
        });
        if near {
            continue;
        }
        grid[cy * gw + cx].push(p);
        out.push(p);
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Position in the next frame of point `p` of the previous frame (pyramidal Lucas-Kanade),
/// starting from the assumed displacement `guess`.
pub(crate) fn lucas_kanade(prev: &Pyramid, next: &Pyramid, p: [f32; 2], guess: [f32; 2]) -> Option<[f32; 2]> {
    let top = prev.levels.len().min(next.levels.len()) - 1;
    let side = (2 * HALF + 1) as usize;
    let mut tpl = vec![[0.0f32; 3]; side * side];
    let mut g = [guess[0] / (1 << top) as f32, guess[1] / (1 << top) as f32];
    let mut d = [0.0f32; 2];
    for l in (0..=top).rev() {
        let k = (1 << l) as f32;
        let (a, b) = (&prev.levels[l], &next.levels[l]);
        let (w, h) = (a.img.width, a.img.height);
        let c = [(p[0] + 0.5) / k - 0.5, (p[1] + 0.5) / k - 0.5];
        let (mut gxx, mut gxy, mut gyy) = (0.0f32, 0.0f32, 0.0f32);
        for (n, t) in tpl.iter_mut().enumerate() {
            let (dx, dy) = ((n % side) as i32 - HALF, (n / side) as i32 - HALF);
            let (x, y) = (c[0] + dx as f32, c[1] + dy as f32);
            let (ix, iy) = (sample(&a.gx, w, h, x, y), sample(&a.gy, w, h, x, y));
            *t = [sample(&a.img.data, w, h, x, y), ix, iy];
            gxx += ix * ix;
            gxy += ix * iy;
            gyy += iy * iy;
        }
        let det = gxx * gyy - gxy * gxy;
        if det < 1e-10 {
            return None;
        }
        let (bw, bh) = (b.img.width, b.img.height);
        let mut v = [0.0f32; 2];
        for _ in 0..24 {
            let (mut ex, mut ey) = (0.0f32, 0.0f32);
            for (n, t) in tpl.iter().enumerate() {
                let (dx, dy) = ((n % side) as i32 - HALF, (n / side) as i32 - HALF);
                let j = sample(&b.img.data, bw, bh, c[0] + dx as f32 + g[0] + v[0], c[1] + dy as f32 + g[1] + v[1]);
                let e = t[0] - j;
                ex += e * t[1];
                ey += e * t[2];
            }
            let eta = [(gyy * ex - gxy * ey) / det, (gxx * ey - gxy * ex) / det];
            v = [v[0] + eta[0], v[1] + eta[1]];
            if eta[0] * eta[0] + eta[1] * eta[1] < 1e-4 {
                break;
            }
            if v[0].abs() > 4.0 * HALF as f32 || v[1].abs() > 4.0 * HALF as f32 {
                return None;
            }
        }
        if l > 0 {
            g = [2.0 * (g[0] + v[0]), 2.0 * (g[1] + v[1])];
        } else {
            d = [g[0] + v[0], g[1] + v[1]];
        }
    }
    let (w, h) = prev.size();
    let q = [p[0] + d[0], p[1] + d[1]];
    let ok = q[0].is_finite() && q[1].is_finite() && q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= (w - 1) as f32 && q[1] <= (h - 1) as f32;
    ok.then_some(q)
}

// ---------------------------------------------------------------------------------------------
// Overall motion

type Pair = ([f32; 2], [f32; 2]);

/// Least-squares similarity that maps the first points of the pairs onto the second ones.
fn fit(pairs: &[Pair]) -> Option<Motion> {
    if pairs.is_empty() {
        return None;
    }
    let n = pairs.len() as f32;
    let (mut pc, mut qc) = ([0.0f32; 2], [0.0f32; 2]);
    for (p, q) in pairs {
        pc = [pc[0] + p[0] / n, pc[1] + p[1] / n];
        qc = [qc[0] + q[0] / n, qc[1] + q[1] / n];
    }
    let (mut dot, mut cross, mut norm) = (0.0f32, 0.0f32, 0.0f32);
    for (p, q) in pairs {
        let (a, b) = ([p[0] - pc[0], p[1] - pc[1]], [q[0] - qc[0], q[1] - qc[1]]);
        dot += a[0] * b[0] + a[1] * b[1];
        cross += a[0] * b[1] - a[1] * b[0];
        norm += a[0] * a[0] + a[1] * a[1];
    }
    let (scale, angle) = if norm < 1e-6 { (1.0, 0.0) } else { (dot.hypot(cross) / norm, cross.atan2(dot)) };
    let m = Motion { x: 0.0, y: 0.0, scale, angle: angle.to_degrees() };
    let r = m.apply(pc);
    Some(Motion { x: qc[0] - r[0], y: qc[1] - r[1], ..m })
}

fn residual(m: &Motion, (p, q): &Pair) -> f32 {
    let r = m.apply(*p);
    (r[0] - q[0]).hypot(r[1] - q[1])
}

/// Robust overall motion (RANSAC then least squares) and the number of points that agree
/// with it.
fn robust_fit(pairs: &[Pair]) -> Option<(Motion, usize)> {
    let n = pairs.len();
    if n < 2 {
        return None;
    }
    let inliers = |m: &Motion| pairs.iter().filter(|pq| residual(m, pq) < INLIER).count();
    // Deterministic draws (xorshift): the same pictures give the same result.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ n as u64;
    let mut rand = |k: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % k as u64) as usize
    };
    let mut best: Option<(Motion, usize)> = None;
    for _ in 0..120 {
        let (i, j) = (rand(n), rand(n));
        let (a, b) = (pairs[i].0, pairs[j].0);
        if i == j || (a[0] - b[0]).hypot(a[1] - b[1]) < 4.0 {
            continue;
        }
        let Some(m) = fit(&[pairs[i], pairs[j]]) else { continue };
        let k = inliers(&m);
        if best.is_none_or(|(_, b)| k > b) {
            best = Some((m, k));
        }
    }
    let (mut m, _) = best?;
    for _ in 0..3 {
        let kept: Vec<Pair> = pairs.iter().copied().filter(|pq| residual(&m, pq) < INLIER).collect();
        m = fit(&kept)?;
    }
    Some((m, inliers(&m)))
}

// ---------------------------------------------------------------------------------------------
// From frame to frame

/// Share of the frame, from its center, where points are chosen: all of it but its very edges.
const INSIDE: f32 = 0.47;

/// Motion from one frame to the next (pixels); `predict`: the expected motion (that of the previous
/// frame).
fn step(prev: &Pyramid, next: &Pyramid, predict: Motion) -> Option<Motion> {
    let (w, h) = prev.size();
    if next.size() != (w, h) {
        return None;
    }
    let c = center(w, h);
    let inside = |x: f32, y: f32| (x - c[0]).abs() <= INSIDE * w as f32 && (y - c[1]).abs() <= INSIDE * h as f32;
    let spacing = ((w * h) as f32 / (MAX_POINTS as f32 * 2.0)).sqrt().clamp(4.0, 24.0);
    /// Of the best detail, what the faintest one is worth.
    const STRONG: f32 = 0.03;
    let points = corners(&prev.levels[0], [0, 0, w as i32, h as i32], &inside, MAX_POINTS, spacing, STRONG);
    if points.len() < MIN_INLIERS {
        return None;
    }
    let follow = |p: [f32; 2]| -> Option<Pair> {
        let e = predict.apply(p);
        let q = lucas_kanade(prev, next, p, [e[0] - p[0], e[1] - p[1]])?;
        let back = lucas_kanade(next, prev, q, [p[0] - q[0], p[1] - q[1]])?;
        ((back[0] - p[0]).hypot(back[1] - p[1]) < ROUND_TRIP).then_some((p, q))
    };
    // The points are tracked in parallel.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
    let chunk = points.len().div_ceil(threads);
    let pairs: Vec<Pair> = std::thread::scope(|s| {
        let jobs: Vec<_> = points.chunks(chunk).map(|c| s.spawn(move || c.iter().filter_map(|p| follow(*p)).collect::<Vec<_>>())).collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    });
    let (m, inliers) = robust_fit(&pairs)?;
    // A huge jump in size or rotation from one frame to the next is an error.
    let sane = (0.8..1.25).contains(&m.scale) && m.angle.abs() < 15.0;
    (sane && inliers >= MIN_INLIERS.max(pairs.len() / 4)).then_some(m)
}

/// How the whole picture moves from `a` to `b`, in pixels; `guess`: the expected motion.
pub(crate) fn between(a: &Pyramid, b: &Pyramid, guess: Motion) -> Option<Motion> {
    step(a, b, guess)
}

/// How a part of a picture moves to the next one, by the details of it that go together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shift {
    /// In heights of the picture, from its center.
    pub motion: Motion,
    /// How many details go this way, of those that were found again.
    pub agree: usize,
    pub of: usize,
    /// Their middle in the first picture, and how far from it they are.
    pub middle: [f32; 2],
    pub spread: f32,
}

impl Shift {
    /// The part of the details that go this way.
    pub fn share(&self) -> f32 {
        self.agree as f32 / self.of.max(1) as f32
    }
}

/// The motion from `a` to `b` of what is `inside` in `a` and `then` in `b`, near `guess`. `around`: the left,
/// top, right and bottom of where to look. Places are in heights of the picture, from its center.
pub fn motion_of(a: &Pyramid, b: &Pyramid, around: [f32; 4], inside: &dyn Fn(f32, f32) -> bool, then: &dyn Fn(f32, f32) -> bool, guess: Motion) -> Option<Shift> {
    /// Of the best detail, what the faintest one is worth: once the best ones are hidden, others would
    /// take their place.
    const FAINTEST: f32 = 0.002;
    let (w, h) = a.size();
    if b.size() != (w, h) {
        return None;
    }
    let (c, k) = (center(w, h), h as f32);
    let (pixel, place) = (|p: [f32; 2]| [p[0] * k + c[0], p[1] * k + c[1]], |p: [f32; 2]| [(p[0] - c[0]) / k, (p[1] - c[1]) / k]);
    let ([x0, y0], [x1, y1]) = (pixel([around[0], around[1]]), pixel([around[2], around[3]]));
    let spacing = (((x1 - x0) * (y1 - y0)).max(1.0) / (MAX_POINTS as f32 * 2.0)).sqrt().clamp(3.0, 24.0);
    let here = |x: f32, y: f32| { let [u, v] = place([x, y]); inside(u, v) };
    let points = corners(&a.levels[0], [x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32], &here, MAX_POINTS, spacing, FAINTEST);
    let pairs: Vec<Pair> = points.iter().filter_map(|p| {
        let near = pixel(guess.apply(place(*p)));
        let q = lucas_kanade(a, b, *p, [near[0] - p[0], near[1] - p[1]])?;
        let back = lucas_kanade(b, a, q, [p[0] - q[0], p[1] - q[1]])?;
        let [u, v] = place(q);
        ((back[0] - p[0]).hypot(back[1] - p[1]) < ROUND_TRIP && then(u, v)).then_some((*p, q))
    }).collect();
    let (m, agree) = robust_fit(&pairs)?;
    if agree < MIN_INLIERS || !(0.7..1.4).contains(&m.scale) || m.angle.abs() > 30.0 {
        return None;
    }
    let kept: Vec<[f32; 2]> = pairs.iter().filter(|pq| residual(&m, pq) < INLIER).map(|pq| pq.0).collect();
    let n = kept.len().max(1) as f32;
    let middle = [0, 1].map(|i| kept.iter().map(|p| p[i]).sum::<f32>() / n);
    let spread = (kept.iter().map(|p| (p[0] - middle[0]).powi(2) + (p[1] - middle[1]).powi(2)).sum::<f32>() / n).sqrt();
    Some(Shift { motion: pixels_to_window(m, w, h), agree, of: pairs.len(), middle: place(middle), spread: spread / k })
}

/// Measures the camera's motion frame after frame, for stabilization ([`crate::stabilize`]): the
/// overall motion of the whole frame between consecutive frames (what moves on its own is left
/// out), chained from the first frame.
#[derive(Default)]
pub struct CameraTracker {
    prev: Option<Pyramid>,
    camera: Motion,
    /// Motion in pixels of the last frame (prediction for the next).
    velocity: Motion,
    /// Frames whose motion could not be measured (a cut, a flash, a blank frame): counted as
    /// still.
    pub lost: usize,
}

impl CameraTracker {
    pub fn new() -> CameraTracker {
        CameraTracker::default()
    }

    /// Next frame, in order: the motion of the scene since the first frame.
    pub fn push(&mut self, image: Gray) -> Motion {
        let pyramid = Pyramid::new(image);
        if let Some(prev) = &self.prev {
            let (w, h) = prev.size();
            match step(prev, &pyramid, self.velocity) {
                Some(m) => {
                    self.velocity = m;
                    self.camera = self.camera.then(&pixels_to_window(m, w, h));
                }
                None => {
                    self.velocity = Motion::IDENTITY;
                    self.lost += 1;
                }
            }
        }
        self.prev = Some(pyramid);
        self.camera
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgba;
    use rveg_core::window::{Window, WindowKind, WindowShape};
    use rveg_core::{Envelope, Time};

    const W: usize = 480;
    const H: usize = 270;

    /// Smooth texture, rich in corners.
    fn texture(x: f32, y: f32) -> f32 {
        0.5 + 0.18 * (0.11 * x + 0.3).sin() * (0.13 * y).sin()
            + 0.12 * (0.037 * x + 0.05 * y).sin() * (0.07 * y - 0.021 * x).cos()
            + 0.1 * (0.23 * x).sin() * (0.19 * y + 1.0).cos()
            + 0.06 * (0.31 * x - 0.17 * y + 2.0).sin()
    }

    /// Scene image carried by the motion `m` (in pixels).
    fn image(m: &Motion) -> Gray {
        let inv = m.inverse();
        let mut data = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let p = inv.apply([x as f32, y as f32]);
                data.push(texture(p[0], p[1]));
            }
        }
        Gray { width: W, height: H, data }
    }

    fn ellipse() -> Window {
        Window { shape: Envelope::constant(WindowShape { x: 0.1, y: -0.05, width: 0.6, height: 0.5, angle: 20.0, soft: 0.1, ..WindowShape::default() }), ..Window::new(WindowKind::Ellipse) }
    }

    fn about_center(dx: f32, dy: f32, scale: f32, angle: f32) -> Motion {
        let c = center(W, H);
        let to = Motion { x: -c[0], y: -c[1], ..Motion::IDENTITY };
        let back = Motion { x: c[0], y: c[1], ..Motion::IDENTITY };
        to.then(&Motion { x: dx, y: dy, scale, angle }).then(&back)
    }

    fn worst_gap(a: &Motion, b: &Motion, points: &[[f32; 2]]) -> f32 {
        points.iter().map(|p| residual(a, &(*p, b.apply(*p)))).fold(0.0, f32::max)
    }

    #[test]
    fn the_camera_is_measured_on_the_whole_frame() {
        let mut camera = CameraTracker::new();
        let mut truth = Motion::IDENTITY;
        let mut found = camera.push(image(&truth));
        assert_eq!(found, Motion::IDENTITY);
        for k in 0..12 {
            let k = k as f32;
            truth = truth.then(&about_center(3.0 * (k * 1.3).sin(), 2.0 * (k * 0.7).cos(), 1.0 + 0.004 * (k * 0.9).sin(), 0.4 * k.sin()));
            found = camera.push(image(&truth));
        }
        let points = [[100.0, 80.0], [380.0, 200.0], [240.0, 135.0], [60.0, 220.0]];
        let gap = worst_gap(&window_to_pixels(found, W, H), &truth, &points);
        assert!(gap < 0.6, "{gap} px");
        assert_eq!(camera.lost, 0);
    }

    #[test]
    fn motion_algebra_is_consistent() {
        let a = Motion { x: 0.1, y: -0.2, scale: 1.3, angle: 25.0 };
        let b = Motion { x: -0.05, y: 0.3, scale: 0.8, angle: -40.0 };
        let p = [0.4, -0.7];
        let both = a.then(&b).apply(p);
        let step = b.apply(a.apply(p));
        assert!((both[0] - step[0]).abs() < 1e-5 && (both[1] - step[1]).abs() < 1e-5);
        let back = a.inverse().apply(a.apply(p));
        assert!((back[0] - p[0]).abs() < 1e-5 && (back[1] - p[1]).abs() < 1e-5);
        // A carried window: its center follows the point, its size and angle follow.
        let s = WindowShape { x: 0.4, y: -0.7, width: 0.2, height: 0.3, angle: 10.0, soft: 0.1, ..WindowShape::default() };
        let t = a.shape(&s);
        assert!((t.x - a.apply(p)[0]).abs() < 1e-6 && (t.width - 0.26).abs() < 1e-6 && (t.angle - 35.0).abs() < 1e-6 && (t.soft - 0.13).abs() < 1e-6);
        // Pixels ↔ windows' frame of reference.
        let px = window_to_pixels(a, W, H);
        let q = [0.2, 0.1];
        let (c, k) = (center(W, H), H as f32);
        let via_px = px.apply([c[0] + q[0] * k, c[1] + q[1] * k]);
        let direct = a.apply(q);
        assert!((via_px[0] - (c[0] + direct[0] * k)).abs() < 1e-3 && (via_px[1] - (c[1] + direct[1] * k)).abs() < 1e-3);
        let round = pixels_to_window(px, W, H);
        assert!((round.x - a.x).abs() < 1e-5 && (round.y - a.y).abs() < 1e-5);
    }

    #[test]
    fn a_picture_that_changes_completely_counts_as_still() {
        let mut camera = CameraTracker::new();
        let moved = image(&about_center(2.0, 1.0, 1.0, 0.0));
        camera.push(image(&Motion::IDENTITY));
        let before = camera.push(moved);
        assert!((before.x - 2.0 / H as f32).abs() < 1e-3 && camera.lost == 0, "{before:?}");
        // A flat picture: no point to find. Then another scene.
        assert_eq!(camera.push(Gray { width: W, height: H, data: vec![0.4; W * H] }), before);
        assert_eq!(camera.push(image(&Motion::IDENTITY)), before);
        let other = Gray { width: W, height: H, data: (0..W * H).map(|i| texture((i % W) as f32 * 1.7 + 300.0, (i / W) as f32 * 0.6 - 80.0)).collect() };
        assert_eq!(camera.push(other), before);
        assert_eq!(camera.lost, 3);
    }

    #[test]
    fn a_tracked_window_is_drawn_where_its_track_puts_it_and_kept_in_the_file() {
        let mut w = ellipse();
        let m = Motion { x: 0.2, y: 0.0, scale: 1.5, angle: 10.0 };
        w.track = Some(Envelope::constant(Motion::IDENTITY).key(Time::from_seconds(1.0), m, rveg_core::Curve::Linear));
        let s = w.shape_at(Time::from_seconds(1.0));
        assert_eq!(s, m.shape(&w.shape.value_at(Time::ZERO)));
        // Halfway, the motion is interpolated.
        assert!((w.shape_at(Time::from_seconds(0.5)).width - 0.6 * 1.25).abs() < 1e-5);
        // The motion is written as four numbers.
        let json = serde_json::to_string(&w).unwrap();
        assert!(json.contains("\"value\":[0.2,0.0,1.5,10.0]"), "{json}");
        let back: Window = serde_json::from_str(&json).unwrap();
        assert_eq!(back, w);
        // A window without tracking is written as before.
        assert!(!serde_json::to_string(&ellipse()).unwrap().contains("track"));
        // The mask follows the window: at the moved center, the layer acts fully.
        let layer = crate::secondary::Layer { windows: vec![w.clone()], correction: crate::color::Grade { saturation: Envelope::constant(0.0), ..Default::default() }, ..Default::default() };
        let g = crate::color::Grade { layers: vec![layer.clone()], ..Default::default() };
        let mut f = Frame::filled(160, 90, Rgba::rgb(0.8, 0.2, 0.1));
        crate::color::GradeOp::new(&g, Time::from_seconds(1.0), crate::color::ColorSpace::Rec709, None).apply(&mut f);
        let c = m.shape(&w.shape.value_at(Time::ZERO));
        let (px, py) = ((80.0 + c.x * 90.0) as u32, (45.0 + c.y * 90.0) as u32);
        let v = f.get(px, py);
        assert!((v.r - v.g).abs() < 0.02, "not desaturated at the tracked center: {v:?}");
        // Cut and offset carry the tracking along.
        let (a, b) = layer.split_at(Time::from_seconds(0.5));
        assert_eq!(b.windows[0].shape_at(Time::from_seconds(0.5)), w.shape_at(Time::from_seconds(1.0)));
        assert_eq!(a.windows[0].shape_at(Time::ZERO), w.shape_at(Time::ZERO));
        assert!(layer.is_animated());
        let shifted = layer.shifted(Time::from_seconds(2.0));
        assert_eq!(shifted.windows[0].shape_at(Time::from_seconds(3.0)), w.shape_at(Time::from_seconds(1.0)));
    }
}
