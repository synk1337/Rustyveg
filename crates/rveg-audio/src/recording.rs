//! What a microphone gives, written as it comes, and where it belongs in what was playing meanwhile.
//!
//! - [`Writer`] puts it in a WAV file (24 bits) that can be read at any moment: after a crash, what was said is
//!   there;
//! - [`Gaps`] puts silence where the computer, too busy, lost some of it: what follows stays in its place;
//! - [`Clock`] says when each sample was heard. The sound card that plays and the microphone each count time by
//!   their own quartz, and give their buffers when they please: one of these instants alone would be wrong by
//!   several milliseconds, all of them together are not;
//! - [`Sides`] finds the microphone that is on one side only, or the same on both: its file is then in mono
//!   ([`settle`]).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const BYTES: u64 = 3;
const HEADER: u64 = 44;
/// A WAV file says its size with 32 bits.
const MOST: u64 = u32::MAX as u64 - 4096;

/// A WAV file being written, 24 bits, that is right about its length every second.
pub struct Writer {
    file: BufWriter<File>,
    path: PathBuf,
    rate: u32,
    channels: usize,
    /// Bytes of sound written, and those its header knows of.
    done: u64,
    said: u64,
}

impl Writer {
    /// A new file: one that exists is not replaced.
    pub fn create(path: &Path, rate: u32, channels: usize) -> std::io::Result<Writer> {
        let file = BufWriter::with_capacity(1 << 16, File::create_new(path)?);
        let mut w = Writer { file, path: path.to_owned(), rate, channels: channels.max(1), done: 0, said: 0 };
        w.file.write_all(&header(rate, w.channels, 0))?;
        w.file.flush()?;
        Ok(w)
    }

    pub fn frames(&self) -> u64 {
        self.done / BYTES / self.channels as u64
    }

    pub fn is_full(&self) -> bool {
        self.done + u64::from(self.rate) * BYTES * self.channels as u64 > MOST
    }

    /// Whole frames, one sample of each channel after the other.
    pub fn write(&mut self, samples: &[f32]) -> std::io::Result<()> {
        for v in samples {
            // Not a number: silence.
            let v = (f64::from(*v) * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            self.file.write_all(&v.to_le_bytes()[..3])?;
        }
        self.done += samples.len() as u64 * BYTES;
        if self.done - self.said >= u64::from(self.rate) * BYTES * self.channels as u64 {
            self.say()?;
        }
        Ok(())
    }

    /// Its header is right about what is in it.
    fn say(&mut self) -> std::io::Result<()> {
        self.said = self.done;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header(self.rate, self.channels, self.done))?;
        self.file.seek(SeekFrom::Start(HEADER + self.done))?;
        self.file.flush()
    }

    pub fn finish(mut self) -> std::io::Result<PathBuf> {
        if self.done % 2 == 1 {
            // The parts of such a file have an even size.
            self.file.write_all(&[0])?;
        }
        self.say()?;
        Ok(std::mem::take(&mut self.path))
    }
}

fn header(rate: u32, channels: usize, bytes: u64) -> [u8; HEADER as usize] {
    let (frame, bytes) = ((channels as u64 * BYTES) as u16, bytes as u32);
    let mut h = [0; HEADER as usize];
    let mut at = 0;
    let mut put = |b: &[u8]| {
        h[at..at + b.len()].copy_from_slice(b);
        at += b.len();
    };
    put(b"RIFF");
    put(&(36 + bytes + bytes % 2).to_le_bytes());
    put(b"WAVEfmt ");
    put(&16u32.to_le_bytes());
    put(&1u16.to_le_bytes());
    put(&(channels as u16).to_le_bytes());
    put(&rate.to_le_bytes());
    put(&(rate * u32::from(frame)).to_le_bytes());
    put(&frame.to_le_bytes());
    put(&24u16.to_le_bytes());
    put(b"data");
    put(&bytes.to_le_bytes());
    h
}

fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut all: Vec<f64> = values.filter(|v| v.is_finite()).collect();
    if all.is_empty() {
        return None;
    }
    let middle = all.len() / 2;
    Some(*all.select_nth_unstable_by(middle, f64::total_cmp).1)
}

/// How many buffers are waited for before one is written, to tell a hole from a buffer that is late.
const AHEAD: usize = 8;
const BEHIND: usize = 24;
/// Under this, in seconds, nothing was lost: instants are not that exact.
const LOST: f64 = 0.008;

/// Puts silence where the microphone lost some of what it heard.
pub struct Gaps {
    rate: f64,
    channels: usize,
    /// Frames given back so far.
    count: u64,
    /// How late each of the last buffers was, by the number of samples before it.
    recent: VecDeque<f64>,
    waiting: VecDeque<(f64, Vec<f32>)>,
}

impl Gaps {
    pub fn new(rate: u32, channels: usize) -> Gaps {
        Gaps { rate: f64::from(rate), channels: channels.max(1), count: 0, recent: VecDeque::new(), waiting: VecDeque::new() }
    }

    /// The next buffer, whose first sample was heard at the instant `at` (seconds). `give`: what is to be written,
    /// with the instant of its first sample.
    pub fn push(&mut self, at: f64, samples: Vec<f32>, give: &mut dyn FnMut(f64, &[f32])) {
        self.waiting.push_back((at, samples));
        if self.waiting.len() > AHEAD {
            self.pop(give);
        }
    }

    /// Nothing follows.
    pub fn end(&mut self, give: &mut dyn FnMut(f64, &[f32])) {
        while !self.waiting.is_empty() {
            self.pop(give);
        }
    }

    fn pop(&mut self, give: &mut dyn FnMut(f64, &[f32])) {
        let mut before = self.count as f64;
        let late: Vec<f64> = self
            .waiting
            .iter()
            .map(|(at, s)| {
                let late = at - before / self.rate;
                before += (s.len() / self.channels) as f64;
                late
            })
            .collect();
        let Some((at, samples)) = self.waiting.pop_front() else { return };
        let mut own = late[0];
        if self.recent.len() >= AHEAD && late.len() >= AHEAD / 2 {
            let was = median(self.recent.iter().copied()).unwrap_or(own);
            let gap = median(late.into_iter()).unwrap_or(own) - was;
            // From this one on, all of them are late: not only this one, nor only those after it.
            if gap > LOST && own - was > gap / 2.0 {
                // Not more than a minute, whatever the instants say: a computer that slept.
                let silence = vec![0.0; (gap.min(60.0) * self.rate).round() as usize * self.channels];
                give(at - gap, &silence);
                self.count += (silence.len() / self.channels) as u64;
                self.recent.clear();
                own -= gap;
            }
        }
        self.recent.push_back(own);
        if self.recent.len() > BEHIND {
            self.recent.pop_front();
        }
        give(at, &samples);
        self.count += (samples.len() / self.channels) as u64;
    }
}

/// Beyond this, in seconds, between two instants that follow one another, one of the two clocks stopped.
const STUMBLE: f64 = 0.005;
/// A quartz is wrong by a few seconds a day: what is measured over less than this, in seconds, says nothing of it.
const LONG: f64 = 60.0;
/// No quartz is that wrong: the instants are.
const WRONG: f64 = 1e-3;

/// When each unit of something that is counted took place.
#[derive(Clone, Debug, Default)]
pub struct Clock {
    /// What was counted, and the instant, in seconds.
    points: Vec<(f64, f64)>,
}

/// [`Clock`], once all its instants agree: the instant of 0, and the time that a unit lasts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub start: f64,
    pub pace: f64,
}

impl Line {
    pub fn at(&self, count: f64) -> f64 {
        self.start + count * self.pace
    }

    pub fn count(&self, at: f64) -> f64 {
        (at - self.start) / self.pace
    }
}

