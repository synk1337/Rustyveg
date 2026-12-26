//! Reads the pictures of a proxy ([`crate::proxy`]): baseline JPEG, 8 bits, in the shapes FFmpeg
//! writes them (one or three components, chroma halved or not).
//!
//! Unlike ordinary JPEG files, they hold video levels (16 to 235, chroma 16 to 240): FFmpeg rounds the
//! full range wrongly, by up to a level.
//!
//! Starting FFmpeg takes about half a second, whatever the file: too long for each jump of the
//! cursor. Reading the pictures here makes any frame of a proxy a few milliseconds away.
//!
//! A picture shown small is read small (a half, a quarter or an eighth): each block gives the
//! averages of its samples at once, without the samples. It is the picture one would get by reducing
//! the whole one, for a fraction of the time and of the memory.
//!
//! The values stay in floating point from the transform to the frame: nothing is rounded to 8 bits
//! on the way. Damaged data gives a damaged picture or `None`, never a panic.

use std::io::{self, BufRead};

use rveg_video::{Frame, Rgba};

/// Natural position of the k-th coefficient of a block.
const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Codes up to this many bits are read in one look.
const FAST: u32 = 10;

struct Huffman {
    /// For the next [`FAST`] bits: length of the code (0: longer) and its value.
    fast: Vec<(u8, u8)>,
    /// First code past those of each length, aligned on 16 bits; and what turns a code of that
    /// length into the position of its value.
    past: [u32; 17],
    delta: [i32; 17],
    values: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8], values: &[u8]) -> Option<Huffman> {
        let mut h = Huffman { fast: vec![(0, 0); 1 << FAST], past: [0; 17], delta: [0; 17], values: values.to_vec() };
        let (mut code, mut k) = (0u32, 0usize);
        for len in 1..=16u32 {
            let n = counts[len as usize - 1] as usize;
            h.delta[len as usize] = k as i32 - code as i32;
            for _ in 0..n {
                if code >= 1 << len {
                    return None;
                }
                if len <= FAST {
                    let from = (code << (FAST - len)) as usize;
                    h.fast[from..from + (1 << (FAST - len))].fill((len as u8, *values.get(k)?));
                }
                code += 1;
                k += 1;
            }
            h.past[len as usize] = code << (16 - len);
            code <<= 1;
        }
        Some(h)
    }
}

/// The bits of a scan, its stuffed zeros already taken out. Past the end, zeros.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// The next bits, from the top.
    next: u64,
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0, next: 0, left: 0 }
    }

    /// At least 56 bits ready.
    #[inline(always)]
    fn fill(&mut self) {
        let word = match self.data.get(self.at..self.at + 8) {
            Some(b) => u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => self.last_bytes(),
        };
        self.next |= word >> self.left;
        self.at += ((63 - self.left) >> 3) as usize;
        self.left |= 56;
    }

    #[cold]
    fn last_bytes(&self) -> u64 {
        (0..8).fold(0, |w, i| w << 8 | u64::from(self.data.get(self.at + i).copied().unwrap_or(0)))
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.next <<= n;
        self.left -= n;
    }

    #[inline(always)]
    fn code(&mut self, h: &Huffman) -> u8 {
        let (len, value) = h.fast[(self.next >> (64 - FAST)) as usize];
        if len > 0 {
            self.skip(u32::from(len));
            return value;
        }
        let ahead = (self.next >> 48) as u32;
        for len in FAST + 1..=16 {
            if ahead < h.past[len as usize] {
                self.skip(len);
                let k = (ahead >> (16 - len)) as i32 + h.delta[len as usize];
                return h.values.get(k as usize).copied().unwrap_or(0);
            }
        }
        self.skip(16);
        0
    }

    /// A coefficient of `n` bits (at most 15), its sign in its first bit.
    #[inline(always)]
    fn signed(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = (self.next >> (64 - n)) as i32;
        self.skip(n);
        if v < 1 << (n - 1) { v - (1 << n) + 1 } else { v }
    }
}

