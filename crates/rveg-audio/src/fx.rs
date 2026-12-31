//! Audio effects (priority #2: SFX and the track effect chain), as plug-ins.
//!
//! As in CLAP/VST3, an effect is split in two:
//! - the **plug-in** ([`AudioFx`]): identity card and declared parameters; the values are
//!   stored in the project;
//! - the **processor** ([`AudioProcessor`]): the DSP state (filters, delay lines…) created for a
//!   render or a playback, reset at every playback jump (`reset`).
//!
//! Parameters are re-read at every block: they are all animatable, and the UI can change them
//! during playback without recreating the processor.

use std::cell::Cell;
use std::f32::consts::{PI, TAU};
use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo, Time};

use crate::{AudioBuffer, db_to_gain};

/// Context of an audio block.
#[derive(Copy, Clone, Debug)]
pub struct AudioContext {
    pub sample_rate: u32,
    /// Instant of the first sample of the block (time local to the chain's owner).
    pub time: Time,
    /// Where the music is at that sample.
    pub pulse: Pulse,
}

/// Where the music is at an instant.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Pulse {
    /// Beats per minute.
    pub tempo: f64,
    /// How many beats since the start of the first bar.
    pub beat: f64,
    /// Beats in a bar.
    pub bar: u32,
}

impl Pulse {
    /// When no music says it: 120 beats per minute, from the very start.
    pub fn plain(t: Time) -> Pulse {
        Pulse { tempo: 120.0, beat: 0.0, bar: 4 }.after(t.seconds())
    }

    /// The same music so many seconds later.
    pub fn after(self, seconds: f64) -> Pulse {
        Pulse { beat: self.beat + seconds * self.tempo / 60.0, ..self }
    }
}

impl Default for Pulse {
    fn default() -> Pulse {
        Pulse::plain(Time::ZERO)
    }
}

impl AudioContext {
    /// Where no music is known.
    pub fn new(sample_rate: u32, time: Time) -> AudioContext {
        AudioContext { sample_rate, time, pulse: Pulse::plain(time) }
    }

    /// Instant just after the last sample of a block of `frames` samples.
    pub fn end(&self, frames: usize) -> Time {
        self.time + Time::from_samples(frames as i64, self.sample_rate)
    }
}

thread_local! {
    static LISTENED_TO: Cell<bool> = const { Cell::new(false) };
    static STOP: Cell<Option<*const dyn Fn() -> bool>> = const { Cell::new(None) };
}

/// Makes a sound on this thread as long as `stop` does not say that nobody wants it any more: an effect made
/// elsewhere, that keeps it waiting, asks ([`given_up`]).
pub fn unless<R>(stop: &dyn Fn() -> bool, make: impl FnOnce() -> R) -> R {
    struct Before(Option<*const dyn Fn() -> bool>);
    impl Drop for Before {
        fn drop(&mut self) {
            STOP.set(self.0);
        }
    }
    // SAFETY: only its lifetime is forgotten: it is taken away before the end of this function, even if `make`
    // panics, and no other thread sees it.
    let stop: *const dyn Fn() -> bool = unsafe { std::mem::transmute::<*const (dyn Fn() -> bool + '_), *const (dyn Fn() -> bool + 'static)>(stop) };
    let _before = Before(STOP.replace(Some(stop)));
    make()
}

/// Nobody wants the sound that this thread makes any more.
pub fn given_up() -> bool {
    // SAFETY: there only during [`unless`], which holds it.
    STOP.get().is_some_and(|stop| unsafe { (*stop)() })
}

/// The sound that this thread makes is heard as it goes: an effect made elsewhere is no longer waited for
/// ([`listened_to`]).
pub fn listen() {
    LISTENED_TO.set(true);
}

/// Whether someone is listening to the sound that this thread makes. If not, it has all its time, and must be
/// exact.
pub fn listened_to() -> bool {
    LISTENED_TO.get()
}

pub trait AudioFx: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    fn instantiate(&self, sample_rate: u32, channels: usize) -> Box<dyn AudioProcessor>;
}

