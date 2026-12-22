//! Beat detection: the tempo of a piece of music, where its beats fall, and which one starts the
//! bar. Cuts and speed ramps are then placed on them.
//!
//! 1. **Onsets**: the spectrum every 10 ms in logarithmic bands; what grows from one instant to
//!    the next (spectral flux) is an attack. The slow part is removed, so that a loud chorus does
//!    not hide a quiet verse.
//! 2. **Tempo**: the autocorrelation of the onsets, with a preference for ordinary tempos (a
//!    piece at 87 is also one at 174: the ear chooses, and the interface has ×2 and ÷2).
//! 3. **Steady grid**: almost all produced music keeps an exact tempo. The best grid (period and
//!    phase) over the whole piece is searched, coarse then fine, and set on the attacks to the
//!    millisecond: it holds through a break without drums, where following the attacks gets lost.
//! 4. **Free tempo**: when no grid fits (a live recording), the beats are followed one by one by
//!    dynamic programming (Ellis, "Beat Tracking by Dynamic Programming", 2007).

use std::f32::consts::TAU;

use rveg_core::Time;

use crate::effects::fft;
use crate::{AudioBuffer, AudioSource};

/// What [`detect`] finds; times in seconds of media.
#[derive(Clone, Debug, PartialEq)]
pub struct Detected {
    pub bpm: f64,
    /// First beat of the analyzed part.
    pub first: f64,
    /// The beats one by one when the tempo moves; empty: a steady grid from `first`.
    pub free: Vec<f64>,
    /// Which beat starts a bar of four (0..4), counted from the first one.
    pub downbeat: usize,
}

/// Onset frames per second.
const RATE: f64 = 100.0;
const BANDS: usize = 36;
/// Bands below ~150 Hz: the kick and the bass.
const LOW_BANDS: usize = 8;
/// Longest part analyzed.
const LONGEST: f64 = 20.0 * 60.0;

/// Reads `n` samples from `start`, all channels averaged.
fn mono(src: &dyn AudioSource, start: i64, n: usize) -> Vec<f32> {
    let channels = src.channels().max(1);
    let mut buf = AudioBuffer::new(channels, n);
    src.read(start, &mut buf);
    let mut out = vec![0.0; n];
    for ch in 0..channels {
        out.iter_mut().zip(buf.channel(ch)).for_each(|(o, x)| *o += x / channels as f32);
    }
    out
}

/// Magnitude in each band, frame by frame (frame `n` is centered on sample `start + n · hop`).
fn spectrogram(src: &dyn AudioSource, start: i64, frames: usize) -> Vec<[f32; BANDS]> {
    let sr = src.sample_rate() as usize;
    let hop = sr as f64 / RATE;
    let size = (sr / 50).next_power_of_two();
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (TAU * i as f32 / size as f32).cos()).collect();
    // Band edges in bins, from 40 Hz to 14 kHz, at least one bin each.
    let mut edges = vec![1usize];
    for b in 1..=BANDS {
        let f = 40.0 * (14_000.0f64 / 40.0).powf(b as f64 / BANDS as f64);
        let bin = (f * size as f64 / sr as f64).round() as usize;
        edges.push(bin.max(edges[b - 1] + 1).min(size / 2));
    }
    let mut out = vec![[0.0f32; BANDS]; frames];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = frames.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (c, part) in out.chunks_mut(chunk).enumerate() {
            let (window, edges) = (&window, &edges);
            scope.spawn(move || {
                let at = |n: usize| start + ((c * chunk + n) as f64 * hop).round() as i64 - size as i64 / 2;
                // A few seconds at a time.
                for (k, group) in part.chunks_mut(256).enumerate() {
                    let first = at(k * 256);
                    let samples = mono(src, first, (at(k * 256 + group.len() - 1) - first) as usize + size);
                    let (mut re, mut im) = (vec![0.0f32; size], vec![0.0f32; size]);
                    for (n, bands) in group.iter_mut().enumerate() {
                        let from = (at(k * 256 + n) - first) as usize;
                        re.iter_mut().zip(&samples[from..from + size]).zip(window).for_each(|((r, x), w)| *r = x * w);
                        im.fill(0.0);
                        fft(&mut re, &mut im, false);
                        for (b, v) in bands.iter_mut().enumerate() {
                            let bins = edges[b]..edges[b + 1].max(edges[b] + 1);
                            let power: f32 = bins.clone().map(|i| re[i] * re[i] + im[i] * im[i]).sum();
                            *v = (power / bins.len() as f32).sqrt();
                        }
                    }
                }
            });
        }
    });
    out
}