/// Eight values side by side.
type Row = [f32; 8];

#[inline(always)]
fn zip(a: &Row, b: &Row, f: impl Fn(f32, f32) -> f32) -> Row {
    let mut out = [0.0; 8];
    for i in 0..8 {
        out[i] = f(a[i], b[i]);
    }
    out
}

/// Inverse transform along the rows' index, on eight columns at once (Arai, Agui and Nakajima:
/// the scale factors are already in the quantization table).
#[inline(always)]
fn transform(v: &mut [Row; 8]) {
    let add = |a: &Row, b: &Row| zip(a, b, |a, b| a + b);
    let sub = |a: &Row, b: &Row| zip(a, b, |a, b| a - b);
    let (t10, t11) = (add(&v[0], &v[4]), sub(&v[0], &v[4]));
    let t13 = add(&v[2], &v[6]);
    let t12 = zip(&sub(&v[2], &v[6]), &t13, |d, s| d * std::f32::consts::SQRT_2 - s);
    let (e0, e3) = (add(&t10, &t13), sub(&t10, &t13));
    let (e1, e2) = (add(&t11, &t12), sub(&t11, &t12));

    let (z13, z10) = (add(&v[5], &v[3]), sub(&v[5], &v[3]));
    let (z11, z12) = (add(&v[1], &v[7]), sub(&v[1], &v[7]));
    let o7 = add(&z11, &z13);
    let t11 = zip(&z11, &z13, |a, b| (a - b) * std::f32::consts::SQRT_2);
    let z5 = zip(&z10, &z12, |a, b| (a + b) * 1.847_759);
    let t10 = zip(&z5, &z12, |z, a| z - a * 1.082_392_2);
    let t12 = zip(&z5, &z10, |z, a| z - a * 2.613_126);
    let o6 = sub(&t12, &o7);
    let o5 = sub(&t11, &o6);
    let o4 = sub(&t10, &o5);

    *v = [add(&e0, &o7), add(&e1, &o6), add(&e2, &o5), add(&e3, &o4), sub(&e3, &o4), sub(&e2, &o5), sub(&e1, &o6), sub(&e0, &o7)];
}

#[inline(always)]
fn transposed(v: &[Row; 8]) -> [Row; 8] {
    let mut out = [[0.0; 8]; 8];
    for (y, row) in v.iter().enumerate() {
        for (x, c) in row.iter().enumerate() {
            out[x][y] = *c;
        }
    }
    out
}

/// What gives, from the eight coefficients of a line of a block, the averages of its samples by
/// groups: `n` values out of 8.
fn averages(n: usize) -> Vec<Row> {
    let cos = |k: usize, over: f32| (k as f32 * std::f32::consts::PI / over).cos();
    let group = 8 / n;
    // The factors of the fast transform, already in the quantization table, taken out again.
    let mean = |x: usize, u: usize| (x * group..(x + 1) * group).map(|i| cos((2 * i + 1) * u, 16.0)).sum::<f32>() / group as f32 / cos(u, 16.0);
    (0..n).map(|x| std::array::from_fn(|u| mean(x, u))).collect()
}

struct Component {
    /// Blocks per unit, across and down.
    h: usize,
    v: usize,
    quant: usize,
    dc: usize,
    ac: usize,
    last_dc: i32,
    /// Samples around zero, whole units.
    plane: Vec<f32>,
    stride: usize,
    /// Values kept of each block, across and down, and what gives them when it is fewer than 8.
    kept: (usize, usize),
    means: (Vec<Row>, Vec<Row>),
}