pub trait AudioProcessor: Send {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext);
    /// Before the block that begins at the instant of `ctx`, and before its latency is asked: an effect that
    /// is made in another program gets there now.
    fn prepare(&mut self, _p: &Params, _ctx: &AudioContext) {}
    /// Where it is in the timeline that is open: on which track, clip or bus, and its place in the chain. It
    /// finds its own window by that.
    fn placed(&mut self, _owner: u64, _index: usize) {}
    /// Forgets the history (playback jump, new render).
    fn reset(&mut self);
    /// How late its answers are, in samples: the mixer gives it the sound that much ahead, so that
    /// nothing is late.
    fn latency(&self) -> usize {
        0
    }
    /// How many samples it has to hear beforehand to answer at once as if it had always been listening:
    /// the mixer gives it those before the first one it asks for.
    fn habit(&self) -> usize {
        0
    }
}

/// All the built-in audio effects: the first track effects, then the library's
/// ([`crate::effects`]).
pub fn builtin() -> Vec<Arc<dyn AudioFx>> {
    let mut all: Vec<Arc<dyn AudioFx>> = vec![Arc::new(Gain), Arc::new(ParametricEq), Arc::new(Compressor), Arc::new(NoiseGate), Arc::new(Delay), Arc::new(Reverb)];
    all.extend(crate::effects::all());
    all
}

macro_rules! plugin {
    ($name:ident, $id:literal, $label:expr, $cat:expr, [$($spec:expr),* $(,)?]) => {
        #[derive(Debug, Clone, Copy)]
        pub struct $name;
        impl $name {
            pub const INFO: PluginInfo = PluginInfo { id: $id, name: $label, category: $cat, params: &[$($spec),*] };
        }
    };
}

pub(crate) use plugin;

// ---------------------------------------------------------------------------------------------
// Animated gain

plugin!(Gain, "rveg.gain", n_("Gain"), n_("Utility"), [ParamSpec::float("gain", n_("Gain"), n_("dB"), -96.0, 24.0, 0.0)]);

impl AudioFx for Gain {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, _: u32, _: usize) -> Box<dyn AudioProcessor> {
        Box::new(GainProc)
    }
}

struct GainProc;

impl AudioProcessor for GainProc {
    /// Gain interpolated linearly within the block: no "zipper noise" on a ramp.
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let n = buf.frames();
        let g0 = db_to_gain(p.float("gain", ctx.time));
        let g1 = db_to_gain(p.float("gain", ctx.end(n)));
        for ch in buf.channels_mut() {
            for (i, s) in ch.iter_mut().enumerate() {
                *s *= g0 + (g1 - g0) * i as f32 / n as f32;
            }
        }
    }
    fn reset(&mut self) {}
}

// ---------------------------------------------------------------------------------------------
// Parametric equalizer (RBJ biquads)

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BandKind {
    LowShelf,
    Peak,
    HighShelf,
    LowPass,
    HighPass,
    /// 0 dB at `freq`, falling on both sides (width: `q`).
    BandPass,
    /// Silence at `freq` (width: `q`).
    Notch,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EqBand {
    pub kind: BandKind,
    pub freq: f32,
    pub gain_db: f32,
    pub q: f32,
}

/// Normalized coefficients (a0 = 1) of a biquad.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Biquad {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Biquad {
    pub const IDENTITY: Biquad = Biquad { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// Formulas from Robert Bristow-Johnson's "Audio EQ Cookbook".
    pub fn design(band: &EqBand, sample_rate: u32) -> Biquad {
        let a = 10f32.powf(band.gain_db / 40.0);
        let w0 = TAU * band.freq.min(sample_rate as f32 * 0.49) / sample_rate as f32;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * band.q.max(0.05));
        let sq = 2.0 * a.sqrt() * alpha;
        let (b0, b1, b2, a0, a1, a2) = match band.kind {
            BandKind::Peak => (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a),
            BandKind::LowShelf => (
                a * ((a + 1.0) - (a - 1.0) * cos + sq),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - sq),
                (a + 1.0) + (a - 1.0) * cos + sq,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - sq,
            ),
            BandKind::HighShelf => (
                a * ((a + 1.0) + (a - 1.0) * cos + sq),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - sq),
                (a + 1.0) - (a - 1.0) * cos + sq,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - sq,
            ),
            BandKind::LowPass => ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            BandKind::HighPass => ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            BandKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            BandKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        };
        Biquad { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 }
    }

    /// One sample through the filter, `z` its state ("transposed direct form II").
    #[inline]
    pub fn tick(&self, z: &mut [f32; 2], x: f32) -> f32 {
        let y = self.b0 * x + z[0];
        z[0] = self.b1 * x - self.a1 * y + z[1];
        z[1] = self.b2 * x - self.a2 * y;
        y
    }

    /// Amplitude response (dB) at frequency `freq`.
    pub fn magnitude_db(&self, freq: f32, sample_rate: u32) -> f32 {
        let w = TAU * freq / sample_rate as f32;
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let num = ((self.b0 + self.b1 * c1 + self.b2 * c2).powi(2) + (self.b1 * s1 + self.b2 * s2).powi(2)).sqrt();
        let den = ((1.0 + self.a1 * c1 + self.a2 * c2).powi(2) + (self.a1 * s1 + self.a2 * s2).powi(2)).sqrt();
        20.0 * (num / den).log10()
    }
}

