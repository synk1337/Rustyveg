//! Several sounds recorded together: the game, the microphone and the chat of a recording, each
//! on its own track of the file.
//!
//! Recording programs often write the mix of all of them as well (OBS's first track, usually).
//! Played with the others, everything would be heard twice, 6 dB louder. [`asides`] finds such a
//! mix by listening: the tracks of a file start at the same sample, so the mix is their sum,
//! sample for sample, but for what the compression lost.

use std::sync::Arc;

use rveg_core::Time;

use crate::source::AudioSource;
use crate::AudioBuffer;

/// Several sounds heard at the same time, from the same start.
#[derive(Clone, Debug)]
pub struct Together(pub Vec<Arc<dyn AudioSource>>);

impl AudioSource for Together {
    fn sample_rate(&self) -> u32 {
        self.0.first().map_or(48_000, |s| s.sample_rate())
    }

    fn channels(&self) -> usize {
        self.0.iter().map(|s| s.channels()).max().unwrap_or(1)
    }

    fn duration(&self) -> Option<Time> {
        self.0.iter().filter_map(|s| s.duration()).max()
    }

    fn read(&self, start: i64, out: &mut AudioBuffer) {
        out.clear();
        let mut one = AudioBuffer::default();
        for src in &self.0 {
            one.resize(src.channels().max(1), out.frames());
            src.read(start, &mut one);
            for ch in 0..out.channels() {
                // A mono sound is heard on every channel.
                let from = one.channel(ch.min(one.channels() - 1));
                out.channel_mut(ch).iter_mut().zip(from).for_each(|(d, s)| *d += s);
            }
        }
    }
}

/// Why a sound is not placed with the others of its file.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Aside {
    /// Nothing is heard in it.
    Silent,
    /// It is the sum of the others.
    Mix,
    /// The same sound as another one (its number).
    Same(usize),
    /// Another one (its number) holds it, with something that is nowhere else.
    Within(usize),
    /// The same thing in another language.
    Language,
    /// What was taken apart of another one (its number): that one holds it.
    Part(usize),
}

/// Length of an instant listened to (samples), and samples averaged into one: what compression
/// changes the most, the high frequencies, does not count.
pub const WINDOW: usize = 4096;
const AVERAGED: usize = 8;
/// Instants listened to: the loudest of each sound (a microphone that says three words in an hour
/// is heard too), and others spread over the file.
const LOUDEST: usize = 48;
const SPREAD: usize = 400;
/// Quieter than this (−80 dB): silence.
const SILENCE: f32 = 1e-4;
/// Part of the energy of a mix that its parts may leave unexplained, over the whole file and at
/// any instant: compression loses at most 0.03 % (AAC) to 0.5 % (Opus after AAC) of it, 1.5 % at
/// the worst instant; a voice that is nowhere else leaves far more while it speaks.
const LOST: f64 = 0.02;
const LOST_AT_ONCE: f64 = 0.06;
/// The same, for a sound that is exactly another one.
const EXACT: f64 = 0.001;
/// How close to 1 the level of a part must be in the mix, and how sure of it.
const LEVEL: std::ops::Range<f64> = 0.75..1.3;
const DOUBT: f64 = 0.1;

