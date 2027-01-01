//! What the scopes measure on a rendered picture: waveform, RGB parade, vectorscope, histogram.
//!
//! The picture is read as it is computed, in floating point and every pixel of it: levels finer than
//! the 8 bits of a screen, and what goes past white or under black, which the file will not have.
//!
//! [`Plan::count`] counts the pixels by column and level; the graphics card does the same where the
//! picture is (`measure`, in `wgsl/display.wgsl`). [`Plan::measure`] makes the light of each point of
//! the scopes from these counts, on the processor in both cases: only the counts come back from the
//! card, not the picture.
//!
//! SDR: a level is the value of the picture (0 black, 1 white). HDR: its luminance on the PQ scale.

use crate::color::Hdr;

/// The scopes to measure, as bits.
pub const WAVEFORM: u8 = 1;
pub const PARADE: u8 = 2;
pub const VECTOR: u8 = 4;
pub const HISTOGRAM: u8 = 8;

/// Levels of a waveform.
pub const ROWS: usize = 512;
/// Columns of a waveform at most, and of each color of a parade.
const COLUMNS: usize = 512;
const PART: usize = 256;
/// Side of the vectorscope, and cells from its center for a chrominance of 0.5.
pub const SIDE: usize = 512;
pub const REACH: f32 = 240.0;
/// Levels of a histogram.
pub const BINS: usize = 256;
/// Share of the 8-bit levels under which a pixel is black, over which it is white, once rounded.
const HALF_STEP: f32 = 0.5 / 255.0;

/// The lowest and highest levels a waveform shows: a little more than black and white in SDR.
pub fn span(hdr: bool) -> (f32, f32) {
    if hdr { (0.0, 1.0) } else { (-0.05, 1.15) }
}

/// What to count on a picture, and where each count goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    w: u32,
    h: u32,
    hdr: Option<Hdr>,
    wanted: u8,
    columns: usize,
    part: usize,
    /// Where the counts of each scope start.
    starts: [usize; 4],
    len: usize,
}

impl Plan {
    pub fn new(w: u32, h: u32, hdr: Option<&Hdr>, wanted: u8) -> Plan {
        // As many columns of the picture in each: where some had one more, they would be brighter, and
        // the scope striped.
        let even = |most: usize| (w as usize).div_ceil((w as usize).div_ceil(most).max(1)).max(1);
        let (columns, part) = (even(COLUMNS), even(PART));
        let sizes = [(WAVEFORM, columns * ROWS), (PARADE, 3 * part * ROWS), (VECTOR, SIDE * SIDE), (HISTOGRAM, 4 * BINS + 2)];
        let mut len = 0;
        let starts = sizes.map(|(bit, size)| {
            let start = len;
            len += if wanted & bit != 0 { size } else { 0 };
            start
        });
        Plan { w, h, hdr: hdr.copied(), wanted, columns, part, starts, len }
    }

    /// How many counts there are.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The level of white: what goes past it is cut in the file.
    fn white(&self) -> f32 {
        self.hdr.map_or(1.0, |h| Hdr::pq_signal(h.peak))
    }

    /// Settings of the `measure` pass.
    pub fn params(&self) -> Vec<f32> {
        let (low, high) = span(self.hdr.is_some());
        let (hdr, room) = self.hdr.map_or((0.0, 1.0), |h| (1.0, h.preview_span()));
        let mut p = vec![self.w as f32, self.h as f32, hdr, room, self.white(), self.wanted as f32, high, 1.0 / (high - low), self.columns as f32, self.part as f32];
        p.extend(self.starts.map(|s| s as f32));
        p
    }

    /// Levels (red, green, blue) of a pixel of the picture, and its color as the screen shows it.
    pub fn levels(&self, c: [f32; 3]) -> ([f32; 3], [f32; 3]) {
        match &self.hdr {
            Some(h) => (c.map(|v| Hdr::pq_signal(Hdr::nits(v))), h.to_sdr(c)),
            None => (c, c),
        }
    }