// Fixed-band equalizer, like the "track EQ": low cut, low shelf, two bells, high shelf, high cut.
// Fixed bands give stable parameter identifiers.
plugin!(ParametricEq, "rveg.eq", n_("Parametric EQ"), n_("EQ"), [
    ParamSpec::toggle("hp_on", n_("Low cut"), false),
    ParamSpec::float("hp_freq", n_("Low cut: frequency"), n_("Hz"), 20.0, 2000.0, 80.0),
    ParamSpec::float("low_freq", n_("Low: frequency"), n_("Hz"), 20.0, 1000.0, 120.0),
    ParamSpec::float("low_gain", n_("Low: gain"), n_("dB"), -24.0, 24.0, 0.0),
    ParamSpec::float("mid1_freq", n_("Mid 1: frequency"), n_("Hz"), 40.0, 16000.0, 500.0),
    ParamSpec::float("mid1_gain", n_("Mid 1: gain"), n_("dB"), -24.0, 24.0, 0.0),
    ParamSpec::float("mid1_q", n_("Mid 1: Q"), "", 0.1, 20.0, 1.0),
    ParamSpec::float("mid2_freq", n_("Mid 2: frequency"), n_("Hz"), 40.0, 16000.0, 2500.0),
    ParamSpec::float("mid2_gain", n_("Mid 2: gain"), n_("dB"), -24.0, 24.0, 0.0),
    ParamSpec::float("mid2_q", n_("Mid 2: Q"), "", 0.1, 20.0, 1.0),
    ParamSpec::float("high_freq", n_("High: frequency"), n_("Hz"), 1000.0, 20000.0, 6000.0),
    ParamSpec::float("high_gain", n_("High: gain"), n_("dB"), -24.0, 24.0, 0.0),
    ParamSpec::toggle("lp_on", n_("High cut"), false),
    ParamSpec::float("lp_freq", n_("High cut: frequency"), n_("Hz"), 500.0, 22000.0, 16000.0),
]);

const EQ_SLOTS: usize = 6;

impl ParametricEq {
    /// Bands active at instant `t` (a neutral band is `None`).
    pub fn bands(p: &Params, t: Time) -> [Option<EqBand>; EQ_SLOTS] {
        let shelf_q = std::f32::consts::FRAC_1_SQRT_2;
        let gain_band = |kind, f: &str, g: &str, q: Option<&str>| {
            let gain_db = p.float(g, t);
            (gain_db.abs() > 1e-3).then(|| EqBand { kind, freq: p.float(f, t), gain_db, q: q.map_or(shelf_q, |q| p.float(q, t)) })
        };
        [
            p.toggle("hp_on").then(|| EqBand { kind: BandKind::HighPass, freq: p.float("hp_freq", t), gain_db: 0.0, q: shelf_q }),
            gain_band(BandKind::LowShelf, "low_freq", "low_gain", None),
            gain_band(BandKind::Peak, "mid1_freq", "mid1_gain", Some("mid1_q")),
            gain_band(BandKind::Peak, "mid2_freq", "mid2_gain", Some("mid2_q")),
            gain_band(BandKind::HighShelf, "high_freq", "high_gain", None),
            p.toggle("lp_on").then(|| EqBand { kind: BandKind::LowPass, freq: p.float("lp_freq", t), gain_db: 0.0, q: shelf_q }),
        ]
    }
}

impl AudioFx for ParametricEq {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, sample_rate: u32, channels: usize) -> Box<dyn AudioProcessor> {
        Box::new(EqProc { sample_rate, bands: [None; EQ_SLOTS], filters: [Biquad::IDENTITY; EQ_SLOTS], state: vec![[[0.0; 2]; EQ_SLOTS]; channels] })
    }
}