/// Attack strength of each frame: overall, and of the low bands. `None`: hardly any attack (a held
/// sound).
fn onsets(spec: &[[f32; BANDS]]) -> Option<(Vec<f32>, Vec<f32>)> {
    let mean = spec.iter().flatten().sum::<f32>() / (spec.len() * BANDS).max(1) as f32;
    let level: Vec<[f32; BANDS]> = spec.iter().map(|s| s.map(|x| (1.0 + 10.0 * x / mean.max(1e-9)).ln())).collect();
    let mut all = vec![0.0; spec.len()];
    let mut low = vec![0.0; spec.len()];
    for n in 2..spec.len() {
        for b in 0..BANDS {
            // Against the neighboring bands two frames earlier: a vibrato is not an attack.
            let before = (b.saturating_sub(1)..=(b + 1).min(BANDS - 1)).map(|i| level[n - 2][i]).fold(0.0, f32::max);
            let up = (level[n][b] - before).max(0.0);
            all[n] += up;
            if b < LOW_BANDS {
                low[n] += up;
            }
        }
    }
    let (all, spread) = flatten(&all);
    (spread > 0.1).then(|| (all, flatten(&low).0))
}

/// Removes the slow part (mean over ±0.5 s), keeps what stands out, at unit spread; and the spread
/// it had.
fn flatten(x: &[f32]) -> (Vec<f32>, f32) {
    let half = (RATE / 2.0) as usize;
    let mut sums = vec![0.0f64; x.len() + 1];
    for (i, v) in x.iter().enumerate() {
        sums[i + 1] = sums[i] + *v as f64;
    }
    let mut out: Vec<f32> = (0..x.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(x.len()));
            (x[i] - ((sums[b] - sums[a]) / (b - a) as f64) as f32).max(0.0)
        })
        .collect();
    let power = (out.iter().map(|v| (v * v) as f64).sum::<f64>() / out.len().max(1) as f64).sqrt() as f32;
    out.iter_mut().for_each(|v| *v /= power.max(1e-9));
    (out, power)
}

