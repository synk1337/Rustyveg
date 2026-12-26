//! What the shapes of a flare are too clean for ([`crate::flare`]): pictures that its elements lay in
//! the light.
//!
//! - **The diffraction star** ([`star`]): what a real lens draws around a strong light. The opening of
//!   the iris is drawn (its blades, the dust and the scratches on the glass), and light does the rest:
//!   far from a hole, it draws the Fourier transform of that hole, larger for red than for blue.
//!   Nothing here imitates a star: the branches, their fringes and the fine rays between them come out
//!   by themselves.
//! - **The dirt of a lens** ([`marks`]): grime, fingerprints, hairs, out of focus.
//! - **The pictures of the user** ([`rveg_core::pictures`]).
//!
//! They are made once and kept ([`made`]), in linear light, each in several sizes: a picture drawn
//! small is read from a small one, or it would shimmer.

use std::f32::consts::{PI, TAU};
use std::sync::{Arc, Mutex, PoisonError};

use crate::color::display_decode;
use crate::png;
use crate::secondary::par_chunks;
use crate::stylize::{hash3, unit};
use crate::transition::fbm_2d;

/// Longest side of a picture of the user, once brought in.
pub const LONGEST: u32 = 512;

/// A picture as the graphics card reads it: one number per pixel, three channels of eight bits, each
/// the fourth root of a light (from full to a ten-millionth of it).
#[derive(Debug, PartialEq)]
pub struct Texture {
    pub w: usize,
    pub h: usize,
    pub texels: Vec<f32>,
}

fn pack(c: [f32; 3]) -> f32 {
    let q = c.map(|v| (v.clamp(0.0, 1.0).sqrt().sqrt() * 255.0 + 0.5) as u32);
    (q[0] | q[1] << 8 | q[2] << 16) as f32
}

fn unpack(t: f32) -> [f32; 3] {
    let u = t as u32;
    [u & 255, u >> 8 & 255, u >> 16 & 255].map(|v| {
        let v = v as f32 / 255.0;
        v * v * v * v
    })
}

impl Texture {
    fn new(w: usize, h: usize, light: &[[f32; 3]]) -> Texture {
        Texture { w, h, texels: light.iter().map(|c| pack(*c)).collect() }
    }

    fn texel(&self, x: i32, y: i32) -> [f32; 3] {
        let (x, y) = (x.clamp(0, self.w as i32 - 1) as usize, y.clamp(0, self.h as i32 - 1) as usize);
        unpack(self.texels[y * self.w + x])
    }

    /// Its light at (`u`, `v`), 0 to 1 across and down (`of_texture`).
    pub fn at(&self, u: f32, v: f32) -> [f32; 3] {
        let (x, y) = (u * self.w as f32 - 0.5, v * self.h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let (a, b, c, d) = (self.texel(x0, y0), self.texel(x0 + 1, y0), self.texel(x0, y0 + 1), self.texel(x0 + 1, y0 + 1));
        std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * fx) * (1.0 - fy) + (c[i] + (d[i] - c[i]) * fx) * fy)
    }
}

/// A picture in its different sizes, the largest first.
#[derive(Debug, PartialEq)]
pub struct Matter {
    pub levels: Vec<Texture>,
}

impl Matter {
    fn new(w: usize, h: usize, light: Vec<[f32; 3]>) -> Matter {
        let mut levels = vec![Texture::new(w, h, &light)];
        let (mut w, mut h, mut light) = (w, h, light);
        while w.min(h) > 8 {
            let (w2, h2) = (w / 2, h / 2);
            let mut half = Vec::with_capacity(w2 * h2);
            for y in 0..h2 {
                for x in 0..w2 {
                    let at = |i: usize, j: usize| light[(2 * y + j) * w + 2 * x + i];
                    let four = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
                    half.push(std::array::from_fn(|k| four.iter().map(|c| c[k]).sum::<f32>() / 4.0));
                }
            }
            (w, h, light) = (w2, h2, half);
            levels.push(Texture::new(w, h, &light));
        }
        Matter { levels }
    }