struct EqProc {
    sample_rate: u32,
    bands: [Option<EqBand>; EQ_SLOTS],
    filters: [Biquad; EQ_SLOTS],
    /// "Transposed direct form II" state per channel and per band.
    state: Vec<[[f32; 2]; EQ_SLOTS]>,
}

impl AudioProcessor for EqProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let bands = ParametricEq::bands(p, ctx.time);
        // The coefficients are only recomputed if the settings changed.
        for (i, band) in bands.iter().enumerate() {
            if *band != self.bands[i] {
                self.filters[i] = band.map_or(Biquad::IDENTITY, |b| Biquad::design(&b, self.sample_rate));
                self.bands[i] = *band;
            }
        }
        for (ch, samples) in buf.channels_mut().into_iter().enumerate() {
            for (slot, (f, z)) in self.filters.iter().zip(self.state[ch].iter_mut()).enumerate() {
                if self.bands[slot].is_none() {
                    *z = [0.0; 2];
                    continue;
                }
                for s in samples.iter_mut() {
                    let x = *s;
                    let y = f.b0 * x + z[0];
                    z[0] = f.b1 * x - f.a1 * y + z[1];
                    z[1] = f.b2 * x - f.a2 * y;
                    *s = y;
                }
            }
        }
    }
    fn reset(&mut self) {
        self.state.iter_mut().flatten().for_each(|z| *z = [0.0; 2]);
    }
}

// ---------------------------------------------------------------------------------------------
// Dynamics

pub(crate) fn time_coef(ms: f32, sample_rate: u32) -> f32 {
    (-1.0 / (ms.max(0.01) * 0.001 * sample_rate as f32)).exp()
}

plugin!(Compressor, "rveg.compressor", n_("Compressor"), n_("Dynamics"), [
    ParamSpec::float("threshold", n_("Threshold"), n_("dB"), -60.0, 0.0, -18.0),
    ParamSpec::float("ratio", n_("Ratio"), ":1", 1.0, 30.0, 3.0),
    ParamSpec::float("attack", n_("Attack"), n_("ms"), 0.1, 200.0, 5.0),
    ParamSpec::float("release", n_("Release"), n_("ms"), 5.0, 2000.0, 120.0),
    ParamSpec::float("makeup", n_("Makeup gain"), n_("dB"), 0.0, 24.0, 0.0),
]);

impl AudioFx for Compressor {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, sample_rate: u32, _: usize) -> Box<dyn AudioProcessor> {
        Box::new(CompressorProc { sample_rate, env: 0.0 })
    }
}

/// Linked stereo compressor, peak detection, hard knee.
struct CompressorProc {
    sample_rate: u32,
    /// Peak envelope (linear): fast attack, slow release.
    env: f32,
}

impl AudioProcessor for CompressorProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let t = ctx.time;
        let threshold = p.float("threshold", t);
        let makeup = db_to_gain(p.float("makeup", t));
        let slope = 1.0 - 1.0 / p.float("ratio", t);
        let attack = time_coef(p.float("attack", t), self.sample_rate);
        let release = time_coef(p.float("release", t), self.sample_rate);
        let mut chans = buf.channels_mut();
        for i in 0..chans.first().map_or(0, |c| c.len()) {
            let level = chans.iter().fold(0.0f32, |m, c| m.max(c[i].abs()));
            let coef = if level > self.env { attack } else { release };
            self.env = level + coef * (self.env - level);
            let over = (crate::gain_to_db(self.env) - threshold).max(0.0);
            let gain = db_to_gain(-over * slope) * makeup;
            for c in chans.iter_mut() {
                c[i] *= gain;
            }
        }
    }
    fn reset(&mut self) {
        self.env = 0.0;
    }
}

plugin!(NoiseGate, "rveg.noise_gate", n_("Noise gate"), n_("Dynamics"), [
    ParamSpec::float("threshold", n_("Threshold"), n_("dB"), -96.0, 0.0, -40.0),
    ParamSpec::float("attack", n_("Attack"), n_("ms"), 0.1, 200.0, 1.0),
    ParamSpec::float("release", n_("Release"), n_("ms"), 5.0, 2000.0, 60.0),
]);

impl AudioFx for NoiseGate {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, sample_rate: u32, _: usize) -> Box<dyn AudioProcessor> {
        Box::new(GateProc { sample_rate, gain: 0.0 })
    }
}

struct GateProc {
    sample_rate: u32,
    gain: f32,
}