impl Clock {
    pub fn note(&mut self, count: f64, at: f64) {
        if count.is_finite() && at.is_finite() && self.points.last().is_none_or(|p| *p != (count, at)) {
            self.points.push((count, at));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// The pieces of it without a stop.
    fn runs(&self, pace: f64) -> impl Iterator<Item = &[(f64, f64)]> {
        let late = move |p: &(f64, f64)| p.1 - p.0 * pace;
        self.points.chunk_by(move |a, b| (late(b) - late(a)).abs() < STUMBLE)
    }

    /// All the instants at once; `pace`: what a unit lasts by what is written on the device, in seconds.
    pub fn line(&self, pace: f64) -> Option<Line> {
        let mut own = pace;
        // How wrong its quartz is, over the longest time it went on without a stop.
        let long = |run: &&[(f64, f64)]| run.last().map_or(0.0, |b| b.1 - run[0].1);
        if let Some(run) = self.runs(pace).max_by(|a, b| long(a).total_cmp(&long(b))).filter(|r| long(r) >= LONG && r.len() >= 50) {
            let fifth = run.len() / 5;
            let ends = [&run[..fifth], &run[run.len() - fifth..]].map(|end| {
                let late = median(end.iter().map(|p| p.1 - p.0 * pace)).unwrap_or_default();
                (end[end.len() / 2].0, late)
            });
            let more = (ends[1].1 - ends[0].1) / (ends[1].0 - ends[0].0);
            if (more / pace).abs() < WRONG {
                own += more;
            }
        }
        let start = median(self.points.iter().map(|p| p.1 - p.0 * own))?;
        Some(Line { start, pace: own })
    }

    /// How long it stopped in all, in seconds, stops too short to be noticed left out.
    pub fn stopped(&self, pace: f64) -> f64 {
        let late = |p: &(f64, f64)| p.1 - p.0 * pace;
        self.points.windows(2).map(|w| late(&w[1]) - late(&w[0])).filter(|d| *d > 0.03).sum()
    }
}

/// What is on each channel of a microphone.
#[derive(Clone, Debug)]
pub struct Sides {
    energy: Vec<f64>,
    /// That of what differs between the first two.
    apart: f64,
}

/// 40 dB lower.
const NOTHING: f64 = 1e-4;

impl Sides {
    pub fn new(channels: usize) -> Sides {
        Sides { energy: vec![0.0; channels.max(1)], apart: 0.0 }
    }

    pub fn hear(&mut self, samples: &[f32]) {
        for frame in samples.chunks_exact(self.energy.len()) {
            for (e, v) in self.energy.iter_mut().zip(frame) {
                *e += f64::from(*v) * f64::from(*v);
            }
            if let [a, b, ..] = frame {
                self.apart += f64::from(a - b) * f64::from(a - b);
            }
        }
    }

    /// The only channel to keep, if the others are empty or say the same. A microphone has a voice on one or two:
    /// beyond, the loudest.
    pub fn only(&self) -> Option<usize> {
        let (loudest, most) = self.energy.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1))?;
        if self.energy.len() < 2 || most <= 0.0 {
            return None;
        }
        let alone = self.energy.iter().enumerate().all(|(i, e)| i == loudest || *e < most * NOTHING);
        (alone || self.energy.len() > 2 || self.apart < most * NOTHING).then_some(loudest)
    }
}

