//! The library's audio effects, beyond the first track effects of [`crate::fx`]: filter,
//! restoration (noise, hum, sibilance), limiter, modulation (chorus, flanger, phaser, tremolo,
//! auto-pan, ring modulator), character (distortion, bitcrusher), pitch, echo and stereo.
//!
//! Everything is written here, with no outside library. Parameters are read at every block, so
//! all of them can be animated and changed during playback.

use std::collections::VecDeque;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::{AudioContext, AudioFx, AudioProcessor, BandKind, Biquad, EqBand, plugin, time_coef};
use crate::{AudioBuffer, db_to_gain, gain_to_db};

pub(crate) fn all() -> Vec<Arc<dyn AudioFx>> {
    vec![
        Arc::new(Filter),
        Arc::new(crate::voice::VoiceCleanup),
        Arc::new(NoiseReduction),
        Arc::new(HumRemover),
        Arc::new(DeEsser),
        Arc::new(Limiter),
        Arc::new(Chorus),
        Arc::new(Flanger),
        Arc::new(Phaser),
        Arc::new(Tremolo),
        Arc::new(AutoPan),
        Arc::new(RingModulator),
        Arc::new(Distortion),
        Arc::new(Bitcrusher),
        Arc::new(PitchShift),
        Arc::new(PingPong),
        Arc::new(StereoTools),
    ]
}

/// `AudioFx` of a plug-in whose processor is built by `$make`.
macro_rules! processor {
    ($name:ident, |$sr:tt, $ch:tt| $make:expr) => {
        impl AudioFx for $name {
            fn info(&self) -> &'static PluginInfo {
                &Self::INFO
            }
            fn instantiate(&self, $sr: u32, $ch: usize) -> Box<dyn AudioProcessor> {
                Box::new($make)
            }
        }
    };
    // It only knows a left and a right.
    ($name:ident, |$sr:tt, $ch:tt| by_sides => $make:expr) => {
        impl AudioFx for $name {
            fn info(&self) -> &'static PluginInfo {
                &Self::INFO
            }
            fn instantiate(&self, $sr: u32, $ch: usize) -> Box<dyn AudioProcessor> {
                crate::around::by_sides($ch, |_| Box::new($make))
            }
        }
    };
}

fn mix(dry: f32, wet: f32, amount: f32) -> f32 {
    dry + (wet - dry) * amount
}

/// Low-frequency oscillator phase (0 … 1) moved on by `rate` Hz for one sample.
fn advance(phase: &mut f32, rate: f32, sample_rate: u32) {
    *phase = (*phase + rate / sample_rate as f32).fract();
}

/// Circular delay line read at a fractional delay (linear interpolation).
#[derive(Clone)]
struct Line {
    data: Vec<f32>,
    pos: usize,
}

impl Line {
    fn new(len: usize) -> Line {
        Line { data: vec![0.0; len.max(2)], pos: 0 }
    }
    fn write(&mut self, x: f32) {
        self.pos = (self.pos + 1) % self.data.len();
        self.data[self.pos] = x;
    }
    /// The sample written `delay` samples ago (0: the last one written).
    fn read(&self, delay: f32) -> f32 {
        let len = self.data.len();
        let d = delay.clamp(0.0, (len - 2) as f32);
        let (k, f) = (d.floor() as usize, d.fract());
        let a = self.data[(self.pos + len - k) % len];
        let b = self.data[(self.pos + len - k - 1) % len];
        a + (b - a) * f
    }
    fn clear(&mut self) {
        self.data.fill(0.0);
    }
}

// ---------------------------------------------------------------------------------------------
// Filter

plugin!(Filter, "rveg.filter", n_("Filter"), n_("Filter"), [
    ParamSpec::choice("kind", n_("Type"), &[n_("Low-pass"), n_("High-pass"), n_("Band-pass"), n_("Notch")], 0),
    ParamSpec::float("freq", n_("Frequency"), n_("Hz"), 20.0, 20000.0, 1000.0),
    ParamSpec::float("q", n_("Resonance"), "", 0.1, 20.0, 0.707),
    ParamSpec::toggle("steep", n_("Steep slope (24 dB/octave)"), false),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 1.0),
]);
processor!(Filter, |sample_rate, channels| FilterProc { sample_rate, design: None, stages: [Biquad::IDENTITY; 2], state: vec![[[0.0; 2]; 2]; channels] });

struct FilterProc {
    sample_rate: u32,
    design: Option<(u32, f32, f32, bool)>,
    stages: [Biquad; 2],
    state: Vec<[[f32; 2]; 2]>,
}

impl AudioProcessor for FilterProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let design = (p.choice("kind"), p.float("freq", ctx.time), p.float("q", ctx.time), p.toggle("steep"));
        if self.design != Some(design) {
            let (kind, freq, q, steep) = design;
            let kind = [BandKind::LowPass, BandKind::HighPass, BandKind::BandPass, BandKind::Notch][kind.min(3) as usize];
            // Steep: two stages, Butterworth when the resonance is neutral (0.707).
            let qs = if steep && matches!(kind, BandKind::LowPass | BandKind::HighPass) { [q * 0.765, q * 1.848] } else { [q; 2] };
            for (stage, q) in self.stages.iter_mut().zip(qs) {
                *stage = Biquad::design(&EqBand { kind, freq, gain_db: 0.0, q }, self.sample_rate);
            }
            self.design = Some(design);
        }
        let (stages, amount) = (if design.3 { 2 } else { 1 }, p.float("mix", ctx.time));
        for (ch, samples) in buf.channels_mut().into_iter().enumerate() {
            let z = &mut self.state[ch];
            for s in samples.iter_mut() {
                let mut y = *s;
                for (f, z) in self.stages.iter().zip(z.iter_mut()).take(stages) {
                    y = f.tick(z, y);
                }
                *s = mix(*s, y, amount);
            }
        }
    }
    fn reset(&mut self) {
        self.state.iter_mut().flatten().for_each(|z| *z = [0.0; 2]);
    }
}

// ---------------------------------------------------------------------------------------------
// Noise reduction: spectral subtraction, the noise learned by itself