    /// Which of its sizes to read when it is drawn `across` pixels wide.
    pub fn level(&self, across: f32) -> usize {
        self.levels.iter().rposition(|t| t.w as f32 >= across * 0.9).unwrap_or(0)
    }

    /// Its width over its height.
    pub fn ratio(&self) -> f32 {
        self.levels[0].w as f32 / self.levels[0].h as f32
    }
}

/// What a picture is made from. Whole numbers: it is made again only when one of them moves.
#[derive(Clone, Debug, PartialEq)]
pub enum Recipe {
    /// The blades of the iris, their roundness (%), the dust on the glass (%), how far the rays show
    /// (%), the draw.
    Star { blades: u32, roundness: u32, dust: u32, reach: u32, seed: u32 },
    /// The dirt, how much (%), how large (%), the draw, the width of the picture over its height (%).
    Marks { kind: Dirt, amount: u32, grain: u32, seed: u32, ratio: u32 },
    /// One of the user's: its name in [`rveg_core::pictures`].
    Own(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dirt {
    Grime,
    Fingerprints,
    Hairs,
}

/// How many are kept.
const KEPT: usize = 24;
type Shelf = Vec<(Recipe, Option<Arc<Matter>>)>;
static MADE: Mutex<Shelf> = Mutex::new(Vec::new());

/// The picture that `recipe` makes, made now if it was not yet. `None`: one of the user's that is not
/// there.
pub fn made(recipe: &Recipe) -> Option<Arc<Matter>> {
    let shelf = || MADE.lock().unwrap_or_else(PoisonError::into_inner);
    {
        let mut all = shelf();
        if let Some(i) = all.iter().position(|(r, _)| r == recipe) {
            // The last one used, last.
            let one = all.remove(i);
            all.push(one);
            return all.last().and_then(|(_, m)| m.clone());
        }
    }
    let new = match recipe {
        Recipe::Star { blades, roundness, dust, reach, seed } => Some(star(*blades, *roundness as f32 / 100.0, *dust as f32 / 100.0, *reach as f32 / 100.0, *seed)),
        Recipe::Marks { kind, amount, grain, seed, ratio } => Some(marks(*kind, *amount as f32 / 100.0, *grain as f32 / 100.0, *seed, *ratio as f32 / 100.0)),
        // Not kept if it is not there: it may come.
        Recipe::Own(name) => Some(own(&rveg_core::pictures::get(name)?)?),
    }
    .map(Arc::new);
    let mut all = shelf();
    if all.len() >= KEPT {
        all.remove(0);
    }
    all.push((recipe.clone(), new.clone()));
    new
}

/// A picture of the user, as kept with the project (a PNG file).
fn own(file: &[u8]) -> Option<Matter> {
    let (w, h, rgb) = png::decode_rgb8(file, (LONGEST * LONGEST) as usize)?;
    if w < 2 || h < 2 {
        return None;
    }
    let light = rgb.chunks_exact(3).map(|c| std::array::from_fn(|i| display_decode(c[i] as f32 / 255.0))).collect();
    Some(Matter::new(w as usize, h as usize, light))
}

/// `rgb` (`w` × `h` pixels) made small enough, as a PNG file for [`rveg_core::pictures::keep`].
pub fn small(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let k = (w.max(h) as f32 / LONGEST as f32).max(1.0);
    let (w2, h2) = (((w as f32 / k).round() as u32).max(2), ((h as f32 / k).round() as u32).max(2));
    if (w2, h2) == (w, h) {
        return png::encode_rgb8(w, h, rgb);
    }
    let mut out = Vec::with_capacity((w2 * h2 * 3) as usize);
    for y in 0..h2 {
        for x in 0..w2 {
            // Every pixel it covers, in linear light.
            let span = |i: u32, n: u32, n2: u32| {
                let from = (i as u64 * n as u64 / n2 as u64) as u32;
                (from, (((i as u64 + 1) * n as u64).div_ceil(n2 as u64) as u32).clamp(from + 1, n.max(from + 1)))
            };
            let ((x0, x1), (y0, y1)) = (span(x, w, w2), span(y, h, h2));
            let mut sum = [0f32; 3];
            for j in y0..y1.min(h) {
                for i in x0..x1.min(w) {
                    let at = (j as usize * w as usize + i as usize) * 3;
                    for (s, v) in sum.iter_mut().zip(&rgb[at..at + 3]) {
                        *s += display_decode(*v as f32 / 255.0);
                    }
                }
            }
            let n = ((x1.min(w) - x0.min(w)) * (y1.min(h) - y0.min(h))).max(1) as f32;
            out.extend(sum.map(|s| (crate::color::display_encode(s / n) * 255.0 + 0.5) as u8));
        }
    }
    png::encode_rgb8(w2, h2, &out)
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Random numbers of [0, 1), one after another.
struct Dice(u32, u32);

impl Dice {
    fn roll(&mut self) -> f32 {
        self.1 += 1;
        unit(hash3(self.1, self.0, 0x0F1A_4E11))
    }

    fn between(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.roll()
    }
}

// ---------------------------------------------------------------------------------------------
// The diffraction star

/// Side of the opening's picture, and of the star's.
const N: usize = 512;
/// Half size of the opening, over that of its picture: the room left makes the star fine.
const OPENING: f32 = 0.42;
/// How many colors the light is made of.
const COLORS: usize = 24;

/// How much light the iris lets through, dust and scratches on it.
fn opening(blades: u32, roundness: f32, dust: f32, seed: u32) -> Vec<f32> {
    let mut dice = Dice(seed, 0);
    let mut out = vec![0f32; N * N];
    let place = |i: usize| ((i as f32 + 0.5) / N as f32 * 2.0 - 1.0) / OPENING;
    let edge = N as f32 * OPENING * 0.5;
    let step = TAU / blades.max(1) as f32;
    for (k, v) in out.iter_mut().enumerate() {
        let (x, y) = (place(k % N), place(k / N));
        let r = x.hypot(y);
        let q = if blades >= 3 {
            let a = y.atan2(x);
            let off = a - step * (a / step + 0.5).floor();
            let flat = r * off.cos() / (step * 0.5).cos();
            flat + (r - flat) * roundness
        } else {
            r
        };
        *v = ((1.0 - q) * edge / 1.2 + 0.5).clamp(0.0, 1.0);
    }
    // What is on the glass holds light back, where it is.
    let mut hide = |x0: f32, x1: f32, y0: f32, y1: f32, cover: &dyn Fn(f32, f32) -> f32| {
        let cell = |v: f32| ((v * OPENING + 1.0) * 0.5 * N as f32).clamp(0.0, N as f32) as usize;
        for j in cell(y0)..(cell(y1) + 1).min(N) {
            for i in cell(x0)..(cell(x1) + 1).min(N) {
                out[j * N + i] *= 1.0 - cover(place(i), place(j)).clamp(0.0, 1.0);
            }
        }
    };
    for _ in 0..(110.0 * dust) as u32 {
        let (x, y) = (dice.between(-1.0, 1.0), dice.between(-1.0, 1.0));
        let (r, flat, dark) = (0.006 + 0.03 * dice.roll().powi(3), 1.0 + dice.roll(), dice.between(0.3, 1.0));
        hide(x - r - 0.02, x + r + 0.02, y - r - 0.02, y + r + 0.02, &|px, py| ((r - (px - x).hypot((py - y) * flat)) / 0.01 + 0.5).clamp(0.0, 1.0) * dark);
    }
    for _ in 0..(30.0 * dust) as u32 {
        let (x, y, a) = (dice.between(-1.0, 1.0), dice.between(-1.0, 1.0), dice.between(0.0, PI));
        let (long, wide) = (0.1 + 0.7 * dice.roll().powi(2), 0.004 + 0.004 * dice.roll());
        let (bend, dark) = (dice.between(-0.15, 0.15), dice.between(0.4, 1.0));
        let (sin, cos) = a.sin_cos();
        hide(x - long, x + long, y - long, y + long, &|px, py| {
            let (u, v) = ((px - x) * cos + (py - y) * sin, (py - y) * cos - (px - x) * sin);
            if u.abs() > long { 0.0 } else { ((wide - (v + bend * u * u).abs()) / 0.008 + 0.5).clamp(0.0, 1.0) * dark }
        });
    }
    out
}

/// Fourier transform of a row, in place.
fn fourier(re: &mut [f32], im: &mut [f32], turns: &[(f32, f32)]) {
    let n = re.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (half, skip) = (len / 2, n / len);
        for start in (0..n).step_by(len) {
            for k in 0..half {
                let (cos, sin) = turns[k * skip];
                let (a, b) = (start + k, start + k + half);
                let (x, y) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                (re[a], im[a]) = (re[a] + x, im[a] + y);
            }
        }
        len *= 2;
    }
}

/// How bright the light that went through `hole` is far behind it, the middle in the middle.
fn far(hole: Vec<f32>) -> Vec<f32> {
    let turns: Vec<(f32, f32)> = (0..N / 2).map(|k| ((k as f32 * TAU / N as f32).cos(), -(k as f32 * TAU / N as f32).sin())).collect();
    // Rows, then columns: two halves of each number side by side.
    let rows = |data: &mut Vec<f32>| {
        par_chunks(data, 2 * N, |_, part| {
            for row in part.chunks_exact_mut(2 * N) {
                let (re, im) = row.split_at_mut(N);
                fourier(re, im, &turns);
            }
        });
    };
    let turned = |data: &[f32]| {
        let mut out = vec![0f32; data.len()];
        for y in 0..N {
            for x in 0..N {
                out[x * 2 * N + y] = data[y * 2 * N + x];
                out[x * 2 * N + N + y] = data[y * 2 * N + N + x];
            }
        }
        out
    };
    let mut data = vec![0f32; 2 * N * N];
    for (row, from) in data.chunks_exact_mut(2 * N).zip(hole.chunks_exact(N)) {
        row[..N].copy_from_slice(from);
    }
    rows(&mut data);
    let mut data = turned(&data);
    rows(&mut data);
    let mut out = vec![0f32; N * N];
    let mut sum = 0f64;
    for y in 0..N {
        for x in 0..N {
            let (re, im) = (data[x * 2 * N + y], data[x * 2 * N + N + y]);
            let v = re * re + im * im;
            sum += v as f64;
            out[((y + N / 2) % N) * N + (x + N / 2) % N] = v;
        }
    }
    out.iter_mut().for_each(|v| *v = (*v as f64 / sum) as f32);
    out
}

/// The star that a strong point of light draws through an iris, dust and scratches on the glass.
pub fn star(blades: u32, roundness: f32, dust: f32, reach: f32, seed: u32) -> Matter {
    let white = far(opening(blades, roundness, dust, seed));
    let read = |x: f32, y: f32| {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (i, j) = ((x0 as usize).min(N - 2), (y0 as usize).min(N - 2));
        let at = |i: usize, j: usize| white[j * N + i];
        (at(i, j) * (1.0 - fx) + at(i + 1, j) * fx) * (1.0 - fy) + (at(i, j + 1) * (1.0 - fx) + at(i + 1, j + 1) * fx) * fy
    };
    // From violet to red, and what each brings to the three channels.
    let colors: Vec<(f32, [f32; 3])> = (0..COLORS)
        .map(|k| {
            let u = k as f32 / (COLORS - 1) as f32;
            (0.55 / (1.0 + (u - 0.5) * 0.62), crate::flare::spectral(u))
        })
        .collect();
    let mut whole = [0f32; 3];
    for (_, c) in &colors {
        (0..3).for_each(|i| whole[i] += c[i]);
    }
    let gain = 10f32.powf(3.3 + 2.4 * reach);
    let mut out = vec![[0f32; 3]; N * N];
    par_chunks(&mut out, N, |start, part| {
        for (k, px) in part.iter_mut().enumerate() {
            let (x, y) = (((start + k) % N) as f32 - N as f32 * 0.5, ((start + k) / N) as f32 - N as f32 * 0.5);
            // It ends before the edge of its picture.
            let r = x.hypot(y) / (N as f32 * 0.5);
            let fade = 1.0 - smooth((r - 0.45) / 0.54);
            if fade <= 0.0 {
                continue;
            }
            let mut sum = [0f32; 3];
            for (k, c) in &colors {
                let v = read(x * k + N as f32 * 0.5, y * k + N as f32 * 0.5) * k * k;
                (0..3).for_each(|i| sum[i] += v * c[i]);
            }
            *px = std::array::from_fn(|i| (1.0 - (-sum[i] / whole[i] * gain).exp()) * fade);
        }
    });
    Matter::new(N, N, out)
}

// ---------------------------------------------------------------------------------------------
// The dirt of the lens

/// Pixels of a picture of dirt: out of focus, it needs no more.
const ROOM: f32 = 230_000.0;

/// The dirt on a lens seen in full light, for a picture `ratio` times as wide as it is high.
pub fn marks(kind: Dirt, amount: f32, grain: f32, seed: u32, ratio: f32) -> Matter {
    let ratio = ratio.clamp(0.2, 5.0);
    let (w, h) = (((ROOM * ratio).sqrt() as usize).max(16), ((ROOM / ratio).sqrt() as usize).max(16));
    let mut sheet = Sheet { w, h, light: vec![[0f32; 3]; w * h] };
    let mut dice = Dice(seed.wrapping_mul(131).wrapping_add(kind as u32), 0);
    match kind {
        Dirt::Grime => grime(&mut sheet, &mut dice, amount, grain),
        Dirt::Fingerprints => fingerprints(&mut sheet, &mut dice, amount, grain),
        Dirt::Hairs => hairs(&mut sheet, &mut dice, (4.0 + 26.0 * amount) as u32, grain, 0.9),
    }
    let light = sheet.light.into_iter().map(|c| c.map(|v| 1.0 - (-v).exp())).collect();
    Matter::new(w, h, light)
}

/// What the dirt is drawn on. Places and sizes are in heights of the picture.
struct Sheet {
    w: usize,
    h: usize,
    light: Vec<[f32; 3]>,
}

impl Sheet {
    fn wide(&self) -> f32 {
        self.w as f32 / self.h as f32
    }

    /// Adds `f` of the place (from `x`, `y`) within the box of half sizes `rx`, `ry`.
    fn add(&mut self, x: f32, y: f32, rx: f32, ry: f32, tint: [f32; 3], f: impl Fn(f32, f32) -> f32) {
        let n = self.h as f32;
        let span = |c: f32, r: f32, most: usize| (((c - r) * n).floor().max(0.0) as usize, (((c + r) * n).ceil().max(0.0) as usize).min(most));
        let ((x0, x1), (y0, y1)) = (span(x, rx, self.w), span(y, ry, self.h));
        for j in y0..y1 {
            for i in x0..x1 {
                let v = f((i as f32 + 0.5) / n - x, (j as f32 + 0.5) / n - y);
                if v > 0.0 {
                    let px = &mut self.light[j * self.w + i];
                    (0..3).for_each(|k| px[k] += v * tint[k]);
                }
            }
        }
    }
}

/// Barely colored: dust is grey, grease a little warm.
fn tinted(dice: &mut Dice, warm: f32) -> [f32; 3] {
    let w = dice.between(-0.4, 1.0) * warm;
    [1.0 + 0.12 * w, 1.0, 1.0 - 0.16 * w]
}

fn grime(sheet: &mut Sheet, dice: &mut Dice, amount: f32, grain: f32) {
    let wide = sheet.wide();
    // Dirt gathers: a few places have most of it.
    let heaps: Vec<[f32; 3]> = (0..6).map(|_| [dice.between(0.0, wide), dice.between(0.0, 1.0), dice.between(0.08, 0.35)]).collect();
    let place = |dice: &mut Dice| {
        if dice.roll() < 0.45 {
            return (dice.between(0.0, wide), dice.roll());
        }
        let [x, y, r] = heaps[(dice.roll() * 6.0) as usize % 6];
        let (a, d) = (dice.roll() * TAU, r * (-2.0 * dice.roll().max(1e-4).ln()).sqrt() * 0.7);
        (x + a.cos() * d, y + a.sin() * d)
    };
    // Specks far out of focus: pale discs, brighter at their rim.
    for _ in 0..(420.0 * amount) as u32 {
        let (x, y) = place(dice);
        let r = (0.006 + 0.05 * dice.roll().powi(3)) * grain;
        let (light, soft, rim, flat) = (0.02 + 0.22 * dice.roll().powi(4), dice.between(0.12, 0.5), dice.between(0.0, 0.8), dice.between(0.85, 1.15));
        let tint = tinted(dice, 1.0);
        sheet.add(x, y, r * 1.2, r * 1.2, tint, |dx, dy| {
            let q = (dx * flat).hypot(dy / flat) / r;
            light * (1.0 - smooth((q - 1.0 + soft) / soft)) * (1.0 - rim * 0.6 + rim * 0.6 * q.powi(4) + 0.4 * rim * (1.0 - ((q - 0.93) / 0.09).powi(2)).max(0.0))
        });
    }
    // Fine dust, nearly sharp.
    for _ in 0..(900.0 * amount) as u32 {
        let (x, y) = place(dice);
        let r = (0.0016 + 0.0035 * dice.roll().powi(2)) * grain.sqrt();
        let light = 0.05 + 0.6 * dice.roll().powi(3);
        sheet.add(x, y, r * 2.0, r * 2.0, [1.0; 3], |dx, dy| light * (1.0 - (dx.hypot(dy) / (2.0 * r)).powi(2)).max(0.0).powi(2));
    }
    // Where a cloth went by: wide arcs of fine lines.
    for _ in 0..3 + (5.0 * amount) as u32 {
        let (a, far, r) = (dice.roll() * TAU, dice.between(0.3, 1.6), dice.between(0.6, 1.9));
        let (cx, cy) = (wide * 0.5 + a.cos() * far, 0.5 + a.sin() * far);
        // Its angles from the middle of the picture: no seam in it.
        let (sin, cos) = (0.5 - cy).atan2(wide * 0.5 - cx).sin_cos();
        let (band, light, salt) = (dice.between(0.05, 0.2), dice.between(0.05, 0.16) * (0.4 + amount), (dice.roll() * 9999.0) as u32);
        let tint = tinted(dice, 1.0);
        sheet.add(wide * 0.5, 0.5, wide * 0.5, 0.5, tint, |dx, dy| {
            let (px, py) = (wide * 0.5 + dx - cx, 0.5 + dy - cy);
            let d = px.hypot(py);
            let across = 1.0 - ((d - r) / band).powi(2);
            if across <= 0.0 {
                return 0.0;
            }
            let along = (py * cos - px * sin).atan2(px * cos + py * sin) * r;
            let lines = fbm_2d(d * 90.0 / grain.max(0.2) + 40.0, along * 1.6 + 40.0, salt);
            let patch = fbm_2d(along * 3.0 + 50.0, d * 4.0 + 50.0, salt + 9);
            light * across * smooth((lines - 0.4) / 0.4) * smooth((patch - 0.3) / 0.4)
        });
    }
    // A veil of grease, uneven.
    let (salt, light) = ((dice.roll() * 9999.0) as u32, 0.1 * amount);
    sheet.add(wide * 0.5, 0.5, wide * 0.5, 0.5, [1.05, 1.0, 0.94], |dx, dy| {
        let v = fbm_2d(dx * 3.0 + 40.0, dy * 3.0 + 40.0, salt);
        light * smooth((v - 0.35) / 0.5)
    });
    hairs(sheet, dice, (6.0 * amount) as u32, grain, 0.35);
}

fn fingerprints(sheet: &mut Sheet, dice: &mut Dice, amount: f32, grain: f32) {
    let wide = sheet.wide();
    for _ in 0..1 + (7.0 * amount) as u32 {
        let (x, y) = (dice.between(0.05, wide - 0.05), dice.between(0.05, 0.95));
        let (rx, long) = (dice.between(0.13, 0.19) * grain, dice.between(1.25, 1.55));
        let (sin, cos) = dice.between(-1.0, 1.0).sin_cos();
        let (light, salt, lines) = (dice.between(0.12, 0.42), (dice.roll() * 9999.0) as u32, dice.between(21.0, 27.0));
        let (whorl, slip) = (dice.between(0.3, 0.75), dice.between(-0.3, 0.3));
        let tint = tinted(dice, 1.0);
        let r = rx * long * 1.15;
        sheet.add(x, y, r, r, tint, |dx, dy| {
            let (u, v) = ((dx * cos + dy * sin) / rx, (dy * cos - dx * sin) / rx);
            let round = u.hypot(v / long);
            if round >= 1.1 {
                return 0.0;
            }
            // The ridges: loops around a core, bent, each finger its own way.
            let bend = fbm_2d(u * 1.4 + 40.0, v * 1.4 + 40.0, salt) - 0.5;
            let loops = u.hypot((v + 0.25) * whorl + slip * u) + 0.34 * bend;
            let ridge = 0.5 + 0.5 * (loops * lines * TAU * 0.5).sin();
            // Pressed more here than there, and broken by the pores.
            let pressed = smooth((fbm_2d(u * 1.8 + 90.0, v * 1.8 + 90.0, salt + 3) - 0.22) / 0.45);
            let pores = fbm_2d(u * 16.0 + 90.0, v * 16.0 + 90.0, salt + 5);
            let edge = (1.0 - smooth((round - 0.35 + 0.9 * bend) / 0.7)).powi(2);
            light * edge * pressed * (0.22 + 0.78 * smooth((ridge - 0.2 + 0.7 * (pores - 0.5)) / 0.75))
        });
    }
}

/// Hairs and lint: long fine curves, a little out of focus.
fn hairs(sheet: &mut Sheet, dice: &mut Dice, count: u32, grain: f32, most: f32) {
    let wide = sheet.wide();
    for _ in 0..count {
        let (mut x, mut y, mut a) = (dice.between(0.0, wide), dice.roll(), dice.roll() * TAU);
        let long = (0.05 + 0.5 * dice.roll().powi(2)) * grain;
        let (curl, waves) = (dice.between(-6.0, 6.0), dice.between(-22.0, 22.0));
        // The farther out of focus, the wider and the paler.
        let r = (0.0022 + 0.007 * dice.roll().powi(2)) * grain.sqrt();
        let light = most * (0.12 + 0.6 * dice.roll().powi(2)) * (0.003 / r).min(1.0).sqrt();
        let step = r * 0.5;
        let n = (long / step) as u32;
        let tint = tinted(dice, 0.6);
        for i in 0..n {
            let t = i as f32 / n as f32;
            a += (curl + waves * (t - 0.5)) * step;
            (x, y) = (x + a.cos() * step, y + a.sin() * step);
            let k = light * 0.28 * smooth(t.min(1.0 - t) * 6.0);
            sheet.add(x, y, r * 1.6, r * 1.6, tint, |dx, dy| k * (1.0 - (dx.hypot(dy) / (1.6 * r)).powi(2)).max(0.0).powi(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(t: &Texture, of: impl Fn(f32, f32) -> bool) -> f32 {
        let mut s = 0.0;
        for y in 0..t.h {
            for x in 0..t.w {
                if of(x as f32 + 0.5 - t.w as f32 * 0.5, y as f32 + 0.5 - t.h as f32 * 0.5) {
                    s += t.texel(x as i32, y as i32)[1];
                }
            }
        }
        s
    }

    #[test]
    fn six_blades_draw_six_branches_and_red_goes_farther_than_blue() {
        let m = star(6, 0.0, 0.0, 0.6, 1);
        let t = &m.levels[0];
        let along = |deg: f32| (100..200).map(|r| t.at(0.5 + deg.to_radians().cos() * r as f32 / 512.0, 0.5 + deg.to_radians().sin() * r as f32 / 512.0)[1]).sum::<f32>();
        let (on, off) = (along(0.0).min(along(60.0)).min(along(120.0)), along(30.0).max(along(90.0)));
        assert!(on > 40.0 * off, "{on} {off}");
        assert_eq!(t.at(0.5, 0.5).map(|v| v > 0.99), [true; 3]);
        // Dust fills the dark between the branches.
        assert!(sum(&star(6, 0.0, 1.0, 0.6, 1).levels[0], |x, y| y.abs() > x.abs() * 0.7 && x.hypot(y) > 90.0) > sum(t, |x, y| y.abs() > x.abs() * 0.7 && x.hypot(y) > 90.0) * 1.05);
        // Nothing on its edge, whatever is asked.
        for (b, r) in [(0, 1.0), (3, 0.0), (9, 0.3)] {
            let t = star(b, r, 0.5, 1.0, 3);
            assert!((0..512).all(|i| t.levels[0].texel(i, 0) == [0.0; 3] && t.levels[0].texel(0, i) == [0.0; 3]));
        }
        assert_eq!((m.levels.len(), m.level(600.0), m.level(200.0), m.level(1.0)), (7, 0, 1, 6));
    }

    #[test]
    fn dirt_covers_the_lens_more_or_less() {
        for kind in [Dirt::Grime, Dirt::Fingerprints, Dirt::Hairs] {
            for ratio in [16.0 / 9.0, 9.0 / 16.0] {
                let (few, many) = (marks(kind, 0.1, 1.0, 5, ratio), marks(kind, 1.0, 1.0, 5, ratio));
                let light = |m: &Matter| sum(&m.levels[0], |_, _| true) / (m.levels[0].w * m.levels[0].h) as f32;
                assert!(light(&few) > 0.0 && light(&many) > 1.5 * light(&few) && light(&many) < 0.4, "{kind:?} {} {}", light(&few), light(&many));
                assert!((few.ratio() - ratio).abs() < 0.02);
            }
        }
    }

    #[test]
    fn a_picture_of_the_user_is_made_small_and_kept() {
        let (w, h) = (900u32, 300u32);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| if i % w < w / 2 { [255, 0, 0] } else { [0, 0, 128] }).collect();
        let name = rveg_core::pictures::keep(small(w, h, &rgb));
        let m = made(&Recipe::Own(name.clone())).unwrap();
        assert_eq!((m.levels[0].w, m.levels[0].h), (512, 171));
        let (a, b) = (m.levels[0].at(0.25, 0.5), m.levels[0].at(0.75, 0.5));
        assert!(a[0] > 0.98 && a[2] < 0.01 && b[0] < 0.01 && (b[2] - display_decode(128.0 / 255.0)).abs() < 0.01, "{a:?} {b:?}");
        assert!(Arc::ptr_eq(&m, &made(&Recipe::Own(name)).unwrap()));
        assert!(made(&Recipe::Own("picture:none".into())).is_none());
        let bad = rveg_core::pictures::keep(b"not a picture".to_vec());
        assert!(made(&Recipe::Own(bad)).is_none());
    }
}
