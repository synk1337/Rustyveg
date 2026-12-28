//! Audio media and generators.
//!
//! [`AudioSource`] is, as for video, **random** access: reading sample `n` does not depend on
//! what was read before. The FFmpeg decoder will implement it; the demo uses a small synthesizer
//! and sound effects (SFX) computed in memory.

use std::f32::consts::{PI, TAU};
use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo, Time};

use crate::{AudioBuffer, Outline};

pub trait AudioSource: Debug + Send + Sync {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> usize;
    /// Duration; `None` for an endless generator.
    fn duration(&self) -> Option<Time>;
    /// Fills `out` (which has `self.channels()` channels) starting at sample `start`.
    /// Outside the media (before 0 or after the end): silence.
    fn read(&self, start: i64, out: &mut AudioBuffer);
    /// The loudest sample of each [`WINDOW`](crate::together::WINDOW) samples, all channels
    /// together, when it is known without reading the sound.
    fn loudness(&self) -> Option<&[f32]> {
        None
    }
    /// Its waveform, when it is known without reading the sound ([`Outline::of`] reads it).
    fn outline(&self) -> Option<Outline> {
        None
    }
}

/// In-memory clip (already decoded sound file, synthesized sound effect…).
#[derive(Debug, Clone)]
pub struct Clip {
    pub sample_rate: u32,
    pub data: AudioBuffer,
}

impl AudioSource for Clip {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        self.data.channels()
    }
    fn duration(&self) -> Option<Time> {
        Some(Time::from_samples(self.data.frames() as i64, self.sample_rate))
    }
    fn read(&self, start: i64, out: &mut AudioBuffer) {
        out.clear();
        let len = self.data.frames() as i64;
        let (from, to) = (start.max(0), (start + out.frames() as i64).min(len));
        if from >= to {
            return;
        }
        for ch in 0..out.channels().min(self.data.channels()) {
            let src = &self.data.channel(ch)[from as usize..to as usize];
            let dst = &mut out.channel_mut(ch)[(from - start) as usize..(to - start) as usize];
            dst.copy_from_slice(src);
        }
    }
}

/// A sound that starts at the sample `at` of a longer one, which is silent elsewhere; `gain` times louder. `None`:
/// silent everywhere.
#[derive(Debug, Clone)]
pub struct Stretch {
    pub source: Option<Arc<dyn AudioSource>>,
    pub sample_rate: u32,
    pub channels: usize,
    pub at: i64,
    pub gain: f32,
    pub length: Option<Time>,
}

impl AudioSource for Stretch {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn duration(&self) -> Option<Time> {
        self.length.or_else(|| Some(self.source.as_ref()?.duration()? + Time::from_samples(self.at, self.sample_rate)))
    }
    fn read(&self, start: i64, out: &mut AudioBuffer) {
        match &self.source {
            Some(source) => source.read(start - self.at, out),
            None => out.clear(),
        }
        if self.gain != 1.0 {
            (0..out.channels()).for_each(|ch| out.channel_mut(ch).iter_mut().for_each(|v| *v *= self.gain));
        }
    }
}

/// Synthesizer note: start and duration in seconds, MIDI number, velocity 0..1.
#[derive(Debug, Clone, Copy)]
pub struct Note {
    pub start: f32,
    pub length: f32,
    pub midi: u8,
    pub velocity: f32,
}

/// Small stateless synthesizer (each sample is computed from the absolute time): soft sawtooth
/// notes + a kick drum. Enough for demo music.
#[derive(Debug, Clone)]
pub struct Synth {
    pub sample_rate: u32,
    pub notes: Vec<Note>,
    /// Instants (s) of the kick drum hits.
    pub kicks: Vec<f32>,
    pub length: f32,
}

const RELEASE: f32 = 0.18;

impl Synth {
    fn note_sample(n: &Note, t: f32, detune: f32) -> f32 {
        let local = t - n.start;
        if local < 0.0 || local > n.length + RELEASE {
            return 0.0;
        }
        let freq = 440.0 * 2f32.powf((n.midi as f32 - 69.0) / 12.0) * detune;
        let attack = (local / 0.006).min(1.0);
        let decay = 0.55 + 0.45 * (-local / 0.15).exp();
        let release = if local > n.length { 1.0 - (local - n.length) / RELEASE } else { 1.0 };
        let mut s = 0.0;
        for h in 1..=6 {
            s += (TAU * freq * h as f32 * local).sin() / (h * h) as f32;
        }
        s * attack * decay * release * n.velocity * 0.18
    }

