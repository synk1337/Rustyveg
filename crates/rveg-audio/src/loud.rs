//! How loud a sound is to the ear, and what brings it to a given loudness without a peak going over.
//!
//! The measure is that of ITU-R BS.1770 (LUFS), with the gates of EBU R 128 and the loudness range of EBU
//! Tech 3342; the peaks are true ones, those that the signal reaches between its samples. A [`Meter`]
//! listens once and keeps, for each millisecond, how strong the sound was and its highest peak
//! ([`Heard`]). That is all it takes to know what any gain would give, its peaks held under a ceiling
//! ([`Heard::fit`]): the [`Leveler`] that plays it holds them the same way ([`Hold`]), millisecond by
//! millisecond.

use std::collections::VecDeque;
use std::f64::consts::PI;

use crate::{AudioBuffer, db_to_gain, gain_to_db};

/// Quieter than this, a passage is a silence and does not count (LUFS).
const SILENCE: f64 = -70.0;
/// The passages this much quieter than the others do not count: for the loudness, for its range (LU).
const GATE: f64 = -10.0;
const RANGE_GATE: f64 = -20.0;
/// Cells in a tenth of a second, the pace of the measures.
const TENTH: usize = 100;
/// The most a sound is turned up (dB): beyond, it is its background noise that would be heard.
pub const MOST_GAIN: f32 = 30.0;

/// Samples in a cell: a millisecond, or as near as whole samples get.
fn cell(sample_rate: u32) -> usize {
    ((sample_rate as usize + 500) / 1000).max(1)
}

/// Mean square to LUFS.
fn lufs(energy: f64) -> f64 {
    if energy <= 1e-15 { f64::NEG_INFINITY } else { 10.0 * energy.log10() - 0.691 }
}

fn energy(lufs: f64) -> f64 {
    10f64.powf((lufs + 0.691) / 10.0)
}

/// How much a channel counts: those behind the listener a little more, the one for the low effects not at all.
fn weight(channel: usize, channels: usize) -> f64 {
    match (channels, channel) {
        (6.., 3) => 0.0,
        (4 | 5, 3..) | (6.., 4..) => 1.41,
        _ => 1.0,
    }
}

/// The filter of the measure: what the head does to a sound, then what the ear hears less of, low down.
struct Ear {
    stages: [[f64; 5]; 2],
    state: Vec<[[f64; 2]; 2]>,
}

impl Ear {
    fn new(sample_rate: u32, channels: usize) -> Ear {
        // The analog filters that the coefficients given for 48 kHz come from.
        let warp = |f: f64| (PI * f.min(f64::from(sample_rate) * 0.49) / f64::from(sample_rate)).tan();
        let shelf = {
            let (k, q) = (warp(1_681.974_450_955_533), 0.707_175_236_955_419_6);
            let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
            let band = high.powf(0.499_666_774_154_541_6);
            let a0 = 1.0 + k / q + k * k;
            [(high + band * k / q + k * k) / a0, 2.0 * (k * k - high) / a0, (high - band * k / q + k * k) / a0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0]
        };
        let low_cut = {
            let (k, q) = (warp(38.135_470_876_024_44), 0.500_327_037_323_877_3);
            let a0 = 1.0 + k / q + k * k;
            [1.0, -2.0, 1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0]
        };
        Ear { stages: [shelf, low_cut], state: vec![[[0.0; 2]; 2]; channels] }
    }

    fn hear(&mut self, channel: usize, x: f32) -> f64 {
        let mut x = f64::from(x);
        for ([b0, b1, b2, a1, a2], z) in self.stages.iter().zip(&mut self.state[channel]) {
            let y = b0 * x + z[0];
            z[0] = b1 * x - a1 * y + z[1];
            z[1] = b2 * x - a2 * y;
            x = y;
        }
        x
    }

    /// What is left of a sound long gone would slow everything down.
    fn settle(&mut self) {
        self.state.iter_mut().flatten().flatten().filter(|z| z.abs() < 1e-18).for_each(|z| *z = 0.0);
    }
}

/// Samples on each side of an instant that say what the signal is worth there.
const SIDE: usize = 12;

/// The height of a signal between its samples.
struct Between {
    /// For each instant between two samples, the share of the samples around.
    shares: Vec<[f32; 2 * SIDE]>,
    /// The last samples of each channel.
    before: Vec<Vec<f32>>,
    line: Vec<f32>,
    sums: Vec<f32>,
}

impl Between {
    fn new(sample_rate: u32, channels: usize) -> Between {
        let parts = match sample_rate {
            ..=88_199 => 4,
            88_200..=176_399 => 2,
            _ => 1,
        };
        let share = |p: usize| {
            let mut all = [0.0f64; 2 * SIDE];
            for (i, h) in all.iter_mut().enumerate() {
                let x = i as f64 - (SIDE as f64 - 1.0) - p as f64 / parts as f64;
                let u = x / SIDE as f64;
                *h = (PI * x).sin() / (PI * x) * bessel(5.0 * (1.0 - u * u).max(0.0).sqrt()) / bessel(5.0);
            }
            let sum: f64 = all.iter().sum();
            all.map(|h| (h / sum) as f32)
        };
        Between { shares: (1..parts).map(share).collect(), before: vec![vec![0.0; 2 * SIDE - 1]; channels], line: Vec::new(), sums: Vec::new() }
    }