plugin!(NoiseReduction, "rveg.audio_denoise", n_("Noise reduction"), n_("Restoration"), [
    ParamSpec::float("reduction", n_("Reduction"), n_("dB"), 0.0, 40.0, 18.0),
    ParamSpec::float("sensitivity", n_("Sensitivity"), "", 0.5, 4.0, 2.5),
]);
processor!(NoiseReduction, |sample_rate, channels| Denoiser::new(sample_rate, channels));

/// Analysis size (≈ 10.7 ms at 48 kHz, also the latency) and hop (half of it).
const NR_SIZE: usize = 512;
const NR_HOP: usize = NR_SIZE / 2;
const NR_BINS: usize = NR_SIZE / 2 + 1;

/// In-place radix-2 FFT (`inverse`: unnormalized inverse).
pub(crate) fn fft(re: &mut [f32], im: &mut [f32], inverse: bool) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2;
    while len <= n {
        let ang = sign * TAU / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (ang * k as f32).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len <<= 1;
    }
}

struct DenoiseChannel {
    input: Vec<f32>,
    output: Vec<f32>,
    acc: Vec<f32>,
    /// Smoothed power per bin, the noise estimate, the gain wanted, the gain applied.
    power: Vec<f32>,
    noise: Vec<f32>,
    wanted: Vec<f32>,
    gain: Vec<f32>,
    learned: bool,
}

struct Denoiser {
    sample_rate: u32,
    window: Vec<f32>,
    channels: Vec<DenoiseChannel>,
    /// Samples taken since the last analysis.
    fill: usize,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Denoiser {
    fn new(sample_rate: u32, channels: usize) -> Denoiser {
        // √Hann: analysis × synthesis sums to 1 at half overlap.
        let window = (0..NR_SIZE).map(|i| (PI * i as f32 / NR_SIZE as f32).sin()).collect();
        let channel = || DenoiseChannel {
            input: vec![0.0; NR_SIZE],
            output: vec![0.0; NR_HOP],
            acc: vec![0.0; NR_SIZE],
            power: vec![0.0; NR_BINS],
            noise: vec![0.0; NR_BINS],
            wanted: vec![1.0; NR_BINS],
            gain: vec![1.0; NR_BINS],
            learned: false,
        };
        Denoiser { sample_rate, window, channels: (0..channels).map(|_| channel()).collect(), fill: 0, re: vec![0.0; NR_SIZE], im: vec![0.0; NR_SIZE] }
    }

    fn analyse(&mut self, ch: usize, floor: f32, sensitivity: f32) {
        let c = &mut self.channels[ch];
        for i in 0..NR_SIZE {
            self.re[i] = c.input[i] * self.window[i];
            self.im[i] = 0.0;
        }
        fft(&mut self.re, &mut self.im, false);
        // A bin that stays under 3× the estimate is noise: the estimate is its average. Above,
        // a voice is there: the estimate only creeps up, by 3 dB a second.
        let rise = 10f32.powf(0.3 * NR_HOP as f32 / self.sample_rate as f32);
        // The power rises slowly and falls fast: a lone spike of noise does not open its bin,
        // and the end of a word does not keep it open.
        for k in 0..NR_BINS {
            let p = self.re[k] * self.re[k] + self.im[k] * self.im[k];
            c.power[k] = match (c.learned, p > c.power[k]) {
                (false, _) => p,
                (true, true) => 0.7 * c.power[k] + 0.3 * p,
                (true, false) => 0.3 * c.power[k] + 0.7 * p,
            };
            c.noise[k] = if !c.learned {
                c.power[k]
            } else if c.power[k] < 3.0 * c.noise[k] {
                0.9 * c.noise[k] + 0.1 * c.power[k]
            } else {
                c.noise[k] * rise
            };
            c.wanted[k] = (1.0 - sensitivity * c.noise[k] / c.power[k].max(1e-20)).max(0.0).sqrt();
        }
        c.learned = true;
        // The gains are smoothed across neighbouring bins and over ≈ 10 ms: no "musical noise"
        // twitter.
        let glide = time_coef(10.0, self.sample_rate / NR_HOP as u32);
        for k in 0..NR_BINS {
            let side = |j: usize| c.wanted[j.min(NR_BINS - 1)];
            let wanted = ((side(k.saturating_sub(1)) + 2.0 * c.wanted[k] + side(k + 1)) * 0.25).max(floor);
            c.gain[k] = c.gain[k] * glide + wanted * (1.0 - glide);
        }
        for k in 0..NR_BINS {
            let g = c.gain[k];
            self.re[k] *= g;
            self.im[k] *= g;
            if k > 0 && k < NR_SIZE / 2 {
                self.re[NR_SIZE - k] = self.re[k];
                self.im[NR_SIZE - k] = -self.im[k];
            }
        }
        fft(&mut self.re, &mut self.im, true);
        let norm = 1.0 / NR_SIZE as f32;
        for i in 0..NR_SIZE {
            c.acc[i] += self.re[i] * norm * self.window[i];
        }
        c.output.copy_from_slice(&c.acc[..NR_HOP]);
        c.acc.copy_within(NR_HOP.., 0);
        c.acc[NR_SIZE - NR_HOP..].fill(0.0);
        c.input.copy_within(NR_HOP.., 0);
    }
}

impl AudioProcessor for Denoiser {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let floor = db_to_gain(-p.float("reduction", ctx.time));
        let sensitivity = p.float("sensitivity", ctx.time);
        let n = buf.frames();
        let channels = buf.channels().min(self.channels.len());
        for i in 0..n {
            let slot = NR_SIZE - NR_HOP + self.fill;
            for ch in 0..channels {
                let s = &mut buf.channel_mut(ch)[i];
                let c = &mut self.channels[ch];
                c.input[slot] = *s;
                *s = c.output[self.fill];
            }
            self.fill += 1;
            if self.fill == NR_HOP {
                self.fill = 0;
                for ch in 0..channels {
                    self.analyse(ch, floor, sensitivity);
                }
            }
        }
    }
    fn reset(&mut self) {
        for c in &mut self.channels {
            c.input.fill(0.0);
            c.output.fill(0.0);
            c.acc.fill(0.0);
            c.wanted.fill(1.0);
            c.gain.fill(1.0);
            c.learned = false;
        }
        self.fill = 0;
    }
    fn latency(&self) -> usize {
        NR_SIZE
    }
}

