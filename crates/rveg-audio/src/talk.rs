//! When someone speaks in a sound ([`listen`]): so that the music goes down while they do.
//!
//! Two of the networks that are here already answer together. The one that cleans voices
//! ([`crate::voice`]) says how loud the voice is without what is behind it, 100 times a second: a fan, a keyboard
//! or a shot do not count, and the first syllable is found where it starts. It takes some other sounds
//! for a voice, though, a song above all: the one that knows what it hears ([`crate::ears`]) has to have heard
//! someone speaking around there.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use rveg_core::Time;

use crate::ears::{self, EVERY, SPAN, Slower};
use crate::voice::{HOP, LATE, RATE, Voice};
use crate::AudioSource;

/// Instants in a second.
const PER_SECOND: f64 = RATE as f64 / HOP as f64;
/// Instants listened to in one go, and those heard before them to get used to the sound.
const TOGETHER: usize = 1500;
const HABIT: usize = 50;
/// Someone speaks for sure where the network says so with this certainty; maybe from this one.
const SURE: f32 = 0.5;
const MAYBE: f32 = 0.12;
/// A voice starts so many decibels under the level it usually has, and stops lower.
const STARTS: f32 = 20.0;
const STOPS: f32 = 26.0;
/// Never under this level (dB of full scale).
const LEAST: f32 = -56.0;
/// Silences shorter than this (seconds) are inside a sentence; what is shorter than this is no word.
const BREATH: f64 = 0.35;
const WORD: f64 = 0.12;
/// Kept before a voice and after it (seconds): a soft consonant, the end of a word.
const BEFORE: f64 = 0.04;
const AFTER: f64 = 0.10;