/// Which of these sounds, recorded together, would be heard twice or not at all.
pub fn asides(sounds: &[Arc<dyn AudioSource>]) -> Vec<Option<Aside>> {
    let mut asides = vec![None; sounds.len()];
    if sounds.len() < 2 {
        return asides;
    }
    let heard = excerpts(sounds);
    for (aside, heard) in asides.iter_mut().zip(&heard) {
        *aside = heard.is_none().then_some(Aside::Silent);
    }
    let heard: Vec<Vec<f64>> = heard.into_iter().map(Option::unwrap_or_default).collect();
    let left = |asides: &[Option<Aside>]| -> Vec<usize> { (0..sounds.len()).filter(|i| asides[*i].is_none()).collect() };
    let fit = |i: usize, all: &[usize]| -> Option<(Vec<usize>, Fit)> {
        let others: Vec<usize> = all.iter().copied().filter(|k| *k != i).collect();
        let parts: Vec<&[f64]> = others.iter().map(|k| heard[*k].as_slice()).collect();
        explain(&heard[i], &parts).map(|fit| (others, fit))
    };
    // The sum of the others (of two only, one of them would be the same as the other). First as
    // they are: a mix with a quiet microphone is nearly the same as the game. A sound that is
    // there twice hides the mix: then without its double, exact, or compressed another way.
    for doubles in [None, Some(EXACT), Some(LOST)] {
        if let Some(lost) = doubles {
            same_as_another(&heard, &mut asides, lost);
        }
        let all = left(&asides);
        let is_mix = |i: &usize| all.len() > 2 && fit(*i, &all).is_some_and(|(others, fit)| fit.is_whole(LOST) && (0..others.len()).all(|k| fit.holds(k)));
        if let Some(mix) = all.iter().copied().find(is_mix) {
            asides[mix] = Some(Aside::Mix);
            return asides;
        }
    }
    // It holds others and more: it alone has everything. (The game is also the mix without the
    // microphone: a level below zero.)
    let all = left(&asides);
    for i in all.iter().copied() {
        let Some((others, fit)) = fit(i, &all) else { continue };
        let held: Vec<usize> = (0..others.len()).filter(|k| fit.holds(*k)).map(|k| others[k]).collect();
        if !held.is_empty() && fit.levels.iter().all(|l| *l > -0.3) {
            for k in held {
                asides[k] = Some(Aside::Within(i));
            }
            break;
        }
    }
    asides
}

/// The same sound on two tracks: the first one is enough.
fn same_as_another(heard: &[Vec<f64>], asides: &mut [Option<Aside>], lost: f64) {
    for i in 0..heard.len() {
        for k in 0..i {
            if asides[i].is_none() && asides[k].is_none() && explain(&heard[i], &[&heard[k]]).is_some_and(|f| f.is_whole(lost) && f.holds(0)) {
                asides[i] = Some(Aside::Same(k));
            }
        }
    }
}

/// The same instants of each sound, on one channel, without their high frequencies; `None` for a
/// sound with nothing in it.
fn excerpts(sounds: &[Arc<dyn AudioSource>]) -> Vec<Option<Vec<f64>>> {
    let loudness: Vec<Vec<f32>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = sounds.iter().map(|src| scope.spawn(|| peaks(src.as_ref()))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_default()).collect()
    });
    let windows = loudness.iter().map(Vec::len).max().unwrap_or(0);
    let mut chosen: Vec<usize> = (0..SPREAD.min(windows)).map(|k| k * windows / SPREAD.min(windows)).collect();
    for peaks in &loudness {
        let mut order: Vec<usize> = (0..peaks.len()).filter(|w| peaks[*w] >= SILENCE).collect();
        order.sort_by(|a, b| peaks[*b].total_cmp(&peaks[*a]));
        chosen.extend(order.into_iter().take(LOUDEST));
    }
    chosen.sort_unstable();
    chosen.dedup();
    let listen = |src: &dyn AudioSource| {
        let mut buf = AudioBuffer::new(src.channels().max(1), WINDOW);
        let mut heard = Vec::with_capacity(chosen.len() * WINDOW / AVERAGED);
        for w in &chosen {
            src.read((w * WINDOW) as i64, &mut buf);
            for from in (0..WINDOW).step_by(AVERAGED) {
                let sum: f32 = (0..buf.channels()).map(|ch| buf.channel(ch)[from..from + AVERAGED].iter().sum::<f32>()).sum();
                heard.push(f64::from(sum / (AVERAGED * buf.channels()) as f32));
            }
        }
        heard
    };
    sounds.iter().zip(&loudness).map(|(src, peaks)| peaks.iter().any(|p| *p >= SILENCE).then(|| listen(src.as_ref()))).collect()
}

/// The loudest sample of each window of a sound.
fn peaks(src: &dyn AudioSource) -> Vec<f32> {
    if let Some(known) = src.loudness() {
        return known.to_vec();
    }
    let total = src.duration().map_or(0, |d| (d.seconds() * f64::from(src.sample_rate())).ceil() as usize);
    let mut buf = AudioBuffer::new(src.channels().max(1), WINDOW);
    let windows = (0..total).step_by(WINDOW);
    windows
        .map(|start| {
            src.read(start as i64, &mut buf);
            buf.peak()
        })
        .collect()
}

/// How a sound is made of others: the level of each, how sure it is, and the part of its energy
/// left over, on the whole and at the worst instant.
struct Fit {
    levels: Vec<f64>,
    doubts: Vec<f64>,
    rest: f64,
    worst: f64,
}

