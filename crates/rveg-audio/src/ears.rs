//! What is heard in a sound: someone speaking, shouting or laughing, shots, explosions, music
//! ([`listen`]).
//!
//! The network is **YAMNet** (M. Plakal and D. Ellis, Google), published with TensorFlow under the
//! Apache 2.0 license (`assets/yamnet.LICENSE`) and trained on the two million excerpts of AudioSet. It
//! looks at about a second at a time, as a picture: 96 instants of 64 bands. It is a MobileNet: 27
//! convolutions that either look around in each channel (3 × 3) or mix the channels (1 × 1), run here
//! without any library. Its weights are kept on 8 bits, one scale per channel, and only the answers
//! that serve were kept: 3.3 MB. An hour of sound takes a few seconds.
//!
//! It knows a voice from a shot very well, a shout from a loud voice much less: how high and how loud
//! the voice is ([`Heard::pitch`], [`Heard::voice`]) is measured beside it.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use rveg_core::Time;

use crate::speech::sound;
use crate::AudioSource;

/// Between two looks (seconds), and what each one covers.
pub const EVERY: f64 = 0.48;
pub const SPAN: f64 = 0.96;

/// Samples per second the network listens at.
const RATE: u32 = 16_000;
/// Samples between two instants, in an instant, and of its transform.
const HOP: usize = 160;
const WINDOW: usize = 400;
const SIZE: usize = 512;
/// The picture: instants, bands. Instants between two looks.
const ROWS: usize = 96;
const BANDS: usize = 64;
const NEXT: usize = 48;
/// Looks read in one go: a quarter of a minute.
const TOGETHER: usize = 32;
/// Below this share of someone speaking, the voice is not measured.
const SPOKEN: f32 = 0.25;

/// What is heard during [`SPAN`]. The first ones are probabilities; a rare sound (a laugh, a shout)
/// is already likely at 0.05.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Heard {
    pub speech: f32,
    pub shout: f32,
    pub laugh: f32,
    /// Cheers, applause, a crowd.
    pub cheer: f32,
    pub music: f32,
    pub shots: f32,
    /// Explosions, heavy blows.
    pub blast: f32,
    /// How loud its loudest instants are (dB of full scale).
    pub level: f32,
    /// The share of it where a voice holds a tone; how loud that voice is (dB), and how high (Hz).
    pub voiced: f32,
    pub voice: f32,
    pub pitch: f32,
}

/// The answers kept from the network, in the order of its last layer.
const ANSWERS: usize = 31;