/// Next block of a component, dequantized and transformed into its plane at `at`.
#[inline(always)]
fn block(bits: &mut Bits, c: &mut Component, dc: &Huffman, ac: &Huffman, quant: &[f32; 64], at: usize) {
    bits.fill();
    let n = u32::from(bits.code(dc)).min(15);
    c.last_dc = c.last_dc.wrapping_add(bits.signed(n));
    let mut coefs = [[0.0f32; 8]; 8];
    coefs[0][0] = c.last_dc as f32 * quant[0];
    let mut k = 1;
    let mut flat = true;
    while k < 64 {
        if bits.left < 32 {
            bits.fill();
        }
        let rs = bits.code(ac);
        let (run, size) = (usize::from(rs >> 4), u32::from(rs & 15));
        if size == 0 {
            if run != 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += run;
        let value = bits.signed(size);
        if k > 63 {
            break;
        }
        let to = usize::from(ZIGZAG[k]);
        coefs[to >> 3][to & 7] = value as f32 * quant[k];
        flat = false;
        k += 1;
    }
    let (stride, (across, down)) = (c.stride, c.kept);
    if flat || (across, down) == (1, 1) {
        for y in 0..down {
            c.plane[at + y * stride..][..across].fill(coefs[0][0]);
        }
        return;
    }
    if (across, down) != (8, 8) {
        for (y, line) in c.means.1.iter().enumerate() {
            let mut row = [0.0; 8];
            for (k, coefs) in line.iter().zip(&coefs) {
                row = zip(&row, coefs, |sum, v| sum + k * v);
            }
            for (out, means) in c.plane[at + y * stride..][..across].iter_mut().zip(&c.means.0) {
                *out = zip(&row, means, |a, b| a * b).iter().sum();
            }
        }
        return;
    }
    transform(&mut coefs);
    let mut rows = transposed(&coefs);
    transform(&mut rows);
    for (y, row) in transposed(&rows).iter().enumerate() {
        c.plane[at + y * stride..][..8].copy_from_slice(row);
    }
}

fn u16_at(data: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(*data.get(at)?) << 8 | usize::from(*data.get(at + 1)?))
}