// ---------------------------------------------------------------------------------------------
// Hum remover: notches on the mains frequency and its harmonics

plugin!(HumRemover, "rveg.dehum", n_("Hum remover"), n_("Restoration"), [
    ParamSpec::choice("mains", n_("Mains frequency"), &[n_("50 Hz (Europe, Asia, Africa)"), n_("60 Hz (Americas)")], 0),
    ParamSpec::count("harmonics", n_("Harmonics"), 1.0, 10.0, 5.0),
    ParamSpec::float("q", n_("Sharpness"), "", 2.0, 60.0, 15.0),
]);
processor!(HumRemover, |sample_rate, channels| HumProc { sample_rate, design: None, notches: Vec::new(), state: vec![Vec::new(); channels] });

struct HumProc {
    sample_rate: u32,
    design: Option<(u32, u32, f32)>,
    notches: Vec<Biquad>,
    state: Vec<Vec<[f32; 2]>>,
}

impl AudioProcessor for HumProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let design = (p.choice("mains"), p.float("harmonics", ctx.time).round().clamp(1.0, 10.0) as u32, p.float("q", ctx.time));
        if self.design != Some(design) {
            let base = if design.0 == 1 { 60.0 } else { 50.0 };
            let nyquist = self.sample_rate as f32 * 0.45;
            self.notches = (1..=design.1)
                .map(|k| base * k as f32)
                .filter(|f| *f < nyquist)
                .map(|freq| Biquad::design(&EqBand { kind: BandKind::Notch, freq, gain_db: 0.0, q: design.2 }, self.sample_rate))
                .collect();
            self.state.iter_mut().for_each(|s| s.resize(self.notches.len(), [0.0; 2]));
            self.design = Some(design);
        }
        for (ch, samples) in buf.channels_mut().into_iter().enumerate() {
            for s in samples.iter_mut() {
                *s = self.notches.iter().zip(self.state[ch].iter_mut()).fold(*s, |x, (f, z)| f.tick(z, x));
            }
        }
    }
    fn reset(&mut self) {
        self.state.iter_mut().flatten().for_each(|z| *z = [0.0; 2]);
    }
}

// ---------------------------------------------------------------------------------------------
// De-esser: only the high band is turned down, while it is too loud. The band is what a
// low-pass leaves (x − low(x)): the two add back to the exact input, with no phase trouble.

plugin!(DeEsser, "rveg.deesser", n_("De-esser"), n_("Restoration"), [
    ParamSpec::float("freq", n_("Frequency"), n_("Hz"), 2000.0, 12000.0, 5500.0),
    ParamSpec::float("threshold", n_("Threshold"), n_("dB"), -60.0, 0.0, -28.0),
    ParamSpec::float("range", n_("Maximum reduction"), n_("dB"), 0.0, 24.0, 10.0),
]);
processor!(DeEsser, |sample_rate, channels| DeEsserProc { sample_rate, freq: 0.0, split: Biquad::IDENTITY, state: vec![[0.0; 2]; channels], env: 0.0 });

struct DeEsserProc {
    sample_rate: u32,
    freq: f32,
    split: Biquad,
    state: Vec<[f32; 2]>,
    env: f32,
}

impl AudioProcessor for DeEsserProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let freq = p.float("freq", ctx.time);
        if freq != self.freq {
            self.split = Biquad::design(&EqBand { kind: BandKind::LowPass, freq, gain_db: 0.0, q: std::f32::consts::FRAC_1_SQRT_2 }, self.sample_rate);
            self.freq = freq;
        }
        let (threshold, range) = (p.float("threshold", ctx.time), p.float("range", ctx.time));
        let (attack, release) = (time_coef(0.5, self.sample_rate), time_coef(60.0, self.sample_rate));
        let channels = buf.channels().min(self.state.len());
        let mut high = [0.0f32; 8];
        for i in 0..buf.frames() {
            let mut level = 0.0f32;
            for (ch, h) in high.iter_mut().enumerate().take(channels) {
                let x = buf.channel(ch)[i];
                *h = x - self.split.tick(&mut self.state[ch], x);
                level = level.max(h.abs());
            }
            let coef = if level > self.env { attack } else { release };
            self.env = level + (self.env - level) * coef;
            // 4:1 above the threshold, at most `range` dB.
            let over = gain_to_db(self.env) - threshold;
            let g = if over > 0.0 { db_to_gain(-(over * 0.75).min(range)) } else { 1.0 };
            for (ch, h) in high.iter().enumerate().take(channels) {
                buf.channel_mut(ch)[i] -= h * (1.0 - g);
            }
        }
    }
    fn reset(&mut self) {
        self.state.iter_mut().for_each(|z| *z = [0.0; 2]);
        self.env = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Limiter: looks ahead (1.5 ms), never lets a sample over the ceiling

plugin!(Limiter, "rveg.limiter", n_("Limiter"), n_("Dynamics"), [
    ParamSpec::float("input", n_("Input gain"), n_("dB"), 0.0, 24.0, 0.0),
    ParamSpec::float("ceiling", n_("Ceiling"), n_("dB"), -24.0, 0.0, -1.0),
    ParamSpec::float("release", n_("Release"), n_("ms"), 1.0, 1000.0, 80.0),
]);
processor!(Limiter, |sample_rate, channels| LimiterProc::new(sample_rate, channels));

struct LimiterProc {
    sample_rate: u32,
    ahead: usize,
    lines: Vec<Vec<f32>>,
    /// Gains wanted by the samples of the window: increasing values, for a running minimum.
    window: VecDeque<(u64, f32)>,
    /// The last `ahead` minimums, and their sum: the gain is their average, so it glides.
    held: Vec<f32>,
    sum: f64,
    n: u64,
    env: f32,
}

impl LimiterProc {
    fn new(sample_rate: u32, channels: usize) -> LimiterProc {
        let ahead = ((0.0015 * sample_rate as f32) as usize).max(1);
        LimiterProc { sample_rate, ahead, lines: vec![vec![0.0; ahead + 1]; channels], window: VecDeque::new(), held: vec![1.0; ahead], sum: ahead as f64, n: 0, env: 1.0 }
    }
}

impl AudioProcessor for LimiterProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let input = db_to_gain(p.float("input", ctx.time));
        let ceiling = db_to_gain(p.float("ceiling", ctx.time));
        let release = time_coef(p.float("release", ctx.time), self.sample_rate);
        let channels = buf.channels().min(self.lines.len());
        let len = self.ahead + 1;
        for i in 0..buf.frames() {
            let slot = (self.n % len as u64) as usize;
            let mut peak = 0.0f32;
            for ch in 0..channels {
                let x = buf.channel(ch)[i] * input;
                peak = peak.max(x.abs());
                self.lines[ch][slot] = x;
            }
            let wanted = if peak > ceiling { ceiling / peak } else { 1.0 };
            while self.window.back().is_some_and(|(_, g)| *g >= wanted) {
                self.window.pop_back();
            }
            self.window.push_back((self.n, wanted));
            while self.window.front().is_some_and(|(k, _)| *k + (len as u64) <= self.n) {
                self.window.pop_front();
            }
            let held = self.window.front().map_or(1.0, |(_, g)| *g);
            let h = (self.n % self.ahead as u64) as usize;
            self.sum += held as f64 - self.held[h] as f64;
            self.held[h] = held;
            let smooth = (self.sum / self.ahead as f64) as f32;
            self.env = if smooth < self.env { smooth } else { smooth + (self.env - smooth) * release };
            let out = ((self.n + 1) % len as u64) as usize;
            for ch in 0..channels {
                buf.channel_mut(ch)[i] = (self.lines[ch][out] * self.env).clamp(-ceiling, ceiling);
            }
            self.n += 1;
        }
    }
    fn reset(&mut self) {
        self.lines.iter_mut().for_each(|l| l.fill(0.0));
        self.window.clear();
        self.held.fill(1.0);
        self.sum = self.ahead as f64;
        self.n = 0;
        self.env = 1.0;
    }
    fn latency(&self) -> usize {
        self.ahead
    }
}

