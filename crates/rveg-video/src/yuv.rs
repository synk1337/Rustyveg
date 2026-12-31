//! Pictures as video files keep them: a full-size luma plane and smaller chroma planes (Y'CbCr).
//!
//! Both ends of the engine speak it. [`Planes`] is a decoded frame that stays as the decoder gave
//! it until the engine that renders turns it into RGB: a fifth to a tenth of the memory of a float
//! frame, and no conversion by FFmpeg, whose cost was several times that of the decoding. [`Coding`]
//! is what an encoder takes: the rendered frame converted once, exactly, on the engine that rendered
//! it.
//!
//! The processor computes here; `wgsl/yuv_in.wgsl` and `wgsl/yuv_out.wgsl` are the same
//! computations on the graphics card.

use std::sync::Arc;

use crate::color::{Hdr, HdrTransfer};
use crate::frame::{Frame, Rgba};

/// How the luma and the chroma are made from R'G'B'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Matrix {
    #[default]
    Bt601,
    Bt709,
    Bt2020,
    Fcc,
    Smpte240,
}

impl Matrix {
    /// Weight of the red and of the blue in the luma.
    pub fn weights(self) -> (f32, f32) {
        match self {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
            Matrix::Fcc => (0.30, 0.11),
            Matrix::Smpte240 => (0.212, 0.087),
        }
    }

    /// From the chroma back to the colors: how much of Cr there is in the red, of Cb and of Cr in the
    /// green, of Cb in the blue.
    pub fn back(self) -> [f32; 4] {
        let (kr, kb) = self.weights();
        let kg = 1.0 - kr - kb;
        let (rv, bu) = (2.0 * (1.0 - kr), 2.0 * (1.0 - kb));
        [rv, -kb * bu / kg, -kr * rv / kg, bu]
    }
}

/// How the samples of a decoded frame are laid out: the luma plane, then Cb, then Cr, without
/// padding; one byte per sample up to 8 bits, two (little-endian) beyond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// How many pixels share a chroma sample across, and down (1 or 2).
    pub across: u32,
    pub down: u32,
    pub bits: u32,
    pub matrix: Matrix,
    /// Samples use the full range (0 to 255) instead of the video range (16 to 235).
    pub full: bool,
}

impl Layout {
    /// Size of the chroma planes of a `w × h` frame.
    pub fn chroma(&self, w: u32, h: u32) -> (u32, u32) {
        (w.div_ceil(self.across), h.div_ceil(self.down))
    }

    /// Bytes of a `w × h` frame.
    pub fn bytes(&self, w: u32, h: u32) -> usize {
        let (cw, ch) = self.chroma(w, h);
        (w as usize * h as usize + 2 * cw as usize * ch as usize) * self.sample()
    }

    /// Bytes of a sample.
    fn sample(&self) -> usize {
        if self.bits > 8 { 2 } else { 1 }
    }

    /// Luma: scale and offset from the samples to 0..1; chroma: to −0.5..0.5.
    fn scales(&self) -> [f32; 4] {
        let unit = (1u32 << (self.bits - 8)) as f32;
        let (y, y0, c, c0) = if self.full {
            let top = ((1u32 << self.bits) - 1) as f32;
            (1.0 / top, 0.0, 1.0 / top, 128.0 * unit)
        } else {
            (1.0 / (219.0 * unit), 16.0 * unit, 1.0 / (224.0 * unit), 128.0 * unit)
        };
        [y, -y0 * y, c, -c0 * c]
    }
}

/// A decoded frame, as its file keeps it.
#[derive(Clone, PartialEq)]
pub struct Planes {
    width: u32,
    height: u32,
    layout: Layout,
    data: Arc<Vec<u8>>,
}

impl std::fmt::Debug for Planes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Planes({}×{}, {:?})", self.width, self.height, self.layout)
    }
}

/// Weights of the four samples around a point `t` of the way between the two middle ones: the cubic
/// FFmpeg brings chroma back with (Keys, a = −0.6).
fn cubic(t: f32) -> [f32; 4] {
    const A: f32 = -0.6;
    let near = |x: f32| ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0;
    let far = |x: f32| ((A * x - 5.0 * A) * x + 8.0 * A) * x - 4.0 * A;
    [far(1.0 + t), near(t), near(1.0 - t), far(2.0 - t)]
}