    fn kick_sample(t0: f32, t: f32) -> f32 {
        let local = t - t0;
        if !(0.0..0.45).contains(&local) {
            return 0.0;
        }
        // Exponential sweep 150 → 45 Hz: the phase is the exact integral of the frequency.
        let (f0, f1, tau) = (150.0, 45.0, 0.04);
        let phase = TAU * (f1 * local + (f0 - f1) * tau * (1.0 - (-local / tau).exp()));
        phase.sin() * (-local / 0.12).exp() * 0.7
    }
}

impl AudioSource for Synth {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        2
    }
    fn duration(&self) -> Option<Time> {
        Some(Time::from_seconds(self.length as f64))
    }
    fn read(&self, start: i64, out: &mut AudioBuffer) {
        out.clear();
        let sr = self.sample_rate as f32;
        let (t0, t1) = (start as f32 / sr, (start + out.frames() as i64) as f32 / sr);
        // Only the notes sounding in this block are computed.
        let notes: Vec<&Note> =
            self.notes.iter().filter(|n| n.start < t1 && n.start + n.length + RELEASE > t0).collect();
        let kicks: Vec<f32> = self.kicks.iter().copied().filter(|k| *k < t1 && k + 0.45 > t0).collect();
        let mut chans = out.channels_mut();
        for i in 0..chans[0].len() {
            let t = (start + i as i64) as f32 / sr;
            if t < 0.0 || t >= self.length {
                continue;
            }
            let kick: f32 = kicks.iter().map(|k| Synth::kick_sample(*k, t)).sum();
            // Slight left/right detune to widen the stereo image.
            let l: f32 = notes.iter().map(|n| Synth::note_sample(n, t, 0.998)).sum();
            let r: f32 = notes.iter().map(|n| Synth::note_sample(n, t, 1.002)).sum();
            chans[0][i] = l + kick;
            if chans.len() > 1 {
                chans[1][i] = r + kick;
            }
        }
    }
}

/// Deterministic white-noise generator (xorshift32).
pub(crate) struct Noise(u32);

impl Noise {
    pub fn new(seed: u32) -> Noise {
        Noise(seed.max(1))
    }

    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}

/// Synthesized sound effects: the equivalent of the `.wav` files of an SFX library.
pub mod sfx {
    use super::*;

    /// "Whoosh": band-pass filtered noise whose frequency rises then falls again, with a left-to-right
    /// pan. The energy peak is in the middle of the clip.
    pub fn whoosh(sample_rate: u32, seconds: f32, seed: u32) -> Clip {
        let n = (seconds * sample_rate as f32) as usize;
        let sr = sample_rate as f32;
        let mut data = AudioBuffer::new(2, n);
        let mut noise = Noise(seed.max(1));
        // State-variable filter (Chamberlin), modulated bandwidth.
        let (mut low, mut band) = (0.0f32, 0.0f32);
        let q = 0.35;
        for i in 0..n {
            let x = i as f32 / n as f32;
            let bell = (PI * x).sin().powi(2);
            // Beyond a sixth of the sample rate, this filter runs away.
            let freq = (300.0 + 4500.0 * bell).min(sr / 6.0);
            let f = 2.0 * (PI * freq / sr).sin();
            let input = noise.next();
            low += f * band;
            let high = input - low - q * band;
            band += f * high;
            let s = band * bell * 0.9;
            let pan = x; // 0 = left, 1 = right
            data.channel_mut(0)[i] = s * (1.0 - pan).sqrt();
            data.channel_mut(1)[i] = s * pan.sqrt();
        }
        Clip { sample_rate, data }
    }

    /// "Impact": low thump (descending sweep) + noise crack + tail.
    pub fn impact(sample_rate: u32, seconds: f32, seed: u32) -> Clip {
        let n = (seconds * sample_rate as f32) as usize;
        let sr = sample_rate as f32;
        let mut data = AudioBuffer::new(2, n);
        let mut noise = Noise(seed.max(1));
        let mut smooth = 0.0f32;
        for i in 0..n {
            let t = i as f32 / sr;
            let (f0, f1, tau) = (110.0, 32.0, 0.09);
            let phase = TAU * (f1 * t + (f0 - f1) * tau * (1.0 - (-t / tau).exp()));
            let boom = phase.sin() * (-t / 0.35).exp();
            smooth += 0.25 * (noise.next() - smooth);
            let crack = smooth * (-t / 0.03).exp() * 1.6;
            let s = (boom + crack) * 0.8;
            data.channel_mut(0)[i] = s;
            data.channel_mut(1)[i] = s;
        }
        Clip { sample_rate, data }
    }
}