/// The file `path`, written by [`Writer`], keeps only its channel number `only`.
pub fn settle(path: &Path, only: usize) -> std::io::Result<()> {
    let mut from = BufReader::with_capacity(1 << 18, File::open(path)?);
    let mut head = [0; HEADER as usize];
    from.read_exact(&mut head)?;
    let channels = usize::from(u16::from_le_bytes([head[22], head[23]])).max(1);
    let rate = u32::from_le_bytes([head[24], head[25], head[26], head[27]]);
    let size = u32::from_le_bytes([head[40], head[41], head[42], head[43]]);
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".part");
    let beside = path.with_file_name(name);
    let written = (|| {
        let mut to = BufWriter::with_capacity(1 << 18, File::create(&beside)?);
        let frames = u64::from(size) / BYTES / channels as u64;
        to.write_all(&header(rate, 1, frames * BYTES))?;
        let mut frame = vec![0; channels * BYTES as usize];
        let own = only.min(channels - 1) * BYTES as usize;
        for _ in 0..frames {
            from.read_exact(&mut frame)?;
            to.write_all(&frame[own..own + BYTES as usize])?;
        }
        if frames % 2 == 1 {
            to.write_all(&[0])?;
        }
        to.flush()
    })();
    drop(from);
    written.and_then(|()| std::fs::rename(&beside, path)).inspect_err(|_| drop(std::fs::remove_file(&beside)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav::decode_wav;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-recording-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Between −1 and 1, never the same.
    fn dice(seed: u64) -> impl FnMut() -> f64 {
        let mut x = seed | 1;
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0
        }
    }

    #[test]
    fn the_file_can_be_read_while_it_is_written() {
        let dir = folder("written");
        let path = dir.join("voice.wav");
        let mut w = Writer::create(&path, 8000, 2).unwrap();
        assert!(Writer::create(&path, 8000, 2).is_err(), "a recording is not replaced");
        let sound = |i: usize| (i as f32 * 0.01).sin() * 0.7;
        let samples: Vec<f32> = (0..18_002).map(sound).collect();
        samples.chunks(334).for_each(|c| w.write(c).unwrap());
        // As a crash would leave it: the last second is missing at most.
        let there = decode_wav(&std::fs::read(&path).unwrap()).unwrap();
        assert!(there.data.frames() >= 1000 && there.data.frames() <= 9001, "{}", there.data.frames());
        assert_eq!(w.frames(), 9001);
        assert_eq!(w.finish().unwrap(), path);
        let whole = decode_wav(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((whole.sample_rate, whole.data.channels(), whole.data.frames()), (8000, 2, 9001));
        let worst = (0..9001).map(|i| (whole.data.channel(1)[i] - sound(2 * i + 1)).abs()).fold(0.0, f32::max);
        assert!(worst < 2e-7, "{worst}");
        // Too loud, or not a number.
        let mut w = Writer::create(&dir.join("odd.wav"), 8000, 1).unwrap();
        w.write(&[2.0, -2.0, f32::NAN]).unwrap();
        let odd = decode_wav(&std::fs::read(w.finish().unwrap()).unwrap()).unwrap();
        assert!(odd.data.channel(0)[0] > 0.999 && odd.data.channel(0)[1..] == [-1.0, 0.0]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_voice_on_one_side_is_kept_alone() {
        let heard = |f: &dyn Fn(f32) -> Vec<f32>| {
            let mut s = Sides::new(f(0.0).len());
            (0..4000).for_each(|i| s.hear(&f((i as f32 * 0.03).sin() * 0.3)));
            s.only()
        };
        assert_eq!(heard(&|v| vec![v]), None);
        assert_eq!(heard(&|v| vec![v, v]), Some(1), "the same on both");
        assert_eq!(heard(&|v| vec![v, v * 0.002]), Some(0), "the other one is only noise");
        assert_eq!(heard(&|v| vec![0.0, v]), Some(1));
        assert_eq!(heard(&|v| vec![v, v * v]), None, "two microphones");
        assert_eq!(heard(&|v| vec![0.0, v * 0.5, v, 0.0]), Some(2));
        assert_eq!(heard(&|_| vec![0.0, 0.0]), None, "nothing at all");
        let dir = folder("sides");
        let mut w = Writer::create(&dir.join("voice.wav"), 48_000, 2).unwrap();
        (0..501).for_each(|i| w.write(&[0.0, i as f32 / 1000.0]).unwrap());
        let path = w.finish().unwrap();
        settle(&path, 1).unwrap();
        let clip = decode_wav(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((clip.sample_rate, clip.data.channels(), clip.data.frames()), (48_000, 1, 501));
        assert!((clip.data.channel(0)[500] - 0.5).abs() < 1e-6);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing is left beside it");
        assert!(settle(&dir.join("nowhere.wav"), 0).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Buffers of 10 ms at 48 kHz whose samples say which one it is; `lost`: those the computer missed.
    /// Returns, for what is written, how far each buffer is from its place, in seconds, and the silence added.
    fn through(jitter: f64, quartz: f64, lost: &[std::ops::Range<usize>]) -> (Vec<f64>, usize) {
        let mut noise = dice(7);
        let (mut gaps, mut out) = (Gaps::new(48_000, 1), Vec::new());
        let mut give = |_: f64, s: &[f32]| out.extend_from_slice(s);
        let mut sent = 0;
        for k in (0..3000).filter(|k| !lost.iter().any(|l| l.contains(k))) {
            let real = k as f64 * 0.01 * (1.0 + quartz);
            gaps.push(5.0 + real + noise() * jitter, vec![(k + 1) as f32; 480], &mut give);
            sent += 480;
        }
        gaps.end(&mut give);
        assert_eq!(out.iter().filter(|v| **v > 0.0).count(), sent, "all that was heard is there");
        // The first sample of each buffer.
        let firsts = (0..out.len()).filter(|i| out[*i] > 0.0 && (*i == 0 || out[i - 1] != out[*i]));
        (firsts.map(|i| (f64::from(out[i]) - 1.0) * 0.01 - i as f64 / 48_000.0).collect(), out.len() - sent)
    }

    #[test]
    fn what_is_lost_leaves_its_place() {
        // Instants that are late or early, a quartz that is wrong: nothing is added.
        assert_eq!(through(0.0, 0.0, &[]).1, 0);
        assert_eq!(through(0.003, 2e-4, &[]).1, 0);
        // Holes: what follows is in its place.
        for jitter in [0.0, 0.002] {
            let (wrong, silence) = through(jitter, 0.0, &[400..403, 1500..1550]);
            assert!((silence as f64 / 48_000.0 - 0.53).abs() < 0.01, "{silence}");
            let worst = wrong.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));
            assert!(worst.is_some_and(|w| w.1.abs() < 0.006), "{jitter}: {worst:?}");
        }
    }

    #[test]
    fn many_instants_make_an_exact_clock() {
        let mut noise = dice(3);
        for (seconds, quartz) in [(2.0, 0.0), (20.0, 5e-5), (900.0, 8e-5), (900.0, -1.2e-4)] {
            let mut clock = Clock::default();
            let real = |count: f64| 12.5 + count / 48_000.0 * (1.0 + quartz);
            (0..(seconds * 100.0) as i64).for_each(|k| clock.note(k as f64 * 480.0, real(k as f64 * 480.0) + noise() * 0.002));
            let line = clock.line(1.0 / 48_000.0).unwrap();
            for at in [0.0, seconds / 2.0, seconds] {
                let count = at * 48_000.0;
                let wrong = (line.at(count) - real(count)).abs();
                assert!(wrong < 0.0012, "{seconds} s, {quartz}: {wrong} at {at}");
            }
            assert!((line.count(line.at(1234.0)) - 1234.0).abs() < 1e-3);
            assert_eq!(clock.stopped(1.0 / 48_000.0), 0.0);
        }
        // What plays stops for a moment: that is not its quartz.
        let mut clock = Clock::default();
        (0..12_000).for_each(|k| clock.note(k as f64 * 480.0, k as f64 * 0.01 + if k > 200 { 0.12 } else { 0.0 }));
        let line = clock.line(1.0 / 48_000.0).unwrap();
        assert!((line.pace * 48_000.0 - 1.0).abs() < 1e-9 && (line.start - 0.12).abs() < 1e-6, "{line:?}");
        assert!((clock.stopped(1.0 / 48_000.0) - 0.12).abs() < 1e-6);
        assert_eq!(Clock::default().line(1.0), None);
    }
}
