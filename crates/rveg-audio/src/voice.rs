//! A voice alone: hiss, a fan, a keyboard, the street are taken away from behind it ([`Voice`]).
//!
//! The network is **DeepFilterNet 3** (H. Schröter, A. N. Escalante-B., T. Rosenkranz and A. Maier),
//! published under the MIT and Apache 2.0 licenses (`assets/deepfilternet.LICENSE`). It hears the sound
//! 100 times a second, as 481 frequencies, and answers twice: how much of each of 32 bands is voice, then,
//! for the frequencies below 4.8 kHz, how to add up five instants in a row so that what is left is the voice. It
//! remembers what it heard with five layers of gated recurrent units. All of it runs here, without any
//! library; its weights are kept on 8 bits, one scale for each number they give: 2.2 MB.
//!
//! It works at 48 kHz, on both sides of a stereo sound together: it listens to their middle, and what it
//! answers is done to each, so that a voice stays where it is.

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::sync::OnceLock;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::AudioBuffer;
use crate::ears::Sinc;
use crate::fx::{AudioContext, AudioFx, AudioProcessor, plugin};

/// Samples per second, between two instants, and in an instant.
pub const RATE: u32 = 48_000;
pub const HOP: usize = 480;
const SIZE: usize = 2 * HOP;
/// Frequencies of an instant, those that are put together again one by one, and the bands of all.
const TONES: usize = SIZE / 2 + 1;
const LOW: usize = 96;
const BANDS: usize = 32;
/// Instants added up, and how many of them come after the one being made.
const ORDER: usize = 5;
const AFTER: usize = 2;
/// How late its answers are, in samples.
pub const LATE: usize = (AFTER + 1) * HOP;

/// Channels of the pictures inside the network, numbers that go from its first part to the others, and in
/// each layer that remembers.
const DEEP: usize = 64;
const SENSE: usize = 512;
const MIND: usize = 256;

/// Below it (the mean of the squares), an instant is silence. After so many of them, there is nothing to
/// listen to.
const SILENCE: f32 = 1e-10;
const QUIET: u32 = 8;

type Tone = [f32; 2];

// ---------------------------------------------------------------------------------------------
// Fourier transform

/// Of [`SIZE`] complex numbers: 960 = 4 × 4 × 4 × 5 × 3.
struct Fourier {
    turns: Vec<Tone>,
}

impl Fourier {
    fn new() -> Fourier {
        Fourier { turns: (0..SIZE).map(|k| (-f64::from(TAU) * k as f64 / SIZE as f64).sin_cos()).map(|(s, c)| [c as f32, s as f32]).collect() }
    }