/// Arpeggio at `bpm` over Am – F – C – G (eighth notes), sustained bass and a kick drum on every
/// beat.
pub fn demo_song(sample_rate: u32, seconds: f32, bpm: f32) -> Synth {
    let beat = 60.0 / bpm.max(20.0);
    let chords: [[u8; 4]; 4] = [[57, 60, 64, 69], [53, 57, 60, 65], [60, 64, 67, 72], [55, 59, 62, 67]];
    let pattern = [0, 1, 2, 3, 2, 1, 0, 1];
    let mut notes = Vec::new();
    let bars = (seconds / (4.0 * beat)).ceil() as usize;
    for bar in 0..bars {
        let chord = chords[bar % 4];
        let t0 = bar as f32 * 4.0 * beat;
        for (k, idx) in pattern.iter().enumerate() {
            let start = t0 + k as f32 * beat / 2.0;
            notes.push(Note { start, length: beat * 0.44, midi: chord[*idx], velocity: if k % 2 == 0 { 0.9 } else { 0.65 } });
        }
        notes.push(Note { start: t0, length: 3.8 * beat, midi: chord[0] - 12, velocity: 0.8 });
    }
    let kicks = (0..(seconds / beat) as usize).map(|b| b as f32 * beat).collect();
    Synth { sample_rate, notes, kicks, length: seconds }
}

/// Pure sine wave (test tone, censorship "bleep").
#[derive(Debug, Clone)]
pub struct Tone {
    pub sample_rate: u32,
    pub freq: f32,
    pub amplitude: f32,
    pub length: f32,
}

impl AudioSource for Tone {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        2
    }
    fn duration(&self) -> Option<Time> {
        Some(Time::from_seconds(self.length as f64))
    }
    fn read(&self, start: i64, out: &mut AudioBuffer) {
        let sr = self.sample_rate as f64;
        let len = (self.length as f64 * sr) as i64;
        for ch in out.channels_mut() {
            for (i, s) in ch.iter_mut().enumerate() {
                let n = start + i as i64;
                // Phase computed in f64 from the absolute index: no drift on long files.
                *s = if (0..len).contains(&n) {
                    self.amplitude * (std::f64::consts::TAU * self.freq as f64 * n as f64 / sr).sin() as f32
                } else {
                    0.0
                };
            }
        }
    }
}

/// A click on every beat, higher on the first one of each bar: the tempo, until there is a music.
#[derive(Debug, Clone)]
pub struct Metronome {
    pub sample_rate: u32,
    pub bpm: f32,
    /// Beats in a bar.
    pub bar: u32,
}

impl AudioSource for Metronome {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        2
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn read(&self, start: i64, out: &mut AudioBuffer) {
        use std::f64::consts::TAU;
        let sr = f64::from(self.sample_rate);
        let beat = 60.0 / f64::from(self.bpm.max(20.0));
        for ch in out.channels_mut() {
            for (i, s) in ch.iter_mut().enumerate() {
                let t = (start + i as i64) as f64 / sr;
                let n = (t / beat).floor();
                let since = t - n * beat;
                *s = if t < 0.0 || since > 0.12 {
                    0.0
                } else {
                    let first = n as i64 % i64::from(self.bar.max(1)) == 0;
                    let (freq, level) = if first { (1568.0, 0.5) } else { (1046.5, 0.3) };
                    // A soft start, so that it does not crackle.
                    (level * (since / 0.0015).min(1.0) * (-since / 0.022).exp() * (TAU * freq * since).sin()) as f32
                };
            }
        }
    }
}

/// Audio generator as a plug-in.
pub trait AudioGenerator: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    fn create(&self, p: &Params, sample_rate: u32) -> Arc<dyn AudioSource>;
}

#[derive(Debug)]
struct BuiltinGenerator {
    info: &'static PluginInfo,
    create: fn(&Params, u32) -> Arc<dyn AudioSource>,
}

impl AudioGenerator for BuiltinGenerator {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }
    fn create(&self, p: &Params, sample_rate: u32) -> Arc<dyn AudioSource> {
        (self.create)(p, sample_rate)
    }
}