// ---------------------------------------------------------------------------------------------
// Chorus and flanger: a delay swept by an oscillator, the right side a quarter turn apart

plugin!(Chorus, "rveg.chorus", n_("Chorus"), n_("Modulation"), [
    ParamSpec::float("rate", n_("Rate"), n_("Hz"), 0.05, 5.0, 0.8),
    ParamSpec::float("depth", n_("Depth"), n_("ms"), 0.0, 10.0, 3.0),
    ParamSpec::float("delay", n_("Delay"), n_("ms"), 5.0, 40.0, 15.0),
    ParamSpec::float("feedback", n_("Feedback"), "", 0.0, 0.9, 0.0),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 0.5),
]);
processor!(Chorus, |sample_rate, channels| Sweep::new(sample_rate, channels));

plugin!(Flanger, "rveg.flanger", n_("Flanger"), n_("Modulation"), [
    ParamSpec::float("rate", n_("Rate"), n_("Hz"), 0.05, 5.0, 0.25),
    ParamSpec::float("depth", n_("Depth"), n_("ms"), 0.0, 5.0, 2.0),
    ParamSpec::float("delay", n_("Delay"), n_("ms"), 0.1, 10.0, 1.0),
    ParamSpec::float("feedback", n_("Feedback"), "", -0.95, 0.95, 0.6),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 0.5),
]);
processor!(Flanger, |sample_rate, channels| Sweep::new(sample_rate, channels));

struct Sweep {
    sample_rate: u32,
    lines: Vec<Line>,
    last: Vec<f32>,
    phase: f32,
}

impl Sweep {
    fn new(sample_rate: u32, channels: usize) -> Sweep {
        Sweep { sample_rate, lines: vec![Line::new((0.055 * sample_rate as f32) as usize); channels], last: vec![0.0; channels], phase: 0.0 }
    }
}

impl AudioProcessor for Sweep {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let ms = self.sample_rate as f32 * 0.001;
        let (rate, depth, delay) = (p.float("rate", ctx.time), p.float("depth", ctx.time) * ms, p.float("delay", ctx.time) * ms);
        let (feedback, amount) = (p.float("feedback", ctx.time), p.float("mix", ctx.time));
        let channels = buf.channels().min(self.lines.len());
        for i in 0..buf.frames() {
            for ch in 0..channels {
                let lfo = 0.5 + 0.5 * (TAU * self.phase + ch as f32 * FRAC_PI_2).sin();
                let x = buf.channel(ch)[i];
                self.lines[ch].write(x + self.last[ch] * feedback);
                let wet = self.lines[ch].read(delay + depth * lfo);
                self.last[ch] = wet;
                buf.channel_mut(ch)[i] = mix(x, wet, amount);
            }
            advance(&mut self.phase, rate, self.sample_rate);
        }
    }
    fn reset(&mut self) {
        self.lines.iter_mut().for_each(Line::clear);
        self.last.fill(0.0);
        self.phase = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Phaser: all-pass stages swept from 200 Hz upward

plugin!(Phaser, "rveg.phaser", n_("Phaser"), n_("Modulation"), [
    ParamSpec::float("rate", n_("Rate"), n_("Hz"), 0.05, 5.0, 0.5),
    ParamSpec::float("depth", n_("Depth"), "", 0.0, 1.0, 0.8),
    ParamSpec::count("stages", n_("Stages"), 2.0, 12.0, 6.0),
    ParamSpec::float("feedback", n_("Feedback"), "", 0.0, 0.9, 0.4),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 0.5),
]);
processor!(Phaser, |sample_rate, channels| PhaserProc { sample_rate, state: vec![[0.0; 12]; channels], last: vec![0.0; channels], phase: 0.0 });

struct PhaserProc {
    sample_rate: u32,
    state: Vec<[f32; 12]>,
    last: Vec<f32>,
    phase: f32,
}