/// When someone speaks in `src` between two instants: from when to when, in order. `each` is told how far it is
/// (0..1), from several threads, and stops everything by returning `false` (`None`).
pub fn listen(src: &dyn AudioSource, from: Time, to: Time, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Vec<(Time, Time)>> {
    // The second one takes most of the time.
    const FIRST: f32 = 0.15;
    let first = (from.seconds() * PER_SECOND).floor() as i64;
    let start = Time::from_samples(first * HOP as i64, RATE);
    let heard = ears::listen(src, start, to, &|x| each(FIRST * x))?;
    let speech: Vec<f32> = heard.iter().map(|h| h.speech).collect();
    if speech.iter().all(|s| *s < MAYBE) {
        return Some(Vec::new());
    }
    let n = ((to - start).seconds() * PER_SECOND).ceil() as usize;
    let level = levels(src, first, n, &speech, &|x| each(FIRST + (1.0 - FIRST) * x))?;
    Some(parts(&level, &speech).into_iter().map(|(a, b)| ((start + a).max(from), (start + b).min(to))).collect())
}

/// How likely it is that someone speaks at the instant `i`: the looks that cover it, and those beside.
fn likely(speech: &[f32], i: usize) -> f32 {
    let at = i as f64 / PER_SECOND;
    let first = ((at - SPAN) / EVERY).floor().max(0.0) as usize;
    let last = (at / EVERY).floor() as usize;
    speech.get(first..=last.min(speech.len().saturating_sub(1))).unwrap_or(&[]).iter().copied().fold(0.0, f32::max)
}

/// How loud the voice alone is at each of `n` instants from the instant `first` of the sound (dB of full
/// scale), where someone may be speaking.
fn levels(src: &dyn AudioSource, first: i64, n: usize, speech: &[f32], each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Vec<f32>> {
    const SILENT: f32 = -120.0;
    let all = Mutex::new(vec![SILENT; n]);
    let worth: Vec<usize> = (0..n).step_by(TOGETHER).filter(|a| (*a..n.min(a + TOGETHER)).step_by(10).any(|i| likely(speech, i) >= MAYBE)).collect();
    let rate = Slower::to(src.sample_rate(), RATE);
    let (next, done, stopped) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut voice = Voice::new(1);
                while let Some(&from) = worth.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let count = TOGETHER.min(n - from);
                    // Its answers are late: what comes after is needed too.
                    let late = LATE / HOP;
                    let mut sound = rate.read(src, (first + from as i64 - HABIT as i64) * HOP as i64, (HABIT + count + late) * HOP);
                    voice.forget();
                    let mut level = Vec::with_capacity(count);
                    for (i, hop) in sound.chunks_exact_mut(HOP).enumerate() {
                        voice.hear(&mut [&mut *hop], 0.0);
                        if i >= HABIT + late {
                            level.push(10.0 * (hop.iter().map(|x| x * x).sum::<f32>() / HOP as f32).max(1e-12).log10());
                        }
                    }
                    all.lock().unwrap_or_else(PoisonError::into_inner)[from..from + count].copy_from_slice(&level);
                    let done = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if !each(done as f32 / worth.len() as f32) {
                        stopped.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    (!stopped.into_inner()).then(|| all.into_inner().unwrap_or_else(PoisonError::into_inner))
}

/// The value that a share `q` of `values` does not reach.
fn ranked(mut values: Vec<f32>, q: f32) -> Option<f32> {
    values.sort_by(f32::total_cmp);
    values.get((values.len().saturating_sub(1) as f32 * q).round() as usize).copied()
}

/// From when to when someone speaks, from the first instant.
fn parts(level: &[f32], speech: &[f32]) -> Vec<(Time, Time)> {
    // How loud a voice is when it is there for sure; if it never is, where it may be.
    let usual = |least: f32| ranked(level.iter().enumerate().filter(|(i, l)| **l > LEAST && likely(speech, *i) >= least).map(|(_, l)| *l).collect(), 0.9);
    let Some(usual) = usual(SURE).or_else(|| usual(MAYBE)) else { return Vec::new() };
    let (starts, stops) = ((usual - STARTS).max(LEAST), (usual - STOPS).max(LEAST));
    let steps = |s: f64| (s * PER_SECOND).round() as usize;
    let mut found: Vec<(usize, usize)> = Vec::new();
    let mut from = None;
    for (i, l) in level.iter().copied().chain([f32::MIN]).enumerate() {
        match from {
            None if l >= starts => from = Some(i),
            Some(a) if l < stops => {
                match found.last_mut().filter(|p| a - p.1 < steps(BREATH)) {
                    Some(last) => last.1 = i,
                    None => found.push((a, i)),
                }
                from = None;
            }
            _ => {}
        }
    }
    let at = |i: usize, by: f64| Time::from_seconds(i as f64 / PER_SECOND + by);
    let spoken = |a: usize, b: usize| (a..b).any(|i| likely(speech, i) >= MAYBE);
    found.into_iter().filter(|&(a, b)| b - a >= steps(WORD) && spoken(a, b)).map(|(a, b)| (at(a, -BEFORE), at(b, AFTER))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Clip;
    use crate::{AudioBuffer, db_to_gain};

    fn seconds(parts: &[(Time, Time)]) -> Vec<(f64, f64)> {
        parts.iter().map(|(a, b)| (a.seconds(), b.seconds())).collect()
    }

    /// The loudness of a voice that speaks at these moments (seconds), over a noise.
    fn level(n: usize, spoken: &[(f64, f64, f32)], noise: f32) -> Vec<f32> {
        (0..n).map(|i| spoken.iter().find(|(a, b, _)| (*a..*b).contains(&(i as f64 / PER_SECOND))).map_or(noise, |s| s.2)).collect()
    }

    #[test]
    fn a_sentence_goes_on_through_its_short_silences() {
        let sure = vec![0.9; 41];
        let level = level(2000, &[(2.0, 3.0, -20.0), (3.2, 4.0, -26.0), (6.0, 7.5, -22.0), (9.0, 9.05, -18.0), (19.0, 20.0, -20.0)], -70.0);
        let found = seconds(&parts(&level, &sure));
        // One sentence and its breath, another one; a click is no word; the last one goes on to the end.
        let wanted = [(1.96, 4.1), (5.96, 7.6), (18.96, 20.1)];
        assert_eq!(found.len(), wanted.len(), "{found:?}");
        assert!(found.iter().zip(wanted).all(|(f, w)| (f.0 - w.0).abs() < 0.011 && (f.1 - w.1).abs() < 0.011), "{found:?}");
    }

    #[test]
    fn what_is_not_said_does_not_count() {
        let level = level(2000, &[(2.0, 4.0, -20.0), (12.0, 14.0, -12.0)], -70.0);
        // Something as loud as a voice at 12 s, where nobody is heard speaking.
        let speech: Vec<f32> = (0..41).map(|k| if k < 12 { 0.9 } else { 0.01 }).collect();
        assert_eq!(seconds(&parts(&level, &speech)).len(), 1);
        assert!(parts(&level, &[0.05; 41]).is_empty());
        // Far under the usual voice: someone behind a wall, what is left of a noise.
        let level = self::level(2000, &[(2.0, 4.0, -20.0), (12.0, 14.0, -48.0)], -70.0);
        assert_eq!(seconds(&parts(&level, &[0.9; 41])).len(), 1);
    }

    #[test]
    fn a_voice_is_found_behind_a_noise() {
        const RATE: u32 = 44_100;
        let voice = crate::voice::tests::talk(RATE, 5.0);
        let mut data = AudioBuffer::new(2, RATE as usize * 24);
        let mut noise = crate::source::Noise::new(5);
        for i in 0..data.frames() {
            // Someone speaks from 5 to 10 s and from 15 to 20 s.
            let said = [15, 5].iter().find_map(|s| i.checked_sub(s * RATE as usize)).and_then(|k| voice.get(k)).copied().unwrap_or(0.0);
            let behind = noise.next() * db_to_gain(-38.0);
            for side in data.channels_mut() {
                side[i] = said + behind;
            }
        }
        let clip = Clip { sample_rate: RATE, data };
        let whole = |c: &Clip| listen(c, Time::ZERO, c.duration().unwrap(), &|_| true);
        let found = seconds(&whole(&clip).unwrap());
        let near = |t: f64, w: f64| (t - w).abs() < 0.35;
        assert!(found.len() == 2 && near(found[0].0, 5.0) && near(found[0].1, 10.0) && near(found[1].0, 15.0) && near(found[1].1, 20.0), "{found:?}");
        // A part of it: the same, at the same place, and nothing outside.
        let part = seconds(&listen(&clip, Time::from_seconds(8.013), Time::from_seconds(17.0), &|_| true).unwrap());
        assert!(part.len() == 2 && part[0].0 >= 8.013 && near(part[0].0, 8.0) && near(part[0].1, 10.0) && near(part[1].0, 15.0) && (16.9..=17.0).contains(&part[1].1), "{part:?}");
        // Stopped at once.
        assert_eq!(listen(&clip, Time::ZERO, Time::from_seconds(24.0), &|_| false), None);
    }

    #[test]
    fn nobody_speaks_in_a_noise_a_tone_or_a_silence() {
        for hz in [0.0, 440.0] {
            let mut data = AudioBuffer::new(1, 48_000 * 8);
            let mut noise = crate::source::Noise::new(3);
            for (i, s) in data.channel_mut(0).iter_mut().enumerate() {
                *s = if hz > 0.0 { 0.3 * (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() } else { 0.1 * noise.next() };
            }
            assert_eq!(listen(&Clip { sample_rate: 48_000, data }, Time::ZERO, Time::from_seconds(8.0), &|_| true), Some(Vec::new()));
        }
        let silence = Clip { sample_rate: 48_000, data: AudioBuffer::new(1, 48_000) };
        assert_eq!(listen(&silence, Time::ZERO, Time::from_seconds(1.0), &|_| true), Some(Vec::new()));
        assert_eq!(listen(&silence, Time::ZERO, Time::ZERO, &|_| true), Some(Vec::new()));
    }

    /// `RUSTYVEG_TALK=in.wav cargo test … talk_of -- --ignored --nocapture`
    #[test]
    #[ignore = "a tool to measure"]
    fn talk_of() {
        for file in std::env::var("RUSTYVEG_TALK").unwrap().split(';') {
            let clip = crate::wav::decode_wav(&std::fs::read(file).unwrap()).unwrap();
            let start = std::time::Instant::now();
            let parts = listen(&clip, Time::ZERO, clip.duration().unwrap(), &|_| true).unwrap();
            if let Ok(dir) = std::env::var("RUSTYVEG_TALK_OUT") {
                let length = clip.duration().unwrap();
                let heard = ears::listen(&clip, Time::ZERO, length, &|_| true).unwrap();
                let speech: Vec<f32> = heard.iter().map(|h| h.speech).collect();
                let level = levels(&clip, 0, (length.seconds() * PER_SECOND).ceil() as usize, &vec![1.0; speech.len()], &|_| true).unwrap();
                let name = std::path::Path::new(file).file_stem().unwrap().to_string_lossy().into_owned();
                let bytes = |v: Vec<f32>| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
                std::fs::write(format!("{dir}/{name}.level"), bytes(level)).unwrap();
                std::fs::write(format!("{dir}/{name}.speech"), bytes(heard.iter().flat_map(|h| [h.speech, h.music, h.shout, h.laugh, h.voiced, h.voice, h.level]).collect())).unwrap();
            }
            println!("TALK {file} {:.2} {}", start.elapsed().as_secs_f64(), parts.iter().map(|(a, b)| format!("{:.2}-{:.2}", a.seconds(), b.seconds())).collect::<Vec<_>>().join(" "));
        }
    }
}