/// Listens to `src` from one instant to another: what is heard every [`EVERY`]. `each` is told how far
/// it is (0..1), from several threads, and stops everything by returning `false` (`None`).
pub fn listen(src: &dyn AudioSource, from: Time, to: Time, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Vec<Heard>> {
    let length = (to - from).seconds();
    let looks = if length > 0.0 { ((length - EVERY / 2.0) / EVERY).ceil().max(1.0) as usize } else { 0 };
    let first = (from.seconds() * f64::from(RATE)).round() as i64;
    let slower = Slower::new(src.sample_rate());
    let next = AtomicUsize::new(0);
    let (done, stopped) = (AtomicUsize::new(0), AtomicBool::new(false));
    let parts: Mutex<Vec<(usize, Vec<Heard>)>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let a = next.fetch_add(TOGETHER, Ordering::Relaxed);
                    if a >= looks || stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let n = TOGETHER.min(looks - a);
                    let samples = slower.read(src, first + (a * NEXT * HOP) as i64, (n * NEXT + ROWS - NEXT) * HOP + WINDOW - HOP);
                    let heard = part(&samples, n);
                    parts.lock().unwrap_or_else(|e| e.into_inner()).push((a, heard));
                    let done = done.fetch_add(n, Ordering::Relaxed) + n;
                    if !each(done as f32 / looks as f32) {
                        stopped.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    if stopped.into_inner() {
        return None;
    }
    let mut parts = parts.into_inner().unwrap_or_else(|e| e.into_inner());
    parts.sort_by_key(|p| p.0);
    Some(parts.into_iter().flat_map(|p| p.1).collect())
}

/// `looks` in a row, in samples at [`RATE`].
fn part(samples: &[f32], looks: usize) -> Vec<Heard> {
    let (picture, levels) = picture(samples, looks * NEXT + ROWS - NEXT);
    (0..looks).map(|j| {
        let at = j * NEXT;
        let a = network(&picture[at * BANDS..][..ROWS * BANDS]);
        let most = |r: std::ops::Range<usize>| a[r].iter().copied().fold(0.0, f32::max);
        let mut heard = Heard {
            speech: most(0..4),
            shout: most(4..10),
            laugh: most(10..16),
            cheer: most(16..19),
            music: a[19],
            shots: most(20..25),
            blast: most(25..ANSWERS),
            level: ranked(&levels[at..at + ROWS], 0.9),
            ..Heard::default()
        };
        if heard.speech > SPOKEN {
            (heard.voiced, heard.voice, heard.pitch) = voice(&samples[at * HOP..]);
        }
        heard
    }).collect()
}

/// The value that a share `q` of `values` does not reach.
fn ranked(values: &[f32], q: f32) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted.get((sorted.len().saturating_sub(1) as f32 * q).round() as usize).copied().unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------------
// The sound

/// The way from a rate to another: a windowed sinc, computed once for each place a sample may take
/// between two others.
pub(crate) struct Sinc {
    /// Both rates, without what they have in common.
    pub(crate) up: i64,
    pub(crate) down: i64,
    /// Samples read on each side.
    pub(crate) half: i64,
    taps: Vec<f32>,
}

impl Sinc {
    /// `zeros` of the sinc on each side: the more, the closer to the highest frequency it stays true.
    pub(crate) fn new(from: u32, to: u32, zeros: f64) -> Sinc {
        let (from, to) = (from.max(1), to.max(1));
        let common = {
            let (mut a, mut b) = (from, to);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        };
        let (up, down) = (i64::from(to / common), i64::from(from / common));
        let ratio = (f64::from(to) / f64::from(from)).min(1.0);
        let half = (zeros / ratio).ceil() as i64;
        let cut = ratio * 0.95;
        let mut taps = Vec::with_capacity((up * 2 * half) as usize);
        for phase in 0..up {
            let shift = phase as f64 / up as f64;
            for k in 1 - half..=half {
                let x = k as f64 - shift;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x * cut).sin() / (std::f64::consts::PI * x * cut) };
                let edge = (x / half as f64).clamp(-1.0, 1.0);
                let window = 0.42 + 0.5 * (std::f64::consts::PI * edge).cos() + 0.08 * (2.0 * std::f64::consts::PI * edge).cos();
                taps.push((sinc * window * cut) as f32);
            }
        }
        Sinc { up, down, half, taps }
    }

    /// The sound at `place`, in parts of a sample ([`Sinc::up`] in each); `samples` begins at `first`.
    pub(crate) fn at(&self, place: i64, samples: &[f32], first: i64) -> f32 {
        let (wide, phase) = (2 * self.half as usize, place.rem_euclid(self.up) as usize);
        let from = (place.div_euclid(self.up) + 1 - self.half - first) as usize;
        samples[from..from + wide].iter().zip(&self.taps[phase * wide..][..wide]).map(|(s, t)| s * t).sum()
    }
}

/// A sound read at [`RATE`], whatever its own rate.
pub(crate) struct Slower {
    rate: u32,
    way: Sinc,
}

impl Slower {
    pub(crate) fn new(rate: u32) -> Slower {
        Slower { rate, way: Sinc::new(rate, RATE, 12.0) }
    }

    /// `len` samples from the sample `at`, at [`RATE`], all channels together.
    pub(crate) fn read(&self, src: &dyn AudioSource, at: i64, len: usize) -> Vec<f32> {
        if self.rate == RATE {
            return sound(src, at, len);
        }
        let Sinc { up, down, half, .. } = self.way;
        let place = |n: i64| ((at + n) * down).div_euclid(up);
        let first = place(0) + 1 - half;
        let samples = sound(src, first, (place(len as i64) + half + 1 - first) as usize);
        (0..len as i64).map(|n| self.way.at((at + n) * down, &samples, first)).collect()
    }
}