    /// For each sample `SIDE` before those of `x`, the highest it gets until the next one, if it is more than
    /// what `peaks` holds.
    fn hear(&mut self, channel: usize, x: &[f32], peaks: &mut [f32]) {
        let before = &mut self.before[channel];
        self.line.clear();
        self.line.extend_from_slice(before);
        self.line.extend_from_slice(x);
        before.copy_from_slice(&self.line[x.len()..]);
        for (p, x) in peaks.iter_mut().zip(&self.line[SIDE - 1..]) {
            *p = p.max(x.abs());
        }
        // A silence has nothing between its samples.
        if self.line.iter().all(|x| x.abs() < 1e-6) {
            return;
        }
        for share in &self.shares {
            self.sums.clear();
            self.sums.resize(x.len(), 0.0);
            for (i, h) in share.iter().enumerate() {
                for (s, x) in self.sums.iter_mut().zip(&self.line[i..]) {
                    *s += h * x;
                }
            }
            for (p, s) in peaks.iter_mut().zip(&self.sums) {
                *p = p.max(s.abs());
            }
        }
    }

    fn reset(&mut self) {
        self.before.iter_mut().for_each(|b| b.fill(0.0));
    }
}

/// The Bessel function I₀, for the window of the filter.
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

/// Listens to a sound, block after block.
pub struct Meter {
    cell: usize,
    ear: Ear,
    between: Between,
    heard: Heard,
    /// The cell on its way: its energy, and how many samples of it there are.
    sum: f64,
    n: usize,
    /// The sample the next peak is that of: they are known late.
    at: i64,
    peaks: Vec<f32>,
    /// The highest of them all.
    top: f32,
    /// The first cells that are no longer kept ([`Live`]).
    gone: usize,
}

impl Meter {
    pub fn new(sample_rate: u32, channels: usize) -> Meter {
        Meter { cell: cell(sample_rate), ear: Ear::new(sample_rate, channels), between: Between::new(sample_rate, channels), heard: Heard::default(), sum: 0.0, n: 0, at: -(SIDE as i64), peaks: Vec::new(), top: 0.0, gone: 0 }
    }

    pub fn push(&mut self, block: &AudioBuffer) {
        let channels = block.channels().min(self.ear.state.len());
        for i in 0..block.frames() {
            for ch in 0..channels {
                let y = self.ear.hear(ch, block.channel(ch)[i]);
                self.sum += y * y * weight(ch, channels);
            }
            self.n += 1;
            if self.n == self.cell {
                self.end_cell();
            }
        }
        self.look(block, channels);
    }

    fn end_cell(&mut self) {
        self.heard.energies.push((self.sum / self.cell as f64) as f32);
        (self.sum, self.n) = (0.0, 0);
        self.ear.settle();
    }

    fn look(&mut self, block: &AudioBuffer, channels: usize) {
        self.peaks.clear();
        self.peaks.resize(block.frames(), 0.0);
        for ch in 0..channels {
            self.between.hear(ch, block.channel(ch), &mut self.peaks);
        }
        for p in &self.peaks {
            if self.at >= 0 {
                let k = (self.at as usize / self.cell).saturating_sub(self.gone);
                self.top = self.top.max(*p);
                if self.heard.peaks.len() <= k {
                    self.heard.peaks.resize(k + 1, 0.0);
                }
                self.heard.peaks[k] = self.heard.peaks[k].max(*p);
            }
            self.at += 1;
        }
    }

    /// What was heard, once the sound is over.
    pub fn finish(mut self) -> Heard {
        let channels = self.ear.state.len();
        self.look(&AudioBuffer::new(channels, SIDE), channels);
        if self.n > 0 {
            self.end_cell();
        }
        let n = self.heard.energies.len();
        self.heard.peaks.resize(n, 0.0);
        self.heard
    }
}

/// How loud a sound is while it plays, from where it started.
pub struct Live {
    meter: Meter,
    /// Each tenth of a second of the last three.
    tenths: VecDeque<f64>,
    /// Each four tenths of a second, one every tenth, since the start.
    stretches: Vec<f64>,
    moment: Moment,
}

/// What a [`Live`] knows at an instant (LUFS; −∞: there was nothing to hear).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Moment {
    /// Right now: over four tenths of a second.
    pub now: f32,
    /// Over the last three seconds.
    pub lately: f32,
    /// Since the start, silences and the much quieter passages left out.
    pub whole: f32,
    /// The highest true peak since the start (dBTP).
    pub peak: f32,
    /// How long it has been listening (seconds).
    pub seconds: f32,
}

impl Live {
    pub fn new(sample_rate: u32, channels: usize) -> Live {
        let nothing = f32::NEG_INFINITY;
        Live { meter: Meter::new(sample_rate, channels), tenths: VecDeque::new(), stretches: Vec::new(), moment: Moment { now: nothing, lately: nothing, whole: nothing, peak: nothing, seconds: 0.0 } }
    }

    /// Whether it is made for a sound of this rate and with as many channels.
    pub fn fits(&self, sample_rate: u32, channels: usize) -> bool {
        (self.meter.cell, self.meter.ear.state.len()) == (cell(sample_rate), channels)
    }