    /// Counts the pixels: `pixel` gives the levels of each and its color on the screen ([`Plan::levels`]).
    pub fn count(&self, pixel: impl Fn(usize) -> ([f32; 3], [f32; 3]) + Sync) -> Vec<u32> {
        let (w, h) = (self.w as usize, self.h as usize);
        let threads = (w * h / 200_000).clamp(1, std::thread::available_parallelism().map_or(1, |n| n.get()).min(8));
        let band = h.div_ceil(threads).max(1);
        let work = |from: usize| {
            let mut counts = vec![0u32; self.len];
            for y in from..(from + band).min(h) {
                for x in 0..w {
                    self.add(&mut counts, x, pixel(y * w + x));
                }
            }
            counts
        };
        let mut parts: Vec<Vec<u32>> = std::thread::scope(|s| {
            let others: Vec<_> = (1..threads).map(|k| s.spawn(move || work(k * band))).collect();
            let mut parts = vec![work(0)];
            parts.extend(others.into_iter().map(|t| t.join().expect("counting pixels")));
            parts
        });
        let mut counts = parts.swap_remove(0);
        for part in parts {
            counts.iter_mut().zip(part).for_each(|(a, b)| *a += b);
        }
        counts
    }

    fn add(&self, counts: &mut [u32], x: usize, (levels, shown): ([f32; 3], [f32; 3])) {
        let (w, [waveform, parade, vector, histogram]) = (self.w as usize, self.starts);
        let (low, high) = span(self.hdr.is_some());
        let row = |v: f32| ((high - v) / (high - low) * (ROWS - 1) as f32 + 0.5).clamp(0.0, (ROWS - 1) as f32) as usize;
        let y = luma(levels);
        if self.wanted & WAVEFORM != 0 {
            counts[waveform + row(y) * self.columns + x * self.columns / w] += 1;
        }
        if self.wanted & PARADE != 0 {
            for (c, v) in levels.into_iter().enumerate() {
                counts[parade + row(v) * 3 * self.part + c * self.part + x * self.part / w] += 1;
            }
        }
        if self.wanted & VECTOR != 0 {
            let (cb, cr) = chroma(shown);
            let at = |v: f32| (SIDE as f32 / 2.0 + v * 2.0 * REACH + 0.5).clamp(0.0, (SIDE - 1) as f32) as usize;
            counts[vector + at(-cr) * SIDE + at(cb)] += 1;
        }
        if self.wanted & HISTOGRAM != 0 {
            let bin = |v: f32| (v * (BINS - 1) as f32 + 0.5).clamp(0.0, (BINS - 1) as f32) as usize;
            for (c, v) in levels.into_iter().chain([y]).enumerate() {
                counts[histogram + c * BINS + bin(v)] += 1;
            }
            let most = levels[0].max(levels[1]).max(levels[2]);
            counts[histogram + 4 * BINS] += (most >= self.white() - HALF_STEP) as u32;
            counts[histogram + 4 * BINS + 1] += (most <= HALF_STEP) as u32;
        }
    }

    /// The scopes, from the counts.
    pub fn measure(&self, counts: &[u32]) -> Measure {
        let on = |bit: u8, k: usize| (self.wanted & bit != 0).then(|| &counts[self.starts[k]..]);
        let pixels = (self.w * self.h).max(1) as f32;
        Measure {
            wanted: self.wanted,
            waveform: on(WAVEFORM, 0).map(|c| Trace::levels(c, self.columns, pixels / self.columns as f32)),
            parade: on(PARADE, 1).map(|c| Trace::levels(c, 3 * self.part, pixels / self.part as f32)),
            vector: on(VECTOR, 2).map(|c| Trace::colors(c, pixels)),
            histogram: on(HISTOGRAM, 3).map(|c| Histogram {
                bins: [0, 1, 2, 3].map(|k| c[k * BINS..(k + 1) * BINS].to_vec()),
                white: c[4 * BINS] as f32 / pixels,
                black: c[4 * BINS + 1] as f32 / pixels,
            }),
        }
    }
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// (Cb, Cr) of a color, each in −0.5..0.5.
pub fn chroma(c: [f32; 3]) -> (f32, f32) {
    let y = luma(c);
    ((c[2] - y) / 1.8556, (c[0] - y) / 1.5748)
}

/// The scopes of a picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    wanted: u8,
    pub waveform: Option<Trace>,
    /// Red, green and blue side by side.
    pub parade: Option<Trace>,
    pub vector: Option<Trace>,
    pub histogram: Option<Histogram>,
}

impl Measure {
    /// Are all the scopes of `wanted` there?
    pub fn has(&self, wanted: u8) -> bool {
        self.wanted & wanted == wanted
    }
}

