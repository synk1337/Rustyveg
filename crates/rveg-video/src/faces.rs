//! Faces in a picture, to keep people in the frame.
//!
//! The detector is **YuNet** (Shiqi Yu and others, "YuNet: A Tiny Millisecond-level Face Detector",
//! 2023), as published in the OpenCV Zoo under the MIT license (`assets/yunet.LICENSE`). It is so
//! small, 53,000 weights, that it is run here without any library: convolutions of 1 × 1 and 3 × 3,
//! halvings, and three grids (one cell for 8, 16 and 32 pixels) that each say whether a face is
//! centered there, how large, and where its eyes and its mouth are.
//!
//! The pictures are reduced to [`WORK`] pixels on a side: a face is seen from about 10 pixels there,
//! that is 30 pixels in a 1080p picture.

use std::sync::OnceLock;

use crate::frame::Frame;
use crate::matching::reduce;

/// Longest side of the picture the faces are looked for in.
pub const WORK: u32 = 640;
/// Below this score, it is not a face.
const SURE: f32 = 0.6;
/// Two boxes that share more than this are the same face.
const SAME: f32 = 0.3;
/// Largest halving of the network: the sides of its input are multiples of it.
const STEP: usize = 32;

/// A face, relative to the picture: 0..1 from the left and the top, whatever its proportions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    /// Its center.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Its eyes, then the corners of its mouth, from the left to the right.
    pub marks: [[f32; 2]; 4],
    /// How sure it is, 0..1.
    pub score: f32,
}

impl Face {
    /// A face seen from the front, upright.
    pub fn upright(x: f32, y: f32, w: f32, h: f32, score: f32) -> Face {
        Face { x, y, w, h, marks: [[-0.22, -0.13], [0.22, -0.13], [-0.18, 0.24], [0.18, 0.24]].map(|[u, v]| [x + u * w, y + v * h]), score }
    }

    /// How far it leans, in degrees clockwise, in a picture `ratio` times wider than high.
    /// Its eyes tell it from the front, what is between them and its mouth from the side.
    pub fn leans(&self, ratio: f32) -> f32 {
        let [a, b, c, d] = self.marks.map(|m| [m[0] * ratio, m[1]]);
        let across = [b[0] - a[0], b[1] - a[1]];
        let down = [(c[0] + d[0] - a[0] - b[0]) / 2.0, (c[1] + d[1] - a[1] - b[1]) / 2.0];
        (across[1] - down[0]).atan2(across[0] + down[1]).to_degrees()
    }

    /// What two faces have in common, over what they cover together (0..1).
    pub fn overlap(&self, o: &Face) -> f32 {
        let side = |a: f32, la: f32, b: f32, lb: f32| ((a + la / 2.0).min(b + lb / 2.0) - (a - la / 2.0).max(b - lb / 2.0)).max(0.0);
        let both = side(self.x, self.w, o.x, o.w) * side(self.y, self.h, o.y, o.h);
        both / (self.w * self.h + o.w * o.h - both).max(1e-9)
    }
}

/// The faces of a picture, the surest first.
pub fn faces(frame: &Frame) -> Vec<Face> {
    let small = reduce(frame, WORK);
    let found = look(&small);
    if !found.is_empty() {
        return found;
    }
    // A face that fills the picture is larger than those it was taught.
    look(&reduce(&small, WORK / 3))
}