    pub fn push(&mut self, block: &AudioBuffer) -> Moment {
        self.meter.push(block);
        self.moment.peak = if self.meter.top > 0.0 { 20.0 * self.meter.top.log10() } else { f32::NEG_INFINITY };
        // The last cell stays: its highest peak may still be on its way.
        let mut new = false;
        while self.meter.heard.energies.len() > TENTH {
            let heard = &mut self.meter.heard;
            self.tenths.push_back(tenths(&heard.energies[..TENTH])[0]);
            heard.energies.drain(..TENTH);
            heard.peaks.drain(..TENTH.min(heard.peaks.len()));
            self.meter.gone += TENTH;
            if self.tenths.len() > 30 {
                self.tenths.pop_front();
            }
            self.stretches.push(self.last(4));
            new = true;
        }
        if new {
            self.moment.seconds = self.stretches.len() as f32 / 10.0;
            self.moment.now = lufs(self.last(4)) as f32;
            self.moment.lately = lufs(self.last(30)) as f32;
            // The first ones are shorter: they only count while there is nothing else.
            let whole = if self.stretches.len() > 3 { &self.stretches[3..] } else { &self.stretches[self.stretches.len() - 1..] };
            self.moment.whole = gated(whole, GATE).map_or(f64::NEG_INFINITY, |(mean, _)| lufs(mean)) as f32;
        }
        self.moment
    }

    /// The mean square of the last `n` tenths of a second.
    fn last(&self, n: usize) -> f64 {
        let n = n.min(self.tenths.len());
        self.tenths.iter().rev().take(n).sum::<f64>() / n.max(1) as f64
    }
}

/// A sound that was listened to: how strong it was and its highest peak, for each cell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    energies: Vec<f32>,
    peaks: Vec<f32>,
}

/// How loud a sound is.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    /// Of the whole of it (LUFS): −∞, there is nothing to hear.
    pub loudness: f32,
    /// How far its quiet passages are from its loud ones (LU).
    pub range: f32,
    /// Its highest true peak (dBTP).
    pub peak: f32,
    /// The loudest three seconds (LUFS).
    pub loudest: f32,
}

/// What brings a sound to a loudness.
#[derive(Clone, Debug, PartialEq)]
pub struct Fitted {
    /// By how much it is turned up or down (dB).
    pub gain_db: f32,
    /// How loud it is then.
    pub after: Reading,
    /// By how much its peaks are held back at most (dB, 0 or more), and during what share of the time.
    pub held_db: f32,
    pub held_share: f32,
}

impl Heard {
    /// Its cells: one each millisecond.
    pub fn len(&self) -> usize {
        self.energies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.energies.is_empty()
    }

    pub fn reading(&self) -> Reading {
        reading(&tenths(&self.energies), self.peaks.iter().fold(0.0, |m, p| m.max(*p)))
    }

    /// The loudness of the three seconds around each tenth of a second (LUFS), once turned up by `gain_db`,
    /// its peaks held under `ceiling_db`.
    pub fn curve(&self, gain_db: f32, ceiling_db: Option<f32>) -> Vec<f32> {
        let gain = db_to_gain(gain_db);
        let energies = match ceiling_db {
            Some(c) => self.held(gain, db_to_gain(c)).energies,
            None => self.energies.iter().map(|e| e * gain * gain).collect(),
        };
        let all = tenths(&energies);
        let sums = running(&all);
        (0..all.len()).map(|i| lufs(mean(&sums, i.saturating_sub(15), (i + 15).min(all.len()))) as f32).collect()
    }

    /// The gain that brings it to `target` (LUFS) with its peaks under `ceiling` (dBTP). Holding them back
    /// takes a little loudness away, and what falls into the silence once turned down does not count any
    /// more: that is made up for. `None`: there is nothing to hear.
    pub fn fit(&self, target: f32, ceiling: f32) -> Option<Fitted> {
        let before = self.reading();
        if !before.loudness.is_finite() {
            return None;
        }
        let top = db_to_gain(ceiling);
        let with = |gain_db: f32| self.held(db_to_gain(gain_db), top);
        let loudness = |h: &Held| loudness_of(&tenths(&h.energies)) as f32;
        let mut gain = (target - before.loudness).min(MOST_GAIN);
        let mut held = with(gain);
        let mut lacks = target - loudness(&held);
        // What a little more gain gives is less and less: as long as it is worth it.
        for _ in 0..12 {
            if lacks.abs() < 0.02 || (lacks > 0.0 && gain >= MOST_GAIN) {
                break;
            }
            let next = (gain + lacks.clamp(-6.0, 6.0)).min(MOST_GAIN);
            let more = with(next);
            let still = target - loudness(&more);
            if lacks > 0.0 && more.least < 1.0 && lacks - still < 0.15 * (next - gain) {
                break;
            }
            (gain, held, lacks) = (next, more, still);
        }
        let after = reading(&tenths(&held.energies), held.peak);
        Some(Fitted { gain_db: gain, after, held_db: -gain_to_db(held.least), held_share: held.count as f32 / self.energies.len().max(1) as f32 })
    }

    /// What it becomes once multiplied by `gain`, its peaks held under `top`.
    fn held(&self, gain: f32, top: f32) -> Held {
        let need = |k: usize| self.peaks.get(k).map_or(1.0, |p| needed(p * gain, top));
        let mut hold = Hold::new();
        let mut out = Held { energies: Vec::with_capacity(self.energies.len()), peak: 0.0, least: 1.0, count: 0 };
        let mut from = 1.0;
        for k in 0..self.energies.len() + AHEAD + 1 {
            let to = hold.push(need(k));
            // The gain where the cell `k - AHEAD` starts, that is where the one before ends.
            let Some(i) = k.checked_sub(AHEAD + 1) else {
                from = to;
                continue;
            };
            let square = (from * from + from * to + to * to) / 3.0;
            out.energies.push(self.energies[i] * gain * gain * square);
            out.peak = out.peak.max(self.peaks[i] * gain * f32::max(from, to));
            out.least = out.least.min(to);
            out.count += usize::from(to < 0.944);
            from = to;
        }
        out
    }
}