/// Where line `y` of the picture falls in the lines of a chroma plane: the line above and the way to
/// the next one. Halved down, a chroma sample sits midway between two lines.
fn line(y: u32, down: u32) -> (i64, f32) {
    match (down, y % 2) {
        (1, _) => (i64::from(y), 0.0),
        (_, 0) => (i64::from(y / 2) - 1, 0.75),
        _ => (i64::from(y / 2), 0.25),
    }
}

impl Planes {
    /// A frame made of these samples (see [`Layout`]).
    pub fn new(width: u32, height: u32, layout: Layout, data: Arc<Vec<u8>>) -> Planes {
        assert_eq!(data.len(), layout.bytes(width, height), "sample buffer size");
        Planes { width, height, layout, data }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn data(&self) -> &Arc<Vec<u8>> {
        &self.data
    }

    /// Line `y` of a plane that starts at sample `start`, `out.len()` samples wide, scaled.
    fn read(&self, start: usize, y: u32, scale: f32, offset: f32, out: &mut [f32]) {
        let at = start + y as usize * out.len();
        if self.layout.bits > 8 {
            for (v, b) in out.iter_mut().zip(self.data[at * 2..].chunks_exact(2)) {
                *v = f32::from(u16::from_le_bytes([b[0], b[1]])) * scale + offset;
            }
        } else {
            for (v, b) in out.iter_mut().zip(&self.data[at..]) {
                *v = f32::from(*b) * scale + offset;
            }
        }
    }

    /// Line `y` of a plane (0: luma, 1: Cb, 2: Cr), as wide as it is.
    pub fn line(&self, plane: usize, y: u32, out: &mut [f32]) {
        let [ky, oy, kc, oc] = self.layout.scales();
        let (cw, ch) = self.layout.chroma(self.width, self.height);
        let luma = self.width as usize * self.height as usize;
        match plane {
            0 => self.read(0, y, ky, oy, out),
            _ => self.read(luma + (plane - 1) * cw as usize * ch as usize, y, kc, oc, out),
        }
    }

    /// The frame in RGB: chroma brought back to every pixel with a cubic, colors kept within 0..1.
    pub fn to_frame(&self) -> Frame {
        let (w, h, l) = (self.width as usize, self.height as usize, &self.layout);
        let (cw, ch) = l.chroma(self.width, self.height);
        let (cw, luma, chroma) = (cw as usize, w * h, cw as usize * ch as usize);
        let [ky, oy, kc, oc] = l.scales();
        let [rv, gu, gv, bu] = l.matrix.back();
        let mut lines = vec![0f32; w];
        let mut one = vec![0f32; cw];
        let mut mixed = [vec![0f32; cw], vec![0f32; cw]];
        let mut wide = [vec![0f32; w], vec![0f32; w]];
        let half = cubic(0.5);
        let mut pixels = Vec::with_capacity(luma);
        for y in 0..self.height {
            self.read(0, y, ky, oy, &mut lines);
            let (above, t) = line(y, l.down);
            for (plane, (mixed, wide)) in mixed.iter_mut().zip(&mut wide).enumerate() {
                let start = luma + plane * chroma;
                if t == 0.0 {
                    self.read(start, above as u32, kc, oc, mixed);
                } else {
                    mixed.fill(0.0);
                    for (k, weight) in cubic(t).into_iter().enumerate() {
                        let y = (above - 1 + k as i64).clamp(0, i64::from(ch) - 1) as u32;
                        self.read(start, y, kc * weight, oc * weight, &mut one);
                        mixed.iter_mut().zip(&one).for_each(|(m, v)| *m += v);
                    }
                }
                if l.across == 1 {
                    wide.copy_from_slice(mixed);
                } else {
                    // Halved across, a chroma sample sits on the first of its two pixels.
                    let at = |i: usize, d: isize| mixed[(i as isize + d).clamp(0, cw as isize - 1) as usize];
                    for (i, two) in wide.chunks_mut(2).enumerate() {
                        two[0] = mixed[i];
                        if let Some(second) = two.get_mut(1) {
                            *second = half[0] * at(i, -1) + half[1] * mixed[i] + half[2] * at(i, 1) + half[3] * at(i, 2);
                        }
                    }
                }
            }
            for ((y, u), v) in lines.iter().zip(&wide[0]).zip(&wide[1]) {
                pixels.push(Rgba::rgb((y + rv * v).clamp(0.0, 1.0), (y + gu * u + gv * v).clamp(0.0, 1.0), (y + bu * u).clamp(0.0, 1.0)));
            }
        }
        Frame::from_pixels(self.width, self.height, pixels)
    }

    /// Settings of the pass `yuv_in`.
    pub fn params(&self) -> Vec<f32> {
        let l = &self.layout;
        let (cw, ch) = l.chroma(self.width, self.height);
        let (kr, kb) = l.matrix.weights();
        let mut p = vec![self.width as f32, self.height as f32, cw as f32, ch as f32, l.across as f32, l.down as f32, l.sample() as f32, 0.0];
        p.extend(l.scales());
        p.extend([kr, kb]);
        p
    }
}

/// A picture as its source gives it: ready to compute with, or still as its file keeps it.
#[derive(Clone, Debug)]
pub enum Picture {
    Rgb(Frame),
    Yuv(Planes),
}

impl Picture {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Picture::Rgb(f) => f.size(),
            Picture::Yuv(p) => p.size(),
        }
    }

    pub fn into_frame(self) -> Frame {
        match self {
            Picture::Rgb(f) => f,
            Picture::Yuv(p) => p.to_frame(),
        }
    }

    /// A number of its own for this picture, from a grid of its samples (`seed`: the number of
    /// another, to tell the pair apart).
    pub fn print(&self, seed: u64) -> u64 {
        // FNV-1a.
        let mut print = seed;
        let mut add = |v: u64| print = (print ^ v).wrapping_mul(0x100_0000_01b3);
        let (w, h) = self.size();
        add(u64::from(w) << 32 | u64::from(h));
        let grid = (0..14).flat_map(|j| (0..24).map(move |i| ((i * 2 + 1) * w / 48, (j * 2 + 1) * h / 28)));
        match self {
            Picture::Rgb(f) => {
                for (x, y) in grid {
                    let p = f.get(x, y);
                    [p.r, p.g, p.b, p.a].into_iter().for_each(|c| add(u64::from(c.to_bits())));
                }
            }
            Picture::Yuv(p) => {
                let s = p.layout.sample();
                let (cw, ch) = p.layout.chroma(w, h);
                let (luma, chroma) = (w as usize * h as usize, cw as usize * ch as usize);
                for (x, y) in grid {
                    let c = (y / p.layout.down) as usize * cw as usize + (x / p.layout.across) as usize;
                    for i in [y as usize * w as usize + x as usize, luma + c, luma + chroma + c] {
                        p.data[i * s..(i + 1) * s].iter().for_each(|b| add(u64::from(*b)));
                    }
                }
            }
        }
        print
    }
}