impl AudioProcessor for GateProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let threshold = db_to_gain(p.float("threshold", ctx.time));
        let attack = time_coef(p.float("attack", ctx.time), self.sample_rate);
        let release = time_coef(p.float("release", ctx.time), self.sample_rate);
        let mut chans = buf.channels_mut();
        for i in 0..chans.first().map_or(0, |c| c.len()) {
            let level = chans.iter().fold(0.0f32, |m, c| m.max(c[i].abs()));
            let (target, coef) = if level >= threshold { (1.0, attack) } else { (0.0, release) };
            self.gain = target + coef * (self.gain - target);
            for c in chans.iter_mut() {
                c[i] *= self.gain;
            }
        }
    }
    fn reset(&mut self) {
        self.gain = 0.0;
    }
}

// ---------------------------------------------------------------------------------------------
// Delay

const MAX_DELAY_MS: f32 = 2000.0;

plugin!(Delay, "rveg.delay", n_("Simple delay"), n_("Echo"), [
    ParamSpec::float("time", n_("Time"), n_("ms"), 1.0, MAX_DELAY_MS, 250.0),
    ParamSpec::float("feedback", n_("Feedback"), "", 0.0, 0.95, 0.3),
    ParamSpec::float("mix", n_("Mix"), "", 0.0, 1.0, 0.3),
]);

impl AudioFx for Delay {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, sample_rate: u32, channels: usize) -> Box<dyn AudioProcessor> {
        let len = (MAX_DELAY_MS * 0.001 * sample_rate as f32).ceil() as usize + 1;
        Box::new(DelayProc { sample_rate, lines: vec![vec![0.0; len]; channels], pos: 0 })
    }
}

/// Circular delay line of maximum length; the delay time is read at every block.
struct DelayProc {
    sample_rate: u32,
    lines: Vec<Vec<f32>>,
    pos: usize,
}

impl AudioProcessor for DelayProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let fb = p.float("feedback", ctx.time);
        let mix = p.float("mix", ctx.time);
        let len = self.lines[0].len();
        let delay = ((p.float("time", ctx.time) * 0.001 * self.sample_rate as f32).round() as usize).clamp(1, len - 1);
        let mut chans = buf.channels_mut();
        for i in 0..chans.first().map_or(0, |c| c.len()) {
            let read = (self.pos + len - delay) % len;
            for (c, line) in chans.iter_mut().zip(self.lines.iter_mut()) {
                let dry = c[i];
                let wet = line[read];
                line[self.pos] = dry + wet * fb;
                c[i] = dry * (1.0 - mix) + wet * mix;
            }
            self.pos = (self.pos + 1) % len;
        }
    }
    fn reset(&mut self) {
        self.lines.iter_mut().for_each(|l| l.fill(0.0));
        self.pos = 0;
    }
}

// ---------------------------------------------------------------------------------------------
// Reverb (Freeverb, public domain)