/// The picture of a JPEG file, `by` times smaller (1, 2, 4 or 8), or `None` if it is not one FFmpeg
/// writes for a proxy.
pub fn decode(data: &[u8], by: usize) -> Option<Frame> {
    if data.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    let mut quants = [[0.0f32; 64]; 4];
    let mut huffs: [[Option<Huffman>; 4]; 2] = Default::default();
    let mut size = (0usize, 0usize);
    let mut components: Vec<(u8, Component)> = Vec::new();
    let mut restart = 0usize;
    let mut at = 2;
    loop {
        // Markers may be padded with 0xff.
        while data.get(at) == Some(&0xff) && data.get(at + 1) == Some(&0xff) {
            at += 1;
        }
        if *data.get(at)? != 0xff {
            return None;
        }
        let marker = *data.get(at + 1)?;
        let len = u16_at(data, at + 2)?;
        let seg = data.get(at + 4..at + 2 + len.max(2))?;
        at += 2 + len.max(2);
        match marker {
            0xdb => {
                let mut s = seg;
                while !s.is_empty() {
                    let (wide, id) = (s[0] >> 4 != 0, usize::from(s[0] & 15));
                    let step = if wide { 2 } else { 1 };
                    let table = s.get(1..1 + 64 * step)?;
                    let out = quants.get_mut(id)?;
                    for k in 0..64 {
                        let q = if wide { u16_at(table, 2 * k)? } else { usize::from(table[k]) };
                        // The factors of the transform, along each axis, and its 1/8.
                        const AXIS: [f32; 8] = [1.0, 1.387_039_8, 1.306_563, 1.175_875_6, 1.0, 0.785_694_96, 0.541_196_1, 0.275_899_4];
                        let to = usize::from(ZIGZAG[k]);
                        out[k] = q as f32 * AXIS[to >> 3] * AXIS[to & 7] / 8.0;
                    }
                    s = &s[1 + 64 * step..];
                }
            }
            0xc4 => {
                let mut s = seg;
                while !s.is_empty() {
                    let (class, id) = (usize::from(s[0] >> 4), usize::from(s[0] & 15));
                    let counts = s.get(1..17)?;
                    let n: usize = counts.iter().map(|c| usize::from(*c)).sum();
                    *huffs.get_mut(class)?.get_mut(id)? = Some(Huffman::new(counts, s.get(17..17 + n)?)?);
                    s = &s[17 + n..];
                }
            }
            0xdd => restart = u16_at(seg, 0)?,
            0xc0 => {
                if *seg.first()? != 8 {
                    return None;
                }
                size = (u16_at(seg, 3)?, u16_at(seg, 1)?);
                let n = usize::from(*seg.get(5)?);
                if size.0 == 0 || size.1 == 0 || !(n == 1 || n == 3) {
                    return None;
                }
                components.clear();
                for c in seg.get(6..6 + 3 * n)?.chunks_exact(3) {
                    let (h, v) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
                    // Alone, a component is not interleaved: one block per unit.
                    let (h, v) = if n == 1 { (1, 1) } else { (h, v) };
                    if !(1..=2).contains(&h) || !(1..=2).contains(&v) || c[2] > 3 {
                        return None;
                    }
                    components.push((c[0], Component { h, v, quant: usize::from(c[2]), dc: 0, ac: 0, last_dc: 0, plane: Vec::new(), stride: 0, kept: (8, 8), means: Default::default() }));
                }
            }
            // Other kinds of JPEG (progressive…).
            0xc1..=0xcf => return None,
            0xda => {
                let n = usize::from(*seg.first()?);
                if components.is_empty() || n != components.len() {
                    return None;
                }
                for c in seg.get(1..1 + 2 * n)?.chunks_exact(2) {
                    let (_, comp) = components.iter_mut().find(|(id, _)| *id == c[0])?;
                    (comp.dc, comp.ac) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
                }
                break;
            }
            _ => {}
        }
    }
    let mut comps: Vec<Component> = components.into_iter().map(|(_, c)| c).collect();
    let (hmax, vmax) = (comps.iter().map(|c| c.h).max()?, comps.iter().map(|c| c.v).max()?);
    // Only the chroma is reduced, both components alike.
    if comps[0].h != hmax || comps[0].v != vmax || (comps.len() == 3 && (comps[1].h, comps[1].v) != (comps[2].h, comps[2].v)) {
        return None;
    }
    let (across, down) = (size.0.div_ceil(8 * hmax), size.1.div_ceil(8 * vmax));
    let by = [1, 2, 4, 8].into_iter().rfind(|n| *n <= by).unwrap_or(1);
    for c in &mut comps {
        // The reduced chroma has its values already, as far as it has enough of them.
        c.kept = ((8 / by * (hmax / c.h)).min(8), (8 / by * (vmax / c.v)).min(8));
        c.means = (averages(c.kept.0), averages(c.kept.1));
        c.stride = across * c.h * c.kept.0;
        c.plane = vec![0.0; c.stride * down * c.v * c.kept.1];
    }

    // The scan without its stuffed zeros, cut at its restart markers.
    let mut clean = Vec::with_capacity(data.len() - at);
    let mut cuts = Vec::new();
    let mut rest = &data[at..];
    while let Some(i) = rest.iter().position(|b| *b == 0xff) {
        clean.extend_from_slice(&rest[..i]);
        match rest.get(i + 1) {
            Some(0) => clean.push(0xff),
            Some(0xd0..=0xd7) => cuts.push(clean.len()),
            _ => {
                rest = &[];
                break;
            }
        }
        rest = &rest[i + 2..];
    }
    clean.extend_from_slice(rest);
    cuts.push(clean.len());

    let units = across * down;
    let per_part = if restart == 0 { units } else { restart };
    let mut from = 0;
    for (part, to) in cuts.into_iter().enumerate() {
        let mut bits = Bits::new(&clean[from..to]);
        from = to;
        for c in &mut comps {
            c.last_dc = 0;
        }
        for unit in part * per_part..((part + 1) * per_part).min(units) {
            let (ux, uy) = (unit % across, unit / across);
            for c in &mut comps {
                let (dc, ac) = (huffs[0].get(c.dc)?.as_ref()?, huffs[1].get(c.ac)?.as_ref()?);
                let quant = &quants[c.quant];
                for by in 0..c.v {
                    for bx in 0..c.h {
                        let at = (uy * c.v + by) * c.kept.1 * c.stride + (ux * c.h + bx) * c.kept.0;
                        block(&mut bits, c, dc, ac, quant, at);
                    }
                }
            }
        }
    }
    Some(picture(&comps, (size.0.div_ceil(by), size.1.div_ceil(by))))
}

