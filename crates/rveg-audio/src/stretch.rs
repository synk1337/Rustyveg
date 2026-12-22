//! Sound played at any speed, constant or changing, forward or backward, from a map that gives the
//! position in the media at each instant of the clip (the integral of its velocity).
//!
//! Two ways:
//! - [`tape`]: like a tape or a record, the pitch follows the speed. Exact positions, band-limited
//!   interpolation (a windowed sine cardinal whose cutoff goes down when the sound is sped up, so
//!   that nothing folds back).
//! - [`Stretch`]: the pitch stays. The **attacks** (drums, consonants) are taken out of the sound
//!   and played once each, as they are, when the map reaches them; what remains (notes, vowels,
//!   ambience) goes through a phase vocoder. Without the first step, a slowed-down drum is smeared
//!   or doubled; without the second, a held note flutters.
//!
//! Where the map stands still, the sound fades out: a frozen picture is silent.
//!
//! The media is read where it is needed, before and after: no latency. A result depends on the
//! map and on where playback started, never on the size of the blocks.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use crate::{AudioBuffer, AudioSource};

/// Position in the media (samples) at a local position of the clip (samples).
pub type Map<'a> = &'a dyn Fn(f64) -> f64;

/// Speed of the map around `t`.
fn speed(map: Map, t: f64) -> f64 {
    const H: f64 = 16.0;
    (map(t + H) - map(t - H)) / (2.0 * H)
}

/// Level of the sound at a given speed: full from 10 % on, silent at a standstill.
pub fn audible(speed: f64) -> f32 {
    let x = (speed.abs() / 0.1).min(1.0) as f32;
    x * x * (3.0 - 2.0 * x)
}

// ---------------------------------------------------------------------------------------------
// Tape

/// Zero crossings of the kernel on each side, and its table's steps per crossing.
const LOBES: usize = 12;
const STEPS: usize = 512;

/// Windowed sine cardinal (Kaiser), for `u` from 0 to [`LOBES`].
fn kernel() -> &'static [f32] {
    static TABLE: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let bessel = |x: f64| {
            let (mut sum, mut term) = (1.0, 1.0);
            for k in 1..32 {
                term *= (x / 2.0 / k as f64).powi(2);
                sum += term;
            }
            sum
        };
        const BETA: f64 = 9.0;
        (0..=LOBES * STEPS + 1)
            .map(|i| {
                let u = i as f64 / STEPS as f64;
                let sinc = if i == 0 { 1.0 } else { (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u) };
                let edge = (1.0 - (u / LOBES as f64).powi(2)).max(0.0).sqrt();
                (sinc * bessel(BETA * edge) / bessel(BETA)) as f32
            })
            .collect()
    })
}