plugin!(Reverb, "rveg.reverb", n_("Reverb"), n_("Space"), [
    ParamSpec::float("room_size", n_("Room size"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("damping", n_("Damping"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("wet", n_("Wet level"), "", 0.0, 1.0, 0.25),
    ParamSpec::float("dry", n_("Dry level"), "", 0.0, 1.0, 1.0),
    ParamSpec::float("width", n_("Stereo width"), "", 0.0, 1.0, 1.0),
]);

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;

impl AudioFx for Reverb {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn instantiate(&self, sample_rate: u32, channels: usize) -> Box<dyn AudioProcessor> {
        let k = sample_rate as f32 / 44_100.0;
        let scaled = |n: usize| ((n as f32 * k) as usize).max(1);
        let make = |spread: usize| Lane {
            combs: COMBS.iter().map(|n| Comb::new(scaled(n + spread))).collect(),
            allpasses: ALLPASSES.iter().map(|n| Allpass::new(scaled(n + spread))).collect(),
        };
        crate::around::by_sides(channels, |_| Box::new(ReverbProc { lanes: [make(0), make(SPREAD)] }))
    }
}

struct Comb {
    buf: Vec<f32>,
    pos: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Comb {
        Comb { buf: vec![0.0; len], pos: 0, store: 0.0 }
    }
    fn tick(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buf[self.pos];
        self.store = out * (1.0 - damp) + self.store * damp;
        self.buf[self.pos] = input + self.store * feedback;
        self.pos = (self.pos + 1) % self.buf.len();
        out
    }
}

struct Allpass {
    buf: Vec<f32>,
    pos: usize,
}

impl Allpass {
    fn new(len: usize) -> Allpass {
        Allpass { buf: vec![0.0; len], pos: 0 }
    }
    fn tick(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.pos];
        self.buf[self.pos] = input + delayed * 0.5;
        self.pos = (self.pos + 1) % self.buf.len();
        delayed - input
    }
}

struct Lane {
    combs: Vec<Comb>,
    allpasses: Vec<Allpass>,
}

impl Lane {
    fn tick(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let mut out: f32 = self.combs.iter_mut().map(|c| c.tick(input, feedback, damp)).sum();
        for ap in &mut self.allpasses {
            out = ap.tick(out);
        }
        out
    }
}

struct ReverbProc {
    lanes: [Lane; 2],
}

impl AudioProcessor for ReverbProc {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        let t = ctx.time;
        let feedback = p.float("room_size", t) * 0.28 + 0.7;
        let damp = p.float("damping", t) * 0.4;
        let wet = p.float("wet", t) * 3.0;
        let width = p.float("width", t);
        let (wet1, wet2) = (wet * (width / 2.0 + 0.5), wet * ((1.0 - width) / 2.0));
        let dry = p.float("dry", t) * 2.0;
        let mut chans = buf.channels_mut();
        let stereo = chans.len() > 1;
        for i in 0..chans.first().map_or(0, |c| c.len()) {
            let l = chans[0][i];
            let r = if stereo { chans[1][i] } else { l };
            let input = (l + r) * 0.015;
            let (out_l, out_r) = (self.lanes[0].tick(input, feedback, damp), self.lanes[1].tick(input, feedback, damp));
            chans[0][i] = out_l * wet1 + out_r * wet2 + l * dry * 0.5;
            if stereo {
                chans[1][i] = out_r * wet1 + out_l * wet2 + r * dry * 0.5;
            }
        }
    }
    fn reset(&mut self) {
        for lane in &mut self.lanes {
            lane.combs.iter_mut().for_each(|c| {
                c.buf.fill(0.0);
                c.store = 0.0;
            });
            lane.allpasses.iter_mut().for_each(|a| a.buf.fill(0.0));
        }
    }
}

/// Test sine wave (used by the equalizer and compressor tests).
pub fn sine(sample_rate: u32, freq: f32, amplitude: f32, frames: usize) -> AudioBuffer {
    let mut b = AudioBuffer::new(2, frames);
    for ch in b.channels_mut() {
        for (i, s) in ch.iter_mut().enumerate() {
            *s = amplitude * (2.0 * PI * freq * i as f32 / sample_rate as f32).sin();
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::ParamValues;
    use rveg_core::params::values;

    const SR: u32 = 48_000;

    /// Processes `buf` in blocks of 512, like the mixer.
    fn run(fx: &dyn AudioFx, v: &ParamValues, mut buf: AudioBuffer) -> AudioBuffer {
        let mut proc = fx.instantiate(SR, buf.channels());
        let p = Params::new(fx.info().params, v);
        let mut out = AudioBuffer::new(buf.channels(), buf.frames());
        let mut start = 0;
        while start < buf.frames() {
            let n = 512.min(buf.frames() - start);
            let mut block = AudioBuffer::new(buf.channels(), n);
            for (dst, src) in block.channels_mut().into_iter().zip(buf.channels_mut()) {
                dst.copy_from_slice(&src[start..start + n]);
            }
            proc.process(&mut block, &p, &AudioContext::new(SR, Time::from_samples(start as i64, SR)));
            out.write_at(start, &block);
            start += n;
        }
        out
    }

    #[test]
    fn ids_are_unique() {
        let all = builtin();
        let mut ids: Vec<_> = all.iter().map(|f| f.info().id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
    }

    #[test]
    fn eq_bands_hit_their_target_gain() {
        let cases = [
            (BandKind::Peak, 1000.0, 6.0, 1000.0, 6.0),
            (BandKind::Peak, 1000.0, -9.0, 1000.0, -9.0),
            (BandKind::LowShelf, 200.0, 4.0, 20.0, 4.0),
            (BandKind::HighShelf, 5000.0, -3.0, 18_000.0, -3.0),
            (BandKind::LowPass, 1000.0, 0.0, 1000.0, -3.01),
            (BandKind::HighPass, 1000.0, 0.0, 1000.0, -3.01),
        ];
        for (kind, freq, gain_db, probe, expected) in cases {
            let q = if kind == BandKind::Peak { 1.0 } else { std::f32::consts::FRAC_1_SQRT_2 };
            let bq = Biquad::design(&EqBand { kind, freq, gain_db, q }, SR);
            let got = bq.magnitude_db(probe, SR);
            assert!((got - expected).abs() < 0.15, "{kind:?}: {got} dB instead of {expected}");
        }
    }

    #[test]
    fn eq_processing_matches_its_response() {
        let v = values([("mid1_freq", 1000.0.into()), ("mid1_gain", 6.0.into())]);
        let out = run(&ParametricEq, &v, sine(SR, 1000.0, 0.25, SR as usize));
        let settled = &out.channel(0)[SR as usize / 2..];
        let peak = settled.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((crate::gain_to_db(peak / 0.25) - 6.0).abs() < 0.2);
    }

    #[test]
    fn neutral_eq_is_transparent() {
        let src = sine(SR, 300.0, 0.5, 4096);
        let out = run(&ParametricEq, &ParamValues::new(), src.clone());
        assert_eq!(out.channel(0), src.channel(0));
    }

    #[test]
    fn compressor_reduces_by_the_ratio() {
        // Sine at −6 dBFS, threshold −20 dB, ratio 4:1 → expected peak −20 + 14/4 = −16.5 dB.
        let v = values([("threshold", (-20.0).into()), ("ratio", 4.0.into()), ("attack", 1.0.into()), ("release", 50.0.into())]);
        let out = run(&Compressor, &v, sine(SR, 200.0, 0.5, SR as usize));
        let settled = &out.channel(0)[SR as usize / 2..];
        let peak_db = crate::gain_to_db(settled.iter().fold(0.0f32, |m, s| m.max(s.abs())));
        assert!((peak_db - -16.5).abs() < 1.0, "peak {peak_db} dB");
    }

    #[test]
    fn gate_silences_quiet_signals_only() {
        let v = values([("threshold", (-30.0).into()), ("release", 20.0.into())]);
        let quiet = run(&NoiseGate, &v, sine(SR, 440.0, 0.01, SR as usize / 2));
        assert!(quiet.channel(0)[SR as usize / 4..].iter().all(|s| s.abs() < 1e-4));
        let loud = run(&NoiseGate, &v, sine(SR, 440.0, 0.5, SR as usize / 2));
        assert!(loud.peak() > 0.45);
    }

    #[test]
    fn delay_repeats_an_impulse() {
        let mut impulse = AudioBuffer::new(1, 2000);
        impulse.channel_mut(0)[0] = 1.0;
        let v = values([("time", 10.0.into()), ("feedback", 0.5.into()), ("mix", 0.5.into())]);
        let out = run(&Delay, &v, impulse);
        let c = out.channel(0);
        assert_eq!(c[0], 0.5);
        assert_eq!(c[480], 0.5);
        assert_eq!(c[960], 0.25);
    }

    #[test]
    fn reverb_has_a_stable_decaying_tail() {
        let mut impulse = AudioBuffer::new(2, SR as usize * 3);
        impulse.channel_mut(0)[0] = 1.0;
        impulse.channel_mut(1)[0] = 1.0;
        let v = values([("room_size", 0.8.into()), ("wet", 0.5.into()), ("dry", 0.0.into())]);
        let out = run(&Reverb, &v, impulse);
        let energy = |from: usize, to: usize| out.channel(0)[from..to].iter().map(|s| s * s).sum::<f32>();
        let early = energy(0, SR as usize / 2);
        let late = energy(SR as usize * 2, SR as usize * 3);
        assert!(early > 0.0 && late < early * 0.05 && out.interleaved().iter().all(|s| s.is_finite()));
    }

    #[test]
    fn gain_ramps_across_the_block() {
        use rveg_core::{Curve, Envelope};
        let env = Envelope::ramp(Time::ZERO, 0.0, Time::from_samples(100, SR), -96.0, Curve::Linear);
        let mut ones = AudioBuffer::new(1, 100);
        ones.channel_mut(0).fill(1.0);
        let out = run(&Gain, &values([("gain", env.into())]), ones);
        assert_eq!(out.channel(0)[0], 1.0);
        assert!(out.channel(0)[99] < 0.02);
    }
}