impl AudioProcessor for PhaserProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let (rate, depth) = (p.float("rate", ctx.time), p.float("depth", ctx.time));
        let stages = (p.float("stages", ctx.time).round() as usize).clamp(2, 12);
        let (feedback, amount) = (p.float("feedback", ctx.time), p.float("mix", ctx.time));
        let channels = buf.channels().min(self.state.len());
        for i in 0..buf.frames() {
            for ch in 0..channels {
                let lfo = 0.5 + 0.5 * (TAU * self.phase + ch as f32 * FRAC_PI_2).sin();
                let freq = (200.0 * 2f32.powf(lfo * depth * 5.0)).min(self.sample_rate as f32 * 0.45);
                let t = (PI * freq / self.sample_rate as f32).tan();
                let a = (t - 1.0) / (t + 1.0);
                let x = buf.channel(ch)[i];
                let mut y = x + self.last[ch] * feedback;
                for z in self.state[ch].iter_mut().take(stages) {
                    let out = a * y + *z;
                    *z = y - a * out;
                    y = out;
                }
                self.last[ch] = y;
                buf.channel_mut(ch)[i] = mix(x, (x + y) * 0.5, amount * 2.0).clamp(-4.0, 4.0);
            }
            advance(&mut self.phase, rate, self.sample_rate);
        }
    }
    fn reset(&mut self) {
        self.state.iter_mut().for_each(|s| s.fill(0.0));
        self.last.fill(0.0);
        self.phase = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Tremolo and auto-pan

plugin!(Tremolo, "rveg.tremolo", n_("Tremolo"), n_("Modulation"), [
    ParamSpec::float("rate", n_("Rate"), n_("Hz"), 0.1, 20.0, 5.0),
    ParamSpec::float("depth", n_("Depth"), "", 0.0, 1.0, 0.5),
    ParamSpec::choice("shape", n_("Shape"), &[n_("Smooth"), n_("Choppy")], 0),
]);
processor!(Tremolo, |sample_rate, _| Wobble { sample_rate, phase: 0.0 });

plugin!(AutoPan, "rveg.autopan", n_("Auto-pan"), n_("Modulation"), [
    ParamSpec::float("rate", n_("Rate"), n_("Hz"), 0.05, 10.0, 0.5),
    ParamSpec::float("depth", n_("Depth"), "", 0.0, 1.0, 1.0),
]);
processor!(AutoPan, |sample_rate, channels| by_sides => Wobble { sample_rate, phase: 0.0 });

/// Tremolo (the level goes up and down) or auto-pan (the sound goes left and right), told
/// apart by their parameters.
struct Wobble {
    sample_rate: u32,
    phase: f32,
}

impl AudioProcessor for Wobble {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let (rate, depth) = (p.float("rate", ctx.time), p.float("depth", ctx.time));
        let pan = !p.declares("shape");
        let choppy = !pan && p.choice("shape") == 1;
        let stereo = buf.channels() >= 2;
        for i in 0..buf.frames() {
            let s = (TAU * self.phase).sin();
            if pan && stereo {
                // Equal power: the centre keeps unity gain.
                let angle = (1.0 + depth * s) * FRAC_PI_4;
                let (gl, gr) = (angle.cos() * std::f32::consts::SQRT_2, angle.sin() * std::f32::consts::SQRT_2);
                buf.channel_mut(0)[i] *= gl;
                buf.channel_mut(1)[i] *= gr;
            } else if !pan {
                let wave = if choppy { (4.0 * s).tanh() / 4f32.tanh() } else { s };
                let g = 1.0 - depth * (0.5 + 0.5 * wave);
                for ch in buf.channels_mut() {
                    ch[i] *= g;
                }
            }
            advance(&mut self.phase, rate, self.sample_rate);
        }
    }
    fn reset(&mut self) {
        self.phase = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Ring modulator

plugin!(RingModulator, "rveg.ring_mod", n_("Ring modulator"), n_("Modulation"), [
    ParamSpec::float("freq", n_("Frequency"), n_("Hz"), 1.0, 2000.0, 60.0),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 0.8),
]);
processor!(RingModulator, |sample_rate, _| RingProc { sample_rate, phase: 0.0 });

struct RingProc {
    sample_rate: u32,
    phase: f32,
}

impl AudioProcessor for RingProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let (freq, amount) = (p.float("freq", ctx.time), p.float("mix", ctx.time));
        for i in 0..buf.frames() {
            let carrier = (TAU * self.phase).sin();
            for ch in buf.channels_mut() {
                ch[i] = mix(ch[i], ch[i] * carrier, amount);
            }
            advance(&mut self.phase, freq, self.sample_rate);
        }
    }
    fn reset(&mut self) {
        self.phase = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Distortion and bitcrusher

plugin!(Distortion, "rveg.distortion", n_("Distortion"), n_("Character"), [
    ParamSpec::choice("kind", n_("Type"), &[n_("Warm (tube)"), n_("Hard clipping"), n_("Fuzz")], 0),
    ParamSpec::float("drive", n_("Drive"), n_("dB"), 0.0, 40.0, 12.0),
    ParamSpec::float("tone", n_("High cut: frequency"), n_("Hz"), 500.0, 20000.0, 9000.0),
    ParamSpec::float("output", n_("Output"), n_("dB"), -24.0, 12.0, -6.0),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 1.0),
]);
processor!(Distortion, |sample_rate, channels| DistortionProc { sample_rate, tone: 0.0, filter: Biquad::IDENTITY, state: vec![[0.0; 2]; channels], dc: vec![[0.0; 2]; channels] });

struct DistortionProc {
    sample_rate: u32,
    tone: f32,
    filter: Biquad,
    state: Vec<[f32; 2]>,
    /// DC blocker per channel (previous input, previous output): fuzz is lopsided.
    dc: Vec<[f32; 2]>,
}

impl AudioProcessor for DistortionProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let tone = p.float("tone", ctx.time);
        if tone != self.tone {
            self.filter = Biquad::design(&EqBand { kind: BandKind::LowPass, freq: tone, gain_db: 0.0, q: std::f32::consts::FRAC_1_SQRT_2 }, self.sample_rate);
            self.tone = tone;
        }
        let kind = p.choice("kind");
        let (drive, out) = (db_to_gain(p.float("drive", ctx.time)), db_to_gain(p.float("output", ctx.time)));
        let amount = p.float("mix", ctx.time);
        let pole = 1.0 - TAU * 20.0 / self.sample_rate as f32;
        for (ch, samples) in buf.channels_mut().into_iter().enumerate().take(self.state.len()) {
            for s in samples.iter_mut() {
                let x = *s * drive;
                let shaped = match kind {
                    1 => x.clamp(-1.0, 1.0),
                    2 => (x + 0.4).tanh() - 0.4f32.tanh(),
                    _ => x.tanh(),
                };
                let [px, py] = self.dc[ch];
                let blocked = shaped - px + pole * py;
                self.dc[ch] = [shaped, blocked];
                let wet = self.filter.tick(&mut self.state[ch], blocked) * out;
                *s = mix(*s, wet, amount);
            }
        }
    }
    fn reset(&mut self) {
        self.state.iter_mut().for_each(|z| *z = [0.0; 2]);
        self.dc.iter_mut().for_each(|z| *z = [0.0; 2]);
    }
}