/// Fills `out` from local sample `start`, the pitch following the speed of `map`. No state: any
/// block, in any order.
pub fn tape(src: &dyn AudioSource, map: Map, start: i64, out: &mut AudioBuffer) {
    let n = out.frames();
    if n == 0 {
        return;
    }
    let at: Vec<f64> = (0..=n).map(|i| map((start + i as i64) as f64)).collect();
    let (low, high) = at.iter().fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
    let fastest = at.windows(2).map(|w| (w[1] - w[0]).abs()).fold(1.0, f64::max);
    let reach = (LOBES as f64 * fastest).ceil() as i64 + 2;
    let first = low.floor() as i64 - reach;
    let mut buf = AudioBuffer::new(src.channels().max(1), (high.ceil() as i64 + reach - first + 1) as usize);
    src.read(first, &mut buf);
    let table = kernel();
    let channels = buf.channels();
    for i in 0..n {
        let step = at[i + 1] - at[i];
        let level = audible(step);
        if level == 0.0 {
            continue;
        }
        // Faster than the original: what would go above the highest frequency is removed.
        let cut = 1.0 / step.abs().max(1.0);
        let x = at[i] - first as f64;
        let half = LOBES as f64 / cut;
        let (from, to) = ((x - half).ceil().max(0.0) as usize, ((x + half).floor() as usize).min(buf.frames() - 1));
        let scale = cut * STEPS as f64;
        for ch in 0..out.channels() {
            let c = &buf.channel(ch.min(channels - 1))[from..=to];
            let mut sum = 0.0f32;
            for (k, s) in c.iter().enumerate() {
                let u = ((from + k) as f64 - x).abs() * scale;
                let j = u as usize;
                let f = (u - j as f64) as f32;
                sum += s * (table[j] + (table[j + 1] - table[j]) * f);
            }
            out.channel_mut(ch)[i] = sum * cut as f32 * level;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Fourier transform

/// Radix-2 transform of one size, its sines ready.
#[derive(Debug)]
struct Fft {
    size: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

/// Bins 0 to size / 2 of a real signal.
#[derive(Clone, Debug, Default)]
struct Spectrum {
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Fft {
    fn new(size: usize) -> Fft {
        let angle = |k: usize| TAU as f64 * k as f64 / size as f64;
        Fft { size, cos: (0..size / 2).map(|k| angle(k).cos() as f32).collect(), sin: (0..size / 2).map(|k| angle(k).sin() as f32).collect() }
    }

    /// In place; `inverse`: not divided by the size.
    fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.size;
        let shift = usize::BITS - n.trailing_zeros();
        for i in 0..n {
            let j = i.reverse_bits() >> shift;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let sign = if inverse { 1.0 } else { -1.0 };
        let mut half = 1;
        while half < n {
            let stride = n / (2 * half);
            for (re, im) in re.chunks_exact_mut(2 * half).zip(im.chunks_exact_mut(2 * half)) {
                let ((ra, rb), (ia, ib)) = (re.split_at_mut(half), im.split_at_mut(half));
                for k in 0..half {
                    let (c, s) = (self.cos[k * stride], sign * self.sin[k * stride]);
                    let (xr, xi) = (rb[k] * c - ib[k] * s, rb[k] * s + ib[k] * c);
                    rb[k] = ra[k] - xr;
                    ib[k] = ia[k] - xi;
                    ra[k] += xr;
                    ia[k] += xi;
                }
            }
            half *= 2;
        }
    }

    /// Spectra of windowed channels, two at a time (the second one as the imaginary part).
    fn forward(&self, channels: &[Vec<f32>], window: &[f32]) -> Vec<Spectrum> {
        let n = self.size;
        let mut out = Vec::with_capacity(channels.len());
        for pair in channels.chunks(2) {
            let mut re: Vec<f32> = pair[0].iter().zip(window).map(|(x, w)| x * w).collect();
            let mut im: Vec<f32> = pair.get(1).map_or_else(|| vec![0.0; n], |c| c.iter().zip(window).map(|(x, w)| x * w).collect());
            self.run(&mut re, &mut im, false);
            let mirror = |k: usize| (n - k) % n;
            out.push(Spectrum { re: (0..=n / 2).map(|k| (re[k] + re[mirror(k)]) * 0.5).collect(), im: (0..=n / 2).map(|k| (im[k] - im[mirror(k)]) * 0.5).collect() });
            if pair.len() > 1 {
                out.push(Spectrum { re: (0..=n / 2).map(|k| (im[k] + im[mirror(k)]) * 0.5).collect(), im: (0..=n / 2).map(|k| (re[mirror(k)] - re[k]) * 0.5).collect() });
            }
        }
        out
    }

    /// Signals of spectra, multiplied by `window` and by `gain`.
    fn backward(&self, spectra: &[Spectrum], window: &[f32], gain: f32) -> Vec<Vec<f32>> {
        let n = self.size;
        let gain = gain / n as f32;
        let mut out = Vec::with_capacity(spectra.len());
        for pair in spectra.chunks(2) {
            let (mut re, mut im) = (vec![0.0; n], vec![0.0; n]);
            for k in 0..=n / 2 {
                let (ar, ai) = (pair[0].re[k], if k % (n / 2) == 0 { 0.0 } else { pair[0].im[k] });
                let (br, bi) = pair.get(1).map_or((0.0, 0.0), |b| (b.re[k], if k % (n / 2) == 0 { 0.0 } else { b.im[k] }));
                // a + i·b, then its mirror: conj(a) + i·conj(b).
                (re[k], im[k]) = (ar - bi, ai + br);
                if k > 0 && k < n / 2 {
                    (re[n - k], im[n - k]) = (ar + bi, br - ai);
                }
            }
            self.run(&mut re, &mut im, true);
            out.push(re.iter().zip(window).map(|(x, w)| x * w * gain).collect());
            if pair.len() > 1 {
                out.push(im.iter().zip(window).map(|(x, w)| x * w * gain).collect());
            }
        }
        out
    }
}

/// Hann window: squared and overlapped four times, it adds up to 1.5.
fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (TAU * i as f32 / n as f32).cos()).collect()
}

const OVERLAP: usize = 4;
const LEVEL: f32 = 1.0 / 1.5;

// ---------------------------------------------------------------------------------------------
// Attacks

/// What was computed around the current position of the media, by index; the farthest is
/// forgotten first.
#[derive(Debug)]
struct Kept<T> {
    items: HashMap<i64, Arc<T>>,
    most: usize,
}

impl<T> Kept<T> {
    fn new(most: usize) -> Kept<T> {
        Kept { items: HashMap::new(), most }
    }

    fn get(&self, i: i64) -> Option<Arc<T>> {
        self.items.get(&i).cloned()
    }

    fn put(&mut self, i: i64, item: T) -> Arc<T> {
        if self.items.len() >= self.most {
            let far = self.items.keys().max_by_key(|k| (**k - i).abs()).copied();
            far.map(|k| self.items.remove(&k));
        }
        let item = Arc::new(item);
        self.items.insert(i, item.clone());
        item
    }
}

/// Frames compared on each side in time, and bins in frequency: a note lasts, an attack is wide.
const IN_TIME: i64 = 9;
const IN_PITCH: usize = 10;
/// How much wider than long a sound has to be to count as struck.
const STRICT: f32 = 2.0;
/// Step of the energies the attacks are found in (samples).
const STEP: usize = 64;

/// The spectra of the media around a point of its grid, and their magnitudes, channels together.
#[derive(Debug)]
struct Frame {
    spectra: Vec<Spectrum>,
    size: Vec<f32>,
}

/// Takes the attacks out of a sound: what is wide in frequency and short in time, where its
/// energy jumps. All of it on a fixed grid of the media, thus the same whatever is read first.
#[derive(Debug)]
struct Split {
    channels: usize,
    size: usize,
    hop: usize,
    /// Length of an attack: before its first sample, held, until its end (samples).
    before: i64,
    held: i64,
    after: i64,
    fft: Fft,
    window: Vec<f32>,
    frames: Kept<Frame>,
    /// The struck part, by frame of the grid, then added up, by hop.
    struck: Kept<Vec<Vec<f32>>>,
    hits: Kept<AudioBuffer>,
    attacks: Kept<Vec<i64>>,
    rest: Kept<AudioBuffer>,
}

fn median(values: &mut [f32]) -> f32 {
    let mid = values.len() / 2;
    *values.select_nth_unstable_by(mid, f32::total_cmp).1
}

impl Split {
    fn new(sample_rate: u32, channels: usize, size: usize) -> Split {
        let ms = |t: f32| (t * sample_rate as f32 / 1000.0) as i64;
        Split {
            channels,
            size,
            hop: size / OVERLAP,
            before: ms(2.0),
            held: ms(10.0),
            after: ms(30.0),
            fft: Fft::new(size),
            window: hann(size),
            frames: Kept::new(64),
            struck: Kept::new(16),
            hits: Kept::new(64),
            attacks: Kept::new(64),
            rest: Kept::new(64),
        }
    }

    fn frame(&mut self, src: &dyn AudioSource, j: i64) -> Arc<Frame> {
        if let Some(f) = self.frames.get(j) {
            return f;
        }
        let mut buf = AudioBuffer::new(self.channels, self.size);
        src.read(j * self.hop as i64 - self.size as i64 / 2, &mut buf);
        let channels: Vec<Vec<f32>> = (0..self.channels).map(|c| buf.channel(c).to_vec()).collect();
        let spectra = self.fft.forward(&channels, &self.window);
        let size = (0..=self.size / 2).map(|k| spectra.iter().map(|s| s.re[k] * s.re[k] + s.im[k] * s.im[k]).sum::<f32>().sqrt()).collect();
        self.frames.put(j, Frame { spectra, size })
    }

    /// The struck part of the sound in frame `j`.
    fn struck(&mut self, src: &dyn AudioSource, j: i64) -> Arc<Vec<Vec<f32>>> {
        if let Some(s) = self.struck.get(j) {
            return s;
        }
        let around: Vec<Arc<Frame>> = (j - IN_TIME..=j + IN_TIME).map(|i| self.frame(src, i)).collect();
        let here = &around[IN_TIME as usize];
        let bins = here.size.len();
        let mut spectra = here.spectra.clone();
        let mut row = [0.0f32; 2 * IN_TIME as usize + 1];
        let mut column = [0.0f32; 2 * IN_PITCH + 1];
        for k in 0..bins {
            for (r, f) in row.iter_mut().zip(&around) {
                *r = f.size[k];
            }
            let (from, to) = (k.saturating_sub(IN_PITCH), (k + IN_PITCH + 1).min(bins));
            let near = &mut column[..to - from];
            near.copy_from_slice(&here.size[from..to]);
            let (long, wide) = (median(&mut row) * STRICT, median(near));
            let share = wide * wide / (wide * wide + long * long + 1e-20);
            for s in &mut spectra {
                s.re[k] *= share;
                s.im[k] *= share;
            }
        }
        let part = self.fft.backward(&spectra, &self.window, LEVEL);
        self.struck.put(j, part)
    }

    /// The struck part over hop `b` of the grid.
    fn hits(&mut self, src: &dyn AudioSource, b: i64) -> Arc<AudioBuffer> {
        if let Some(h) = self.hits.get(b) {
            return h;
        }
        let mut out = AudioBuffer::new(self.channels, self.hop);
        for j in b - 1..=b + 2 {
            let part = self.struck(src, j);
            let from = ((b - j) * self.hop as i64 + self.size as i64 / 2) as usize;
            for (c, samples) in part.iter().enumerate() {
                for (o, s) in out.channel_mut(c).iter_mut().zip(&samples[from..]) {
                    *o += s;
                }
            }
        }
        self.hits.put(b, out)
    }

    /// Where the attacks of hop `b` start (samples of the media).
    fn attacks(&mut self, src: &dyn AudioSource, b: i64) -> Arc<Vec<i64>> {
        if let Some(a) = self.attacks.get(b) {
            return a;
        }
        /// Steps before an attack it is compared with, and around it where it is the strongest.
        const PAST: usize = 12;
        const ALONE: usize = 10;
        const QUIET: f32 = 1e-6 * STEP as f32;
        let steps = self.hop / STEP;
        let lead = (PAST + ALONE).div_ceil(steps);
        let follow = (ALONE + 1).div_ceil(steps);
        let mut energy = Vec::new();
        for i in b - lead as i64..=b + follow as i64 {
            let hits = self.hits(src, i);
            energy.extend((0..steps).map(|s| (0..self.channels).map(|c| hits.channel(c)[s * STEP..][..STEP].iter().map(|x| x * x).sum::<f32>()).sum::<f32>()));
        }
        // How much louder two steps are than those before them.
        let jump = |i: usize| {
            let past = energy[i - PAST..i].iter().sum::<f32>() / PAST as f32;
            (energy[i] + energy[i + 1]) / (2.0 * (past + QUIET))
        };
        let first = lead * steps;
        let mut found = Vec::new();
        for i in first..first + steps {
            let here = jump(i);
            if here > 6.0 && (i - ALONE..i).all(|k| jump(k) < here) && (i + 1..=i + ALONE).all(|k| k + 1 >= energy.len() || jump(k) <= here) {
                found.push(b * self.hop as i64 + ((i - first) * STEP) as i64);
            }
        }
        self.attacks.put(b, found)
    }

    /// The attacks from `from` to `to` (samples of the media).
    fn between(&mut self, src: &dyn AudioSource, from: i64, to: i64) -> Vec<i64> {
        let hop = self.hop as i64;
        (from.div_euclid(hop)..=to.div_euclid(hop)).flat_map(|b| self.attacks(src, b).to_vec()).filter(|a| (from..=to).contains(a)).collect()
    }

    /// Share of the struck part that belongs to attack `a`, `t` samples after its start; `next`:
    /// the attack that follows, which takes over.
    fn shape(&self, t: i64, next: Option<i64>) -> f32 {
        let rise = |t: i64| {
            let x = ((t + self.before) as f32 / self.before as f32).clamp(0.0, 1.0);
            0.5 - 0.5 * (PI * x).cos()
        };
        let x = ((t - self.held) as f32 / (self.after - self.held) as f32).clamp(0.0, 1.0);
        rise(t) * (0.5 + 0.5 * (PI * x).cos()) * (1.0 - next.map_or(0.0, |n| rise(t - n)))
    }

    /// The sound of attack `a`, from [`Split::before`] its start to [`Split::after`] it.
    fn attack(&mut self, src: &dyn AudioSource, a: i64) -> Vec<Vec<f32>> {
        let next = self.between(src, a + 1, a + self.after + self.before).first().map(|n| n - a);
        let hop = self.hop as i64;
        let mut out = vec![vec![0.0; (self.before + self.after) as usize]; self.channels];
        for i in 0..self.before + self.after {
            let t = i - self.before;
            let hits = self.hits(src, (a + t).div_euclid(hop));
            let g = self.shape(t, next);
            for (c, o) in out.iter_mut().enumerate() {
                o[i as usize] = hits.channel(c)[(a + t).rem_euclid(hop) as usize] * g;
            }
        }
        out
    }

    /// The sound without its attacks, over hop `b` of the grid.
    fn rest(&mut self, src: &dyn AudioSource, b: i64) -> Arc<AudioBuffer> {
        if let Some(r) = self.rest.get(b) {
            return r;
        }
        let hop = self.hop as i64;
        let mut out = AudioBuffer::new(self.channels, self.hop);
        src.read(b * hop, &mut out);
        let near = self.between(src, b * hop - self.after, (b + 1) * hop + self.before);
        if !near.is_empty() {
            let hits = self.hits(src, b);
            for (n, a) in near.iter().enumerate() {
                let next = near.get(n + 1).map(|x| x - a);
                for i in 0..hop {
                    let t = b * hop + i - a;
                    if t < -self.before || t >= self.after {
                        continue;
                    }
                    let g = self.shape(t, next);
                    for c in 0..self.channels {
                        out.channel_mut(c)[i as usize] -= hits.channel(c)[i as usize] * g;
                    }
                }
            }
        }
        self.rest.put(b, out)
    }

    /// `n` samples of the sound without its attacks, from `from`; backward: read from `from` down.
    fn read(&mut self, src: &dyn AudioSource, from: i64, n: usize, backward: bool) -> Vec<Vec<f32>> {
        let hop = self.hop as i64;
        let mut out = vec![Vec::with_capacity(n); self.channels];
        let low = if backward { from - n as i64 + 1 } else { from };
        let mut at = low;
        while at < low + n as i64 {
            let rest = self.rest(src, at.div_euclid(hop));
            let i = at.rem_euclid(hop);
            let len = (hop - i).min(low + n as i64 - at);
            for (c, o) in out.iter_mut().enumerate() {
                o.extend_from_slice(&rest.channel(c)[i as usize..(i + len) as usize]);
            }
            at += len;
        }
        if backward {
            out.iter_mut().for_each(|o| o.reverse());
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// The pitch stays

/// Above this speed, the attacks are too close together to be told apart: everything goes
/// through the vocoder.
const TOO_FAST: f64 = 4.0;

/// A sound that plays at any speed while its pitch stays. Blocks are asked for one after another;
/// any other start is a jump.
///
/// The vocoder: frames of the media, taken where the map says, overlapped at a fixed pace. The one
/// before each frame, one hop earlier in the media, tells how far the phases move in one hop; each
/// group of bins around a peak is turned by one angle, the same for all channels, so as to go on
/// from the last frame played. Notes stay continuous, and the picture between the speakers holds.
#[derive(Debug)]
pub struct Stretch {
    channels: usize,
    size: usize,
    hop: usize,
    fft: Fft,
    window: Vec<f32>,
    split: Split,
    /// The sample that follows the last block, the next frame, and the last one played.
    next: Option<i64>,
    frame: i64,
    last: Option<Vec<Spectrum>>,
    /// Frames added up from `next` on.
    sum: Vec<Vec<f32>>,
}

impl Stretch {
    pub fn new(sample_rate: u32, channels: usize) -> Stretch {
        // ≈ 85 ms: long enough for low notes, short enough for speech.
        let size = ((sample_rate as f32 * 0.085) as usize).next_power_of_two().max(1024);
        let size = if size as f32 > sample_rate as f32 * 0.12 { size / 2 } else { size };
        let channels = channels.max(1);
        Stretch {
            channels,
            size,
            hop: size / OVERLAP,
            fft: Fft::new(size),
            window: hann(size),
            split: Split::new(sample_rate, channels, size / 2),
            next: None,
            frame: 0,
            last: None,
            sum: vec![Vec::new(); channels],
        }
    }

    /// Forgets where it was (a jump, another media).
    pub fn reset(&mut self) {
        self.next = None;
    }

    /// Fills `out` from local sample `start`.
    pub fn render(&mut self, src: &dyn AudioSource, map: Map, start: i64, out: &mut AudioBuffer) {
        let n = out.frames();
        let (size, hop) = (self.size as i64, self.hop as i64);
        if self.next != Some(start) {
            // From the first frame that reaches this sample.
            self.frame = (start - size / 2).div_euclid(hop) + 1;
            self.last = None;
            self.sum.iter_mut().for_each(|s| s.clear());
        }
        for s in &mut self.sum {
            s.resize(n + self.size, 0.0);
        }
        while self.frame * hop - size / 2 < start + n as i64 {
            let at = self.frame * hop;
            let part = self.vocode(src, map, at as f64);
            let from = at - size / 2 - start;
            for (sum, samples) in self.sum.iter_mut().zip(&part) {
                let skipped = (-from).max(0) as usize;
                for (o, s) in sum[(from.max(0)) as usize..].iter_mut().zip(&samples[skipped.min(samples.len())..]) {
                    *o += s;
                }
            }
            self.frame += 1;
        }
        self.strike(src, map, start, n);
        for ch in 0..out.channels() {
            let sum = &self.sum[ch.min(self.channels - 1)];
            out.channel_mut(ch).copy_from_slice(&sum[..n]);
        }
        // The level that goes with the speed, every few samples of the clip.
        let level = |k: i64| audible(speed(map, (k * STEP as i64) as f64));
        let mut i = 0;
        while i < n {
            let (k, within) = ((start + i as i64).div_euclid(STEP as i64), (start + i as i64).rem_euclid(STEP as i64) as usize);
            let to = (i + STEP - within).min(n);
            let (from, next) = (level(k), level(k + 1));
            if from < 1.0 || next < 1.0 {
                for ch in 0..out.channels() {
                    for (j, x) in out.channel_mut(ch)[i..to].iter_mut().enumerate() {
                        *x *= from + (next - from) * (within + j) as f32 / STEP as f32;
                    }
                }
            }
            i = to;
        }
        for s in &mut self.sum {
            s.copy_within(n.., 0);
            s.truncate(self.size);
        }
        self.next = Some(start + n as i64);
    }

    /// The windowed frame centered on local sample `at`.
    fn vocode(&mut self, src: &dyn AudioSource, map: Map, at: f64) -> Vec<Vec<f32>> {
        let pace = speed(map, at);
        let backward = pace < 0.0;
        let center = map(at).round() as i64;
        // The frame, and the one a hop before it in the direction of the sound.
        let (from, len) = (if backward { center + (self.size / 2 + self.hop) as i64 } else { center - (self.size / 2 + self.hop) as i64 }, self.size + self.hop);
        let samples = if pace.abs() > TOO_FAST {
            let mut buf = AudioBuffer::new(self.channels, len);
            src.read(if backward { from - len as i64 + 1 } else { from }, &mut buf);
            (0..self.channels).map(|c| if backward { buf.channel(c).iter().rev().copied().collect() } else { buf.channel(c).to_vec() }).collect()
        } else {
            self.split.read(src, from, len, backward)
        };
        let cut = |from: usize| samples.iter().map(|s: &Vec<f32>| s[from..from + self.size].to_vec()).collect::<Vec<_>>();
        let mut here = self.fft.forward(&cut(self.hop), &self.window);
        if let Some(last) = &self.last {
            let before = self.fft.forward(&cut(0), &self.window);
            let bins = self.size / 2 + 1;
            let power: Vec<f32> = (0..bins).map(|k| here.iter().map(|s| s.re[k] * s.re[k] + s.im[k] * s.im[k]).sum()).collect();
            // At its own speed, the sound goes back to exactly what it was.
            let settle = if (pace - 1.0).abs() < 1e-3 { 0.75 } else { 1.0 };
            for (from, to) in groups(&power) {
                let (mut re, mut im) = (0.0f32, 0.0f32);
                for (y, x) in last.iter().zip(&before) {
                    for k in from..to {
                        re += y.re[k] * x.re[k] + y.im[k] * x.im[k];
                        im += y.im[k] * x.re[k] - y.re[k] * x.im[k];
                    }
                }
                let (s, c) = (im.atan2(re) * settle).sin_cos();
                for h in &mut here {
                    for k in from..to {
                        (h.re[k], h.im[k]) = (h.re[k] * c - h.im[k] * s, h.re[k] * s + h.im[k] * c);
                    }
                }
            }
        }
        let out = self.fft.backward(&here, &self.window, LEVEL);
        self.last = Some(here);
        out
    }

    /// Plays each attack the map goes through, once, as it is.
    fn strike(&mut self, src: &dyn AudioSource, map: Map, start: i64, n: usize) {
        const GRID: i64 = 32;
        let (before, after) = (self.split.before, self.split.after);
        let mut t = (start - after).div_euclid(GRID) * GRID;
        let mut from = map(t as f64);
        while t < start + n as i64 + after {
            let to = map((t + GRID) as f64);
            let (low, high) = (from.min(to), from.max(to));
            let pace = (to - from) / GRID as f64;
            if high > low && pace.abs() <= TOO_FAST {
                for a in self.split.between(src, low.ceil() as i64, high.ceil() as i64 - 1) {
                    let hit = t + ((a as f64 - from) / pace).round() as i64;
                    let sound = self.split.attack(src, a);
                    for (sum, samples) in self.sum.iter_mut().zip(&sound) {
                        for (i, s) in samples.iter().enumerate() {
                            let offset = i as i64 - before;
                            let at = hit + if pace < 0.0 { -offset } else { offset } - start;
                            if (0..n as i64).contains(&at) {
                                sum[at as usize] += s;
                            }
                        }
                    }
                }
            }
            (from, t) = (to, t + GRID);
        }
    }
}

/// Groups of bins around each peak of a spectrum, cut at the lowest point between two peaks.
fn groups(power: &[f32]) -> Vec<(usize, usize)> {
    let n = power.len();
    let at = |k: usize| power[k];
    let peaks: Vec<usize> = (0..n).filter(|k| (k.saturating_sub(2)..(k + 3).min(n)).all(|j| j == *k || at(j) < at(*k) || (at(j) == at(*k) && j > *k))).collect();
    let mut out = Vec::with_capacity(peaks.len() + 1);
    let mut from = 0;
    for pair in peaks.windows(2) {
        let cut = (pair[0] + 1..=pair[1]).min_by(|a, b| at(*a).total_cmp(&at(*b))).unwrap_or(pair[1]);
        out.push((from, cut));
        from = cut;
    }
    out.push((from, n));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Clip;

    const SR: u32 = 48_000;

    fn clip(seconds: f32, f: impl Fn(f32) -> f32) -> Clip {
        let n = (seconds * SR as f32) as usize;
        let mut data = AudioBuffer::new(2, n);
        for i in 0..n {
            let x = f(i as f32 / SR as f32);
            data.channel_mut(0)[i] = x;
            data.channel_mut(1)[i] = x * 0.5;
        }
        Clip { sample_rate: SR, data }
    }

    fn stretched(src: &Clip, map: Map, seconds: f32) -> AudioBuffer {
        let mut s = Stretch::new(SR, 2);
        let mut out = AudioBuffer::new(2, (seconds * SR as f32) as usize);
        let mut at = 0;
        // Blocks of uneven sizes, as they come.
        for len in [512, 100, 1024, 333].iter().cycle() {
            let len = (*len).min(out.frames() - at);
            if len == 0 {
                break;
            }
            let mut block = AudioBuffer::new(2, len);
            s.render(src, map, at as i64, &mut block);
            for c in 0..2 {
                out.channel_mut(c)[at..at + len].copy_from_slice(block.channel(c));
            }
            at += len;
        }
        out
    }

    /// Level of frequency `f` in a stretch of sound (amplitude), and what is left without it (rms).
    fn tone(x: &[f32], f: f32) -> (f32, f32) {
        let n = x.len() as f64;
        let w = |i: usize| std::f64::consts::TAU * f as f64 * i as f64 / SR as f64;
        let (c, s) = x.iter().enumerate().fold((0.0, 0.0), |(c, s), (i, v)| (c + *v as f64 * w(i).cos(), s + *v as f64 * w(i).sin()));
        let (c, s) = (2.0 * c / n, 2.0 * s / n);
        let left = x.iter().enumerate().map(|(i, v)| (*v as f64 - c * w(i).cos() - s * w(i).sin()).powi(2)).sum::<f64>() / n;
        ((c * c + s * s).sqrt() as f32, left.sqrt() as f32)
    }

    #[test]
    fn a_note_keeps_its_pitch_or_follows_the_speed() {
        let src = clip(8.0, |t| 0.5 * (TAU * 440.0 * t).sin());
        for v in [0.25, 0.5, 0.8, 1.5, 3.0, 8.0, -1.0] {
            let map = move |t: f64| if v < 0.0 { 7.0 * SR as f64 + v * t } else { v * t + 4800.0 };
            let out = stretched(&src, &map, (6.0 / v.abs() as f32).min(0.9));
            let mid = &out.channel(0)[9600..out.frames() - 4800];
            let (level, left) = tone(mid, 440.0);
            assert!((level - 0.5).abs() < 0.01 && left < 0.005, "x{v}: {level} at 440 Hz, {left} left");
            assert!(out.channel(1).iter().zip(out.channel(0)).all(|(r, l)| (r - l * 0.5).abs() < 1e-3), "the channels stay together");
            let mut tape_out = AudioBuffer::new(2, 24_000);
            tape(&src, &map, 0, &mut tape_out);
            let (level, left) = tone(tape_out.channel(0), 440.0 * v.abs() as f32);
            assert!((level - 0.5).abs() < 0.005 && left < 0.002, "tape x{v}: {level}, {left} left");
        }
    }

    #[test]
    fn at_normal_speed_the_sound_is_untouched() {
        let src = clip(3.0, |t| 0.3 * (TAU * 220.0 * t).sin() + 0.4 * (TAU * 90.0 * t).sin() * (-(t * 4.0).fract() * 12.0).exp());
        let out = stretched(&src, &|t| t + 7000.0, 1.5);
        let worst = out.channel(0).iter().zip(&src.data.channel(0)[7000..]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-3, "{worst}");
    }

    /// Clicks every quarter of a second over a chord.
    fn drums(t: f32) -> f32 {
        let since = (t * 4.0).fract() / 4.0;
        let noise = ((t * 48_000.0).round() * 12.9898).sin() * 43_758.547;
        0.8 * (noise - noise.floor() - 0.5) * 2.0 * (-since * 120.0).exp() + 0.1 * (TAU * 330.0 * t).sin() + 0.1 * (TAU * 495.0 * t).sin()
    }

    #[test]
    fn attacks_are_played_once_and_stay_sharp() {
        let src = clip(12.0, drums);
        for v in [0.25f64, 0.5, 2.0] {
            let out = stretched(&src, &move |t| v * t + 100.0, 2.0);
            let x = out.channel(0);
            // Level of each millisecond: the hits stand out of the chord.
            let e: Vec<f32> = x.chunks(48).map(|c| (c.iter().map(|x| x * x).sum::<f32>() / 48.0).sqrt()).collect();
            let hits: Vec<usize> = (3..e.len()).filter(|i| e[*i] > 0.3 && e[i - 3..*i].iter().all(|x| *x < 0.3)).collect();
            let expected: Vec<f64> = (1..).map(|k| (k as f64 * 12_000.0 - 100.0) / v / 48.0).take_while(|ms| *ms < 1990.0).collect();
            assert!(hits.len() >= expected.len() && hits.iter().zip(&expected).all(|(h, e)| (*h as f64 - e).abs() < 4.0), "x{v}: {hits:?} instead of {expected:?}");
            // Nothing heard before a hit.
            assert!(hits.iter().all(|h| e[h - 8] < 0.2), "x{v}");
        }
    }

    #[test]
    fn a_chord_stays_a_chord() {
        // Notes close together, and low.
        let notes = [110.0, 164.8, 220.0, 277.2];
        let src = clip(6.0, |t| notes.iter().map(|f| 0.15 * (TAU * f * t).sin()).sum());
        for v in [0.3f64, 0.7, 1.8] {
            let out = stretched(&src, &move |t| v * t + 4800.0, 1.8);
            let mid = &out.channel(0)[9600..9600 + 48_000];
            for f in notes {
                let (level, _) = tone(mid, f);
                assert!((level - 0.15).abs() < 0.015, "x{v}: {f} Hz at {level}");
            }
        }
    }

    #[test]
    fn a_ramp_is_the_same_whatever_the_blocks_and_silent_at_a_standstill() {
        let src = clip(6.0, drums);
        // Slows down to a stop, stays, goes backward.
        let map = |t: f64| {
            let s = t / SR as f64;
            SR as f64 * (1.0 + if s < 1.0 { s - s * s / 2.0 } else if s < 1.3 { 0.5 } else { 0.5 - (s - 1.3) * 0.8 })
        };
        let out = stretched(&src, &map, 2.0);
        let mut whole = AudioBuffer::new(2, out.frames());
        Stretch::new(SR, 2).render(&src, &map, 0, &mut whole);
        let gap = |a: &AudioBuffer| a.channel(0).iter().zip(out.channel(0)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(gap(&whole) < 1e-5, "{}", gap(&whole));
        let level = |a: &AudioBuffer, from: f32, to: f32| a.channel(0)[(from * SR as f32) as usize..(to * SR as f32) as usize].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let mut record = AudioBuffer::new(2, out.frames());
        tape(&src, &map, 0, &mut record);
        for a in [&out, &record] {
            assert!(level(a, 0.0, 0.8) > 0.1 && level(a, 1.05, 1.25) == 0.0 && level(a, 1.4, 1.9) > 0.1);
        }
    }

    #[test]
    fn outside_the_media_it_is_silent() {
        let src = clip(0.5, |t| 0.5 * (TAU * 440.0 * t).sin());
        let map = |t: f64| 0.5 * t + 48_000.0;
        assert_eq!(stretched(&src, &map, 0.5).peak(), 0.0);
        let mut out = AudioBuffer::new(2, 4800);
        tape(&src, &map, 0, &mut out);
        assert_eq!(out.peak(), 0.0);
    }

    /// Stretches `RUSTYVEG_SOUND` (raw 32-bit stereo at 48 kHz) at `RUSTYVEG_SPEEDS`: by hand.
    #[test]
    #[ignore = "measures, on a file to give"]
    fn stretch_a_file() {
        let Some(path) = std::env::var_os("RUSTYVEG_SOUND") else { return };
        let bytes = std::fs::read(&path).unwrap();
        let x: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let mut data = AudioBuffer::new(2, x.len() / 2);
        for (i, p) in x.chunks_exact(2).enumerate() {
            (data.channel_mut(0)[i], data.channel_mut(1)[i]) = (p[0], p[1]);
        }
        let src = Clip { sample_rate: SR, data };
        for v in std::env::var("RUSTYVEG_SPEEDS").unwrap().split(',') {
            let speed: f64 = v.parse().unwrap();
            let secs = src.data.frames() as f32 / SR as f32 / speed as f32;
            let t = std::time::Instant::now();
            let out = stretched(&src, &move |t| speed * t, secs);
            println!("x{v}: {:.2} % of a core", t.elapsed().as_secs_f32() / secs * 100.0);
            let bytes: Vec<u8> = out.interleaved().iter().flat_map(|x| x.to_le_bytes()).collect();
            std::fs::write(format!("{}.{v}.raw", path.to_string_lossy()), bytes).unwrap();
        }
    }
}