    /// `v` transformed, not divided by its size; `aside` is as long.
    fn run(&self, v: &mut Vec<Tone>, aside: &mut Vec<Tone>, inverse: bool) {
        let turn = |k: usize| {
            let [c, s] = self.turns[k % SIZE];
            if inverse { [c, -s] } else { [c, s] }
        };
        let (mut left, mut side) = (SIZE, 1);
        for by in [4, 4, 4, 5, 3] {
            let part = left / by;
            for p in 0..part {
                for k in 0..by {
                    let turns: [Tone; 5] = std::array::from_fn(|j| turn(j * k * (SIZE / by) + p * k * side));
                    let out = &mut aside[side * (by * p + k)..][..side];
                    out.fill([0.0; 2]);
                    for (j, [c, s]) in turns.into_iter().enumerate().take(by) {
                        for (o, i) in out.iter_mut().zip(&v[side * (p + part * j)..][..side]) {
                            o[0] += i[0] * c - i[1] * s;
                            o[1] += i[0] * s + i[1] * c;
                        }
                    }
                }
            }
            std::mem::swap(v, aside);
            (left, side) = (part, side * by);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The weights

/// For each table of the network, in the order it is used: the scales of what it gives, its weights, and
/// what is added (32-bit floats, the lowest byte first).
static WEIGHTS: &[u8] = include_bytes!("../assets/deepfilternet.i8");

/// Numbers computed together.
const WIDE: usize = 16;

/// Tables side by side: each turns its part of the numbers in into its part of the numbers out.
struct Table {
    /// Numbers in and out of each one.
    rows: usize,
    outs: usize,
    /// For each [`WIDE`] numbers out, those of each number in.
    w: Vec<f32>,
}

impl Table {
    fn run(&self, x: &[f32], y: &mut [f32]) {
        let one = self.rows * WIDE * self.outs.div_ceil(WIDE);
        for ((w, x), y) in self.w.chunks_exact(one).zip(x.chunks_exact(self.rows)).zip(y.chunks_exact_mut(self.outs)) {
            for (w, y) in w.chunks_exact(self.rows * WIDE).zip(y.chunks_mut(WIDE)) {
                y.copy_from_slice(&sums(w, x)[..y.len()]);
            }
        }
    }
}

/// [`WIDE`] sums of the same numbers, each with its own weights.
#[inline]
fn sums(w: &[f32], x: &[f32]) -> [f32; WIDE] {
    let mut sums = [0.0f32; WIDE];
    let (fours, by_four) = (x.chunks_exact(4), w.chunks_exact(4 * WIDE));
    let (left, w_left) = (fours.remainder(), by_four.remainder());
    for (x, w) in fours.zip(by_four) {
        let (ab, cd) = w.split_at(2 * WIDE);
        let ((a, b), (c, d)) = (ab.split_at(WIDE), cd.split_at(WIDE));
        for k in 0..WIDE {
            sums[k] += (x[0] * a[k] + x[1] * b[k]) + (x[2] * c[k] + x[3] * d[k]);
        }
    }
    for (x, w) in left.iter().zip(w_left.chunks_exact(WIDE)) {
        for k in 0..WIDE {
            sums[k] += x * w[k];
        }
    }
    sums
}

/// The same table for each place, and what is added.
struct Mix {
    w: Table,
    b: Vec<f32>,
}

impl Mix {
    /// `x` is changed place by place into `y`, never below zero.
    fn run(&self, x: &[f32], y: &mut [f32]) {
        for (x, y) in x.chunks_exact(self.w.rows).zip(y.chunks_exact_mut(self.w.outs)) {
            self.w.run(x, y);
            y.iter_mut().zip(&self.b).for_each(|(y, b)| *y = (*y + b).max(0.0));
        }
    }
}

/// A look at both neighbours in each channel, then a mix of the channels.
struct Look {
    around: Vec<f32>,
    mix: Mix,
}

impl Look {
    /// Every place, or one in two.
    fn run(&self, x: &[f32], y: &mut [f32], aside: &mut [f32]) {
        let (places, step) = (x.len() / DEEP, x.len() / y.len());
        let aside = &mut aside[..y.len()];
        aside.fill(0.0);
        for (i, out) in aside.chunks_exact_mut(DEEP).enumerate() {
            for (k, w) in self.around.chunks_exact(DEEP).enumerate() {
                let at = i * step + k;
                if (1..=places).contains(&at) {
                    add(out, w, &x[(at - 1) * DEEP..][..DEEP]);
                }
            }
        }
        self.mix.run(aside, y);
    }

    /// Twice as many places.
    fn widen(&self, x: &[f32], y: &mut [f32], aside: &mut [f32]) {
        let places = y.len() / DEEP;
        let aside = &mut aside[..y.len()];
        aside.fill(0.0);
        for (i, x) in x.chunks_exact(DEEP).enumerate() {
            for (k, w) in self.around.chunks_exact(DEEP).enumerate() {
                let at = 2 * i + k;
                if (1..=places).contains(&at) {
                    add(&mut aside[(at - 1) * DEEP..][..DEEP], w, x);
                }
            }
        }
        self.mix.run(aside, y);
    }
}

fn add(out: &mut [f32], w: &[f32], x: &[f32]) {
    for ((o, w), x) in out.iter_mut().zip(w).zip(x) {
        *o += w * x;
    }
}

/// A scale for each channel, and what is added.
struct Level {
    w: Vec<f32>,
    b: Vec<f32>,
}

impl Level {
    /// Added to `y`, never below zero.
    fn add(&self, x: &[f32], y: &mut [f32]) {
        for (x, y) in x.chunks_exact(DEEP).zip(y.chunks_exact_mut(DEEP)) {
            for (((y, x), w), b) in y.iter_mut().zip(x).zip(&self.w).zip(&self.b) {
                *y += (x * w + b).max(0.0);
            }
        }
    }
}

/// A layer that remembers: what it lets go of, what it forgets first, what it learns.
struct Gated {
    gates: [Gate; 3],
}

struct Gate {
    heard: Table,
    known: Table,
    b: [Vec<f32>; 2],
}

impl Gate {
    fn run(&self, x: &[f32], mind: &[f32], heard: &mut [f32; MIND], known: &mut [f32; MIND]) {
        self.heard.run(x, heard);
        self.known.run(mind, known);
        heard.iter_mut().zip(&self.b[0]).for_each(|(v, b)| *v += b);
        known.iter_mut().zip(&self.b[1]).for_each(|(v, b)| *v += b);
    }
}

impl Gated {
    fn run(&self, x: &[f32], mind: &mut [f32; MIND]) {
        let [keep, reset, new] = &self.gates;
        let (mut heard, mut known) = ([0.0; MIND], [0.0; MIND]);
        let mut gate = |g: &Gate| {
            g.run(x, mind, &mut heard, &mut known);
            let mut open = [0.0; MIND];
            for ((o, h), k) in open.iter_mut().zip(&heard).zip(&known) {
                *o = share(h + k);
            }
            open
        };
        let (keep, reset) = (gate(keep), gate(reset));
        new.run(x, mind, &mut heard, &mut known);
        for i in 0..MIND {
            let learned = (heard[i] + reset[i] * known[i]).tanh();
            mind[i] = learned + keep[i] * (mind[i] - learned);
        }
    }
}

/// From anything to a share, 0..1.
fn share(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

struct Network {
    // What it hears.
    entry: Mix,
    bands: [Look; 3],
    low: Table,
    low_mix: Mix,
    low_look: Look,
    low_sense: Table,
    narrow: Table,
    mind: Gated,
    wide: Table,
    // How much of each band is voice.
    band_narrow: Table,
    band_minds: [Gated; 2],
    band_wide: Table,
    back: [(Level, Look); 3],
    first: Level,
    gain: (Vec<f32>, f32),
    // How to add up the low frequencies.
    tone_narrow: Table,
    tone_minds: [Gated; 2],
    tone_beside: Table,
    path: Table,
    path_mix: Mix,
    tone_wide: Table,
}

struct Reader(&'static [u8]);

impl Reader {
    fn floats(&mut self, n: usize) -> Vec<f32> {
        let (a, b) = self.0.split_at(4 * n);
        self.0 = b;
        a.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    fn table(&mut self, groups: usize, rows: usize, outs: usize) -> Table {
        let scales = self.floats(groups * outs);
        let (from, rest) = self.0.split_at(groups * rows * outs);
        self.0 = rest;
        let blocks = outs.div_ceil(WIDE);
        let mut w = vec![0.0; groups * blocks * rows * WIDE];
        for (g, w) in w.chunks_exact_mut(blocks * rows * WIDE).enumerate() {
            for i in 0..rows {
                for o in 0..outs {
                    w[(o / WIDE * rows + i) * WIDE + o % WIDE] = f32::from(from[(g * rows + i) * outs + o] as i8) * scales[g * outs + o];
                }
            }
        }
        Table { rows, outs, w }
    }

    fn mix(&mut self, rows: usize, outs: usize) -> Mix {
        Mix { w: self.table(1, rows, outs), b: self.floats(outs) }
    }

    fn look(&mut self) -> Look {
        Look { around: self.floats(3 * DEEP), mix: self.mix(DEEP, DEEP) }
    }

    fn level(&mut self) -> Level {
        Level { w: self.floats(DEEP), b: self.floats(DEEP) }
    }

    fn gated(&mut self) -> Gated {
        let tables: [[Table; 2]; 3] = std::array::from_fn(|_| std::array::from_fn(|_| self.table(1, MIND, MIND)));
        Gated { gates: tables.map(|[heard, known]| Gate { heard, known, b: [self.floats(MIND), self.floats(MIND)] }) }
    }

    fn network(mut self) -> Network {
        let r = &mut self;
        let net = Network {
            entry: r.mix(9, DEEP),
            bands: std::array::from_fn(|_| r.look()),
            low: r.table(2, 9, DEEP / 2),
            low_mix: r.mix(DEEP, DEEP),
            low_look: r.look(),
            low_sense: r.table(32, 96, 16),
            narrow: r.table(16, 32, 16),
            mind: r.gated(),
            wide: r.table(16, 16, 32),
            band_narrow: {
                // How much louder than the rest the voice is: nothing asks for it.
                r.floats(SENSE + 1);
                r.table(16, 32, 16)
            },
            band_minds: [r.gated(), r.gated()],
            band_wide: r.table(16, 16, 32),
            back: std::array::from_fn(|_| (r.level(), r.look())),
            first: r.level(),
            gain: (r.floats(3 * DEEP), r.floats(1)[0]),
            tone_narrow: r.table(8, 64, 32),
            tone_minds: [r.gated(), r.gated()],
            tone_beside: r.table(16, 32, 16),
            path: r.table(2, 160, 5),
            path_mix: r.mix(2 * ORDER, 2 * ORDER),
            tone_wide: r.table(16, 16, 60),
        };
        debug_assert!(r.0.is_empty());
        net
    }
}

/// What never changes: the weights, the shape of an instant, the bands.
struct Known {
    net: Network,
    fourier: Fourier,
    window: Vec<f32>,
    /// How many frequencies each band has.
    bands: [usize; BANDS],
}

fn known() -> &'static Known {
    static KNOWN: OnceLock<Known> = OnceLock::new();
    KNOWN.get_or_init(|| Known {
        net: Reader(WEIGHTS).network(),
        fourier: Fourier::new(),
        window: (0..SIZE).map(|i| (FRAC_PI_2 * (PI * (i as f32 + 0.5) / SIZE as f32).sin().powi(2)).sin()).collect(),
        bands: bands(),
    })
}

/// Bands as wide as the ear hears them, of two frequencies at least.
fn bands() -> [usize; BANDS] {
    const LEAST: i64 = 2;
    let (ear, tone) = (|hz: f64| 9.265 * (hz / (24.7 * 9.265)).ln_1p(), |ear: f64| 24.7 * 9.265 * (ear / 9.265).exp_m1());
    let wide = f64::from(RATE) / SIZE as f64;
    let step = ear(f64::from(RATE) / 2.0) / BANDS as f64;
    let (mut before, mut over) = (0i64, 0i64);
    let mut bands: [usize; BANDS] = std::array::from_fn(|i| {
        let end = (tone((i + 1) as f64 * step) / wide).round() as i64;
        let mut n = end - before - over;
        (over, before) = ((LEAST - n).max(0), end);
        n = n.max(LEAST);
        n as usize
    });
    let others: usize = bands[..BANDS - 1].iter().sum();
    bands[BANDS - 1] = TONES - others;
    bands
}

// ---------------------------------------------------------------------------------------------
// What it hears, one instant after another

/// One voice being cleaned: what was heard before, and what it made of it.
pub struct Voice {
    /// For each side: its last [`SIZE`] samples, what is left of the last instant, and its last
    /// [`ORDER`] instants, the oldest first.
    sides: Vec<Side>,
    /// What the network is told: the last three instants of the bands, then of the low frequencies (their real parts,
    /// then the others).
    bands: [Vec<f32>; 3],
    lows: [Vec<f32>; 3],
    /// How loud each band, and each low frequency, usually is.
    usual_band: [f32; BANDS],
    usual_tone: [f32; LOW],
    /// The picture of the last [`ORDER`] instants of the low frequencies.
    paths: [Vec<f32>; ORDER],
    minds: [[f32; MIND]; 5],
    /// Instants of silence in a row.
    quiet: u32,
    aside: Aside,
}

struct Side {
    heard: Vec<f32>,
    rest: Vec<f32>,
    tones: [Vec<Tone>; ORDER],
}

/// Room to work, so that nothing is allocated while a sound plays.
struct Aside {
    v: Vec<Tone>,
    w: Vec<Tone>,
    middle: Vec<Tone>,
    pictures: [Vec<f32>; 9],
    gains: [f32; BANDS],
    ways: Vec<f32>,
}

impl Voice {
    pub fn new(sides: usize) -> Voice {
        let picture = |places: usize| vec![0.0; places * DEEP];
        let mut voice = Voice {
            sides: (0..sides).map(|_| Side { heard: vec![0.0; SIZE], rest: vec![0.0; HOP], tones: std::array::from_fn(|_| vec![[0.0; 2]; TONES]) }).collect(),
            bands: std::array::from_fn(|_| vec![0.0; BANDS]),
            lows: std::array::from_fn(|_| vec![0.0; 2 * LOW]),
            usual_band: [0.0; BANDS],
            usual_tone: [0.0; LOW],
            paths: std::array::from_fn(|_| picture(LOW)),
            minds: [[0.0; MIND]; 5],
            quiet: 0,
            aside: Aside {
                v: vec![[0.0; 2]; SIZE],
                w: vec![[0.0; 2]; SIZE],
                middle: vec![[0.0; 2]; TONES],
                pictures: [picture(BANDS), picture(BANDS / 2), picture(BANDS / 4), picture(BANDS / 4), picture(LOW), picture(LOW / 2), picture(BANDS), picture(BANDS), vec![0.0; LOW * 2 * ORDER]],
                gains: [0.0; BANDS],
                ways: vec![0.0; LOW * 2 * ORDER],
            },
        };
        voice.forget();
        voice
    }

    /// As if nothing had been heard yet.
    pub fn forget(&mut self) {
        for side in &mut self.sides {
            side.heard.fill(0.0);
            side.rest.fill(0.0);
            side.tones.iter_mut().for_each(|t| t.fill([0.0; 2]));
        }
        self.bands.iter_mut().chain(&mut self.lows).chain(&mut self.paths).for_each(|v| v.fill(0.0));
        // As the network learned to begin.
        self.usual_band = std::array::from_fn(|i| -60.0 - 30.0 * i as f32 / (BANDS - 1) as f32);
        self.usual_tone = std::array::from_fn(|i| 1e-3 - 9e-4 * i as f32 / (LOW - 1) as f32);
        self.minds = [[0.0; MIND]; 5];
        // A silence before the first sound, as before the start of a file, is not listened to: it would
        // take the noise that comes next for something new, and let it through for a second.
        self.quiet = QUIET;
    }

    /// Hears the [`HOP`] samples of each side, and puts in their place those it heard [`LATE`] samples
    /// before, without what is not a voice. `rest`: how much of it stays, 0 (nothing) to 1 (all).
    pub fn hear<S: AsRef<[f32]> + AsMut<[f32]>>(&mut self, sound: &mut [S], rest: f32) {
        let known = known();
        let mut power = 0.0;
        for (side, sound) in self.sides.iter_mut().zip(sound.iter()) {
            let sound = sound.as_ref();
            side.heard.copy_within(HOP.., 0);
            side.heard[HOP..].copy_from_slice(sound);
            power += sound.iter().map(|s| s * s).sum::<f32>();
        }
        self.quiet = if power < SILENCE * HOP as f32 { self.quiet + 1 } else { 0 };
        if self.quiet > QUIET {
            sound.iter_mut().for_each(|s| s.as_mut().fill(0.0));
            return;
        }
        self.listen(known);
        self.think(&known.net);
        self.speak(known, sound, rest);
    }

    /// The new instant of each side, and what the network is told of it.
    fn listen(&mut self, known: &Known) {
        let a = &mut self.aside;
        a.middle.fill([0.0; 2]);
        let scale = 1.0 / self.sides.len() as f32;
        for pair in self.sides.chunks_mut(2) {
            for (i, (v, w)) in a.v.iter_mut().zip(&known.window).enumerate() {
                *v = [pair[0].heard[i] * w / SIZE as f32, pair.get(1).map_or(0.0, |s| s.heard[i] * w / SIZE as f32)];
            }
            known.fourier.run(&mut a.v, &mut a.w, false);
            for (n, side) in pair.iter_mut().enumerate() {
                side.tones.rotate_left(1);
                for (k, (tone, middle)) in side.tones[ORDER - 1].iter_mut().zip(&mut a.middle).enumerate() {
                    let ([pr, pi], [qr, qi]) = (a.v[k], a.v[(SIZE - k) % SIZE]);
                    *tone = if n == 0 { [(pr + qr) / 2.0, (pi - qi) / 2.0] } else { [(pi + qi) / 2.0, (qr - pr) / 2.0] };
                    middle[0] += tone[0] * scale;
                    middle[1] += tone[1] * scale;
                }
            }
        }
        const KEEP: f32 = 0.99;
        self.bands.rotate_left(1);
        let mut left = &a.middle[..];
        for ((x, usual), n) in self.bands[2].iter_mut().zip(&mut self.usual_band).zip(known.bands) {
            let (of, rest) = left.split_at(n);
            left = rest;
            let power = of.iter().map(|t| t[0] * t[0] + t[1] * t[1]).sum::<f32>() / n as f32;
            let db = 10.0 * (power + 1e-10).log10();
            *usual = db * (1.0 - KEEP) + *usual * KEEP;
            *x = (db - *usual) / 40.0;
        }
        self.lows.rotate_left(1);
        let (re, im) = self.lows[2].split_at_mut(LOW);
        for (((re, im), usual), [x, y]) in re.iter_mut().zip(im).zip(&mut self.usual_tone).zip(&a.middle) {
            *usual = (x * x + y * y).sqrt() * (1.0 - KEEP) + *usual * KEEP;
            let scale = 1.0 / usual.sqrt();
            (*re, *im) = (x * scale, y * scale);
        }
    }

    /// The network: from what it was told to the gain of each band and the ways to add up the low
    /// frequencies.
    fn think(&mut self, net: &Network) {
        let Aside { pictures, gains, ways, .. } = &mut self.aside;
        let [e0, e1, e2, e3, spare, half, up, down, path] = pictures;
        // Three instants × three neighbours of a picture with one channel.
        let nine = |rows: [&[f32]; 3], f: usize| -> [f32; 9] { std::array::from_fn(|k| (f + k % 3).checked_sub(1).and_then(|f| rows[k / 3].get(f)).copied().unwrap_or(0.0)) };
        for (f, y) in e0.chunks_exact_mut(DEEP).enumerate() {
            net.entry.run(&nine(self.bands.each_ref().map(|b| &b[..]), f), y);
        }
        let [first, second, third] = &net.bands;
        first.run(e0, e1, spare);
        second.run(e1, e2, spare);
        third.run(e2, e3, spare);
        self.paths.rotate_left(1);
        let c0 = &mut self.paths[ORDER - 1];
        for (f, y) in spare.chunks_exact_mut(DEEP).enumerate() {
            let mut both = [0.0; 18];
            both[..9].copy_from_slice(&nine(self.lows.each_ref().map(|l| &l[..LOW]), f));
            both[9..].copy_from_slice(&nine(self.lows.each_ref().map(|l| &l[LOW..]), f));
            net.low.run(&both, y);
        }
        net.low_mix.run(spare, c0);
        net.low_look.run(c0, half, spare);

        let (mut sense, mut narrow) = ([0.0; SENSE], [0.0; MIND]);
        net.low_sense.run(half, &mut sense);
        sense.iter_mut().zip(&*e3).for_each(|(s, e)| *s = s.max(0.0) + e);
        net.narrow.run(&sense, &mut narrow);
        positive(&mut narrow);
        let [mind, band_one, band_two, tone_one, tone_two] = &mut self.minds;
        net.mind.run(&narrow, mind);
        net.wide.run(mind, &mut sense);
        positive(&mut sense);

        net.band_narrow.run(&sense, &mut narrow);
        positive(&mut narrow);
        net.band_minds[0].run(&narrow, band_one);
        net.band_minds[1].run(band_one, band_two);
        let up4 = &mut up[..BANDS / 4 * DEEP];
        net.band_wide.run(band_two, up4);
        positive(up4);
        let [(l3, k3), (l2, k2), (l1, k1)] = &net.back;
        l3.add(e3, up4);
        k3.run(up4, &mut down[..BANDS / 4 * DEEP], spare);
        l2.add(e2, &mut down[..BANDS / 4 * DEEP]);
        k2.widen(&down[..BANDS / 4 * DEEP], &mut up[..BANDS / 2 * DEEP], spare);
        l1.add(e1, &mut up[..BANDS / 2 * DEEP]);
        k1.widen(&up[..BANDS / 2 * DEEP], down, spare);
        net.first.add(e0, down);
        for (f, gain) in gains.iter_mut().enumerate() {
            let mut sum = net.gain.1;
            for (k, w) in net.gain.0.chunks_exact(DEEP).enumerate() {
                if (1..=BANDS).contains(&(f + k)) {
                    sum += w.iter().zip(&down[(f + k - 1) * DEEP..][..DEEP]).map(|(w, x)| w * x).sum::<f32>();
                }
            }
            *gain = share(sum);
        }

        net.tone_narrow.run(&sense, &mut narrow);
        positive(&mut narrow);
        net.tone_minds[0].run(&narrow, tone_one);
        net.tone_minds[1].run(tone_one, tone_two);
        net.tone_beside.run(&sense, &mut narrow);
        narrow.iter_mut().zip(&*tone_two).for_each(|(n, t)| *n += t);
        let mut five = [0.0; 5 * DEEP];
        for (f, y) in path.chunks_exact_mut(2 * ORDER).enumerate() {
            for (t, c0) in self.paths.iter().enumerate() {
                let (a, b) = c0[f * DEEP..][..DEEP].split_at(DEEP / 2);
                five[t * DEEP / 2..][..DEEP / 2].copy_from_slice(a);
                five[(ORDER + t) * DEEP / 2..][..DEEP / 2].copy_from_slice(b);
            }
            let mut ten = [0.0; 2 * ORDER];
            net.path.run(&five, &mut ten);
            net.path_mix.run(&ten, y);
        }
        net.tone_wide.run(&narrow, ways);
        ways.iter_mut().zip(&*path).for_each(|(w, p)| *w = w.tanh() + p);
    }

    /// What is left of each side, [`AFTER`] instants ago.
    fn speak(&mut self, known: &Known, sound: &mut [impl AsMut<[f32]>], rest: f32) {
        let a = &mut self.aside;
        for (pair, sound) in self.sides.chunks_mut(2).zip(sound.chunks_mut(2)) {
            a.v.fill([0.0; 2]);
            for (n, side) in pair.iter().enumerate() {
                let (mut band, mut end) = (0, known.bands[0]);
                for (k, before) in side.tones[ORDER - 1 - AFTER].iter().enumerate() {
                    if k == end {
                        band += 1;
                        end += known.bands[band];
                    }
                    let mut voice = if k < LOW {
                        a.ways[k * 2 * ORDER..].chunks_exact(2).zip(&side.tones).fold([0.0; 2], |s, (w, t)| {
                            let t = t[k];
                            [s[0] + t[0] * w[0] - t[1] * w[1], s[1] + t[0] * w[1] + t[1] * w[0]]
                        })
                    } else {
                        before.map(|x| x * a.gains[band])
                    };
                    for (v, b) in voice.iter_mut().zip(before) {
                        *v += (b - *v) * rest;
                    }
                    // The second side as the imaginary part: a + i·b, then its mirror.
                    let [x, y] = voice;
                    let (this, mirror) = if n == 0 { ([x, y], [x, -y]) } else { ([-y, x], [y, x]) };
                    let add = |v: &mut Tone, t: Tone| *v = [v[0] + t[0], v[1] + t[1]];
                    if k == 0 || k == SIZE / 2 {
                        a.v[k][n] += x;
                    } else {
                        add(&mut a.v[k], this);
                        add(&mut a.v[SIZE - k], mirror);
                    }
                }
            }
            known.fourier.run(&mut a.v, &mut a.w, true);
            for (n, (side, sound)) in pair.iter_mut().zip(sound).enumerate() {
                for (i, s) in sound.as_mut().iter_mut().enumerate() {
                    *s = side.rest[i] + a.v[i][n] * known.window[i];
                    side.rest[i] = a.v[HOP + i][n] * known.window[HOP + i];
                }
            }
        }
    }
}

fn positive(x: &mut [f32]) {
    x.iter_mut().for_each(|x| *x = x.max(0.0));
}

// ---------------------------------------------------------------------------------------------
// The effect

plugin!(VoiceCleanup, "rveg.voice_cleanup", n_("Voice cleanup"), n_("Restoration"), [
    ParamSpec::float("amount", n_("Amount"), "%", 0.0, 100.0, 100.0),
]);

impl AudioFx for VoiceCleanup {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, sample_rate: u32, channels: usize) -> Box<dyn AudioProcessor> {
        Box::new(Cleaner::new(sample_rate, channels))
    }
}

/// Instants heard beforehand, after a jump: a fifth of a second. More changes nothing (measured on a
/// voice behind a fan, a hiss, a keyboard and a street).
const HABIT: usize = 20;

struct Cleaner {
    voice: Voice,
    /// The [`HOP`] samples of each side being filled, and the first one still to be: those after it are
    /// what comes out.
    hop: Vec<Vec<f32>>,
    at: usize,
    sample_rate: u32,
    /// To [`RATE`] and back, and the sound there, for a project at another rate.
    rates: Option<([Rate; 2], Vec<Vec<f32>>)>,
    late: usize,
}

impl Cleaner {
    fn new(sample_rate: u32, channels: usize) -> Cleaner {
        let mut late = LATE + HOP;
        let rates = (sample_rate != RATE).then(|| {
            let (there, back) = (Sinc::new(sample_rate, RATE, Rate::ZEROS), Sinc::new(RATE, sample_rate, Rate::ZEROS));
            let clean = late as i64;
            // The last sample that comes back is made of those that are already there.
            late = there.half as usize + ((clean + back.half + 2) as u64 * u64::from(sample_rate)).div_ceil(u64::from(RATE)) as usize;
            let begins = clean * back.up - late as i64 * back.down;
            ([Rate::new(there, 0, channels), Rate::new(back, begins, channels)], vec![Vec::new(); channels])
        });
        Cleaner { voice: Voice::new(channels), hop: vec![vec![0.0; HOP]; channels], at: 0, sample_rate, rates, late }
    }
}

/// A sound that comes little by little, turned to another rate.
struct Rate {
    way: Sinc,
    /// Where its first sample is, in the sound that comes ([`Sinc::up`] parts in a sample).
    begins: i64,
    /// What is still needed of the sound that came, from its sample `first`.
    came: Vec<Vec<f32>>,
    first: i64,
    /// Samples made.
    made: i64,
}

impl Rate {
    /// True up to nine tenths of the highest frequency.
    const ZEROS: f64 = 48.0;

    fn new(way: Sinc, begins: i64, channels: usize) -> Rate {
        let mut rate = Rate { way, begins, came: vec![Vec::new(); channels], first: 0, made: 0 };
        rate.forget();
        rate
    }

    fn forget(&mut self) {
        // Silence before the first one.
        self.first = self.begins.div_euclid(self.way.up) + 1 - self.way.half;
        self.made = 0;
        for came in &mut self.came {
            came.clear();
            came.resize((-self.first).max(0) as usize, 0.0);
        }
    }

    fn come(&mut self, sound: &[impl AsRef<[f32]>]) {
        self.came.iter_mut().zip(sound).for_each(|(c, s)| c.extend_from_slice(s.as_ref()));
    }

    /// How many samples can be made of what came.
    fn ready(&self) -> usize {
        let end = self.first + self.came.first().map_or(0, |c| c.len() as i64);
        let parts = (end - self.way.half) * self.way.up - self.begins;
        ((parts + self.way.down - 1).div_euclid(self.way.down) - self.made).max(0) as usize
    }

    /// The next ones, as many as `out` holds.
    fn make(&mut self, out: &mut [impl AsMut<[f32]>]) {
        let (way, first) = (&self.way, self.first);
        let place = |n: i64| self.begins + n * way.down;
        let mut made = self.made;
        for (out, came) in out.iter_mut().zip(&self.came) {
            made = self.made;
            for s in out.as_mut() {
                *s = way.at(place(made), came, first);
                made += 1;
            }
        }
        let next = place(made).div_euclid(way.up) + 1 - way.half;
        self.came.iter_mut().for_each(|c| drop(c.drain(..(next - first) as usize)));
        (self.first, self.made) = (next, made);
    }
}

impl AudioProcessor for Cleaner {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        // In decibels down to −40, then nothing.
        const LEAST: f32 = 0.01;
        let rest = (LEAST.powf(p.float("amount", ctx.time).clamp(0.0, 100.0) / 100.0) - LEAST) / (1.0 - LEAST);
        let Cleaner { voice, hop, at, rates, .. } = self;
        let mut sound = buf.channels_mut();
        if let Some(([there, back], middle)) = rates {
            there.come(&sound);
            let ready = there.ready();
            middle.iter_mut().for_each(|m| m.resize(ready, 0.0));
            there.make(middle);
            clean(voice, hop, at, middle, rest);
            back.come(middle);
            back.make(&mut sound);
        } else {
            clean(voice, hop, at, &mut sound, rest);
        }
    }
    fn reset(&mut self) {
        self.voice.forget();
        self.hop.iter_mut().for_each(|h| h.fill(0.0));
        self.at = 0;
        self.rates.iter_mut().flat_map(|(rates, _)| rates).for_each(Rate::forget);
    }
    fn latency(&self) -> usize {
        self.late
    }
    fn habit(&self) -> usize {
        HABIT * self.sample_rate as usize / 100
    }
}

/// `sound`, at [`RATE`], cleaned [`LATE`] + [`HOP`] samples later.
fn clean(voice: &mut Voice, hop: &mut [Vec<f32>], at: &mut usize, sound: &mut [impl AsMut<[f32]>], rest: f32) {
    let frames = sound.first_mut().map_or(0, |s| s.as_mut().len());
    let mut done = 0;
    while done < frames {
        let n = (HOP - *at).min(frames - done);
        for (hop, sound) in hop.iter_mut().zip(sound.iter_mut()) {
            hop[*at..][..n].swap_with_slice(&mut sound.as_mut()[done..][..n]);
        }
        (*at, done) = (*at + n, done + n);
        if *at == HOP {
            voice.hear(hop, rest);
            *at = 0;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::gain_to_db;
    use rveg_core::Time;
    use rveg_core::params::{defaults, values};

    /// Someone who says vowels, and stops between them (samples at `rate`).
    pub(crate) fn talk(rate: u32, seconds: f64) -> Vec<f32> {
        const VOWELS: [[f64; 3]; 4] = [[730.0, 1090.0, 2440.0], [270.0, 2290.0, 3010.0], [530.0, 1840.0, 2480.0], [300.0, 870.0, 2240.0]];
        let turn = std::f64::consts::TAU;
        (0..(seconds * f64::from(rate)) as usize).map(|n| {
            let t = n as f64 / f64::from(rate);
            let (word, at) = ((t / 0.35) as usize, t % 0.35);
            let loud = (at / 0.03).min((0.25 - at) / 0.05).clamp(0.0, 1.0);
            let hz = |f: f64| 1.0 / (1.0 + ((f - 125.0) / 90.0).max(0.0));
            let sum: f64 = (1..32).map(|k| {
                let f = 125.0 * f64::from(k);
                let throat: f64 = VOWELS[word % 4].iter().map(|v| 1.0 / (1.0 + ((f - v) / 90.0).powi(2))).sum();
                (throat + 0.03) * hz(f).sqrt() * (turn * f * t + 4.0 * f64::from(k) * (turn * 3.0 * t).sin()).sin()
            }).sum();
            (0.35 * loud * sum) as f32
        }).collect()
    }

    fn hiss(frames: usize, a: f32, mut seed: u32) -> Vec<f32> {
        (0..frames).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * a
        }).collect()
    }

    fn plus(a: &[f32], b: &[f32]) -> Vec<f32> {
        a.iter().zip(b).map(|(a, b)| a + b).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// What comes out of the effect, brought back where it was; the blocks are of `parts` samples, one after
    /// another.
    fn run(rate: u32, amount: f32, sides: &[Vec<f32>], parts: &[usize]) -> Vec<Vec<f32>> {
        let mut fx = VoiceCleanup.instantiate(rate, sides.len());
        let mut set = defaults(VoiceCleanup::INFO.params);
        set.extend(values([("amount", amount.into())]));
        let (params, late) = (Params::new(VoiceCleanup::INFO.params, &set), fx.latency());
        let sides: Vec<Vec<f32>> = sides.iter().map(|s| s.iter().copied().chain(vec![0.0; late]).collect()).collect();
        let (mut out, mut parts) = (vec![Vec::new(); sides.len()], parts.iter().cycle());
        while out[0].len() < sides[0].len() {
            let at = out[0].len();
            let to = (at + parts.next().unwrap()).min(sides[0].len());
            let mut buf = AudioBuffer::from_channels(sides.iter().map(|s| s[at..to].to_vec()).collect());
            fx.process(&mut buf, &params, &AudioContext { sample_rate: rate, time: Time::ZERO });
            out.iter_mut().enumerate().for_each(|(c, out)| out.extend_from_slice(buf.channel(c)));
        }
        out.iter_mut().for_each(|o| drop(o.drain(..late)));
        out
    }

    #[test]
    fn an_instant_goes_to_its_frequencies_and_back() {
        let known = known();
        assert_eq!(known.bands.iter().sum::<usize>(), TONES);
        assert_eq!((known.bands[0], known.bands[BANDS - 1]), (2, 67));
        let sound: Vec<Tone> = hiss(2 * SIZE, 1.0, 3).chunks_exact(2).map(|p| [p[0], p[1]]).collect();
        let (mut v, mut w) = (sound.clone(), vec![[0.0; 2]; SIZE]);
        known.fourier.run(&mut v, &mut w, false);
        for k in [0, 1, 7, 480, 959] {
            let slow = sound.iter().enumerate().fold([0.0f64; 2], |s, (n, x)| {
                let (sin, cos) = (-std::f64::consts::TAU * (k * n % SIZE) as f64 / SIZE as f64).sin_cos();
                let [re, im] = x.map(f64::from);
                [s[0] + re * cos - im * sin, s[1] + re * sin + im * cos]
            });
            assert!((0..2).all(|i| (f64::from(v[k][i]) - slow[i]).abs() < 1e-3), "{k}: {:?} instead of {slow:?}", v[k]);
        }
        known.fourier.run(&mut v, &mut w, true);
        assert!(v.iter().zip(&sound).all(|(a, b)| (0..2).all(|i| (a[i] / SIZE as f32 - b[i]).abs() < 1e-5)));
    }

    /// The same sound went through the published network, with its weights as published, in another
    /// program.
    #[test]
    fn the_network_answers_as_published() {
        let sound = plus(&talk(RATE, 0.6), &hiss(28_800, 0.03, 9));
        let mut voice = Voice::new(1);
        let (mut gains, mut ways) = (Vec::new(), Vec::new());
        for hop in sound.chunks_exact(HOP) {
            voice.hear(&mut [hop.to_vec()], 0.0);
            gains.push(voice.aside.gains);
            ways.push(voice.aside.ways.clone());
        }
        for (instant, band, e) in [(20, 0, 0.3651), (20, 5, 0.2462), (20, 12, 0.2729), (20, 25, 0.0862), (29, 8, 0.3062), (50, 3, 0.4248), (50, 20, 0.3239)] {
            let got = gains[instant][band];
            assert!((got - e).abs() < 0.03, "gain {instant}, {band}: {got} instead of {e}");
        }
        for (instant, tone, way, e) in [(20, 5, 4, 0.7358), (20, 10, 5, 0.0006), (20, 40, 4, 0.9169), (50, 20, 4, 0.5811), (50, 7, 8, 0.0007)] {
            let got = ways[instant][tone * 2 * ORDER + way];
            assert!((got - e).abs() < 0.03, "way {instant}, {tone}, {way}: {got} instead of {e}");
        }
    }

    #[test]
    fn nothing_changes_but_the_time_when_nothing_is_taken_away() {
        for rate in [48_000, 44_100, 96_000, 22_050] {
            let n = rate as usize / 2;
            let sides = [talk(rate, 0.5), (0..n).map(|i| 0.3 * (i as f32 * 0.31).sin()).collect()];
            let whole = run(rate, 0.0, &sides, &[512]);
            for (side, (out, sound)) in whole.iter().zip(&sides).enumerate() {
                let worst = out.iter().zip(sound).skip(200).take(n - 400).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(worst < 2e-4, "{rate} Hz, side {side}: {worst}");
            }
            // Whatever the blocks.
            assert_eq!(whole, run(rate, 0.0, &sides, &[1, 7, 480, 481, 1300]));
        }
    }

    #[test]
    fn a_voice_comes_out_of_the_noise() {
        for rate in [48_000, 44_100] {
            let voice = talk(rate, 2.4);
            let noise = hiss(voice.len(), 0.06, 5);
            let out = &run(rate, 100.0, &[plus(&voice, &noise)], &[512])[0];
            let half = run(rate, 50.0, &[plus(&voice, &noise)], &[512]);
            // The second half: a word, then the quiet after it, and so on.
            let second = |from: f64, to: f64| (from * f64::from(rate)) as usize..(to * f64::from(rate)) as usize;
            for word in 3..6 {
                let start = 0.35 * f64::from(word);
                let (said, quiet) = (second(start + 0.05, start + 0.2), second(start + 0.27, start + 0.33));
                let kept = gain_to_db(rms(&out[said.clone()]) / rms(&voice[said]));
                assert!(kept.abs() < 1.5, "{rate} Hz: word {word}, {kept} dB");
                let left = gain_to_db(rms(&out[quiet.clone()]) / rms(&noise[quiet.clone()]));
                assert!(left < -25.0, "{rate} Hz: after word {word}, {left} dB of noise");
                let left = gain_to_db(rms(&half[0][quiet.clone()]) / rms(&noise[quiet]));
                assert!((left + 20.0).abs() < 1.5, "{rate} Hz: at a half, {left} dB");
            }
        }
    }

    #[test]
    fn a_voice_stays_on_its_side() {
        let voice = talk(RATE, 1.5);
        let right: Vec<f32> = voice.iter().map(|v| v * 0.25).collect();
        let out = run(RATE, 100.0, &[plus(&voice, &hiss(voice.len(), 0.03, 1)), plus(&right, &hiss(voice.len(), 0.03, 2))], &[512]);
        let apart = gain_to_db(rms(&out[0][24_000..]) / rms(&out[1][24_000..]));
        assert!((apart - 12.04).abs() < 0.5, "{apart} dB");
    }

    #[test]
    fn it_forgets_and_takes_a_silence_for_nothing() {
        let sound = plus(&talk(RATE, 0.6), &hiss(28_800, 0.03, 9));
        let mut voice = Voice::new(1);
        let hear = |voice: &mut Voice, sound: &[f32]| -> Vec<f32> {
            let mut out = sound.to_vec();
            out.chunks_exact_mut(HOP).for_each(|hop| voice.hear(&mut [hop], 0.0));
            out
        };
        let first = hear(&mut voice, &sound);
        let silence = hear(&mut voice, &[0.0; 48_000]);
        assert!(silence[10 * HOP..].iter().all(|s| *s == 0.0));
        // The voice goes on as before the silence.
        let again = hear(&mut voice, &sound);
        let words = 4 * HOP..20 * HOP;
        assert!(gain_to_db(rms(&again[words.clone()]) / rms(&first[words])).abs() < 1.0);
        voice.forget();
        assert_eq!(first, hear(&mut voice, &sound));
        // A silence before the first sound changes nothing.
        voice.forget();
        assert!(hear(&mut voice, &[0.0; 9600]).iter().all(|s| *s == 0.0));
        assert_eq!(first, hear(&mut voice, &sound));
    }
}