plugin!(Bitcrusher, "rveg.bitcrusher", n_("Bitcrusher"), n_("Character"), [
    ParamSpec::count("bits", n_("Bits"), 1.0, 16.0, 8.0),
    ParamSpec::count("downsample", n_("Sample rate division"), 1.0, 32.0, 4.0),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 1.0),
]);
processor!(Bitcrusher, |_, channels| CrushProc { held: vec![0.0; channels], count: 0 });

struct CrushProc {
    held: Vec<f32>,
    count: usize,
}

impl AudioProcessor for CrushProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let bits = p.float("bits", ctx.time).round().clamp(1.0, 16.0);
        let every = (p.float("downsample", ctx.time).round() as usize).clamp(1, 32);
        let amount = p.float("mix", ctx.time);
        let step = 2.0 / 2f32.powf(bits);
        let channels = buf.channels().min(self.held.len());
        for i in 0..buf.frames() {
            if self.count == 0 {
                for ch in 0..channels {
                    self.held[ch] = ((buf.channel(ch)[i] / step).round() * step).clamp(-1.0, 1.0);
                }
            }
            self.count = (self.count + 1) % every;
            for ch in 0..channels {
                let x = buf.channel(ch)[i];
                buf.channel_mut(ch)[i] = mix(x, self.held[ch], amount);
            }
        }
    }
    fn reset(&mut self) {
        self.held.fill(0.0);
        self.count = 0;
    }
}

// ---------------------------------------------------------------------------------------------
// Pitch shift: two read heads glide through a delay line, crossfaded; the length does not
// change (unlike the playback rate, which changes both)

plugin!(PitchShift, "rveg.pitch_shift", n_("Pitch shift"), n_("Pitch"), [
    ParamSpec::float("semitones", n_("Semitones"), "", -24.0, 24.0, 0.0),
    ParamSpec::float("cents", n_("Fine tune"), n_("cents"), -100.0, 100.0, 0.0),
    ParamSpec::float("window", n_("Grain size"), n_("ms"), 20.0, 120.0, 50.0),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 1.0),
]);
processor!(PitchShift, |sample_rate, channels| PitchProc { sample_rate, lines: vec![Line::new((0.125 * sample_rate as f32) as usize + 4); channels], phase: 0.0 });

struct PitchProc {
    sample_rate: u32,
    lines: Vec<Line>,
    phase: f32,
}

impl AudioProcessor for PitchProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let ratio = 2f32.powf((p.float("semitones", ctx.time) + p.float("cents", ctx.time) * 0.01) / 12.0);
        let window = (p.float("window", ctx.time) * 0.001 * self.sample_rate as f32).max(16.0);
        let amount = p.float("mix", ctx.time);
        let channels = buf.channels().min(self.lines.len());
        for i in 0..buf.frames() {
            let (a, b) = (self.phase, (self.phase + 0.5).fract());
            // sin² + cos² = 1: constant power, and each head is silent when it jumps back.
            let (ga, gb) = ((PI * a).sin().powi(2), (PI * b).sin().powi(2));
            for ch in 0..channels {
                let x = buf.channel(ch)[i];
                let line = &mut self.lines[ch];
                line.write(x);
                let wet = line.read(a * window) * ga + line.read(b * window) * gb;
                buf.channel_mut(ch)[i] = mix(x, wet, amount);
            }
            self.phase = (self.phase + (1.0 - ratio) / window).rem_euclid(1.0);
        }
    }
    fn reset(&mut self) {
        self.lines.iter_mut().for_each(Line::clear);
        self.phase = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Ping-pong delay: the echoes bounce from one side to the other

plugin!(PingPong, "rveg.ping_pong", n_("Ping-pong delay"), n_("Echo"), [
    ParamSpec::float("time", n_("Time"), n_("ms"), 10.0, 2000.0, 375.0),
    ParamSpec::float("feedback", n_("Feedback"), "", 0.0, 0.95, 0.45),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 0.35),
]);
processor!(PingPong, |sample_rate, channels| by_sides => PingPongProc { sample_rate, left: Line::new(2 * sample_rate as usize + 2), right: Line::new(2 * sample_rate as usize + 2) });

struct PingPongProc {
    sample_rate: u32,
    left: Line,
    right: Line,
}

impl AudioProcessor for PingPongProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let delay = (p.float("time", ctx.time) * 0.001 * self.sample_rate as f32).round() - 1.0;
        let (feedback, amount) = (p.float("feedback", ctx.time), p.float("mix", ctx.time));
        let stereo = buf.channels() >= 2;
        for i in 0..buf.frames() {
            let (l, r) = if stereo { (buf.channel(0)[i], buf.channel(1)[i]) } else { (buf.channel(0)[i], buf.channel(0)[i]) };
            let (el, er) = (self.left.read(delay), self.right.read(delay));
            self.left.write((l + r) * 0.5 + er * feedback);
            self.right.write(el);
            buf.channel_mut(0)[i] = mix(l, el, amount);
            if stereo {
                buf.channel_mut(1)[i] = mix(r, er, amount);
            }
        }
    }
    fn reset(&mut self) {
        self.left.clear();
        self.right.clear();
    }
}

// ---------------------------------------------------------------------------------------------
// Stereo tools: width (0 = mono), swap, polarity

plugin!(StereoTools, "rveg.stereo", n_("Stereo tools"), n_("Stereo"), [
    ParamSpec::float("width", n_("Width"), "", 0.0, 2.0, 1.0),
    ParamSpec::toggle("swap", n_("Swap left and right"), false),
    ParamSpec::toggle("invert_left", n_("Invert left polarity"), false),
    ParamSpec::toggle("invert_right", n_("Invert right polarity"), false),
]);
processor!(StereoTools, |_, channels| by_sides => StereoProc);

