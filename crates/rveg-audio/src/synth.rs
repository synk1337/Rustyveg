//! Small synthesis kit for the sound effects of [`crate::sounds`]: filtered noise, sweeping tones,
//! struck objects (sums of damped sines), a room, and the final levelling.
//!
//! A sound is written on a [`Take`]: a stereo sheet on which each element is added at a time, with
//! a gain and a pan. Everything is deterministic: the same settings give the same samples.

use std::f32::consts::{FRAC_PI_4, PI, SQRT_2, TAU};

use rveg_core::Time;

use crate::AudioBuffer;
use crate::source::{AudioSource, Clip, Noise};

/// State-variable filter (trapezoidal integration): stable however fast its frequency moves.
#[derive(Clone, Debug, Default)]
pub(crate) struct Svf {
    ic1: f32,
    ic2: f32,
    freq: f32,
    g: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Pass {
    Low,
    Band,
    High,
}

impl Svf {
    pub fn tick(&mut self, x: f32, pass: Pass, freq: f32, q: f32, sr: f32) -> f32 {
        if freq != self.freq {
            self.freq = freq;
            self.g = (PI * (freq / sr).clamp(1e-5, 0.45)).tan();
        }
        let (g, k) = (self.g, 1.0 / q);
        let a1 = 1.0 / (1.0 + g * (g + k));
        let v3 = x - self.ic2;
        let v1 = a1 * self.ic1 + g * a1 * v3;
        let v2 = self.ic2 + g * a1 * self.ic1 + g * g * a1 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        match pass {
            Pass::Low => v2,
            // Unit gain at the centre, whatever the resonance.
            Pass::Band => k * v1,
            Pass::High => x - k * v1 - v2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Wave {
    Sine,
    Triangle,
    Saw,
    Square,
}

/// Correction that rounds the jump of a sawtooth, so that it does not alias (polyBLEP).
fn blep(phase: f32, dt: f32) -> f32 {
    if phase < dt {
        let x = phase / dt;
        2.0 * x - x * x - 1.0
    } else if phase > 1.0 - dt {
        let x = (phase - 1.0) / dt;
        x * x + 2.0 * x + 1.0
    } else {
        0.0
    }
}

impl Wave {
    /// Value at `phase` (0..1), `dt`: the phase covered by one sample.
    fn at(self, phase: f32, dt: f32) -> f32 {
        let dt = dt.clamp(1e-6, 0.49);
        match self {
            Wave::Sine => (TAU * phase).sin(),
            Wave::Triangle => 1.0 - 4.0 * (phase - 0.5).abs(),
            Wave::Saw => 2.0 * phase - 1.0 - blep(phase, dt),
            Wave::Square => {
                let half = (phase + 0.5).fract();
                (if phase < 0.5 { 1.0 } else { -1.0 }) + blep(phase, dt) - blep(half, dt)
            }
        }
    }
}

/// From `a` to `b` (both > 0) at `x` (0..1), at a constant ratio: how the ear hears a glide.
pub(crate) fn glide(a: f32, b: f32, x: f32) -> f32 {
    a * (b / a).powf(x.clamp(0.0, 1.0))
}

/// Rises until `peak` (0..1) with the power `rise`, falls after it with the power `fall`.
pub(crate) fn swell(x: f32, peak: f32, rise: f32, fall: f32) -> f32 {
    if !(0.0..=1.0).contains(&x) {
        return 0.0;
    }
    if x < peak { (x / peak).powf(rise) } else { ((1.0 - x) / (1.0 - peak).max(1e-6)).powf(fall) }
}

/// Attack of `a` seconds, then an exponential decay of time constant `tau`.
pub(crate) fn hit(t: f32, a: f32, tau: f32) -> f32 {
    if t < 0.0 {
        0.0
    } else if t < a {
        t / a
    } else {
        (-(t - a) / tau).exp()
    }
}

/// Gains left and right of a pan from −1 to 1, at constant power (1 at the centre).
fn pan_gains(pan: f32) -> (f32, f32) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * FRAC_PI_4;
    (SQRT_2 * a.cos(), SQRT_2 * a.sin())
}

/// A noise passing by: what a whoosh is made of. The frequency and the level rise until `peak`,
/// then fall; `pan` goes from its first to its second value.
pub(crate) struct Sweep {
    pub gain: f32,
    pub pass: Pass,
    pub low: f32,
    pub high: f32,
    pub q: f32,
    pub peak: f32,
    pub rise: f32,
    pub fall: f32,
    pub pan: (f32, f32),
    pub width: f32,
}

/// The sheet a sound is written on.
pub(crate) struct Take {
    pub sr: f32,
    /// Length of the sound itself (s); its echo goes on after it.
    pub body: f32,
    /// Frequency ratio of the Pitch setting.
    pub pitch: f32,
    pub noise: Noise,
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl Take {
    pub fn new(sample_rate: u32, body: f32, total: f32, semitones: f32, seed: u32) -> Take {
        let n = (total * sample_rate as f32) as usize;
        Take { sr: sample_rate as f32, body, pitch: 2f32.powf(semitones / 12.0), noise: Noise::new(seed), l: vec![0.0; n], r: vec![0.0; n] }
    }

    /// Random number between `a` and `b`.
    pub fn random(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * (self.noise.next() * 0.5 + 0.5)
    }

    /// Time until the next event of a kind that comes `rate` times per second on average.
    pub fn wait(&mut self, rate: f32) -> f32 {
        -self.random(1e-4, 1.0).ln() / rate
    }

    /// Samples from `at` for `len` seconds, within the sheet.
    fn span(&self, at: f32, len: f32) -> (usize, usize) {
        let from = (at.max(0.0) * self.sr) as usize;
        (from.min(self.l.len()), (((at + len).max(0.0) * self.sr) as usize).min(self.l.len()))
    }

    /// An oscillator: `freq` and `amp` are given the seconds since its start.
    #[allow(clippy::too_many_arguments)]
    pub fn tone(&mut self, at: f32, len: f32, gain: f32, pan: f32, wave: Wave, freq: impl Fn(f32) -> f32, amp: impl Fn(f32) -> f32) {
        let (from, to) = self.span(at, len);
        let (gl, gr) = pan_gains(pan);
        let mut phase = 0.0f32;
        for i in from..to {
            let t = (i - from) as f32 / self.sr;
            let dt = freq(t) * self.pitch / self.sr;
            let v = wave.at(phase, dt) * amp(t) * gain;
            phase = (phase + dt).rem_euclid(1.0);
            self.l[i] += v * gl;
            self.r[i] += v * gr;
        }
    }

    /// Filtered noise. `width`: 0, the same on both sides; 1, two unrelated noises.
    #[allow(clippy::too_many_arguments)]
    pub fn hiss(&mut self, at: f32, len: f32, gain: f32, width: f32, pass: Pass, q: f32, freq: impl Fn(f32) -> f32, amp: impl Fn(f32) -> f32) {
        self.moving_hiss(at, len, gain, width, pass, q, freq, amp, |_| 0.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn moving_hiss(&mut self, at: f32, len: f32, gain: f32, width: f32, pass: Pass, q: f32, freq: impl Fn(f32) -> f32, amp: impl Fn(f32) -> f32, pan: impl Fn(f32) -> f32) {
        let (from, to) = self.span(at, len);
        let mut filters = [Svf::default(), Svf::default()];
        let common = (1.0 - width * width).max(0.0).sqrt();
        for i in from..to {
            let t = (i - from) as f32 / self.sr;
            let f = freq(t) * self.pitch;
            let shared = self.noise.next() * common;
            let (a, b) = (shared + self.noise.next() * width, shared + self.noise.next() * width);
            let g = amp(t) * gain;
            let (gl, gr) = pan_gains(pan(t));
            self.l[i] += filters[0].tick(a, pass, f, q, self.sr) * g * gl;
            self.r[i] += filters[1].tick(b, pass, f, q, self.sr) * g * gr;
        }
    }

    pub fn sweep(&mut self, s: Sweep) {
        let body = self.body;
        let env = move |t: f32| swell(t / body, s.peak, s.rise, s.fall);
        let freq = move |t: f32| glide(s.low, s.high, env(t).powf(0.6));
        self.moving_hiss(0.0, body, s.gain, s.width, s.pass, s.q, freq, env, move |t| s.pan.0 + (s.pan.1 - s.pan.0) * t / body);
    }

    /// A struck object: `modes` are its frequencies, each with its decay (s) and gain.
    pub fn ring(&mut self, at: f32, gain: f32, pan: f32, modes: &[(f32, f32, f32)]) {
        let (gl, gr) = pan_gains(pan);
        for (freq, decay, level) in modes {
            let w = TAU * freq * self.pitch / self.sr;
            if w >= PI * 0.95 {
                continue;
            }
            let (from, to) = self.span(at, decay * 9.0);
            // y[n] = r^n sin(w n), by recurrence.
            let r = (-1.0 / (decay * self.sr)).exp();
            let (a1, a2) = (2.0 * r * w.cos(), r * r);
            let (mut y1, mut y2) = (0.0f32, -w.sin() / r);
            for i in from..to {
                let y = a1 * y1 - a2 * y2;
                (y2, y1) = (y1, y);
                let v = y * level * gain;
                self.l[i] += v * gl;
                self.r[i] += v * gr;
            }
        }
    }

    /// A note of a soft bell or a mallet, `bright`: how much its upper partials ring.
    pub fn bell(&mut self, at: f32, freq: f32, decay: f32, gain: f32, pan: f32, bright: f32) {
        self.ring(at, gain, pan, &[(freq, decay, 1.0), (freq * 2.0, decay * 0.6, 0.45 * bright), (freq * 3.01, decay * 0.4, 0.3 * bright), (freq * 4.16, decay * 0.25, 0.22 * bright), (freq * 5.43, decay * 0.16, 0.16 * bright)]);
    }

    /// Multiplies everything written so far by a gain that depends on the time.
    pub fn shape(&mut self, f: impl Fn(f32) -> f32) {
        for i in 0..self.l.len() {
            let g = f(i as f32 / self.sr);
            self.l[i] *= g;
            self.r[i] *= g;
        }
    }

    /// Saturation: thicker and denser, `drive` ≥ 1.
    pub fn drive(&mut self, drive: f32) {
        for s in self.l.iter_mut().chain(self.r.iter_mut()) {
            *s = (*s * drive).tanh();
        }
    }

    /// Filters everything written so far; `freq` depends on the time.
    pub fn filter(&mut self, pass: Pass, q: f32, freq: impl Fn(f32) -> f32) {
        let mut filters = [Svf::default(), Svf::default()];
        for i in 0..self.l.len() {
            let f = freq(i as f32 / self.sr) * self.pitch;
            self.l[i] = filters[0].tick(self.l[i], pass, f, q, self.sr);
            self.r[i] = filters[1].tick(self.r[i], pass, f, q, self.sr);
        }
    }

    /// Plays the sound itself backwards (its echo comes after).
    pub fn reverse(&mut self) {
        let n = ((self.body * self.sr) as usize).min(self.l.len());
        self.l[..n].reverse();
        self.r[..n].reverse();
    }

    /// A room around the sound: 8 delays that feed one another (Hadamard), darker as they decay.
    /// `space` from 0 (none) to 1 (a cathedral).
    pub fn room(&mut self, space: f32) {
        const DELAYS: [f32; 8] = [0.0297, 0.0371, 0.0411, 0.0437, 0.0533, 0.0599, 0.0673, 0.0731];
        let size = 0.45 + 0.85 * space;
        let rt60 = 0.25 + 3.6 * space * space;
        let mut lines: Vec<(Vec<f32>, usize, f32, f32)> = DELAYS
            .iter()
            .map(|d| {
                let secs = d * size;
                (vec![0.0; ((secs * self.sr) as usize).max(1)], 0, 10f32.powf(-3.0 * secs / rt60), 0.0)
            })
            .collect();
        let damping = 0.45 - 0.2 * space;
        let (wet, dry) = (0.35 + 0.5 * space, 1.0 - 0.35 * space);
        for i in 0..self.l.len() {
            let (l, r) = (self.l[i], self.r[i]);
            let mut out = [0.0f32; 8];
            for (o, (buf, pos, gain, low)) in out.iter_mut().zip(&mut lines) {
                *low += (buf[*pos] - *low) * (1.0 - damping);
                *o = *low * *gain;
            }
            let wet_l = out[0] - out[2] + out[4] - out[6];
            let wet_r = out[1] - out[3] + out[5] - out[7];
            // Hadamard transform of the eight lines.
            for step in [1, 2, 4] {
                for a in 0..8 {
                    if a & step == 0 {
                        let (x, y) = (out[a], out[a + step]);
                        (out[a], out[a + step]) = (x + y, x - y);
                    }
                }
            }
            for (k, (o, (buf, pos, ..))) in out.iter().zip(&mut lines).enumerate() {
                buf[*pos] = o / 8f32.sqrt() + if k % 2 == 0 { l } else { r } * 0.5;
                *pos = (*pos + 1) % buf.len();
            }
            self.l[i] = l * dry + wet_l * wet;
            self.r[i] = r * dry + wet_r * wet;
        }
    }

    /// Removes any offset, fades the very end and brings the sound to `level` (dB, its loudest
    /// 50 ms), its peaks staying under −1 dB.
    pub fn finish(&mut self, level: f32) {
        let n = self.l.len();
        let slow = 1.0 - TAU * 8.0 / self.sr;
        for ch in [&mut self.l, &mut self.r] {
            let (mut x1, mut y1) = (0.0f32, 0.0f32);
            for s in ch.iter_mut() {
                let y = *s - x1 + slow * y1;
                (x1, y1) = (*s, y);
                *s = y;
            }
        }
        let fade = ((0.12 * self.sr) as usize).min(n / 6).max(1);
        for i in 0..fade.min(n) {
            let g = i as f32 / fade as f32;
            let g = g * g * (3.0 - 2.0 * g);
            self.l[n - 1 - i] *= g;
            self.r[n - 1 - i] *= g;
        }
        self.even_out(level);
    }

    /// Brings the sound to `level` (see [`Take::finish`]).
    pub fn even_out(&mut self, level: f32) {
        let g = self.gain_to(level);
        self.l.iter_mut().chain(self.r.iter_mut()).for_each(|s| *s *= g);
    }

    /// Gain that brings the loudest 50 ms to `level` dB without passing −1 dB of peak. Low
    /// frequencies count less, as for the ear.
    fn gain_to(&self, level: f32) -> f32 {
        let window = (0.05 * self.sr) as usize;
        let a = 1.0 - (-TAU * 120.0 / self.sr).exp();
        let (mut low, mut sum, mut loudest, mut peak) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for (i, (l, r)) in self.l.iter().zip(&self.r).enumerate() {
            peak = peak.max(l.abs()).max(r.abs());
            let m = (l + r) * 0.5;
            low += (m - low) * a;
            let heard = m - 0.75 * low;
            sum += heard * heard + 0.25 * (l - r) * (l - r);
            if (i + 1) % window == 0 || i + 1 == self.l.len() {
                loudest = loudest.max(sum / window as f32);
                sum = 0.0;
            }
        }
        if peak <= 0.0 {
            return 1.0;
        }
        (10f32.powf(level / 20.0) / loudest.sqrt().max(1e-6)).min(0.89 / peak)
    }

    pub fn into_clip(self) -> Clip {
        let mut data = AudioBuffer::new(2, self.l.len());
        data.channel_mut(0).copy_from_slice(&self.l);
        data.channel_mut(1).copy_from_slice(&self.r);
        Clip { sample_rate: self.sr as u32, data }
    }

    /// The sound joined end to beginning over `fade` seconds, repeated for `length` seconds.
    pub fn into_loop(self, fade: f32, length: f32) -> Loop {
        let fade = ((fade * self.sr) as usize).min(self.l.len() / 2);
        let n = self.l.len() - fade;
        let mut data = AudioBuffer::new(2, n);
        for (ch, src) in [&self.l, &self.r].into_iter().enumerate() {
            let dst = data.channel_mut(ch);
            dst.copy_from_slice(&src[..n]);
            for i in 0..fade {
                let (s, c) = (i as f32 / fade as f32 * PI / 2.0).sin_cos();
                dst[i] = src[i] * s + src[n + i] * c;
            }
        }
        Loop { sample_rate: self.sr as u32, data, length }
    }
}

/// An ambience: a few seconds that repeat without a seam, as long as asked.
#[derive(Clone, Debug)]
pub(crate) struct Loop {
    sample_rate: u32,
    data: AudioBuffer,
    length: f32,
}

impl AudioSource for Loop {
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
        let period = self.data.frames() as i64;
        let end = (self.length as f64 * self.sample_rate as f64) as i64;
        if period == 0 {
            return;
        }
        for ch in 0..out.channels().min(2) {
            let src = self.data.channel(ch);
            for (i, s) in out.channel_mut(ch).iter_mut().enumerate() {
                let n = start + i as i64;
                if (0..end).contains(&n) {
                    *s = src[(n % period) as usize];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// Level (linear) of `freq` in `x`.
    fn level_at(x: &[f32], freq: f32) -> f32 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, s) in x.iter().enumerate() {
            let a = std::f64::consts::TAU * freq as f64 * i as f64 / SR as f64;
            re += *s as f64 * a.cos();
            im += *s as f64 * a.sin();
        }
        (2.0 * (re * re + im * im).sqrt() / x.len() as f64) as f32
    }

    #[test]
    fn a_struck_mode_has_its_frequency_and_its_decay() {
        let mut t = Take::new(SR, 1.0, 1.0, 0.0, 1);
        t.ring(0.0, 1.0, 0.0, &[(440.0, 0.2, 1.0)]);
        let peak = |a: usize, b: usize| t.l[a..b].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak(0, 480) - 1.0).abs() < 0.03, "{}", peak(0, 480));
        // After one time constant: 1/e.
        let later = peak(9600, 9600 + 110);
        assert!((later - (-1.0f32).exp()).abs() < 0.02, "{later}");
        assert!(level_at(&t.l[..4800], 440.0) > 10.0 * level_at(&t.l[..4800], 620.0));
        assert_eq!(t.l, t.r, "in the middle");
    }

    #[test]
    fn waves_keep_their_pitch_and_do_not_alias_much() {
        for wave in [Wave::Sine, Wave::Triangle, Wave::Saw, Wave::Square] {
            let mut t = Take::new(SR, 0.5, 0.5, 12.0, 1);
            t.tone(0.0, 0.5, 1.0, 0.0, wave, |_| 1000.0, |_| 1.0);
            // One octave up.
            assert!(level_at(&t.l, 2000.0) > 0.6, "{wave:?}");
            // A saw at 2 kHz has harmonics at 2, 4… kHz; between them, only what aliases.
            assert!(level_at(&t.l, 2700.0) < 0.01, "{wave:?}: {}", level_at(&t.l, 2700.0));
        }
    }

    #[test]
    fn the_filter_keeps_its_band_even_when_it_moves() {
        let run = |pass, freq: f32| {
            let mut f = Svf::default();
            let x: Vec<f32> = (0..9600).map(|i| (TAU * 1000.0 * i as f32 / SR as f32).sin()).map(|s| f.tick(s, pass, freq, 0.707, SR as f32)).collect();
            level_at(&x[4800..], 1000.0)
        };
        assert!((run(Pass::Low, 1000.0) - 0.707).abs() < 0.01);
        assert!((run(Pass::Band, 1000.0) - 1.0).abs() < 0.01);
        assert!(run(Pass::Low, 100.0) < 0.012 && run(Pass::High, 10_000.0) < 0.012);
        // Swept at full speed over the whole spectrum: it stays bounded.
        let (mut f, mut noise) = (Svf::default(), Noise::new(3));
        let worst = (0..SR).map(|i| f.tick(noise.next(), Pass::Band, 20.0 + 20_000.0 * (0.5 + 0.5 * (i as f32 * 0.7).sin()), 12.0, SR as f32).abs()).fold(0.0, f32::max);
        assert!(worst < 4.0, "{worst}");
    }

    #[test]
    fn the_room_rings_then_dies_out() {
        let mut t = Take::new(SR, 0.1, 4.0, 0.0, 1);
        t.hiss(0.0, 0.05, 1.0, 1.0, Pass::Low, 0.7, |_| 4000.0, |_| 1.0);
        t.room(0.5);
        let energy = |a: f32, b: f32| t.l[(a * t.sr) as usize..(b * t.sr) as usize].iter().map(|s| s * s).sum::<f32>();
        assert!(energy(0.2, 0.4) > 1e-3, "it rings after the sound");
        // About 1.15 s to lose 60 dB.
        let drop = 10.0 * (energy(0.2, 0.4) / energy(0.775, 0.975)).log10();
        assert!((15.0..60.0).contains(&drop), "{drop} dB in half the reverberation time");
        assert!(energy(3.5, 4.0) < 1e-5);
    }

    #[test]
    fn loops_have_no_seam() {
        let mut t = Take::new(SR, 3.0, 3.0, 0.0, 1);
        t.tone(0.0, 3.0, 0.5, 0.0, Wave::Sine, |_| 100.0, |_| 1.0);
        let l = t.into_loop(0.5, 10.0);
        assert_eq!(l.duration(), Some(Time::from_seconds(10.0)));
        let mut buf = AudioBuffer::new(2, SR as usize * 11);
        l.read(0, &mut buf);
        let x = buf.channel(0);
        let jump = x[..SR as usize * 10].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(jump < 0.02, "{jump}");
        assert!(x[SR as usize * 10..].iter().all(|s| *s == 0.0), "nothing after its length");
        // Reading a part gives the same samples.
        let mut part = AudioBuffer::new(2, 1000);
        l.read(119_500, &mut part);
        assert_eq!(part.channel(0), &x[119_500..120_500]);
    }

    #[test]
    fn levels_are_evened_out_under_the_peak_limit() {
        for gain in [0.01, 3.0] {
            let mut t = Take::new(SR, 1.0, 1.0, 0.0, 1);
            t.hiss(0.0, 1.0, gain, 0.0, Pass::Band, 0.7, |_| 1500.0, |_| 1.0);
            t.finish(-20.0);
            let clip = t.into_clip();
            let rms = 20.0 * clip.data.rms().log10();
            assert!((-22.0..-18.0).contains(&rms), "{rms}");
        }
        let mut t = Take::new(SR, 0.3, 0.3, 0.0, 1);
        t.ring(0.0, 5.0, 0.0, &[(200.0, 0.01, 1.0)]);
        t.finish(0.0);
        assert!(t.into_clip().data.peak() <= 0.8901);
    }
}