/// The picture an encoder takes: the luma plane, then Cb and Cr by turns, in video range, without
/// padding; the sizes chroma halves are made even (the last line or column doubled).
///
/// SDR: Rec.709. HDR: Rec.2020, PQ or HLG.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coding {
    /// 10 bits (in the high bits of 16) instead of 8.
    pub deep: bool,
    /// Chroma halved across only (4:2:2) instead of both ways (4:2:0).
    pub tall: bool,
    pub hdr: Option<Hdr>,
    pub colors: Colors,
}

/// How the colors of a [`Coding`] go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Colors {
    /// As luma and chroma, the chroma halved.
    #[default]
    Halved,
    /// All of them: red, green, blue and alpha of each pixel in 16 bits, whatever `deep` and `tall` say. The
    /// picture is over black, and its alpha full.
    Whole,
    /// The same with its transparency, the colors as they are where the picture is whole.
    Clear,
}

/// How much of the pixels around goes into the chroma of a pair, by their offset from the first of
/// the pair, where it sits: a cubic, which keeps the edges of colored titles sharper than an
/// average.
const TAPS: [(i32, f32); 5] = [(-3, -1.0 / 32.0), (-1, 9.0 / 32.0), (0, 0.5), (1, 9.0 / 32.0), (3, -1.0 / 32.0)];