/// A fast Fourier transform of a fixed size, its sines computed once.
struct Fourier {
    n: usize,
    order: Vec<u32>,
    turns: Vec<[f32; 2]>,
}

impl Fourier {
    fn new(n: usize) -> Fourier {
        let bits = n.trailing_zeros();
        Fourier {
            n,
            order: (0..n as u32).map(|i| i.reverse_bits() >> (32 - bits)).collect(),
            turns: (0..n / 2).map(|k| (-TAU * k as f32 / n as f32).sin_cos()).map(|(s, c)| [c, s]).collect(),
        }
    }

    fn run(&self, v: &mut [[f32; 2]]) {
        for (i, j) in self.order.iter().enumerate() {
            if i < *j as usize {
                v.swap(i, *j as usize);
            }
        }
        let mut half = 1;
        while half < self.n {
            let step = self.n / (2 * half);
            for block in v.chunks_exact_mut(2 * half) {
                let (a, b) = block.split_at_mut(half);
                for (k, (a, b)) in a.iter_mut().zip(b).enumerate() {
                    let [c, s] = self.turns[k * step];
                    let x = [b[0] * c - b[1] * s, b[0] * s + b[1] * c];
                    *b = [a[0] - x[0], a[1] - x[1]];
                    *a = [a[0] + x[0], a[1] + x[1]];
                }
            }
            half *= 2;
        }
    }

    /// The strengths, up to half the rate, of two real sounds transformed as one.
    fn strengths(&self, v: &mut [[f32; 2]], one: &mut [f32], other: &mut [f32]) {
        self.run(v);
        for k in 0..=self.n / 2 {
            let (p, q) = (v[k], v[(self.n - k) % self.n]);
            let len = |x: f32, y: f32| (x * x + y * y).sqrt() / 2.0;
            one[k] = len(p[0] + q[0], p[1] - q[1]);
            other[k] = len(p[1] + q[1], q[0] - p[0]);
        }
    }
}

fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (TAU * i as f32 / n as f32).cos()).collect()
}

/// The picture of a sound: `rows` instants of [`BANDS`] bands (logarithms), and how loud each is (dB).
fn picture(samples: &[f32], rows: usize) -> (Vec<f32>, Vec<f32>) {
    struct Tools {
        fourier: Fourier,
        window: Vec<f32>,
        /// Of each strength: the band whose top is above it, and how much it counts there; the rest is
        /// for the band below.
        share: Vec<Option<(usize, f32)>>,
    }
    static TOOLS: OnceLock<Tools> = OnceLock::new();
    let t = TOOLS.get_or_init(|| {
        let mel = |hz: f32| 1127.0 * (1.0 + hz / 700.0).ln();
        let (low, high) = (mel(125.0), mel(7500.0));
        let step = (high - low) / (BANDS + 1) as f32;
        let share = (0..=SIZE / 2).map(|k| {
            let at = (mel(k as f32 * RATE as f32 / SIZE as f32) - low) / step;
            (k > 0 && at > 0.0 && at < (BANDS + 1) as f32).then(|| (at as usize, at.fract()))
        }).collect();
        Tools { fourier: Fourier::new(SIZE), window: hann(WINDOW), share }
    });
    let mut out = vec![0.0; rows * BANDS];
    let mut levels = vec![0.0; rows];
    let mut strengths = [vec![0.0; SIZE / 2 + 1], vec![0.0; SIZE / 2 + 1]];
    let mut v = vec![[0.0; 2]; SIZE];
    for (pair, out) in out.chunks_mut(2 * BANDS).enumerate() {
        v.fill([0.0; 2]);
        for (i, w) in t.window.iter().enumerate() {
            v[i] = [0, 1].map(|k| samples.get((2 * pair + k) * HOP + i).map_or(0.0, |s| s * w));
        }
        let [one, other] = &mut strengths;
        t.fourier.strengths(&mut v, one, other);
        for (k, row) in out.chunks_exact_mut(BANDS).enumerate() {
            for (x, share) in strengths[k].iter().zip(&t.share) {
                if let Some((band, part)) = *share {
                    if band < BANDS {
                        row[band] += x * part;
                    }
                    if band > 0 {
                        row[band - 1] += x * (1.0 - part);
                    }
                }
            }
            row.iter_mut().for_each(|b| *b = (*b + 0.001).ln());
            // A sine of amplitude 1 is at −3 dB; what is below 140 Hz does not count.
            let power: f32 = strengths[k][5..].iter().map(|x| x * x).sum::<f32>() / 30_000.0;
            levels[2 * pair + k] = 10.0 * power.max(1e-12).log10();
        }
    }
    (out, levels)
}

