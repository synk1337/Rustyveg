//! A picture at a size of its own, whatever its shape, three bytes a pixel: what the AI models look at.

use crate::frame::Rgba;
use crate::yuv::Picture;

/// Which samples of a line of `from` make each one of a line of `to`, and how much of each: an average
/// when there are fewer of them, a straight line from one to the next when there are more.
fn mix(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let step = from as f32 / to as f32;
    let reach = step.max(1.0);
    let one = |i: usize| {
        let middle = (i as f32 + 0.5) * step - 0.5;
        let (first, last) = ((middle - reach).floor() as i64 + 1, (middle + reach).ceil() as i64 - 1);
        let inside = |k: i64| k.clamp(0, from as i64 - 1) as usize;
        let mut parts = vec![0.0; inside(last) - inside(first) + 1];
        for k in first..=last {
            parts[inside(k) - inside(first)] += 1.0 - (k as f32 - middle).abs() / reach;
        }
        let all: f32 = parts.iter().sum();
        parts.iter_mut().for_each(|p| *p /= all);
        (inside(first), parts)
    };
    (0..to).map(one).collect()
}

/// A plane of `size`, whose lines `read` gives, at size `to`.
fn resized(size: (usize, usize), to: (usize, usize), read: impl Fn(usize, &mut [f32])) -> Vec<f32> {
    let (across, down) = (mix(size.0, to.0), mix(size.1, to.1));
    let mut out = Vec::with_capacity(to.0 * to.1);
    let (mut line, mut sum) = (vec![0f32; size.0], vec![0f32; size.0]);
    for (first, parts) in &down {
        sum.fill(0.0);
        for (k, part) in parts.iter().enumerate() {
            read(first + k, &mut line);
            sum.iter_mut().zip(&line).for_each(|(s, v)| *s += part * v);
        }
        out.extend(across.iter().map(|(first, parts)| parts.iter().zip(&sum[*first..]).map(|(p, v)| p * v).sum::<f32>()));
    }
    out
}

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

impl Picture {
    /// The picture, `w` × `h`, over black, three bytes a pixel.
    pub fn squashed(&self, w: usize, h: usize) -> Vec<u8> {
        let (pw, ph) = self.size();
        if pw == 0 || ph == 0 {
            return vec![0; w * h * 3];
        }
        let size = (pw as usize, ph as usize);
        let mut out = Vec::with_capacity(w * h * 3);
        match self {
            Picture::Rgb(f) => {
                let black = Rgba::rgb(0.0, 0.0, 0.0);
                let part = |of: fn(Rgba) -> f32| {
                    resized(size, (w, h), |y, line| line.iter_mut().zip(&f.pixels()[y * size.0..]).for_each(|(v, p)| *v = of(p.over(black))))
                };
                let [r, g, b] = [part(|p| p.r), part(|p| p.g), part(|p| p.b)];
                for ((r, g), b) in r.into_iter().zip(g).zip(b) {
                    out.extend([byte(r), byte(g), byte(b)]);
                }
            }
            Picture::Yuv(p) => {
                let (cw, ch) = p.layout().chroma(pw, ph);
                let luma = resized(size, (w, h), |y, line| p.line(0, y as u32, line));
                let [cb, cr] = [1, 2].map(|k| resized((cw as usize, ch as usize), (w, h), |y, line| p.line(k, y as u32, line)));
                let [rv, gu, gv, bu] = p.layout().matrix.back();
                for ((y, u), v) in luma.into_iter().zip(cb).zip(cr) {
                    out.extend([byte(y + rv * v), byte(y + gu * u + gv * v), byte(y + bu * u)]);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;
    use crate::yuv::{Layout, Matrix, Planes};
    use std::sync::Arc;

    #[test]
    fn a_picture_is_squashed_without_moving() {
        // A slope across and another down: whatever the size, each place keeps its color.
        let f = Frame::from_fn(160, 90, |x, y| Rgba::rgb((x as f32 + 0.5) / 160.0, (y as f32 + 0.5) / 90.0, 0.25));
        for (w, h) in [(64, 64), (160, 90), (300, 200)] {
            let out = Picture::Rgb(f.clone()).squashed(w, h);
            assert_eq!(out.len(), w * h * 3);
            for (i, p) in out.chunks_exact(3).enumerate() {
                let (x, y) = (i % w, i / w);
                // The edges have nothing beyond them to be mixed with.
                if (3..w - 3).contains(&x) && (3..h - 3).contains(&y) {
                    let want = [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32, 0.25].map(byte);
                    assert!(p.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{w}×{h}, {x}, {y}: {p:?} for {want:?}");
                }
            }
        }
        // Its holes are black.
        let hole = Frame::from_fn(16, 8, |x, _| if x < 8 { Rgba::TRANSPARENT } else { Rgba::rgb(1.0, 1.0, 1.0) });
        let out = Picture::Rgb(hole).squashed(4, 1);
        assert_eq!((&out[..3], &out[9..]), (&[0, 0, 0][..], &[255, 255, 255][..]));
    }

    #[test]
    fn a_picture_as_its_file_keeps_it_gives_the_same() {
        let (w, h) = (64u32, 36u32);
        for bits in [8, 10] {
            let layout = Layout { across: 2, down: 2, bits, matrix: Matrix::Bt709, full: false };
            let unit = 1 << (bits - 8);
            let mut data = Vec::new();
            let mut put = |v: u32| if bits > 8 { data.extend((v as u16 * unit).to_le_bytes()) } else { data.push(v as u8) };
            (0..w * h).for_each(|i| put(40 + 2 * (i % w) + (i / w)));
            (0..w / 2 * h / 2).for_each(|i| put(100 + i % (w / 2)));
            (0..w / 2 * h / 2).for_each(|i| put(150 - i / (w / 2)));
            let p = Planes::new(w, h, layout, Arc::new(data));
            let (a, b) = (Picture::Yuv(p.clone()).squashed(40, 40), Picture::Rgb(p.to_frame()).squashed(40, 40));
            assert!(a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= 3), "{bits} bits");
        }
    }
}