/// The beat's period in frames, and how much the onsets repeat at it (their correlation, ≤ 1).
fn tempo(o: &[f32]) -> Option<(f64, f32)> {
    let longest = (RATE * 60.0 / 40.0) as usize;
    if o.len() < longest * 2 {
        return None;
    }
    let mean = o.iter().sum::<f32>() / o.len() as f32;
    let auto = |lag: usize| -> f32 {
        if lag >= o.len() {
            return 0.0;
        }
        o[lag..].iter().zip(o).map(|(a, b)| (a - mean) * (b - mean)).sum::<f32>() / (o.len() - lag) as f32
    };
    let ac: Vec<f32> = (0..=longest * 4 + 4).map(auto).collect();
    // A period that is not a whole number of frames spreads over two lags.
    let near = |lag: usize| ac[lag.saturating_sub(1)..(lag + 2).min(ac.len())].iter().copied().fold(0.0, f32::max);
    let shortest = (RATE * 60.0 / 220.0) as usize;
    let (lag, _) = (shortest..=longest)
        .map(|lag| {
            let octaves = (RATE * 60.0 / lag as f64 / 120.0).log2();
            let usual = (-0.5 * (octaves / 0.8).powi(2)).exp() as f32;
            (lag, usual * (ac[lag] + 0.5 * near(lag * 2) + 0.25 * near(lag * 4)))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    // The top of the peak, between the lags.
    let (l, c, r) = (ac[lag - 1], ac[lag], ac[lag + 1]);
    let bend = l - 2.0 * c + r;
    let top = if bend < 0.0 { (0.5 * (l - r) / bend).clamp(-0.5, 0.5) } else { 0.0 };
    Some((lag as f64 + top as f64, near(lag) / ac[0].max(1e-9)))
}

/// Mean attack on the grid `phase + k · period` (in frames).
fn on_grid(o: &[f32], period: f64, phase: f64) -> f32 {
    let (mut sum, mut n, mut x) = (0.0, 0, phase);
    while x < (o.len() - 1) as f64 {
        let (i, f) = (x as usize, x.fract() as f32);
        sum += o[i] * (1.0 - f) + o[i + 1] * f;
        n += 1;
        x += period;
    }
    sum / n.max(1) as f32
}

/// The best grid with a period within `spread` of `period`, tried finely enough not to drift by
/// more than half a frame over `o`: (period, phase, mean attack on it).
fn best_grid(o: &[f32], period: f64, spread: f64) -> (f64, f64, f32) {
    let step = 0.5 * period / o.len() as f64;
    let n = (spread / step).ceil() as i64;
    let mut best = (period, 0.0, f32::MIN);
    for k in -n..=n {
        let p = period + k as f64 * step;
        let phases = p.ceil() as usize;
        for ph in 0..phases {
            let score = on_grid(o, p, ph as f64);
            if score > best.2 {
                best = (p, ph as f64, score);
            }
        }
    }
    best
}

/// The beats followed one by one (frames): each one weighs its attack and how far its distance to
/// the previous one is from `period`.
fn follow(o: &[f32], period: f64) -> Vec<usize> {
    // Attacks spread a little, so that a beat slightly aside still counts.
    let soft: Vec<f32> = (0..o.len()).map(|i| o[i] + 0.6 * (o[i.saturating_sub(1)] + o[(i + 1).min(o.len() - 1)])).collect();
    let (near, far) = ((period * 0.5).round() as usize, (period * 2.0).round() as usize);
    let cost: Vec<f32> = (0..=far).map(|d| if d == 0 { f32::MAX } else { 60.0 * (d as f64 / period).ln().powi(2) as f32 }).collect();
    let mut score = soft.clone();
    let mut previous: Vec<Option<usize>> = vec![None; o.len()];
    for i in near..o.len() {
        let best = (near..=far.min(i)).map(|d| (i - d, score[i - d] - cost[d])).max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((p, s)) = best.filter(|(_, s)| *s > 0.0) {
            score[i] += s;
            previous[i] = Some(p);
        }
    }
    let tail = o.len().saturating_sub(far);
    let Some(mut at) = (tail..o.len()).max_by(|a, b| score[*a].total_cmp(&score[*b])) else { return Vec::new() };
    let mut beats = vec![at];
    while let Some(p) = previous[at] {
        beats.push(p);
        at = p;
    }
    beats.reverse();
    beats
}

/// How far the attacks start from `beats` (seconds), on average, to the millisecond: the sound
/// around all the beats is laid on top of each other, and its steepest rise looked for.
fn offset(src: &dyn AudioSource, beats: &[f64]) -> f64 {
    const REACH: usize = 45;
    let sr = src.sample_rate() as f64;
    let ms = (sr / 1000.0).round() as usize;
    let mut level = [0.0f32; 2 * REACH];
    for t in beats.iter().step_by(beats.len().div_ceil(300).max(1)) {
        let x = mono(src, (t * sr) as i64 - (REACH * ms) as i64, 2 * REACH * ms);
        // A plain difference favors the attack's highs over the bass that rings on.
        let bins: Vec<f32> = x.chunks(ms).map(|c| c.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f32>()).collect();
        let peak = bins.iter().copied().fold(0.0, f32::max);
        if peak > 1e-6 {
            level.iter_mut().zip(&bins).for_each(|(l, b)| *l += b / peak);
        }
    }
    let rise = |i: usize| level[i..i + 4].iter().sum::<f32>() - level[i - 4..i].iter().sum::<f32>();
    let at = (4..2 * REACH - 4).max_by(|a, b| rise(*a).total_cmp(&rise(*b))).unwrap_or(REACH);
    if rise(at) <= 0.0 { 0.0 } else { (at as f64 - REACH as f64) / 1000.0 }
}

/// Semitones from E1 (41 Hz) of the harmony of a beat.
const NOTES: usize = 56;

/// What sounds just after `t` (seconds), semitone by semitone, at unit total: the bass and the
/// chord, once the attack is over; and the level of the bass. `None`: silence.
fn harmony(src: &dyn AudioSource, t: f64) -> Option<([f32; NOTES], f32)> {
    const SIZE: usize = 8192;
    let sr = src.sample_rate() as f64;
    let mut re = mono(src, ((t + 0.06) * sr) as i64, SIZE);
    re.iter_mut().enumerate().for_each(|(i, x)| *x *= 0.5 - 0.5 * (TAU * i as f32 / SIZE as f32).cos());
    let mut im = vec![0.0; SIZE];
    fft(&mut re, &mut im, false);
    let mut notes = [0.0f32; NOTES];
    for i in 1..SIZE / 2 {
        let note = (12.0 * (i as f64 * sr / SIZE as f64 / 41.2).log2()).round();
        if (0.0..NOTES as f64).contains(&note) {
            let v = &mut notes[note as usize];
            *v = v.max((re[i] * re[i] + im[i] * im[i]).sqrt());
        }
    }
    let total = notes.iter().sum::<f32>();
    // Up to 130 Hz.
    let bass = notes[..20].iter().sum::<f32>();
    (total > 1.0).then(|| (notes.map(|x| x / total), bass))
}

/// Which beat of four starts the bar (`beats`, in seconds): the one with the strongest bass
/// (its attacks, then what rings on), and where the four beats that follow sound the most unlike
/// the four before (chords change with the bar).
fn downbeat(src: &dyn AudioSource, low: &[f32], from: f64, beats: &[f64]) -> usize {
    let mut bass = [0.0f32; 4];
    for (k, t) in beats.iter().enumerate() {
        let f = ((t - from) * RATE).round().max(0.0) as usize;
        if f < low.len() {
            bass[k % 4] += low[f.saturating_sub(2)..(f + 3).min(low.len())].iter().copied().fold(0.0, f32::max);
        }
    }
    // A minute or two is enough to tell.
    let skip = beats.len().saturating_sub(256) / 2 / 4 * 4;
    let sounds: Vec<Option<([f32; NOTES], f32)>> = beats[skip..].iter().take(256).map(|t| harmony(src, *t)).collect();
    let mut held = [0.0f32; 4];
    sounds.iter().enumerate().for_each(|(k, s)| held[k % 4] += s.map_or(0.0, |s| s.1));
    let mut change = [0.0f32; 4];
    for k in 4..sounds.len().saturating_sub(3) {
        // Eight beats that all sound: a silence is not a change of chord.
        let Some(around) = sounds[k - 4..k + 4].iter().map(|s| s.map(|s| s.0)).collect::<Option<Vec<_>>>() else { continue };
        change[k % 4] += (0..NOTES).map(|i| (0..4).map(|j| around[4 + j][i] - around[j][i]).sum::<f32>().abs()).sum::<f32>();
    }
    let share = |i: usize| [bass, held, change].iter().map(|v| v[i] / v.iter().sum::<f32>().max(1e-9)).sum::<f32>();
    (0..4).max_by(|a, b| share(*a).total_cmp(&share(*b))).unwrap_or(0)
}

/// Finds the beat of `src` between `from` and `to` (at most twenty minutes); `None` when nothing
/// repeats enough to be one (a voice, an ambience, less than a few seconds).
pub fn detect(src: &dyn AudioSource, from: Time, to: Time) -> Option<Detected> {
    let sr = src.sample_rate() as f64;
    let from_s = from.seconds().max(0.0);
    let length = (to.seconds() - from_s).min(LONGEST);
    if length < 4.0 {
        return None;
    }
    let start = (from_s * sr).round() as i64;
    let spec = spectrogram(src, start, (length * RATE) as usize);
    if spec.iter().flatten().all(|x| *x < 1e-7) {
        return None;
    }
    let (o, low) = onsets(&spec)?;
    let (period, repeats) = tempo(&o)?;
    // Chance alone correlates by about 1/√n.
    if repeats < 0.08f32.max(3.0 / (o.len() as f32).sqrt()) {
        return None;
    }

    // The grid on the liveliest minute, then over everything.
    let minute = ((60.0 * RATE) as usize).min(o.len());
    let mut sum: f32 = o[..minute].iter().sum();
    let mut best = (0, sum);
    for i in minute..o.len() {
        sum += o[i] - o[i - minute];
        if sum > best.1 {
            best = (i + 1 - minute, sum);
        }
    }
    let (p, _, _) = best_grid(&o[best.0..best.0 + minute], period, period * 0.02);
    let (p, phase, on) = best_grid(&o, p, 2.0 * p / minute as f64);
    let beats = follow(&o, period);
    let followed = beats.iter().map(|b| o[*b]).sum::<f32>() / beats.len().max(1) as f32;
    let seconds = |frame: f64| from_s + frame / RATE;

    // The followed beats choose the attacks they fall on, a grid cannot: it wins as long as it holds
    // half as well (a moving tempo leaves it a fifth).
    if on >= 0.45 * followed {
        let count = (o.len() as f64 / p) as usize;
        let times: Vec<f64> = (0..=count).map(|k| phase + k as f64 * p).filter(|x| *x < o.len() as f64).map(seconds).collect();
        // A tempo this close to a whole number is that number, if it does not move the last beat.
        let mut bpm = 60.0 * RATE / p;
        let drift = |bpm: f64| (60.0 / bpm - p / RATE).abs() * count as f64;
        let mut first = times[0];
        if drift(bpm.round()) < 0.02 {
            // Around the middle, so that neither end is off.
            let middle = times[times.len() / 2];
            bpm = bpm.round();
            first = middle - (times.len() / 2) as f64 * 60.0 / bpm;
        }
        let exact: Vec<f64> = (0..times.len()).map(|k| first + k as f64 * 60.0 / bpm).collect();
        first += offset(src, &exact);
        let mut bar = downbeat(src, &low, from_s, &times);
        // The first beat of the part; one right at its start is not lost to a few milliseconds.
        while first >= from_s + 60.0 / bpm - 0.02 {
            first -= 60.0 / bpm;
            bar = (bar + 1) % 4;
        }
        while first < from_s - 0.02 {
            first += 60.0 / bpm;
            bar = (bar + 3) % 4;
        }
        first = first.max(from_s);
        return Some(Detected { bpm, first, free: Vec::new(), downbeat: bar });
    }
    if beats.len() < 4 {
        return None;
    }
    let times: Vec<f64> = beats.iter().map(|b| seconds(*b as f64)).collect();
    let shift = offset(src, &times);
    let bpm = 60.0 * (times.len() - 1) as f64 / (times[times.len() - 1] - times[0]);
    let free: Vec<f64> = times.iter().map(|t| (t + shift).max(from_s)).collect();
    Some(Detected { bpm, first: free[0], free, downbeat: downbeat(src, &low, from_s, &times) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Clip, demo_song};

    const SR: u32 = 48_000;

    fn clip(x: Vec<f32>) -> Clip {
        let mut data = AudioBuffer::new(1, x.len());
        data.channel_mut(0).copy_from_slice(&x);
        Clip { sample_rate: SR, data }
    }

    /// A drum pattern: `beats` in seconds, a kick on 1 and 3, a snare on 2 and 4, hats on the
    /// eighths; `bass` marks the first beat of each bar (`bar`: which one).
    fn drums(beats: &[f64], bar: usize, length: f64, silent: std::ops::Range<f64>) -> Clip {
        let n = (length * SR as f64) as usize;
        let mut x = vec![0.0f32; n];
        let mut seed = 1u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 8_388_608.0 - 1.0
        };
        let mut hit = |t: f64, kind: u8, amp: f32| {
            if silent.contains(&t) {
                return;
            }
            let start = (t * SR as f64) as usize;
            let long = [0.25, 0.12, 0.03, 0.6][kind as usize];
            let mut last = 0.0;
            for i in 0..(long * SR as f64) as usize {
                let u = i as f32 / SR as f32;
                let s = match kind {
                    0 => (TAU * (50.0 * u + 4.0 * (1.0 - (-u / 0.03).exp()))).sin() * (-u / 0.08).exp(),
                    1 => noise() * (-u / 0.04).exp(),
                    2 => {
                        let w = noise();
                        let h = w - last;
                        last = w;
                        h * (-u / 0.01).exp()
                    }
                    _ => (TAU * 55.0 * u).sin() * (-u / 0.3).exp(),
                };
                if let Some(v) = x.get_mut(start + i) {
                    *v += s * amp;
                }
            }
        };
        for (k, t) in beats.iter().enumerate() {
            let place = (k + 4 - bar) % 4;
            hit(*t, if place % 2 == 0 { 0 } else { 1 }, if place % 2 == 0 { 0.7 } else { 0.4 });
            hit(*t, 2, 0.15);
            if let Some(next) = beats.get(k + 1) {
                hit((t + next) / 2.0, 2, 0.15);
            }
            if place == 0 {
                hit(*t, 3, 0.5);
            }
        }
        clip(x)
    }

    fn whole(src: &dyn AudioSource) -> Option<Detected> {
        detect(src, Time::ZERO, src.duration().unwrap())
    }

    #[test]
    fn a_steady_tempo_is_exact_through_a_break() {
        for (bpm, first, bar) in [(128.0, 0.31, 2), (92.5, 0.05, 0), (140.0, 0.2, 1)] {
            let length = 60.0;
            let beats: Vec<f64> = (0..).map(|k| first + k as f64 * 60.0 / bpm).take_while(|t| *t < length - 0.1).collect();
            // Twelve seconds without a sound in the middle.
            let d = whole(&drums(&beats, bar, length, 25.0..37.0)).expect("a beat");
            assert!(d.free.is_empty(), "{bpm}: a steady grid");
            assert!((d.bpm - bpm).abs() < 0.02, "{bpm}: {}", d.bpm);
            // The grid's first beat may be one before or after: compared modulo the beat.
            let k = ((d.first - first) * bpm / 60.0).round();
            let last = first + (beats.len() - 1) as f64 * 60.0 / bpm;
            let end = d.first + (beats.len() as f64 - 1.0 - k) * 60.0 / d.bpm;
            assert!((d.first - first - k * 60.0 / bpm).abs() < 0.006, "{bpm}: first {} for {first}", d.first);
            assert!((end - last).abs() < 0.01, "{bpm}: the last beat is {} ms off", (end - last) * 1000.0);
            assert_eq!((d.downbeat as i64 + k as i64).rem_euclid(4) as usize, bar, "{bpm}: bar");
        }
    }

    #[test]
    fn a_moving_tempo_is_followed() {
        // From 96 to 116 beats per minute, up and down.
        let mut beats = vec![0.4];
        while beats[beats.len() - 1] < 58.0 {
            let t: f64 = beats[beats.len() - 1];
            beats.push(t + 60.0 / (106.0 + 10.0 * (t * 0.2).sin()));
        }
        let d = whole(&drums(&beats, 0, 60.0, 0.0..0.0)).expect("a beat");
        assert!(!d.free.is_empty());
        let off: Vec<f64> = beats[2..beats.len() - 2].iter().map(|b| d.free.iter().map(|f| (f - b).abs()).fold(f64::MAX, f64::min)).collect();
        let found = off.iter().filter(|o| **o < 0.02).count();
        assert!(found as f64 >= 0.95 * off.len() as f64, "{found} of {} beats", off.len());
        assert!((d.bpm - 106.0).abs() < 4.0, "{}", d.bpm);
    }

    #[test]
    fn the_demo_song_and_a_part_of_it() {
        let song = demo_song(SR, 24.0, 120.0);
        let d = whole(&song).expect("a beat");
        assert_eq!(d.bpm, 120.0);
        assert!(d.first < 0.008, "first {}", d.first);
        assert_eq!(d.downbeat, 0);
        // From 5.2 s: the first beat is at 5.5, the fourth of its bar.
        let d = detect(&song, Time::from_seconds(5.2), Time::from_seconds(20.0)).expect("a beat");
        assert!((d.first - 5.5).abs() < 0.008, "first {}", d.first);
        assert_eq!(d.downbeat, 1);
    }

    #[test]
    fn no_beat_in_noise_a_tone_or_silence() {
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 8_388_608.0 - 1.0
        };
        let n = SR as usize * 20;
        assert_eq!(whole(&clip((0..n).map(|_| noise() * 0.3).collect())), None, "noise");
        assert_eq!(whole(&clip((0..n).map(|i| (TAU * 440.0 * (i % 48_000) as f32 / SR as f32).sin() * 0.5).collect())), None, "tone");
        assert_eq!(whole(&clip(vec![0.0; n])), None, "silence");
        assert_eq!(whole(&clip(vec![0.1; SR as usize])), None, "too short");
    }
}