/// Colors of the picture (video levels, BT.601), the reduced chroma spread smoothly.
fn picture(comps: &[Component], (width, height): (usize, usize)) -> Frame {
    // Planes are centered on 128, black is at 16.
    const BLACK: f32 = 112.0;
    const LUMA: f32 = 1.0 / 219.0;
    const CHROMA: f32 = 1.0 / 224.0;
    let mut pixels = Vec::with_capacity(width * height);
    let luma = &comps[0];
    let (mut cb, mut cr) = (vec![0.0f32; width + 2], vec![0.0f32; width + 2]);
    for y in 0..height {
        let l = &luma.plane[y * luma.stride..][..width];
        if comps.len() < 3 {
            pixels.extend(l.iter().map(|v| {
                let v = ((v + BLACK) * LUMA).clamp(0.0, 1.0);
                Rgba { r: v, g: v, b: v, a: 1.0 }
            }));
            continue;
        }
        for (c, out) in [(&comps[1], &mut cb), (&comps[2], &mut cr)] {
            let (halved_x, halved_y) = (c.h * c.kept.0 < luma.h * luma.kept.0, c.v * c.kept.1 < luma.v * luma.kept.1);
            let (cw, ch) = (if halved_x { width.div_ceil(2) } else { width }, if halved_y { height.div_ceil(2) } else { height });
            let row = |r: usize| &c.plane[r.min(ch - 1) * c.stride..][..cw];
            // The line of chroma this one sits on, and the nearest other.
            let (near, far) = if halved_y { (y / 2, if y % 2 == 0 { (y / 2).saturating_sub(1) } else { y / 2 + 1 }) } else { (y, y) };
            let (near, far) = (row(near), row(far));
            if halved_x {
                let mut last = near[0] * 0.75 + far[0] * 0.25;
                for (x, pair) in out.chunks_exact_mut(2).enumerate().take(cw) {
                    let here = near[x] * 0.75 + far[x] * 0.25;
                    let next = if x + 1 < cw { near[x + 1] * 0.75 + far[x + 1] * 0.25 } else { here };
                    pair[0] = here * 0.75 + last * 0.25;
                    pair[1] = here * 0.75 + next * 0.25;
                    last = here;
                }
            } else {
                for ((o, n), f) in out.iter_mut().zip(near).zip(far) {
                    *o = n * 0.75 + f * 0.25;
                }
            }
        }
        pixels.extend(l.iter().zip(&cb).zip(&cr).map(|((l, b), r)| {
            let (l, b, r) = ((l + BLACK) * LUMA, b * CHROMA, r * CHROMA);
            Rgba {
                r: (l + 1.402 * r).clamp(0.0, 1.0),
                g: (l - 0.344_136_3 * b - 0.714_136_3 * r).clamp(0.0, 1.0),
                b: (l + 1.772 * b).clamp(0.0, 1.0),
                a: 1.0,
            }
        }));
    }
    Frame::from_pixels(width as u32, height as u32, pixels)
}