struct Held {
    energies: Vec<f32>,
    peak: f32,
    /// The lowest gain, and the cells turned down by more than half a decibel.
    least: f32,
    count: usize,
}

/// The mean square of each tenth of a second; what is left at the end only counts if it is all there is.
fn tenths(energies: &[f32]) -> Vec<f64> {
    let mean = |c: &[f32]| c.iter().map(|e| f64::from(*e)).sum::<f64>() / c.len() as f64;
    let whole = energies.chunks_exact(TENTH);
    if whole.len() == 0 && !energies.is_empty() {
        return vec![mean(energies)];
    }
    whole.map(mean).collect()
}

/// The sums of what comes before each place.
fn running(all: &[f64]) -> Vec<f64> {
    std::iter::once(0.0).chain(all.iter().scan(0.0, |sum, e| {
        *sum += e;
        Some(*sum)
    })).collect()
}

fn mean(sums: &[f64], from: usize, to: usize) -> f64 {
    ((sums[to] - sums[from]) / (to - from).max(1) as f64).max(0.0)
}

/// The mean square of each stretch of `n` tenths of a second, one every tenth.
fn stretches(all: &[f64], n: usize) -> Vec<f64> {
    let (sums, n) = (running(all), n.min(all.len()));
    if n == 0 { Vec::new() } else { (0..=all.len() - n).map(|i| mean(&sums, i, i + n)).collect() }
}

/// The mean of those that are above the silence and not further than `gate` under the mean of these; with the
/// least that counts.
fn gated(all: &[f64], gate: f64) -> Option<(f64, f64)> {
    let mean_over = |least: f64| {
        let (sum, n) = all.iter().filter(|e| **e >= least).fold((0.0, 0u64), |(s, n), e| (s + e, n + 1));
        (n > 0).then(|| sum / n as f64)
    };
    let silence = energy(SILENCE);
    let least = (mean_over(silence)? * 10f64.powf(gate / 10.0)).max(silence);
    Some((mean_over(least)?, least))
}

fn loudness_of(tenths: &[f64]) -> f64 {
    gated(&stretches(tenths, 4), GATE).map_or(f64::NEG_INFINITY, |(mean, _)| lufs(mean))
}

fn reading(tenths: &[f64], peak: f32) -> Reading {
    let mut short = stretches(tenths, 30);
    let loudest = short.iter().fold(0.0, |m: f64, e| m.max(*e));
    let range = gated(&short, RANGE_GATE).map_or(0.0, |(_, least)| {
        short.retain(|e| *e >= least);
        short.sort_unstable_by(f64::total_cmp);
        let at = |share: f64| lufs(short[((short.len() - 1) as f64 * share).round() as usize]);
        at(0.95) - at(0.10)
    });
    Reading { loudness: loudness_of(tenths) as f32, range: range as f32, peak: if peak > 0.0 { 20.0 * peak.log10() } else { f32::NEG_INFINITY }, loudest: lufs(loudest) as f32 }
}

// ---------------------------------------------------------------------------------------------
// Holding the peaks

/// Cells over which the gain goes down before a peak, and for which it stays down after it.
const AHEAD: usize = 4;
const STAY: usize = 10;

fn needed(peak: f32, top: f32) -> f32 {
    if peak > top { top / peak } else { 1.0 }
}

/// The gain that holds the peaks back, cell after cell: down a few milliseconds before each, back at once
/// after one alone, slowly after a passage that is loud all along, so that it does not pump.
struct Hold {
    /// The needs of the last cells that may still be the lowest.
    window: VecDeque<(u64, f32)>,
    n: u64,
    fast: f32,
    slow: f32,
    last: [f32; AHEAD + 1],
}

impl Hold {
    fn new() -> Hold {
        Hold { window: VecDeque::new(), n: 0, fast: 1.0, slow: 1.0, last: [1.0; AHEAD + 1] }
    }

    /// `need`: the gain the peak of the next cell calls for. Returns the one where the cell `AHEAD` before it
    /// starts: never more than what this one and the one before need.
    fn push(&mut self, need: f32) -> f32 {
        let pace = |ms: f32| 1.0 - (-1.0 / ms).exp();
        while self.window.back().is_some_and(|w| w.1 >= need) {
            self.window.pop_back();
        }
        self.window.push_back((self.n, need));
        while self.window.front().is_some_and(|w| w.0 + (AHEAD + 2 + STAY) as u64 <= self.n) {
            self.window.pop_front();
        }
        let least = self.window.front().map_or(1.0, |w| w.1);
        self.fast = (self.fast + (1.0 - self.fast) * pace(60.0)).min(least);
        // Quicker to come down, it would hold back what follows each word: less loud, for more to hold back.
        self.slow += (least - self.slow) * pace(if least < self.slow { 1000.0 } else { 500.0 });
        if self.slow > 0.99999 {
            self.slow = 1.0;
        }
        self.last[(self.n % (AHEAD as u64 + 1)) as usize] = self.fast.min(self.slow);
        self.n += 1;
        self.last.iter().sum::<f32>() / (AHEAD + 1) as f32
    }
}