/// How many pixels are at each level.
#[derive(Clone, Debug, PartialEq)]
pub struct Histogram {
    /// Red, green, blue, luminance.
    pub bins: [Vec<u32>; 4],
    /// Share of the pixels with a component at white or past it, and of those that are black.
    pub white: f32,
    pub black: f32,
}

/// A scope as it is lit: 0 to 255 at each point, from the top left.
#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    pub w: usize,
    pub h: usize,
    pub light: Vec<u8>,
}

/// Share of a cell in those above and under it, and in itself: levels of 8 bits fall on one row out of
/// two, and would show as lines.
const SOFT: [f32; 3] = [0.25, 0.5, 0.25];

/// The counts with each row spread a little over its neighbors.
fn soften(counts: &[u32], w: usize, h: usize, weights: &[f32; 3]) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    for (y, row) in out.chunks_mut(w).enumerate() {
        for (k, weight) in weights.iter().enumerate() {
            let from = y as isize + k as isize - 1;
            if (0..h as isize).contains(&from) {
                let from = &counts[from as usize * w..][..w];
                row.iter_mut().zip(from).for_each(|(o, n)| *o += *n as f32 * weight);
            }
        }
    }
    out
}

/// The light of each density (pixels per cell): `full` of them are as bright as it gets, a lone pixel
/// (`lone` of it left in its cell) still shows.
fn lit(density: &[f32], full: f32, power: f32, least: f32, lone: f32) -> Vec<u8> {
    const N: usize = 1024;
    // Read by the square root: most densities are far below the brightest.
    let table: Vec<f32> = (0..=N).map(|i| ((i as f32 / N as f32).powi(2)).powf(power)).collect();
    density
        .iter()
        .map(|&d| {
            if d <= 0.0 {
                return 0;
            }
            let v = table[((d / full).min(1.0).sqrt() * N as f32) as usize];
            (v.max(least * (d / lone).min(1.0)) * 255.0 + 0.5) as u8
        })
        .collect()
}

impl Trace {
    /// A waveform `w` columns wide; `pixels` of the picture fall in each.
    fn levels(counts: &[u32], w: usize, pixels: f32) -> Trace {
        let density = soften(counts, w, ROWS, &SOFT);
        // As bright as it gets: the pixels of a column spread over a quarter of the levels.
        let full = (pixels / (ROWS as f32 / 4.0)).max(SOFT[1]);
        Trace { w, h: ROWS, light: lit(&density, full, 0.45, 0.3, SOFT[1]) }
    }