static TONE: PluginInfo = PluginInfo {
    id: "rveg.gen.tone",
    name: n_("Tone"),
    category: n_("Generators"),
    params: &[
        ParamSpec::float("freq", n_("Frequency"), n_("Hz"), 20.0, 20000.0, 1000.0),
        ParamSpec::float("level", n_("Level"), n_("dB"), -96.0, 0.0, -12.0),
        ParamSpec::float("length", n_("Length"), n_("s"), 0.05, 3600.0, 5.0),
    ],
};
static SONG: PluginInfo = PluginInfo {
    id: "rveg.gen.demo_song",
    name: n_("Demo music"),
    category: n_("Generators"),
    params: &[
        ParamSpec::float("length", n_("Length"), n_("s"), 1.0, 600.0, 12.0),
        ParamSpec::float("bpm", n_("Tempo"), n_("BPM"), 40.0, 240.0, 120.0),
    ],
};
/// Id of the metronome, the music of a template that has none.
pub const METRONOME_ID: &str = "rveg.gen.metronome";
static METRONOME: PluginInfo = PluginInfo {
    id: METRONOME_ID,
    name: n_("Metronome"),
    category: n_("Generators"),
    params: &[ParamSpec::float("bpm", n_("Tempo"), n_("BPM"), 20.0, 400.0, 120.0), ParamSpec::float("bar", n_("Beats per bar"), "", 1.0, 16.0, 4.0)],
};

/// All the built-in audio generators.
pub fn builtin() -> Vec<Arc<dyn AudioGenerator>> {
    let g = |info: &'static PluginInfo, create: fn(&Params, u32) -> Arc<dyn AudioSource>| -> Arc<dyn AudioGenerator> {
        Arc::new(BuiltinGenerator { info, create })
    };
    // A generator's parameters are not animated: they are read at t = 0.
    const Z: Time = Time::ZERO;
    let mut all = crate::sounds::generators();
    all.extend([
        g(&TONE, |p, sr| {
            let amplitude = crate::db_to_gain(p.float("level", Z));
            Arc::new(Tone { sample_rate: sr, freq: p.float("freq", Z), amplitude, length: p.float("length", Z) })
        }),
        g(&SONG, |p, sr| Arc::new(demo_song(sr, p.float("length", Z), p.float("bpm", Z)))),
        g(&METRONOME, |p, sr| Arc::new(Metronome { sample_rate: sr, bpm: p.float("bpm", Z), bar: p.float("bar", Z).round() as u32 })),
    ]);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_generator_builds_with_defaults() {
        for g in builtin() {
            let v = rveg_core::params::defaults(g.info().params);
            let src = g.create(&Params::new(g.info().params, &v), 48_000);
            // Three seconds: some sounds take their time to rise.
            let mut buf = AudioBuffer::new(src.channels(), 144_000);
            src.read(0, &mut buf);
            assert!(buf.peak() > 0.01, "{}", g.info().name);
            // And none runs away at a low sample rate.
            let src = g.create(&Params::new(g.info().params, &v), 8_000);
            let mut buf = AudioBuffer::new(src.channels(), 24_000);
            src.read(0, &mut buf);
            assert!(buf.peak() < 4.0, "{} at 8 kHz: {}", g.info().name, buf.peak());
        }
    }

    #[test]
    fn clip_reads_silence_outside_and_data_inside() {
        let mut data = AudioBuffer::new(1, 4);
        data.channel_mut(0).copy_from_slice(&[1.0, 2.0, 3.0, 4.0]);
        let clip = Clip { sample_rate: 48_000, data };
        let mut out = AudioBuffer::new(1, 4);
        clip.read(-2, &mut out);
        assert_eq!(out.channel(0), &[0.0, 0.0, 1.0, 2.0]);
        clip.read(3, &mut out);
        assert_eq!(out.channel(0), &[4.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn synth_is_random_access() {
        let synth = Synth {
            sample_rate: 48_000,
            notes: vec![Note { start: 0.0, length: 0.5, midi: 69, velocity: 1.0 }],
            kicks: vec![0.0],
            length: 1.0,
        };
        let mut whole = AudioBuffer::new(2, 960);
        synth.read(0, &mut whole);
        let mut part = AudioBuffer::new(2, 480);
        synth.read(480, &mut part);
        assert_eq!(&whole.channel(0)[480..], part.channel(0));
        assert!(whole.peak() > 0.1);
    }

    #[test]
    fn sfx_are_audible_and_bounded() {
        for clip in [sfx::whoosh(48_000, 0.8, 3), sfx::impact(48_000, 1.0, 5)] {
            let p = clip.data.peak();
            assert!(p > 0.05 && p < 4.0, "peak {p}");
            assert!(clip.data.interleaved().iter().all(|s| s.is_finite()));
        }
    }
}