/// Turns a sound up or down and holds its peaks, as [`Heard::fit`] says: the last thing it goes through.
pub struct Leveler {
    cell: usize,
    between: Between,
    hold: Hold,
    /// The sound on its way out, already turned up or down.
    lines: Vec<VecDeque<f32>>,
    /// The highest peak of the cell on its way in, and how many of its samples there are.
    peak: f32,
    n: i64,
    /// The gains at the ends of the cells to come out, and where one is in the first.
    gains: VecDeque<f32>,
    out: usize,
    gain: Option<f32>,
    peaks: Vec<f32>,
}

impl Leveler {
    pub fn new(sample_rate: u32, channels: usize) -> Leveler {
        let mut l = Leveler { cell: cell(sample_rate), between: Between::new(sample_rate, channels), hold: Hold::new(), lines: vec![VecDeque::new(); channels], peak: 0.0, n: 0, gains: VecDeque::new(), out: 0, gain: None, peaks: Vec::new() };
        l.reset();
        l
    }

    /// How late it is, in samples.
    pub fn late(&self) -> usize {
        (AHEAD + 2) * self.cell + SIDE
    }

    /// The whole of a sound, in its place.
    pub fn whole(sound: &mut AudioBuffer, sample_rate: u32, gain_db: f32, ceiling_db: f32) {
        const BLOCK: usize = 4096;
        let (frames, channels) = (sound.frames(), sound.channels());
        let mut leveler = Leveler::new(sample_rate, channels);
        let (late, mut block) = (leveler.late(), AudioBuffer::default());
        for at in (0..frames + late).step_by(BLOCK) {
            let n = BLOCK.min(frames + late - at);
            block.resize(channels, n);
            let there = n.min(frames.saturating_sub(at));
            for ch in 0..channels {
                block.channel_mut(ch)[..there].copy_from_slice(&sound.channel(ch)[at.min(frames)..][..there]);
            }
            leveler.level(&mut block, gain_db, ceiling_db);
            let skip = late.saturating_sub(at).min(n);
            for ch in 0..channels {
                sound.channel_mut(ch)[(at + skip).saturating_sub(late)..][..n - skip].copy_from_slice(&block.channel(ch)[skip..]);
            }
        }
    }

    /// Forgets what it heard.
    pub fn reset(&mut self) {
        let late = self.late();
        self.between.reset();
        self.hold = Hold::new();
        for l in &mut self.lines {
            l.clear();
            l.resize(late, 0.0);
        }
        (self.peak, self.n, self.gain) = (0.0, 0, None);
        // The silence before the first sample is `late` long, and ends where the first cell starts: the gains
        // there, but for those the first cells will give.
        let cells = late.div_ceil(self.cell);
        self.gains = std::iter::repeat_n(1.0, cells - AHEAD).collect();
        self.out = cells * self.cell - late;
    }