/// The voice during [`SPAN`]: the share of it where it holds a tone, how loud it is (dB) and how high
/// (Hz).
///
/// The height of a voice is that of the harmonics that stand out best from what lies between them.
fn voice(samples: &[f32]) -> (f32, f32, f32) {
    const LONG: usize = 1024;
    /// Heights tried, from 85 to 520 Hz.
    const HEIGHTS: usize = 60;
    /// How far (dB) the harmonics of a voice stand out.
    const CLEAR: f32 = 9.0;
    /// Where a harmonic is among the strengths, and the hollows before and after it.
    type Tooth = [(usize, f32); 3];
    struct Tools {
        fourier: Fourier,
        window: Vec<f32>,
        /// For each height, its harmonics.
        combs: Vec<(f32, Vec<Tooth>)>,
    }
    static TOOLS: OnceLock<Tools> = OnceLock::new();
    let bin = RATE as f32 / LONG as f32;
    let t = TOOLS.get_or_init(|| {
        let combs = (0..HEIGHTS).map(|i| {
            let hz = 85.0 * (520f32 / 85.0).powf(i as f32 / (HEIGHTS - 1) as f32);
            let at = |k: f32| {
                let x = k * hz / bin;
                (x as usize, x.fract())
            };
            let harmonics = ((3400.0 / hz) as usize).clamp(3, 10);
            (hz, (1..=harmonics).map(|k| [at(k as f32), at(k as f32 - 0.5), at(k as f32 + 0.5)]).collect())
        }).collect();
        Tools { fourier: Fourier::new(LONG), window: hann(LONG), combs }
    });
    let instants = ROWS / 2;
    let mut strengths = [vec![0.0; LONG / 2 + 1], vec![0.0; LONG / 2 + 1]];
    let (mut v, mut db) = (vec![[0.0; 2]; LONG], vec![0.0; LONG / 2 + 1]);
    let (mut loud, mut high) = (Vec::new(), Vec::new());
    for pair in 0..instants / 2 {
        for (i, w) in t.window.iter().enumerate() {
            v[i] = [0, 1].map(|k| samples.get((2 * pair + k) * 2 * HOP + i).map_or(0.0, |s| s * w));
        }
        let [one, other] = &mut strengths;
        t.fourier.strengths(&mut v, one, other);
        for s in &strengths {
            db.iter_mut().zip(s).for_each(|(d, s)| *d = 20.0 * (s * 4.0 / LONG as f32 + 1e-6).log10());
            let at = |(k, part): (usize, f32)| db[k] * (1.0 - part) + db[k + 1] * part;
            let stands = |comb: &[Tooth]| comb.iter().map(|[top, a, b]| at(*top) - (at(*a) + at(*b)) / 2.0).sum::<f32>() / comb.len() as f32;
            let best = t.combs.iter().map(|(hz, comb)| (stands(comb), *hz)).max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, hz)) = best.filter(|b| b.0 > CLEAR) {
                high.push(hz);
                let power: f32 = s[9..].iter().map(|x| x * x).sum::<f32>() / 196_608.0;
                loud.push(10.0 * power.max(1e-12).log10());
            }
        }
    }
    (high.len() as f32 / instants as f32, ranked(&loud, 0.8), ranked(&high, 0.7))
}

// ---------------------------------------------------------------------------------------------
// The network