struct StereoProc;

impl AudioProcessor for StereoProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        if buf.channels() < 2 {
            return;
        }
        let width = p.float("width", ctx.time);
        let (swap, il, ir) = (p.toggle("swap"), p.toggle("invert_left"), p.toggle("invert_right"));
        let sign = |inv: bool| if inv { -1.0 } else { 1.0 };
        for i in 0..buf.frames() {
            let (mut l, mut r) = (buf.channel(0)[i], buf.channel(1)[i]);
            if swap {
                std::mem::swap(&mut l, &mut r);
            }
            let (m, s) = ((l + r) * 0.5, (l - r) * 0.5 * width);
            buf.channel_mut(0)[i] = (m + s) * sign(il);
            buf.channel_mut(1)[i] = (m - s) * sign(ir);
        }
    }
    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::sine;
    use rveg_core::params::{defaults, values};
    use rveg_core::{ParamValue, ParamValues, Time};

    const SR: u32 = 48_000;

    /// Runs `fx` over `buf` in blocks of 512, `set` overriding its defaults.
    fn run(fx: &dyn AudioFx, set: ParamValues, mut buf: AudioBuffer) -> AudioBuffer {
        let mut v = defaults(fx.info().params);
        v.extend(set);
        let mut proc = fx.instantiate(SR, buf.channels());
        let params = Params::new(fx.info().params, &v);
        let mut out = AudioBuffer::new(buf.channels(), 0);
        let mut pos = 0;
        while pos < buf.frames() {
            let len = 512.min(buf.frames() - pos);
            let mut block = AudioBuffer::new(buf.channels(), len);
            for ch in 0..buf.channels() {
                block.channel_mut(ch).copy_from_slice(&buf.channel(ch)[pos..pos + len]);
            }
            proc.process(&mut block, &params, &AudioContext::new(SR, Time::from_samples(pos as i64, SR)));
            for ch in 0..buf.channels() {
                buf.channel_mut(ch)[pos..pos + len].copy_from_slice(block.channel(ch));
            }
            pos += len;
        }
        out.resize(buf.channels(), buf.frames());
        out.write_at(0, &buf);
        out
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    fn stereo(l: AudioBuffer, r: AudioBuffer) -> AudioBuffer {
        let mut b = AudioBuffer::new(2, l.frames());
        b.channel_mut(0).copy_from_slice(l.channel(0));
        b.channel_mut(1).copy_from_slice(r.channel(0));
        b
    }

    /// Repeatable white noise of amplitude `a`, the same on both sides.
    fn noise(frames: usize, a: f32, mut seed: u32) -> AudioBuffer {
        let mut b = AudioBuffer::new(2, frames);
        for i in 0..frames {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let s = ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * a;
            b.channel_mut(0)[i] = s;
            b.channel_mut(1)[i] = s;
        }
        b
    }

    #[test]
    fn every_effect_is_finite_on_loud_noise() {
        for fx in all() {
            let out = run(fx.as_ref(), ParamValues::new(), stereo(noise(24_000, 1.0, 1), noise(24_000, 1.0, 2)));
            assert!(out.channel(0).iter().chain(out.channel(1)).all(|s| s.is_finite() && s.abs() < 8.0), "{}", fx.info().id);
        }
    }

    /// On the six speakers of a home cinema: what is played by none of those behind is not brought there.
    #[test]
    fn every_effect_leaves_each_sound_on_its_speakers() {
        for fx in crate::fx::builtin() {
            let mut six = AudioBuffer::new(6, 24_000);
            for ch in 0..4 {
                six.channel_mut(ch).copy_from_slice(noise(24_000, 0.4, ch as u32 + 1).channel(0));
            }
            let id = fx.info().id;
            let out = run(fx.as_ref(), ParamValues::new(), six);
            assert_eq!((out.channels(), out.frames()), (6, 24_000), "{id}");
            assert!((0..6).all(|ch| out.channel(ch).iter().all(|s| s.is_finite() && s.abs() < 8.0)), "{id}");
            assert!((4..6).all(|ch| out.channel(ch).iter().all(|s| *s == 0.0)), "{id}: heard behind");
            assert!((0..3).all(|ch| rms(out.channel(ch)) > 1e-4), "{id}: a speaker lost its sound");
        }
    }

    #[test]
    fn filter_cuts_above_its_frequency() {
        let lp = |steep: bool, f: f32| rms(&run(&Filter, values([("freq", 1000.0.into()), ("steep", steep.into())]), sine(SR, f, 0.5, 24_000)).channel(0)[4800..]);
        assert!((gain_to_db(lp(false, 100.0) / 0.3536)).abs() < 0.2);
        // One octave above: −12 dB per octave asymptote, steeper with 24 dB.
        let (gentle, steep) = (gain_to_db(lp(false, 4000.0) / 0.3536), gain_to_db(lp(true, 4000.0) / 0.3536));
        assert!(gentle < -20.0 && steep < gentle - 15.0, "{gentle} {steep}");
    }

    #[test]
    fn hum_remover_takes_the_hum_and_leaves_the_voice() {
        let hum = |f: f32| rms(&run(&HumRemover, ParamValues::new(), sine(SR, f, 0.5, 48_000)).channel(0)[24_000..]);
        assert!(gain_to_db(hum(50.0) / 0.3536) < -30.0);
        assert!(gain_to_db(hum(150.0) / 0.3536) < -30.0);
        assert!(gain_to_db(hum(1000.0) / 0.3536).abs() < 0.5);
    }

    #[test]
    fn noise_reduction_lowers_the_floor_between_words() {
        // A "voice": 1 kHz bursts of 200 ms, every 400 ms, over a hiss.
        let n = SR as usize * 3;
        let hiss = noise(n, 0.02, 7);
        let mut voice = sine(SR, 1000.0, 0.3, n);
        for (i, s) in voice.channel_mut(0).iter_mut().enumerate() {
            if (i / 9600) % 2 == 1 {
                *s = 0.0;
            }
        }
        let mut both = voice.clone();
        both.add_from(&hiss, 1.0);
        let out = run(&NoiseReduction, ParamValues::new(), both);
        let lag = NR_SIZE;
        // A gap in the last second, and a burst (their edges aside).
        let gap = rms(&out.channel(0)[2 * 48_000 - 9600 + 1000 + lag..2 * 48_000 - 1000 + lag]);
        let burst = rms(&out.channel(0)[2 * 48_000 + 1000 + lag..2 * 48_000 + 8600 + lag]);
        let before = rms(&hiss.channel(0)[2 * 48_000 - 9600 + 1000..2 * 48_000 - 1000]);
        assert!(gain_to_db(gap / before) < -12.0, "the floor goes down: {} dB", gain_to_db(gap / before));
        assert!(gain_to_db(burst / 0.2121).abs() < 0.5, "the voice stays: {} dB", gain_to_db(burst / 0.2121));
        // Noise alone: close to the 18 dB asked for.
        let only = run(&NoiseReduction, ParamValues::new(), hiss.clone());
        assert!(gain_to_db(rms(&only.channel(0)[96_000..]) / rms(&hiss.channel(0)[96_000..])) < -15.0);
    }

    #[test]
    fn noise_reduction_without_noise_gives_back_the_sound() {
        let src = sine(SR, 440.0, 0.4, 24_000);
        let out = run(&NoiseReduction, values([("reduction", 0.0.into())]), src.clone());
        let err = (NR_SIZE..24_000).map(|i| (out.channel(0)[i] - src.channel(0)[i - NR_SIZE]).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-4, "{err}");
    }

    #[test]
    fn de_esser_tames_sibilance_only() {
        let level = |f: f32| rms(&run(&DeEsser, ParamValues::new(), sine(SR, f, 0.5, 24_000)).channel(0)[4800..]);
        assert!(gain_to_db(level(8000.0) / 0.3536) < -6.0);
        assert!(gain_to_db(level(300.0) / 0.3536).abs() < 0.5);
    }

    #[test]
    fn limiter_never_crosses_its_ceiling() {
        let loud = stereo(sine(SR, 100.0, 1.0, 24_000), noise(24_000, 1.0, 3));
        let out = run(&Limiter, values([("input", 12.0.into()), ("ceiling", (-3.0).into())]), loud);
        let ceiling = db_to_gain(-3.0);
        assert!(out.peak() <= ceiling + 1e-6, "{}", out.peak());
        assert!(out.peak() > ceiling * 0.9);
        // Quiet: untouched, only late by the look-ahead.
        let quiet = sine(SR, 440.0, 0.1, 4800);
        let out = run(&Limiter, ParamValues::new(), quiet.clone());
        let ahead = (0.0015 * SR as f32) as usize;
        assert!((ahead..4800).all(|i| (out.channel(0)[i] - quiet.channel(0)[i - ahead]).abs() < 1e-6));
    }

    #[test]
    fn pitch_shift_moves_the_frequency_and_keeps_the_length() {
        let out = run(&PitchShift, values([("semitones", 12.0.into())]), sine(SR, 220.0, 0.5, 48_000));
        // Zero crossings count the frequency: one octave up, about 440 Hz.
        let x = &out.channel(0)[12_000..36_000];
        let crossings = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32 / 0.5;
        assert!((crossings - 440.0).abs() < 25.0, "{crossings} Hz");
        assert_eq!(out.frames(), 48_000);
        // At 0, the sound comes back (late by at most a grain).
        let same = run(&PitchShift, ParamValues::new(), sine(SR, 220.0, 0.5, 48_000));
        assert!((rms(&same.channel(0)[12_000..]) - 0.3536).abs() < 0.02);
    }

    #[test]
    fn stereo_width_zero_is_mono_and_swap_swaps() {
        let src = stereo(sine(SR, 440.0, 0.5, 4800), sine(SR, 660.0, 0.2, 4800));
        let mono = run(&StereoTools, values([("width", 0.0.into())]), src.clone());
        assert_eq!(mono.channel(0), mono.channel(1));
        let swapped = run(&StereoTools, values([("swap", true.into())]), src.clone());
        assert!(swapped.channel(0).iter().zip(src.channel(1)).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn ping_pong_bounces_from_left_to_right() {
        let mut click = AudioBuffer::new(2, 48_000);
        click.channel_mut(0)[0] = 1.0;
        click.channel_mut(1)[0] = 1.0;
        let out = run(&PingPong, values([("time", 100.0.into()), ("mix", 1.0.into())]), click);
        let at = |ch: usize, ms: usize| out.channel(ch)[ms * 48 - 2..ms * 48 + 2].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(at(0, 100) > 0.5 && at(1, 100) < 1e-3, "first echo on the left");
        assert!(at(1, 200) > 0.4 && at(0, 200) < 1e-3, "second on the right");
        assert!(at(0, 300) > 0.15, "third on the left again");
    }

    #[test]
    fn bitcrusher_steps_and_ring_mod_moves_the_frequency() {
        let crushed = run(&Bitcrusher, values([("bits", 2.0.into()), ("downsample", 1.0.into())]), sine(SR, 100.0, 0.9, 4800));
        assert!(crushed.channel(0).iter().all(|s| [-1.0, -0.5, 0.0, 0.5, 1.0].iter().any(|q| (s - q).abs() < 1e-6)));
        let ring = run(&RingModulator, values([("freq", 100.0.into()), ("mix", 1.0.into())]), sine(SR, 1000.0, 0.5, 48_000));
        // 1000 × 100 Hz → 900 and 1100 Hz: the level halves on each.
        assert!((rms(ring.channel(0)) - 0.25).abs() < 0.01);
    }

    #[test]
    fn modulations_keep_a_silent_input_silent() {
        for fx in [&Chorus as &dyn AudioFx, &Flanger, &Phaser, &Tremolo, &AutoPan, &RingModulator] {
            let out = run(fx, ParamValues::new(), AudioBuffer::new(2, 4800));
            assert_eq!(out.peak(), 0.0, "{}", fx.info().id);
        }
        // Auto-pan keeps a centred sound's power.
        let out = run(&AutoPan, ParamValues::new(), stereo(sine(SR, 440.0, 0.5, 48_000), sine(SR, 440.0, 0.5, 48_000)));
        let power = (rms(out.channel(0)).powi(2) + rms(out.channel(1)).powi(2)) / 2.0;
        assert!((power.sqrt() - 0.3536).abs() < 0.01);
        let _ = ParamValue::Toggle(false);
    }
}