/// Next picture of a stream of JPEG files one after another (`-f mjpeg`); `None` at its end.
pub fn read_one(from: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "not a JPEG stream");
    let mut out = vec![0; 2];
    if from.fill_buf()?.is_empty() {
        return Ok(None);
    }
    from.read_exact(&mut out)?;
    if out != [0xff, 0xd8] {
        return Err(bad());
    }
    loop {
        let start = out.len();
        out.resize(start + 4, 0);
        from.read_exact(&mut out[start..])?;
        if out[start] != 0xff {
            return Err(bad());
        }
        let (marker, len) = (out[start + 1], u16_at(&out, start + 2).unwrap_or(0));
        if len < 2 {
            return Err(bad());
        }
        out.resize(start + 2 + len, 0);
        from.read_exact(&mut out[start + 4..])?;
        if marker == 0xda {
            break;
        }
    }
    // The scan: 0xff is followed by a zero or a restart marker, until the end of the picture.
    loop {
        from.read_until(0xff, &mut out)?;
        let mut next = [0u8];
        from.read_exact(&mut next)?;
        out.push(next[0]);
        if next[0] == 0xd9 {
            return Ok(Some(out));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transform_of_one_coefficient_is_its_cosine() {
        // Coefficient (u = 3 across, v = 2 down) alone: the product of two cosines.
        let axis = [1.0, 1.387_039_8, 1.306_563, 1.175_875_6, 1.0, 0.785_694_96, 0.541_196_1, 0.275_899_4f32];
        let mut v = [[0.0f32; 8]; 8];
        v[2][3] = 100.0 * axis[2] * axis[3] / 8.0;
        transform(&mut v);
        let mut v = transposed(&v);
        transform(&mut v);
        let v = transposed(&v);
        for (y, row) in v.iter().enumerate() {
            for (x, got) in row.iter().enumerate() {
                let cos = |i: usize, k: usize| ((2 * i + 1) as f32 * k as f32 * std::f32::consts::PI / 16.0).cos();
                let want = 100.0 / 4.0 * cos(x, 3) * cos(y, 2);
                assert!((got - want).abs() < 1e-3, "({x}, {y}): {got}, {want}");
            }
        }
    }

    #[test]
    fn damaged_data_never_panics() {
        assert!(decode(&[], 1).is_none());
        assert!(decode(&[0xff, 0xd8, 0xff], 1).is_none());
        // A picture of 16 × 16 in gray whose tables are right, its scan cut or filled with noise.
        let mut head = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
        head.extend([1u8; 64]);
        head.extend([0xff, 0xc0, 0, 11, 8, 0, 16, 0, 16, 1, 1, 0x11, 0]);
        for class in [0x00, 0x10] {
            head.extend([0xff, 0xc4, 0, 19 + 3, class, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0xf0]);
        }
        head.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0]);
        let (mut noise, mut seen) = (1u32, 0);
        for len in 0..200 {
            let mut data = head.clone();
            data.extend((0..len).map(|_| {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (noise >> 24) as u8
            }));
            let whole = decode(&data, 1).unwrap();
            assert_eq!(whole.size(), (16, 16), "{len}");
            // Read smaller: the averages of the whole one (inside the levels, which are cut off).
            for by in [2u32, 4, 8] {
                let small = decode(&data, by as usize).unwrap();
                assert_eq!(small.size(), (16 / by, 16 / by));
                for (x, y) in (0..16 / by).flat_map(|x| (0..16 / by).map(move |y| (x, y))) {
                    let all: Vec<f32> = (0..by * by).map(|k| whole.get(x * by + k % by, y * by + k / by).r).collect();
                    if all.iter().all(|v| *v > 0.0 && *v < 1.0) {
                        seen += 1;
                        let (got, want) = (small.get(x, y).r, all.iter().sum::<f32>() / all.len() as f32);
                        assert!((got - want).abs() < 1e-4, "{by}: {got}, {want}");
                    }
                }
            }
        }
        assert!(seen > 1000, "{seen}");
        for cut in 0..head.len() {
            let _ = decode(&head[..cut], 1 + cut % 9);
        }
    }
}