fn look(f: &Frame) -> Vec<Face> {
    let (w, h) = (f.size().0 as usize, f.size().1 as usize);
    if w < 8 || h < 8 {
        return Vec::new();
    }
    // Blue, green, red, from 0 to 255; black beyond the right and the bottom.
    let (pw, ph) = (w.next_multiple_of(STEP), h.next_multiple_of(STEP));
    let mut input = Map::new(3, pw, ph);
    for (y, row) in f.pixels().chunks_exact(w).enumerate() {
        for (x, p) in row.iter().enumerate() {
            for (c, v) in [p.b, p.g, p.r].into_iter().enumerate() {
                input.data[(c * ph + y) * pw + x] = (v * 255.0).clamp(0.0, 255.0);
            }
        }
    }
    let mut found = Vec::new();
    for g in run(input) {
        let step = (pw / g.cls.w) as f32;
        for i in 0..g.cls.data.len() {
            let score = (sigmoid(g.cls.data[i]) * sigmoid(g.obj.data[i])).sqrt();
            if score < SURE {
                continue;
            }
            let n = g.cls.data.len();
            let b = |k: usize| g.bbox.data[k * n + i];
            let (cx, cy) = ((i % g.cls.w) as f32, (i / g.cls.w) as f32);
            // Eyes, nose, corners of the mouth: x and y of each.
            let p = |k: usize| [(cx + g.marks.data[2 * k * n + i]) * step / w as f32, (cy + g.marks.data[(2 * k + 1) * n + i]) * step / h as f32];
            let marks = [p(0), p(1), p(3), p(4)];
            let face = Face { x: (cx + b(0)) * step / w as f32, y: (cy + b(1)) * step / h as f32, w: b(2).exp() * step / w as f32, h: b(3).exp() * step / h as f32, marks, score };
            if [face.x, face.y, face.w, face.h].iter().chain(marks.as_flattened()).all(|v| v.is_finite()) {
                found.push(face);
            }
        }
    }
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Face> = Vec::new();
    for f in found {
        if kept.iter().all(|k| k.overlap(&f) <= SAME) {
            kept.push(f);
        }
    }
    kept
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

// ---------------------------------------------------------------------------------------------
// The network

/// Weights and biases, layer by layer (32-bit floats, the lowest byte first).
static WEIGHTS: &[u8] = include_bytes!("../assets/yunet.f32");

fn weights() -> &'static [f32] {
    static READ: OnceLock<Vec<f32>> = OnceLock::new();
    READ.get_or_init(|| WEIGHTS.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// Channels of `w` × `h` values, one after the other.
#[derive(Clone)]
struct Map {
    c: usize,
    w: usize,
    h: usize,
    data: Vec<f32>,
}

impl Map {
    fn new(c: usize, w: usize, h: usize) -> Map {
        Map { c, w, h, data: vec![0.0; c * w * h] }
    }

    fn positive(mut self) -> Map {
        self.data.iter_mut().for_each(|v| *v = v.max(0.0));
        self
    }

    /// The largest of each 2 × 2.
    fn halved(&self) -> Map {
        let mut out = Map::new(self.c, self.w / 2, self.h / 2);
        let (w, n) = (self.w, self.w * self.h);
        for (k, row) in out.data.chunks_exact_mut(self.w / 2).enumerate() {
            let (c, y) = (k / (self.h / 2), k % (self.h / 2));
            let a = &self.data[c * n + 2 * y * w..][..w];
            let b = &self.data[c * n + (2 * y + 1) * w..][..w];
            for ((v, a), b) in row.iter_mut().zip(a.chunks_exact(2)).zip(b.chunks_exact(2)) {
                *v = a[0].max(a[1]).max(b[0]).max(b[1]);
            }
        }
        out
    }

    /// Adds `small`, twice as large.
    fn plus_doubled(mut self, small: &Map) -> Map {
        let (w, h) = (self.w, self.h);
        for (k, row) in self.data.chunks_exact_mut(w).enumerate() {
            let from = &small.data[((k / h) * small.h + (k % h) / 2) * small.w..][..small.w];
            row.chunks_exact_mut(2).zip(from).for_each(|(v, s)| {
                v[0] += s;
                v[1] += s;
            });
        }
        self
    }
}

/// What the network says of one grid: is it a face, is something centered there, and its box.
struct Grid {
    cls: Map,
    obj: Map,
    bbox: Map,
    marks: Map,
}

/// The weights not read yet.
struct Layers(&'static [f32]);

impl Layers {
    fn take(&mut self, n: usize) -> &'static [f32] {
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }

    /// The first layer: 3 × 3 over all the channels, every other pixel.
    fn entry(&mut self, x: &Map, out: usize) -> Map {
        let (w, b) = (self.take(out * x.c * 9), self.take(out));
        let mut r = Map::new(out, x.w / 2, x.h / 2);
        let n = r.w * r.h;
        // Of a row, the pixels to the left of those kept, those kept, and those to their right.
        let mut parts = vec![0.0; 3 * r.w];
        for (o, plane) in r.data.chunks_exact_mut(n).enumerate() {
            plane.fill(b[o]);
        }
        for c in 0..x.c {
            for y in 0..x.h {
                let row = &x.data[(c * x.h + y) * x.w..][..x.w];
                for k in 0..x.w / 2 {
                    parts[k] = if k == 0 { 0.0 } else { row[2 * k - 1] };
                    parts[r.w + k] = row[2 * k];
                    parts[2 * r.w + k] = row[2 * k + 1];
                }
                // This row is above, on or below the centers of the rows it counts for.
                for (dy, to) in [(0, y + 1), (1, y), (2, y.wrapping_sub(1))] {
                    if to % 2 != 0 || to / 2 >= r.h {
                        continue;
                    }
                    for o in 0..out {
                        let k = &w[(o * x.c + c) * 9 + dy * 3..][..3];
                        let dst = &mut r.data[o * n + to / 2 * r.w..][..r.w];
                        let (l, rest) = parts.split_at(r.w);
                        let (m, right) = rest.split_at(r.w);
                        for (((v, l), m), q) in dst.iter_mut().zip(l).zip(m).zip(right) {
                            *v += k[0] * l + k[1] * m + k[2] * q;
                        }
                    }
                }
            }
        }
        r.positive()
    }

    /// Mixes the channels (1 × 1), then looks around in each (3 × 3).
    fn pair(&mut self, x: &Map, out: usize) -> Map {
        let (w, b) = (self.take(out * x.c), self.take(out));
        let mixed = mix(x, w, b);
        let (w, b) = (self.take(out * 9), self.take(out));
        around(&mixed, w, b)
    }

    fn block(&mut self, x: &Map, out: usize) -> Map {
        self.pair(x, out).positive()
    }
}

/// Each channel out is a sum of those in, pixel by pixel.
fn mix(x: &Map, w: &[f32], b: &[f32]) -> Map {
    /// Pixels done at a time, so that they stay close to the processor.
    const RUN: usize = 1024;
    let n = x.w * x.h;
    let mut r = Map::new(b.len(), x.w, x.h);
    for at in (0..n).step_by(RUN) {
        let len = RUN.min(n - at);
        for (o, plane) in r.data.chunks_exact_mut(n).enumerate() {
            let dst = &mut plane[at..at + len];
            dst.fill(b[o]);
            let w = &w[o * x.c..][..x.c];
            // Four at a time (their number is always a multiple of four).
            for (k, w) in w.chunks_exact(4).enumerate() {
                let part = |i: usize| &x.data[(4 * k + i) * n + at..][..len];
                let (p, q, s, t) = (part(0), part(1), part(2), part(3));
                for i in 0..len {
                    dst[i] += w[0] * p[i] + w[1] * q[i] + w[2] * s[i] + w[3] * t[i];
                }
            }
        }
    }
    r
}

/// 3 × 3 in each channel, zero beyond the edges.
fn around(x: &Map, w: &[f32], b: &[f32]) -> Map {
    let mut r = Map::new(x.c, x.w, x.h);
    let (n, width) = (x.w * x.h, x.w);
    let mut rows = vec![0.0; 3 * (width + 2)];
    for (c, plane) in r.data.chunks_exact_mut(n).enumerate() {
        let w = &w[c * 9..][..9];
        for (y, dst) in plane.chunks_exact_mut(width).enumerate() {
            for (k, row) in rows.chunks_exact_mut(width + 2).enumerate() {
                match (y + k).checked_sub(1).filter(|y| *y < x.h) {
                    Some(from) => row[1..=width].copy_from_slice(&x.data[c * n + from * width..][..width]),
                    None => row.fill(0.0),
                }
            }
            let (p, rest) = rows.split_at(width + 2);
            let (q, s) = rest.split_at(width + 2);
            for i in 0..width {
                let (p, q, s) = (&p[i..i + 3], &q[i..i + 3], &s[i..i + 3]);
                dst[i] = b[c] + w[0] * p[0] + w[1] * p[1] + w[2] * p[2] + w[3] * q[0] + w[4] * q[1] + w[5] * q[2] + w[6] * s[0] + w[7] * s[1] + w[8] * s[2];
            }
        }
    }
    r
}

/// The whole network, whose sides are multiples of [`STEP`]: the grids of 8, 16 and 32 pixels.
fn run(input: Map) -> [Grid; 3] {
    let mut l = Layers(weights());
    let x = l.entry(&input, 16);
    let mut x = l.block(&x, 16).halved();
    for out in [16, 32, 32, 64] {
        x = l.block(&x, out);
    }
    let mut level = |x: &Map| {
        let y = l.block(&x.halved(), 64);
        l.block(&y, 64)
    };
    let fine = level(&x);
    let middle = level(&fine);
    let coarse = level(&middle);
    let coarse = l.block(&coarse, 64);
    let middle = l.block(&middle.plus_doubled(&coarse), 64);
    let fine = l.block(&fine.plus_doubled(&middle), 64);
    let levels = [&fine, &middle, &coarse];
    let cls = levels.map(|x| l.pair(x, 1));
    let bbox = levels.map(|x| l.pair(x, 4));
    let obj = levels.map(|x| l.pair(x, 1));
    let marks = levels.map(|x| l.pair(x, 10));
    let mut all = cls.into_iter().zip(obj).zip(bbox).zip(marks).map(|(((cls, obj), bbox), marks)| Grid { cls, obj, bbox, marks });
    std::array::from_fn(|_| all.next().expect("three grids"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same picture went through the published model with another program.
    #[test]
    fn the_network_answers_as_published() {
        let (w, h) = (128, 96);
        let mut x = Map::new(3, w, h);
        for i in 0..w * h {
            let (px, py) = (i % w, i / w);
            let rgb = [(px * 7 + py * 3) % 256, (px * px / 5 + py * 11) % 256, (px * py / 7) % 256];
            for c in 0..3 {
                x.data[c * w * h + i] = rgb[2 - c] as f32;
            }
        }
        // For the first, the middle and the last cell: face, something, and the box.
        let expected = [
            [[0.645029, 1.31658e-07, 0.479316, 0.273206, 0.94377, 1.17082], [0.682082, 4.01191e-06, 0.61442, 0.579215, 1.19015, 1.81831], [0.527316, 4.55498e-05, 0.732437, 0.202633, 0.646449, 0.89348]],
            [[0.581788, 3.67255e-05, 0.526886, 0.477605, 0.0783737, 0.257324], [0.564339, 2.33748e-05, 0.423852, 0.473389, 0.0125048, 0.458393], [0.49152, 6.6549e-05, 0.453556, 0.435215, -0.180897, -0.0949843]],
            [[0.536168, 0.000148691, 0.954586, 1.12243, 0.845283, 1.04859], [0.483605, 0.000171165, 0.215395, 0.742648, 0.494518, 0.615776], [0.510055, 0.000360437, 0.168655, 0.597469, 0.780851, 0.874412]],
        ];
        // For the first cell: the eyes, the nose, the corners of the mouth.
        let marks = [
            [0.0956454, -0.167263, 0.689984, -0.331761, 0.321344, 0.881898, 0.188462, 0.474916, 0.561063, 1.58462],
            [0.255242, 0.0389955, 0.330062, 0.0371412, 0.215536, 0.128871, 0.193521, 0.236955, 0.308459, 0.226579],
            [0.0727621, 0.39618, 0.767365, 0.410661, 0.371888, 1.14488, 0.207043, 1.57397, 0.666269, 1.61375],
        ];
        for ((g, cells), marks) in run(x).iter().zip(expected).zip(marks) {
            let n = g.cls.data.len();
            for (k, e) in marks.into_iter().enumerate() {
                assert!((g.marks.data[k * n] - e).abs() < 1e-3, "{} instead of {e}", g.marks.data[k * n]);
            }
            for (i, e) in [0, n / 2, n - 1].into_iter().zip(cells) {
                let b = |k: usize| g.bbox.data[k * n + i];
                let got = [sigmoid(g.cls.data[i]), sigmoid(g.obj.data[i]), b(0), b(1), b(2), b(3)];
                for (a, b) in got.iter().zip(e) {
                    assert!((a - b).abs() < 1e-3 * b.abs().max(0.01), "{got:?} instead of {e:?}");
                }
            }
        }
    }

    #[test]
    fn all_the_weights_are_used_and_nothing_is_no_face() {
        assert_eq!(weights().len(), 53_104);
        let plain = Frame::from_fn(320, 180, |x, y| crate::Rgba::rgb(x as f32 / 320.0, y as f32 / 180.0, 0.4));
        assert!(faces(&plain).is_empty());
        for (w, h) in [(1, 1), (7, 90), (33, 9), (1280, 20)] {
            faces(&Frame::from_fn(w, h, |x, y| crate::Rgba::rgb((x % 3) as f32, (y % 2) as f32, 0.0)));
        }
    }
}