    fn colors(counts: &[u32], pixels: f32) -> Trace {
        let density = soften(counts, SIDE, SIDE, &SOFT);
        // The same across.
        let mut both = vec![0.0f32; density.len()];
        for (out, row) in both.chunks_mut(SIDE).zip(density.chunks(SIDE)) {
            for x in 0..SIDE {
                let at = |x: usize| row.get(x).copied().unwrap_or(0.0);
                out[x] = 0.5 * row[x] + 0.25 * (at(x.wrapping_sub(1)) + at(x + 1));
            }
        }
        Trace { w: SIDE, h: SIDE, light: lit(&both, (pixels / 16_000.0).max(0.25), 0.5, 0.25, 0.25) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(w: u32, h: u32, hdr: Option<&Hdr>, f: impl Fn(usize, usize) -> [f32; 3] + Sync) -> Measure {
        let plan = Plan::new(w, h, hdr, WAVEFORM | PARADE | VECTOR | HISTOGRAM);
        plan.measure(&plan.count(|i| plan.levels(f(i % w as usize, i / w as usize))))
    }

    /// The middle of the places where `light` is the brightest.
    fn brightest(light: impl Iterator<Item = u8> + Clone) -> f32 {
        let top = light.clone().max().unwrap();
        let at: Vec<usize> = light.enumerate().filter(|(_, v)| *v == top).map(|(i, _)| i).collect();
        at.iter().sum::<usize>() as f32 / at.len() as f32
    }

    /// The level of the brightest rows of a column.
    fn level(t: &Trace, column: usize, hdr: bool) -> f32 {
        let (low, high) = span(hdr);
        high - brightest((0..t.h).map(|r| t.light[r * t.w + column])) / (t.h - 1) as f32 * (high - low)
    }

    #[test]
    fn levels_are_where_they_should_be_past_white_too() {
        let m = measure(64, 36, None, |x, _| if x < 32 { [0.5; 3] } else { [1.1, 0.25, -0.03] });
        let w = m.waveform.unwrap();
        assert!((level(&w, 5, false) - 0.5).abs() < 0.003);
        let p = m.parade.unwrap();
        let part = p.w / 3;
        for (c, want) in [1.1, 0.25, -0.03].into_iter().enumerate() {
            assert!((level(&p, c * part + part - 2, false) - want).abs() < 0.003, "component {c}");
        }
        let h = m.histogram.unwrap();
        assert_eq!((h.white, h.black), (0.5, 0.0));
        assert_eq!(h.bins[1].iter().sum::<u32>(), 64 * 36);
        // Far past the scale: on its edge, not lost.
        let far = measure(8, 8, None, |_, _| [4.0; 3]).waveform.unwrap();
        assert!(far.light[2] > 0);
    }

    #[test]
    fn a_plain_picture_is_as_bright_all_along() {
        for w in [320, 640, 854, 960, 1280, 1920, 3840] {
            let m = measure(w, 20, None, |_, _| [0.4; 3]);
            for t in [m.waveform.unwrap(), m.parade.unwrap()] {
                let row = (0..t.h).max_by_key(|r| t.light[r * t.w]).unwrap();
                let light = &t.light[row * t.w..][..t.w];
                // The last column may have less of an odd width.
                let uneven = light.iter().filter(|v| v.abs_diff(light[0]) > 3).count();
                assert!(t.w >= 240 && uneven <= 3, "{w}: {uneven} of {} columns", t.w);
            }
        }
    }

    #[test]
    fn hdr_levels_are_luminances() {
        let h = Hdr::default();
        let m = measure(64, 36, Some(&h), |x, _| [Hdr::value_of_nits(if x < 32 { 203.0 } else { 2000.0 }); 3]);
        let w = m.waveform.unwrap();
        assert!((level(&w, 5, true) - Hdr::pq_signal(203.0)).abs() < 0.003);
        // Past the peak: still read, and counted as cut.
        assert!((level(&w, 50, true) - Hdr::pq_signal(2000.0)).abs() < 0.003);
        assert_eq!(m.histogram.unwrap().white, 0.5);
    }

    #[test]
    fn colors_lean_toward_their_hue_and_greys_stay_in_the_middle() {
        let at = |c: [f32; 3]| {
            let t = measure(16, 16, None, |_, _| c).vector.unwrap();
            let across = (0..SIDE).map(|x| (0..SIDE).map(|y| t.light[y * SIDE + x]).max().unwrap()).collect::<Vec<_>>();
            (brightest(across.into_iter()), brightest(t.light.chunks(SIDE).map(|r| *r.iter().max().unwrap())))
        };
        let middle = SIDE as f32 / 2.0;
        assert_eq!(at([0.5; 3]), (middle, middle));
        let (x, y) = at([0.8, 0.0, 0.0]);
        assert!(x < middle && y < middle / 2.0, "red: {x}, {y}");
    }

    #[test]
    fn a_ramp_of_8_bits_leaves_no_dark_lines() {
        // One level per column, 256 of them: each column of the waveform has its own, and they
        // follow one another without a hole.
        let m = measure(1024, 64, None, |x, _| [(x / 4) as f32 / 255.0; 3]);
        let w = m.waveform.unwrap();
        let (low, high) = span(false);
        let row = |v: f32| ((high - v) / (high - low) * (ROWS - 1) as f32) as usize;
        for r in row(1.0)..=row(0.0) {
            assert!(w.light[r * w.w..(r + 1) * w.w].iter().any(|v| *v > 100), "row {r}");
        }
    }

    #[test]
    fn only_what_is_asked_for_is_measured() {
        let plan = Plan::new(32, 32, None, HISTOGRAM);
        assert_eq!(plan.len(), 4 * BINS + 2);
        let m = plan.measure(&plan.count(|_| ([0.0; 3], [0.0; 3])));
        assert!(m.has(HISTOGRAM) && !m.has(HISTOGRAM | VECTOR) && m.waveform.is_none());
        assert_eq!(m.histogram.unwrap().black, 1.0);
        assert!(Plan::new(32, 32, None, 0).is_empty());
    }
}