    /// The next samples, turned up by `gain_db`, their true peaks held under `ceiling_db`.
    pub fn level(&mut self, buf: &mut AudioBuffer, gain_db: f32, ceiling_db: f32) {
        let (frames, channels) = (buf.frames(), buf.channels().min(self.lines.len()));
        let (to, top) = (db_to_gain(gain_db), db_to_gain(ceiling_db));
        // Changed while it plays: it glides over the block.
        let from = self.gain.replace(to).unwrap_or(to);
        self.peaks.clear();
        self.peaks.resize(frames, 0.0);
        for ch in 0..channels {
            let x = buf.channel_mut(ch);
            if from == to {
                x.iter_mut().for_each(|x| *x *= to);
            } else {
                x.iter_mut().enumerate().for_each(|(i, x)| *x *= from + (to - from) * i as f32 / frames as f32);
            }
            self.between.hear(ch, x, &mut self.peaks);
            self.lines[ch].extend(x.iter());
        }
        for i in 0..frames {
            // The peak of a sample is known `SIDE` samples later.
            if self.n >= SIDE as i64 {
                self.peak = self.peak.max(self.peaks[i]);
                if (self.n + 1 - SIDE as i64) % self.cell as i64 == 0 {
                    let gain = self.hold.push(needed(std::mem::take(&mut self.peak), top));
                    self.gains.push_back(gain);
                }
            }
            self.n += 1;
        }
        let mut done = 0;
        while done < frames {
            let (a, b) = (self.gains[0], self.gains[1]);
            let part = (self.cell - self.out).min(frames - done);
            for ch in 0..channels {
                let out = &mut buf.channel_mut(ch)[done..done + part];
                for (k, (y, x)) in out.iter_mut().zip(self.lines[ch].drain(..part)).enumerate() {
                    *y = (x * (a + (b - a) * (self.out + k) as f32 / self.cell as f32)).clamp(-top, top);
                }
            }
            done += part;
            self.out += part;
            if self.out == self.cell {
                self.gains.pop_front();
                self.out = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// Sines of `hz`, one after the other: how long (seconds), how high (dBFS, each channel).
    fn tones(sample_rate: u32, hz: f64, channels: usize, parts: &[(f64, &[f64])]) -> AudioBuffer {
        let counts: Vec<usize> = parts.iter().map(|p| (p.0 * f64::from(sample_rate)).round() as usize).collect();
        let mut out = AudioBuffer::new(channels, counts.iter().sum());
        let mut at = 0;
        for ((_, levels), n) in parts.iter().zip(counts) {
            for i in at..at + n {
                let x = (2.0 * PI * hz * i as f64 / f64::from(sample_rate)).sin();
                for ch in 0..channels {
                    out.channel_mut(ch)[i] = (x * 10f64.powf(levels[ch.min(levels.len() - 1)] / 20.0)) as f32;
                }
            }
            at += n;
        }
        out
    }

    fn hear(sample_rate: u32, x: &AudioBuffer) -> Heard {
        let mut m = Meter::new(sample_rate, x.channels());
        let mut at = 0;
        // In blocks of any size.
        for n in [512, 1, 333, 4_096].into_iter().cycle() {
            let n = n.min(x.frames() - at);
            if n == 0 {
                break;
            }
            m.push(&part(x, at, n));
            at += n;
        }
        m.finish()
    }

    fn part(x: &AudioBuffer, at: usize, n: usize) -> AudioBuffer {
        AudioBuffer::from_channels((0..x.channels()).map(|ch| x.channel(ch)[at..at + n].to_vec()).collect())
    }

    #[test]
    fn while_it_plays_it_says_the_same_as_once_it_is_over() {
        // Loud, quiet, silent, then loud again: 26 s, more than what is kept of each tenth.
        let x = tones(SR, 997.0, 2, &[(6.0, &[-20.0]), (9.0, &[-34.0]), (4.0, &[-120.0]), (7.0, &[-14.0, -17.0])]);
        let mut live = Live::new(SR, 2);
        assert!(live.fits(SR, 2) && !live.fits(44_100, 2) && !live.fits(SR, 1));
        let mut at = 0;
        let mut said = Vec::new();
        while at < x.frames() {
            let n = 512.min(x.frames() - at);
            said.push(live.push(&part(&x, at, n)));
            at += n;
            if said.len() % 500 == 0 {
                let whole = hear(SR, &part(&x, 0, at)).reading();
                let m = said.last().unwrap();
                assert!((m.whole - whole.loudness).abs() < 0.12, "{m:?} for {whole:?}");
                // Cut there, a tone goes a little higher than it does when it goes on.
                assert!((-0.7..0.01).contains(&(m.peak - whole.peak)), "{m:?} for {whole:?}");
            }
        }
        let after = |s: f32| said[(s * SR as f32 / 512.0) as usize];
        // A tone of −20 dBFS in both channels: −20 LUFS.
        assert!((after(3.5).now + 20.0).abs() < 0.1 && (after(3.5).lately + 20.0).abs() < 0.1, "{:?}", after(3.5));
        assert!((after(3.5).seconds - 3.5).abs() < 0.11);
        assert!(after(18.9).now < -70.0 && after(18.9).lately < -70.0 && after(18.9).whole > -22.0, "{:?}", after(18.9));
        // What is kept does not grow with each millisecond.
        assert!(live.meter.heard.energies.len() <= TENTH + 11 && live.meter.heard.peaks.len() <= TENTH + 11 && live.tenths.len() == 30);
    }

    /// `x` through a leveler, in blocks of `size`, in its place.
    fn leveled(x: &AudioBuffer, gain: f32, ceiling: f32, size: usize) -> AudioBuffer {
        let mut l = Leveler::new(SR, x.channels());
        let (late, mut out) = (l.late(), Vec::new());
        let mut long = AudioBuffer::new(x.channels(), x.frames() + late);
        long.write_at(0, x);
        let mut at = 0;
        while at < long.frames() {
            let mut b = part(&long, at, size.min(long.frames() - at));
            at += b.frames();
            l.level(&mut b, gain, ceiling);
            out.push(b);
        }
        AudioBuffer::from_channels((0..x.channels()).map(|ch| out.iter().flat_map(|b| b.channel(ch)).copied().skip(late).collect()).collect())
    }

    #[test]
    fn what_falls_into_the_silence_is_made_up_for() {
        // Two loud seconds, three softer ones and a long murmur: turned down, the murmur is a silence, and the
        // softer ones are too far from what is left to count.
        let parts = [(2.0, -10.0), (3.0, -25.0), (60.0, -65.0)];
        let energies: Vec<f32> = parts.iter().flat_map(|(long, level)| vec![energy(*level) as f32; (long * 1000.0) as usize]).collect();
        let heard = Heard { peaks: energies.iter().map(|e| e.sqrt()).collect(), energies };
        let was = heard.reading().loudness;
        for target in [-36.0, -30.0, -24.0, -20.0, -16.0, -14.0] {
            let f = heard.fit(target, -1.0).unwrap();
            assert!((f.after.loudness - target).abs() < 0.05 && f.held_db.abs() < 0.01, "{target}: {f:?}");
        }
        // The difference is one that is heard.
        let f = heard.fit(-24.0, -1.0).unwrap();
        assert!((f.gain_db - (-24.0 - was)).abs() > 2.0, "{was}: {f:?}");
    }

    /// The minimum requirements of EBU Tech 3341, table 1.
    #[test]
    fn the_test_signals_of_the_ebu_read_what_they_should() {
        let tone = |parts: &[(f64, &[f64])]| hear(SR, &tones(SR, 1000.0, 2, parts)).reading();
        let near = |a: f32, b: f32| (a - b).abs() <= 0.1;
        for level in [-23.0, -33.0] {
            let r = tone(&[(20.0, &[level])]);
            assert!(near(r.loudness, level as f32) && near(r.loudest, level as f32) && near(r.range, 0.0), "{r:?}");
        }
        for (parts, what) in [
            (&[(10.0, &[-36.0][..]), (60.0, &[-23.0]), (10.0, &[-36.0])][..], "3"),
            (&[(10.0, &[-72.0]), (10.0, &[-36.0]), (60.0, &[-23.0]), (10.0, &[-36.0]), (10.0, &[-72.0])], "4"),
            (&[(20.0, &[-26.0]), (20.1, &[-20.0]), (20.0, &[-26.0])], "5"),
        ] {
            let r = tone(parts);
            assert!(near(r.loudness, -23.0), "case {what}: {r:?}");
        }
        // 5.1: left, right, center, low effects (that do not count), behind.
        let r = hear(SR, &tones(SR, 1000.0, 6, &[(20.0, &[-28.0, -28.0, -24.0, -10.0, -30.0, -30.0])])).reading();
        assert!(near(r.loudness, -23.0), "case 6: {r:?}");
        // The loudest three seconds, wherever they start.
        for i in [0, 1, 7, 19] {
            let r = tone(&[(f64::from(i) * 0.15, &[-200.0]), (3.0, &[-23.0]), (1.0, &[-200.0])]);
            assert!(near(r.loudest, -23.0), "case 10, {i}: {r:?}");
        }
        // At other rates, the ear is the same.
        for rate in [44_100, 96_000, 32_000] {
            for (hz, level) in [(1000.0, -23.0), (100.0, -23.0)] {
                let (a, b) = (hear(rate, &tones(rate, hz, 2, &[(5.0, &[level])])).reading(), hear(SR, &tones(SR, hz, 2, &[(5.0, &[level])])).reading());
                assert!((a.loudness - b.loudness).abs() < 0.05, "{rate} Hz, {hz}: {a:?} {b:?}");
            }
        }
    }

    /// EBU Tech 3342, table 1.
    #[test]
    fn the_range_goes_from_the_quiet_passages_to_the_loud_ones() {
        for (levels, range) in [(&[-20.0, -30.0][..], 10.0), (&[-20.0, -15.0], 5.0), (&[-40.0, -20.0], 20.0), (&[-50.0, -35.0, -20.0, -35.0, -50.0], 15.0)] {
            let levels: Vec<[f64; 1]> = levels.iter().map(|l| [*l]).collect();
            let parts: Vec<(f64, &[f64])> = levels.iter().map(|l| (20.0, &l[..])).collect();
            let r = hear(SR, &tones(SR, 1000.0, 2, &parts)).reading();
            assert!((r.range - range).abs() <= 1.0, "{levels:?}: {r:?}");
        }
    }

    #[test]
    fn a_peak_between_two_samples_is_seen() {
        // Cases 15 to 19: a quarter, a sixth, an eighth of the rate, at phases that miss the top.
        for (share, phase, high, peak) in [(4.0, 0.0, 0.5, -6.0), (4.0, 45.0, 0.5, -6.0), (6.0, 60.0, 0.5, -6.0), (8.0, 67.5, 0.5, -6.0), (4.0, 45.0, 1.41, 3.0)] {
            let n = 4800usize;
            let x: Vec<f32> = (0..n)
                .map(|i| {
                    let soft = (i.min(n - 1 - i) as f64 / 480.0).min(1.0);
                    (high * soft * (2.0 * PI * i as f64 / share + f64::to_radians(phase)).sin()) as f32
                })
                .collect();
            let r = hear(SR, &AudioBuffer::from_channels(vec![x.clone(), x])).reading();
            assert!((-0.4..=0.2).contains(&(r.peak - peak)), "1/{share}, {phase}°: {r:?}");
        }
    }

    #[test]
    fn a_silence_is_as_loud_as_nothing_and_is_left_alone() {
        let r = hear(SR, &AudioBuffer::new(2, SR as usize)).reading();
        assert_eq!((r.loudness, r.peak, r.range), (f32::NEG_INFINITY, f32::NEG_INFINITY, 0.0));
        assert_eq!(hear(SR, &AudioBuffer::new(2, SR as usize)).fit(-14.0, -1.0), None);
        assert_eq!(Meter::new(SR, 2).finish().fit(-14.0, -1.0), None);
        // A very short one is heard all the same.
        assert!((hear(SR, &tones(SR, 1000.0, 2, &[(0.05, &[-20.0])])).reading().loudness + 20.0).abs() < 1.5);
    }

    /// Like a game: a rumble, and shots far above it.
    fn game(seconds: usize) -> AudioBuffer {
        let n = seconds * SR as usize;
        let mut noise = 1u32;
        let mut random = move || {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 8) as f32 / 8_388_608.0 - 1.0
        };
        let mut low = [0.0f32; 2];
        let ch: Vec<Vec<f32>> = (0..2)
            .map(|c| {
                (0..n)
                    .map(|i| {
                        let r = random();
                        low[c] += (r - low[c]) * 0.05;
                        let shot = (i % (SR as usize * 3 / 4)) as f32 / SR as f32;
                        let bed = 0.2 * low[c] + 0.03 * (i as f32 * 0.02).sin();
                        bed + if i / SR as usize % 5 < 3 { 0.7 * r * (-shot * 30.0).exp() } else { 0.0 }
                    })
                    .collect()
            })
            .collect();
        AudioBuffer::from_channels(ch)
    }

    #[test]
    fn what_is_turned_up_gets_to_its_loudness_with_no_peak_over() {
        let x = game(20);
        let heard = hear(SR, &x);
        for (target, ceiling) in [(-14.0, -1.0), (-23.0, -1.0), (-24.0, -2.0), (-16.0, -1.0), (-30.0, -1.0)] {
            let f = heard.fit(target, ceiling).unwrap();
            let y = leveled(&x, f.gain_db, ceiling, 512);
            let r = hear(SR, &y).reading();
            // What was foreseen is what comes out.
            assert!((f.after.loudness - target).abs() < 0.05, "{target}: {f:?}");
            assert!((r.loudness - target).abs() < 0.1 && (r.range - f.after.range).abs() < 0.3, "{target}: {f:?} {r:?}");
            assert!(r.peak <= ceiling + 0.1 && (r.peak - f.after.peak).abs() < 0.3, "{target}: {f:?} {r:?}");
            assert_eq!(y.frames(), x.frames());
        }
        // Quiet enough, nothing is held back: it is the very same sound.
        let f = heard.fit(-30.0, -1.0).unwrap();
        assert_eq!((f.held_db, f.held_share), (0.0, 0.0));
        let y = leveled(&x, f.gain_db, -1.0, 480);
        let g = db_to_gain(f.gain_db);
        assert!(x.channel(0).iter().zip(y.channel(0)).all(|(x, y)| (x * g - y).abs() < 1e-6));
        // The curve shows it as it comes out.
        let c = heard.curve(f.gain_db, Some(-1.0));
        assert_eq!(c.len(), 200);
        assert!((c[100] - f.after.loudest).abs() < 6.0);
    }

    /// RUSTYVEG_LOUD="target;in.f32;out.f32" (48 kHz, stereo): what is heard in it, and what becomes of it.
    #[test]
    #[ignore = "to be run by hand on a file"]
    fn loud_of() {
        let asked = std::env::var("RUSTYVEG_LOUD").unwrap();
        let [target, from, to] = asked.split(';').collect::<Vec<_>>()[..] else { panic!("target;in.f32;out.f32") };
        let all: Vec<f32> = std::fs::read(from).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let x = AudioBuffer::from_channels((0..2).map(|ch| all.iter().skip(ch).step_by(2).copied().collect()).collect());
        let start = std::time::Instant::now();
        let mut m = Meter::new(SR, x.channels());
        let blocks: Vec<AudioBuffer> = (0..x.frames()).step_by(512).map(|at| part(&x, at, 512.min(x.frames() - at))).collect();
        blocks.iter().for_each(|b| m.push(b));
        let heard = m.finish();
        let took = [start.elapsed(), { heard.reading(); start.elapsed() }];
        let f = heard.fit(target.parse().unwrap(), -1.0);
        println!("LOUD {:?} {f:?} {} s in {took:?} then {:?}", heard.reading(), x.frames() / SR as usize, start.elapsed());
        if let Some(f) = f {
            let y = leveled(&x, f.gain_db, -1.0, 512);
            println!("THEN {:?}", hear(SR, &y).reading());
            std::fs::write(to, (0..y.frames()).flat_map(|i| [y.channel(0)[i], y.channel(1)[i]]).flat_map(f32::to_le_bytes).collect::<Vec<u8>>()).unwrap();
        }
    }

    #[test]
    fn what_cannot_be_reached_stops_where_more_gain_gives_nothing() {
        // Peaks 40 dB above a bed that is barely there.
        let mut x = AudioBuffer::new(2, 10 * SR as usize);
        for ch in 0..2 {
            for (i, x) in x.channel_mut(ch).iter_mut().enumerate() {
                *x = 0.0005 * (i as f32 * 0.13).sin() + if i % 24_000 < 40 { 0.9 } else { 0.0 };
            }
        }
        let f = hear(SR, &x).fit(-6.0, -1.0).unwrap();
        assert!(f.gain_db <= MOST_GAIN && f.after.loudness < -6.0 && f.after.peak <= -0.99, "{f:?}");
    }

    #[test]
    fn the_size_of_the_blocks_changes_nothing_and_a_new_gain_glides() {
        let x = game(3);
        let whole = leveled(&x, 14.0, -1.0, 144_000);
        let mut same = x.clone();
        Leveler::whole(&mut same, SR, 14.0, -1.0);
        assert!(whole.channel(0).iter().zip(same.channel(0)).all(|(a, b)| (a - b).abs() < 1e-5));
        for size in [512, 37, 48, 1000] {
            let y = leveled(&x, 14.0, -1.0, size);
            assert!(whole.channel(1).iter().zip(y.channel(1)).all(|(a, b)| (a - b).abs() < 1e-5), "blocks of {size}");
        }
        let mut l = Leveler::new(SR, 1);
        let one = || AudioBuffer::from_channels(vec![vec![0.1; 512]]);
        let mut last = 0.1;
        for gain in [0.0, 0.0, 12.0, 12.0, 0.0, 0.0] {
            let mut b = one();
            l.level(&mut b, gain, -1.0);
            for y in b.channel(0).iter().skip(if gain == 0.0 && last == 0.1 { 300 } else { 0 }) {
                assert!((y - last).abs() < 0.002, "{last} then {y}");
                last = *y;
            }
        }
    }
}