impl Fit {
    /// There is nothing else in it.
    fn is_whole(&self, lost: f64) -> bool {
        self.rest < lost && self.worst < LOST_AT_ONCE
    }

    /// Part `k` is in it, at its own level.
    fn holds(&self, k: usize) -> bool {
        LEVEL.contains(&self.levels[k]) && self.doubts[k] < DOUBT
    }
}

/// The levels of `parts` whose sum is the closest to `sound` (least squares). `None` if they are
/// too alike to be told apart.
fn explain(sound: &[f64], parts: &[&[f64]]) -> Option<Fit> {
    let n = parts.len();
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
    let total = dot(sound, sound);
    if n == 0 || total <= 0.0 {
        return None;
    }
    // [ products of the parts | their products with the sound | identity ], solved in place.
    let width = 2 * n + 1;
    let mut m = vec![vec![0.0; width]; n];
    for i in 0..n {
        for k in 0..n {
            m[i][k] = dot(parts[i], parts[k]);
        }
        m[i][n] = dot(parts[i], sound);
        m[i][n + 1 + i] = 1.0;
    }
    let scale: Vec<f64> = (0..n).map(|i| m[i][i]).collect();
    for col in 0..n {
        let pivot = (col..n).max_by(|a, b| m[*a][col].abs().total_cmp(&m[*b][col].abs()))?;
        m.swap(col, pivot);
        if m[col][col].abs() <= scale[col] * 1e-4 {
            return None;
        }
        let by = m[col][col];
        m[col].iter_mut().for_each(|x| *x /= by);
        let line = m[col].clone();
        for (_, row) in m.iter_mut().enumerate().filter(|(i, _)| *i != col) {
            let by = row[col];
            row.iter_mut().zip(&line).for_each(|(x, l)| *x -= by * l);
        }
    }
    let levels: Vec<f64> = (0..n).map(|i| m[i][n]).collect();
    let (mut left, mut worst) = (0.0, 0.0f64);
    for from in (0..sound.len()).step_by(WINDOW / AVERAGED) {
        let window = from..(from + WINDOW / AVERAGED).min(sound.len());
        let samples = window.len() as f64;
        let (mut heard, mut unexplained) = (0.0, 0.0);
        for i in window {
            let sum: f64 = levels.iter().zip(parts).map(|(l, p)| l * p[i]).sum();
            heard += sound[i] * sound[i];
            unexplained += (sound[i] - sum) * (sound[i] - sum);
        }
        left += unexplained;
        // Below −60 dB, compression does as it likes.
        if heard > 1e-6 * samples {
            worst = worst.max(unexplained / heard);
        }
    }
    let rest = left / total;
    // Neighboring samples of a sound are alike: about one in twenty says something new.
    let doubts = (0..n).map(|i| (rest * total * m[i][n + 1 + i].max(0.0) / (sound.len() as f64 / 20.0)).sqrt()).collect();
    Some(Fit { levels, doubts, rest, worst })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Clip, Noise};

    const SR: u32 = 48_000;

    /// A sound of its own: noise that comes and goes.
    fn sound(seed: u32, level: f32, every: f32, seconds: f32) -> AudioBuffer {
        let mut noise = Noise::new(seed);
        let mut data = AudioBuffer::new(1, (seconds * SR as f32) as usize);
        let mut low = 0.0;
        for (i, s) in data.channel_mut(0).iter_mut().enumerate() {
            let t = i as f32 / SR as f32;
            low += (noise.next() - low) * 0.1;
            *s = low * level * if (t % every) < every * 0.4 { 1.0 } else { 0.02 };
        }
        data
    }

    /// Their sum, with a little noise as compression adds: it follows the sound.
    fn mix(sounds: &[&AudioBuffer], noise: f32) -> AudioBuffer {
        let mut out = AudioBuffer::new(1, sounds[0].frames());
        sounds.iter().for_each(|s| out.add_from(s, 1.0));
        let mut n = Noise::new(99);
        out.channel_mut(0).iter_mut().for_each(|s| *s += n.next() * noise * s.abs());
        out
    }

    fn src(data: &AudioBuffer) -> Arc<dyn AudioSource> {
        Arc::new(Clip { sample_rate: SR, data: data.clone() })
    }

    #[test]
    fn the_mix_is_left_aside_wherever_it_is() {
        let (game, mic, chat) = (sound(1, 0.8, 1.3, 20.0), sound(2, 0.2, 7.0, 20.0), sound(3, 0.15, 5.0, 20.0));
        let all = mix(&[&game, &mic, &chat], 0.1);
        assert_eq!(asides(&[src(&all), src(&game), src(&mic), src(&chat)]), [Some(Aside::Mix), None, None, None]);
        assert_eq!(asides(&[src(&game), src(&mic), src(&all), src(&chat)]), [None, None, Some(Aside::Mix), None]);
        // Nothing in common: all of them.
        assert_eq!(asides(&[src(&game), src(&mic), src(&chat)]), [None; 3]);
        // A microphone much quieter than the game is a part of the mix all the same.
        let far = sound(4, 0.02, 9.0, 20.0);
        assert_eq!(asides(&[src(&mix(&[&game, &far], 0.05)), src(&game), src(&far)]), [Some(Aside::Mix), None, None]);
    }

    #[test]
    fn silence_and_doubles_are_left_aside() {
        let (game, mic, chat) = (sound(1, 0.8, 1.3, 20.0), sound(2, 0.2, 7.0, 20.0), sound(3, 0.15, 5.0, 20.0));
        let nothing = AudioBuffer::new(1, game.frames());
        assert_eq!(asides(&[src(&game), src(&mic), src(&nothing), src(&nothing)]), [None, None, Some(Aside::Silent), Some(Aside::Silent)]);
        assert_eq!(asides(&[src(&game), src(&game), src(&mic)]), [None, Some(Aside::Same(0)), None]);
        // The same one, compressed another way.
        assert_eq!(asides(&[src(&game), src(&mix(&[&game], 0.2))]), [None, Some(Aside::Same(0))]);
        // Everything, and the microphone apart: the chat is only in the first one.
        let all = mix(&[&game, &mic, &chat], 0.1);
        assert_eq!(asides(&[src(&all), src(&mic)]), [None, Some(Aside::Within(0))]);
        assert_eq!(asides(&[src(&mic), src(&all), src(&game)]), [Some(Aside::Within(1)), None, Some(Aside::Within(1))]);
        // The mix, its parts, one of them twice, and silence.
        let mixed = mix(&[&game, &mic], 0.1);
        assert_eq!(asides(&[src(&mixed), src(&game), src(&mic), src(&mic), src(&nothing)]), [Some(Aside::Mix), None, None, Some(Aside::Same(2)), Some(Aside::Silent)]);
        // One sound only, even silent, or nothing: nothing to compare.
        assert_eq!(asides(&[src(&nothing)]), [None]);
        assert!(asides(&[]).is_empty());
    }

    #[test]
    fn a_few_words_in_a_long_recording_are_heard() {
        let game = sound(1, 0.8, 1.3, 300.0);
        let mut mic = AudioBuffer::new(1, game.frames());
        let words = sound(2, 0.3, 7.0, 1.0);
        mic.channel_mut(0)[7_654_321..7_654_321 + words.frames()].copy_from_slice(words.channel(0));
        assert_eq!(asides(&[src(&mix(&[&game, &mic], 0.1)), src(&game), src(&mic)]), [Some(Aside::Mix), None, None]);
        assert_eq!(asides(&[src(&game), src(&mic)]), [None, None]);
    }

    #[test]
    fn sounds_together_add_up() {
        let (a, b) = (sound(1, 0.5, 1.0, 1.0), sound(2, 0.5, 1.0, 2.0));
        let mut wide = AudioBuffer::new(2, a.frames());
        wide.channel_mut(1).copy_from_slice(a.channel(0));
        let both = Together(vec![src(&wide), src(&b)]);
        assert_eq!((both.channels(), both.duration()), (2, Some(Time::from_seconds(2.0))));
        let mut out = AudioBuffer::new(2, 100);
        both.read(1000, &mut out);
        assert_eq!(out.channel(0)[7], b.channel(0)[1007]);
        assert_eq!(out.channel(1)[7], a.channel(0)[1007] + b.channel(0)[1007]);
        both.read(60_000, &mut out);
        assert_eq!(out.channel(1)[7], b.channel(0)[60_007]);
    }
}