/// For each layer and for each channel out, its scale; the weights; and for each channel out again,
/// what is added (32-bit floats, the lowest byte first).
static WEIGHTS: &[u8] = include_bytes!("../assets/yamnet.i8");

/// Channels out of each layer after the first, and whether it keeps one instant and one band in two.
const LAYERS: [(usize, bool); 13] = [
    (64, false),
    (128, true),
    (128, false),
    (256, true),
    (256, false),
    (512, true),
    (512, false),
    (512, false),
    (512, false),
    (512, false),
    (512, false),
    (1024, true),
    (1024, false),
];

/// Channels out computed together.
const WIDE: usize = 8;

/// A mix of all the channels, the weights in the order they are read: for each [`WIDE`] channels out,
/// those of each channel in.
struct Mix {
    w: Vec<f32>,
    b: Vec<f32>,
}

/// A look around: 9 places × the channels.
struct Around {
    w: Vec<f32>,
    b: Vec<f32>,
}

struct Network {
    entry: Mix,
    layers: Vec<(Around, Mix)>,
    answers: Mix,
}

fn weights() -> &'static Network {
    static READ: OnceLock<Network> = OnceLock::new();
    READ.get_or_init(|| {
        let mut left = WEIGHTS;
        let floats = |left: &mut &[u8], n: usize| -> Vec<f32> {
            let (a, b) = left.split_at(4 * n);
            *left = b;
            a.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
        };
        // `rows` × `out` weights, and what is added.
        let mut take = |rows: usize, out: usize| {
            let scales = floats(&mut left, out);
            let (w, rest) = left.split_at(rows * out);
            left = rest;
            let w: Vec<f32> = w.iter().enumerate().map(|(i, w)| f32::from(*w as i8) * scales[i % out]).collect();
            (w, floats(&mut left, out))
        };
        let mix = |(w, b): (Vec<f32>, Vec<f32>)| {
            let (out, rows) = (b.len(), w.len() / b.len());
            let packed = (0..out.div_ceil(WIDE)).flat_map(|p| (0..rows).flat_map(move |i| (0..WIDE).map(move |k| (i, p * WIDE + k))));
            Mix { w: packed.map(|(i, o)| if o < out { w[i * out + o] } else { 0.0 }).collect(), b }
        };
        let entry = mix(take(9, 32));
        let mut channels = 32;
        let layers = LAYERS.iter().map(|(out, _)| {
            let (w, b) = take(9, channels);
            let around = Around { w, b };
            let m = mix(take(channels, *out));
            channels = *out;
            (around, m)
        }).collect();
        Network { entry, layers, answers: mix(take(channels, ANSWERS)) }
    })
}

impl Mix {
    /// Each channel out is a sum of those in, place by place.
    fn run(&self, x: &[f32], positive: bool) -> Vec<f32> {
        /// Places computed together.
        const HIGH: usize = 4;
        let out = self.b.len();
        let channels = self.w.len() / WIDE / out.div_ceil(WIDE);
        let mut r = vec![0.0; x.len() / channels * out];
        let floor = if positive { 0.0 } else { f32::NEG_INFINITY };
        for (x, r) in x.chunks(HIGH * channels).zip(r.chunks_mut(HIGH * out)) {
            // The last places may be fewer: the last one is computed again.
            let places = x.len() / channels;
            let rows: [&[f32]; HIGH] = std::array::from_fn(|k| &x[k.min(places - 1) * channels..][..channels]);
            for (p, w) in self.w.chunks_exact(WIDE * channels).enumerate() {
                let mut sums = [[0.0f32; WIDE]; HIGH];
                let [r0, r1, r2, r3] = rows;
                for ((((w, a), b), c), d) in w.chunks_exact(WIDE).zip(r0).zip(r1).zip(r2).zip(r3) {
                    for (sums, v) in sums.iter_mut().zip([a, b, c, d]) {
                        for k in 0..WIDE {
                            sums[k] += v * w[k];
                        }
                    }
                }
                let from = p * WIDE;
                let len = WIDE.min(out - from);
                for (sums, r) in sums.iter().zip(r.chunks_exact_mut(out)) {
                    for ((r, s), b) in r[from..from + len].iter_mut().zip(sums).zip(&self.b[from..]) {
                        *r = (s + b).max(floor);
                    }
                }
            }
        }
        r
    }
}