impl Coding {
    /// Eight bits, all the colors, and what is transparent: for a picture alone.
    pub const CLEAR: Coding = Coding { deep: false, tall: false, hdr: None, colors: Colors::Clear };

    fn is_whole(&self) -> bool {
        self.colors != Colors::Halved
    }

    /// The name FFmpeg gives this layout.
    pub fn ffmpeg(&self) -> &'static str {
        if self.is_whole() {
            return "rgba64le";
        }
        match (self.tall, self.deep) {
            (false, false) => "nv12",
            (false, true) => "p010le",
            (true, false) => "nv16",
            (true, true) => "p210le",
        }
    }

    /// The size of the picture once coded.
    pub fn size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.is_whole() {
            return (w, h);
        }
        (w.next_multiple_of(2), if self.tall { h } else { h.next_multiple_of(2) })
    }

    /// Bytes of a `w × h` frame once coded.
    pub fn bytes(&self, w: u32, h: u32) -> usize {
        let (w, h) = self.size(w, h);
        let samples = w as usize * h as usize;
        if self.is_whole() {
            return 8 * samples;
        }
        (samples + if self.tall { samples } else { samples / 2 }) * if self.deep { 2 } else { 1 }
    }

    pub fn matrix(&self) -> Matrix {
        if self.hdr.is_some() { Matrix::Bt2020 } else { Matrix::Bt709 }
    }

    /// The value written for a luma of 0..1, or a chroma of −0.5..0.5.
    fn luma(&self, y: f32) -> u16 {
        if self.deep { ((y * 876.0 + 64.5) as u16) << 6 } else { (y * 219.0 + 16.5) as u16 }
    }

    fn chroma(&self, c: f32) -> u16 {
        let c = c.clamp(-0.5, 0.5);
        if self.deep { ((c * 896.0 + 512.5) as u16) << 6 } else { (c * 224.0 + 128.5) as u16 }
    }

    /// `frame` (over black, unless it keeps its transparency) as the encoder takes it.
    pub fn code(&self, frame: &Frame) -> Vec<u8> {
        if self.is_whole() {
            let whole = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
            let one = |p: &Rgba| {
                let a = if self.colors == Colors::Clear { p.a.clamp(0.0, 1.0) } else { 1.0 };
                let color = if a > 0.0 { [p.r, p.g, p.b].map(|v| v / a) } else { [0.0; 3] };
                let [r, g, b] = self.hdr.map_or(color, |hdr| hdr.encode(color));
                [r, g, b, a].map(whole)
            };
            return frame.pixels().iter().flat_map(one).flat_map(u16::to_le_bytes).collect();
        }
        let ((w, h), (fw, fh)) = (self.size(frame.width(), frame.height()), frame.size());
        let mut out = vec![0u8; self.bytes(fw, fh)];
        let step = if self.deep { 2 } else { 1 };
        let put = |out: &mut [u8], i: usize, v: u16| if self.deep { out[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes()) } else { out[i] = v as u8 };
        let (ys, cs) = out.split_at_mut(w as usize * h as usize * step);
        let (kr, kb) = self.matrix().weights();
        let kg = 1.0 - kr - kb;
        let (iu, iv) = (0.5 / (1.0 - kb), 0.5 / (1.0 - kr));
        let (wide, last) = (w as usize, fw as i32 - 1);
        // Cb and Cr of a line, and those of the pairs of the lines read so far.
        let mut line = vec![[0f32; 2]; fw as usize];
        let mut pairs = vec![[0f32; 2]; wide / 2];
        let share = if self.tall { 1.0 } else { 0.5 };
        for y in 0..h {
            let row = &frame.pixels()[y.min(fh - 1) as usize * fw as usize..][..fw as usize];
            for (x, p) in row.iter().enumerate() {
                let [r, g, b] = match &self.hdr {
                    Some(hdr) => hdr.encode([p.r, p.g, p.b]).map(|v| v.clamp(0.0, 1.0)),
                    None => [p.r, p.g, p.b].map(|v| v.clamp(0.0, 1.0)),
                };
                let l = kr * r + kg * g + kb * b;
                put(ys, y as usize * wide + x, self.luma(l));
                line[x] = [(b - l) * iu, (r - l) * iv];
            }
            if fw < w {
                let i = y as usize * wide + fw as usize;
                let (from, to) = ((i - 1) * step, i * step);
                ys.copy_within(from..to, to);
            }
            for (i, pair) in pairs.iter_mut().enumerate() {
                for (d, k) in TAPS {
                    let c = line[(2 * i as i32 + d).clamp(0, last) as usize];
                    pair[0] += c[0] * k * share;
                    pair[1] += c[1] * k * share;
                }
            }
            if self.tall || y % 2 == 1 {
                let at = (y / if self.tall { 1 } else { 2 }) as usize * wide;
                for (i, pair) in pairs.iter_mut().enumerate() {
                    put(cs, at + 2 * i, self.chroma(pair[0]));
                    put(cs, at + 2 * i + 1, self.chroma(pair[1]));
                    *pair = [0.0; 2];
                }
            }
        }
        out
    }

    /// Settings of the pass `yuv_out` for a `w × h` frame.
    pub fn params(&self, w: u32, h: u32) -> Vec<f32> {
        let (cw, ch) = self.size(w, h);
        let (kr, kb) = self.matrix().weights();
        let mode = match self.hdr.map(|h| h.transfer) {
            None => 0.0,
            Some(HdrTransfer::Pq) => 1.0,
            Some(HdrTransfer::Hlg) => 2.0,
        };
        let colors = f32::from(self.colors as u8);
        let mut p = vec![w as f32, h as f32, cw as f32, ch as f32, f32::from(u8::from(self.deep)), f32::from(u8::from(self.tall)), mode, colors, kr, kb];
        p.extend(self.hdr.unwrap_or_default().params());
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture with colored edges and slopes.
    fn picture(w: u32, h: u32) -> Frame {
        Frame::from_fn(w, h, |x, y| {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            let disc = (u - 0.5).powi(2) + (v - 0.4).powi(2) < 0.05;
            if disc { Rgba::rgb(0.9, 0.1, 0.2) } else { Rgba::rgb(u, 0.5 * v + 0.2, 1.0 - 0.6 * u) }
        })
    }

    /// Coded planes read back as a decoder gives them.
    fn decoded(coding: &Coding, w: u32, h: u32, bytes: &[u8]) -> Planes {
        let (cw, ch) = coding.size(w, h);
        let layout = Layout { across: 2, down: if coding.tall { 1 } else { 2 }, bits: if coding.deep { 10 } else { 8 }, matrix: coding.matrix(), full: false };
        let step = layout.sample();
        let samples: Vec<Vec<u8>> = bytes.chunks_exact(step).map(|b| if step == 2 { (u16::from_le_bytes([b[0], b[1]]) >> 6).to_le_bytes().to_vec() } else { b.to_vec() }).collect();
        let (luma, chroma) = samples.split_at(cw as usize * ch as usize);
        let data = luma.iter().chain(chroma.iter().step_by(2)).chain(chroma.iter().skip(1).step_by(2)).flatten().copied().collect();
        Planes::new(cw, ch, layout, Arc::new(data))
    }

    #[test]
    fn plain_colors_have_their_published_codes() {
        // Rec.709 bars at 100 %: white, yellow, cyan, green, magenta, red, blue, black.
        let coding = Coding { deep: false, tall: false, hdr: None, colors: Colors::Halved };
        for (c, code) in [
            ([1.0, 1.0, 1.0], [235, 128, 128]),
            ([1.0, 1.0, 0.0], [219, 16, 138]),
            ([0.0, 1.0, 1.0], [188, 154, 16]),
            ([0.0, 1.0, 0.0], [173, 42, 26]),
            ([1.0, 0.0, 1.0], [78, 214, 230]),
            ([1.0, 0.0, 0.0], [63, 102, 240]),
            ([0.0, 0.0, 1.0], [32, 240, 118]),
            ([0.0, 0.0, 0.0], [16, 128, 128]),
        ] {
            let bytes = coding.code(&Frame::filled(4, 2, Rgba::rgb(c[0], c[1], c[2])));
            assert_eq!((bytes.len(), [bytes[0], bytes[8], bytes[9]]), (12, code), "{c:?}");
            let deep = Coding { deep: true, tall: true, hdr: None, colors: Colors::Halved }.code(&Frame::filled(4, 2, Rgba::rgb(c[0], c[1], c[2])));
            let at = |i: usize| f32::from(u16::from_le_bytes([deep[2 * i], deep[2 * i + 1]]) >> 6) / 4.0;
            assert!(deep.len() == 32 && [0, 8, 9].iter().zip(code).all(|(i, v)| (at(*i) - f32::from(v)).abs() <= 0.75), "{c:?} in 10 bits");
        }
        // PQ: the reference white (203 cd/m²) is 58 % of the signal.
        let bytes = Coding { deep: true, tall: false, hdr: Some(Hdr::default()), colors: Colors::Halved }.code(&Frame::filled(2, 2, Rgba::WHITE));
        let luma = f32::from(u16::from_le_bytes([bytes[0], bytes[1]]) >> 6);
        assert!(((luma - 64.0) / 876.0 - 0.5807).abs() < 1.5e-3, "{luma}");
    }

    #[test]
    fn a_coded_picture_decodes_to_itself() {
        let src = picture(64, 36);
        for coding in [Coding { deep: false, tall: false, hdr: None, colors: Colors::Halved }, Coding { deep: true, tall: false, hdr: None, colors: Colors::Halved }, Coding { deep: true, tall: true, hdr: None, colors: Colors::Halved }] {
            let back = decoded(&coding, 64, 36, &coding.code(&src)).to_frame();
            // Away from the edge of the disc, the picture itself.
            let far = src.pixels().iter().zip(back.pixels()).filter(|(a, b)| (a.g - b.g).abs() > 0.02).count();
            let shift = src.pixels().iter().zip(back.pixels()).map(|(a, b)| b.r - a.r).sum::<f32>() / (64.0 * 36.0);
            assert!(far < 220 && shift.abs() < 0.002, "{coding:?}: {far} pixels off, shifted by {shift}");
        }
        // A gray picture: exact to the level, in every layout a file can have.
        let gray = Frame::from_fn(48, 20, |x, _| { let v = (x * 5) as f32 / 255.0; Rgba::rgb(v, v, v) });
        let coding = Coding { deep: true, tall: false, hdr: None, colors: Colors::Halved };
        let back = decoded(&coding, 48, 20, &coding.code(&gray)).to_frame();
        assert!(gray.pixels().iter().zip(back.pixels()).all(|(a, b)| (a.r - b.r).abs() < 0.0012 && (a.b - b.b).abs() < 0.0012));
    }

    #[test]
    fn odd_sizes_double_their_last_line_and_column() {
        let coding = Coding { deep: false, tall: false, hdr: None, colors: Colors::Halved };
        let src = picture(7, 5);
        let bytes = coding.code(&src);
        assert_eq!((coding.size(7, 5), bytes.len()), ((8, 6), 8 * 6 * 3 / 2));
        for y in 0..6 {
            assert_eq!(bytes[y * 8 + 6], bytes[y * 8 + 7]);
        }
        assert_eq!(bytes[4 * 8..5 * 8], bytes[5 * 8..6 * 8]);
        // And a decoded frame of odd size has its half samples.
        let layout = Layout { across: 2, down: 2, bits: 8, matrix: Matrix::Bt709, full: true };
        assert_eq!((layout.chroma(7, 5), layout.bytes(7, 5)), ((4, 3), 35 + 24));
        let gray = Planes::new(7, 5, layout, Arc::new([vec![255; 35], vec![128; 24]].concat())).to_frame();
        assert!(gray.pixels().iter().all(|p| (p.r - 1.0).abs() < 1e-6 && (p.g - 1.0).abs() < 1e-6));
    }
}