impl Around {
    /// 3 × 3 in each channel, zero beyond the edges; `half`: one instant and one band in two.
    fn run(&self, x: &[f32], (h, w): (usize, usize), half: bool) -> Vec<f32> {
        let c = self.b.len();
        // Halved, the first place looks at itself and after; otherwise, before as well.
        let (step, before) = if half { (2, 0) } else { (1, 1) };
        let mut r = Vec::with_capacity(h / step * (w / step) * c);
        for y in 0..h / step {
            for x_ in 0..w / step {
                let from = r.len();
                r.extend_from_slice(&self.b);
                let dst = &mut r[from..];
                for k in 0..9 {
                    let (yy, xx) = (y * step + k / 3, x_ * step + k % 3);
                    if yy < before || xx < before || yy - before >= h || xx - before >= w {
                        continue;
                    }
                    let src = &x[((yy - before) * w + xx - before) * c..][..c];
                    for ((d, s), w) in dst.iter_mut().zip(src).zip(&self.w[k * c..][..c]) {
                        *d += s * w;
                    }
                }
                dst.iter_mut().for_each(|d| *d = d.max(0.0));
            }
        }
        r
    }
}

/// What the network says of a picture of [`ROWS`] instants: the probability of each answer.
fn network(picture: &[f32]) -> Vec<f32> {
    let net = weights();
    let (mut h, mut w) = (ROWS / 2, BANDS / 2);
    // The first layer: 3 × 3 on the only channel, one place in two, as a mix of nine channels.
    let mut nine = vec![0.0; h * w * 9];
    for (i, n) in nine.chunks_exact_mut(9).enumerate() {
        let (y, x) = (2 * (i / w), 2 * (i % w));
        for (k, n) in n.iter_mut().enumerate() {
            let (y, x) = (y + k / 3, x + k % 3);
            if y < ROWS && x < BANDS {
                *n = picture[y * BANDS + x];
            }
        }
    }
    let mut x = net.entry.run(&nine, true);
    for ((around, mix), (_, half)) in net.layers.iter().zip(LAYERS) {
        x = mix.run(&around.run(&x, (h, w), half), true);
        if half {
            (h, w) = (h / 2, w / 2);
        }
    }
    let channels = x.len() / (h * w);
    let mut mean = vec![0.0; channels];
    for place in x.chunks_exact(channels) {
        mean.iter_mut().zip(place).for_each(|(m, p)| *m += p / (h * w) as f32);
    }
    net.answers.run(&mean, false).into_iter().map(|x| 1.0 / (1.0 + (-x).exp())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Clip;
    use crate::AudioBuffer;

    fn clip(rate: u32, seconds: f64, f: impl Fn(f64) -> f32) -> Clip {
        let n = (seconds * f64::from(rate)) as usize;
        let mut data = AudioBuffer::new(2, n);
        for ch in 0..2 {
            data.channel_mut(ch).iter_mut().enumerate().for_each(|(i, v)| *v = f(i as f64 / f64::from(rate)));
        }
        Clip { sample_rate: rate, data }
    }

    fn hear(c: &Clip) -> Vec<Heard> {
        listen(c, Time::ZERO, c.duration().expect("a length"), &|_| true).expect("not stopped")
    }

    /// The same sound went through the published network, with its weights as published, in another
    /// program.
    #[test]
    fn the_network_answers_as_published() {
        let samples: Vec<f32> = (0..15_600).map(|n| {
            let t = n as f64 / 16_000.0;
            let tone = 0.3 * (std::f64::consts::TAU * 220.0 * t + 3.0 * (std::f64::consts::TAU * 3.0 * t).sin()).sin();
            let beeps = 0.2 * (std::f64::consts::TAU * 1234.0 * t).sin() * f64::from(((t * 8.0) as i32) % 2);
            let ticks = 0.25 * (((n * 7919) % 1009) as f64 / 504.5 - 1.0) * (-(t % 0.25) * 30.0).exp();
            (tone + beeps + ticks) as f32
        }).collect();
        let (picture, _) = picture(&samples, ROWS);
        for ((row, band), e) in [(0, 0), (0, 63), (50, 10), (95, 33)].into_iter().zip([0.0816, 2.1525, -0.1596, -5.4263]) {
            let got = picture[row * BANDS + band];
            assert!((got - e).abs() < 2e-3, "{got} instead of {e}");
        }
        let logit = |p: f64| (p / (1.0 - p)).ln();
        let got = network(&picture);
        assert_eq!(got.len(), ANSWERS);
        for (k, e) in [(0, 2.927e-05), (1, 8.215e-08), (3, 3.746e-06), (18, 3.048e-09), (19, 0.9789), (25, 2.162e-08)] {
            let (a, b) = (logit(f64::from(got[k])), logit(e));
            assert!((a - b).abs() < 0.03 * b.abs().max(8.0), "answer {k}: {a} instead of {b}");
        }
    }

    #[test]
    fn a_silence_a_tone_and_shots_are_told_apart() {
        for rate in [16_000, 44_100, 48_000] {
            let silence = hear(&clip(rate, 3.0, |_| 0.0));
            assert_eq!(silence.len(), 6);
            assert!(silence.iter().all(|h| h.speech.max(h.shots).max(h.shout).max(h.music) < 0.05 && h.level < -100.0), "{silence:?}");
            // A bang that echoes, every second; and a flute.
            let noise = |t: f64| ((t * 7_919_131.0).sin() * 43_758.547).fract();
            let shots = hear(&clip(rate, 3.0, |t| {
                let s = t % 1.0;
                ((0.8 * noise(t) + 0.6 * (std::f64::consts::TAU * 120.0 * s).sin()) * (-s * 90.0).exp() + 0.12 * noise(t) * (-s * 5.0).exp()) as f32
            }));
            let most = |heard: &[Heard], f: fn(&Heard) -> f32| heard.iter().map(f).fold(0.0, f32::max);
            assert!(most(&shots, |h| h.shots) > 0.1 && most(&shots, |h| h.speech) < 0.02 && shots[1].level > -45.0, "{shots:?}");
            let flute = hear(&clip(rate, 3.0, |t| 0.3 * (std::f64::consts::TAU * 880.0 * t).sin() as f32));
            assert!(most(&flute, |h| h.shots) < 0.01, "{flute:?}");
        }
    }

    #[test]
    fn a_voice_is_measured_whatever_the_rate() {
        for (rate, hz) in [(48_000, 130.0), (44_100, 310.0), (22_050, 200.0)] {
            let sung = |t: f64| (1..20).map(|k| (std::f64::consts::TAU * hz * f64::from(k) * t).sin() / f64::from(k)).sum::<f64>() as f32 * 0.2;
            let samples = Slower::new(rate).read(&clip(rate, 1.5, sung), 1600, 16_000);
            let (voiced, level, pitch) = voice(&samples);
            assert!(voiced > 0.95 && (pitch / hz as f32 - 1.0).abs() < 0.03 && (-20.0..-10.0).contains(&level), "{voiced} {level} {pitch}");
        }
        // Noise holds no tone.
        let (voiced, ..) = voice(&(0..16_000).map(|i| ((f64::from(i) * 7_919.131).sin() * 43_758.547).fract() as f32).collect::<Vec<_>>());
        assert!(voiced < 0.1, "{voiced}");
    }

    #[test]
    fn it_can_be_stopped_and_an_empty_sound_says_nothing() {
        let c = clip(16_000, 40.0, |_| 0.0);
        assert!(listen(&c, Time::ZERO, Time::from_seconds(40.0), &|_| false).is_none());
        assert_eq!(listen(&c, Time::ZERO, Time::ZERO, &|_| true), Some(Vec::new()));
        assert_eq!(listen(&c, Time::from_seconds(10.0), Time::from_seconds(20.0), &|_| true).map(|h| h.len()), Some(21));
    }
}
