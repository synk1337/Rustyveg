//! What is in a sound, each thing apart: the voice, the music and the sound effects of a video ([`crate::dbs`]), or
//! the voice and the instruments of a song ([`crate::scnet`]). The parts add up to the sound they come from.
//!
//! The networks hear a few seconds at once, as frequencies. The sound is read window by window, each one partly over
//! the last: what they say of an instant goes slowly from one to the next.
//!
//! The one for videos takes the steady shots of a game for drums. What it gives is then listened to ([`Sorter`]) by
//! the network that finds the best moments ([`rveg_audio::ears`]): music where nothing plays goes to the effects.

use std::path::Path;

use rveg_audio::fourier::{Fourier, hann};
use rveg_audio::source::Clip;
use rveg_audio::{AudioBuffer, ears};
use rveg_core::Time;

use crate::client::{Feed, Got, Job, Model, Trouble, Want};
use crate::tensor::Tensor;
use crate::{dbs, scnet};

/// The file of the models, beside the engine, and their names in it.
pub const MODELS: &str = "apart.models";
pub(crate) const SPLIT: &str = "video bands";
pub(crate) const VIDEO: &str = "video";
pub(crate) const SONG: &str = "song";

/// Samples per second it hears.
pub const RATE: u32 = 44_100;

/// An instant of both sides.
pub type Sample = [f32; 2];
/// A frequency: real, imaginary.
type Tone = [f32; 2];

/// What a sound is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Someone speaks, with music and sound effects.
    Video,
    /// Someone sings, with instruments.
    Song,
}

/// What is taken apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Voice,
    Music,
    Effects,
    Drums,
    Bass,
    /// The instruments that are neither drums nor a bass.
    Others,
    /// All of them.
    Instruments,
}

impl Kind {
    /// What it is made of.
    pub fn parts(self) -> &'static [Part] {
        match self {
            Kind::Video => &[Part::Voice, Part::Music, Part::Effects],
            Kind::Song => &[Part::Voice, Part::Drums, Part::Bass, Part::Others],
        }
    }

    /// The parts of a file of them ([`crate::separate`]), in order: a song has its instruments together too.
    pub fn tracks(self) -> &'static [Part] {
        match self {
            Kind::Video => self.parts(),
            Kind::Song => &[Part::Voice, Part::Instruments, Part::Drums, Part::Bass, Part::Others],
        }
    }

    /// Samples heard at once.
    pub fn window(self) -> usize {
        match self {
            Kind::Video => 6 * RATE as usize,
            Kind::Song => 11 * RATE as usize,
        }
    }

    /// Samples from a window to the next.
    fn hop(self) -> usize {
        match self {
            // Nothing is gained by hearing it all twice.
            Kind::Video => self.window() / 4 * 3,
            Kind::Song => self.window() / 2,
        }
    }
}

/// From a sound to its frequencies and back: `size` samples every `hop`, in the middle of each `window`.
struct Way {
    fourier: Fourier,
    window: Vec<f32>,
    hop: usize,
    frames: usize,
    tones: usize,
}

impl Way {
    fn new(kind: Kind) -> Way {
        let (size, frames, window) = match kind {
            Kind::Video => (2048, dbs::FRAMES, hann(2048)),
            // It takes sounds as they are, only lighter.
            Kind::Song => (4096, scnet::FRAMES, vec![1.0 / 64.0; 4096]),
        };
        Way { fourier: Fourier::new(size), window, hop: size / 4, frames, tones: size / 2 + 1 }
    }

    /// The frequencies of both sides, in lines of instants. The sound is mirrored before its start and after its end.
    fn there(&self, sound: &[Sample]) -> [Vec<Tone>; 2] {
        let (size, frames) = (self.window.len(), self.frames);
        // As long as the instants need.
        let long = (frames - 1) * self.hop;
        let at = |i: i64| {
            let i = if i < 0 { -i } else { i } as usize;
            let i = if i >= long.max(sound.len()) { 2 * long.max(sound.len()) - 2 - i } else { i };
            sound.get(i).copied().unwrap_or_default()
        };
        let mut out = [vec![[0.0; 2]; self.tones * frames], vec![[0.0; 2]; self.tones * frames]];
        let mut v = vec![[0.0; 2]; size];
        let mut heard = [vec![[0.0; 2]; self.tones], vec![[0.0; 2]; self.tones]];
        for t in 0..frames {
            let from = (t * self.hop) as i64 - size as i64 / 2;
            for (i, (v, w)) in v.iter_mut().zip(&self.window).enumerate() {
                *v = at(from + i as i64).map(|s| s * w);
            }
            let [left, right] = &mut heard;
            self.fourier.forth(&mut v, left, right);
            for (out, heard) in out.iter_mut().zip(&heard) {
                for (f, tone) in heard.iter().enumerate() {
                    out[f * frames + t] = *tone;
                }
            }
        }
        out
    }

    /// The sound of these frequencies, `len` samples of it.
    fn back(&self, tones: [&[Tone]; 2], len: usize) -> Vec<Sample> {
        let (size, frames) = (self.window.len(), self.frames);
        let half = size / 2;
        let mut out = vec![[0.0; 2]; half + (frames - 1) * self.hop + half];
        let mut power = vec![0.0; out.len()];
        let mut v = vec![[0.0; 2]; size];
        let mut heard = [vec![[0.0; 2]; self.tones], vec![[0.0; 2]; self.tones]];
        for t in 0..frames {
            for (heard, tones) in heard.iter_mut().zip(tones) {
                heard.iter_mut().enumerate().for_each(|(f, h)| *h = tones[f * frames + t]);
            }
            self.fourier.back(&heard[0], &heard[1], &mut v);
            let at = t * self.hop;
            for (((out, power), v), w) in out[at..].iter_mut().zip(&mut power[at..]).zip(&v).zip(&self.window) {
                out[0] += v[0] * w;
                out[1] += v[1] * w;
                *power += w * w;
            }
        }
        out.drain(..half);
        out.truncate(len);
        for (out, power) in out.iter_mut().zip(&power[half..]) {
            let by = 1.0 / power.max(1e-9);
            *out = out.map(|v| v * by);
        }
        out
    }
}

/// Its mean and its deviation.
fn spread<'a>(v: impl Iterator<Item = &'a f32> + Clone, less: usize) -> (f64, f64) {
    let (n, sum) = v.clone().fold((0usize, 0.0f64), |(n, s), v| (n + 1, s + f64::from(*v)));
    let mean = sum / n.max(1) as f64;
    let all = v.fold(0.0f64, |s, v| s + (f64::from(*v) - mean).powi(2));
    (mean, (all / n.saturating_sub(less).max(1) as f64).sqrt())
}

fn refused(why: &str) -> Trouble {
    Trouble::Refused(why.to_owned())
}

/// Whether anything was answered. A sound is never made of nothing: such an answer is that of a card that lost what it
/// was doing, and the work starts again.
fn answered<'a>(mut numbers: impl Iterator<Item = &'a f32>) -> Result<(), Trouble> {
    if numbers.any(|v| *v != 0.0) { Ok(()) } else { Err(Trouble::Fallen("the graphics card answered nothing".into())) }
}

/// The parts of a window of a sound, in the order of [`Kind::parts`].
struct Ear {
    kind: Kind,
    way: Way,
    models: Vec<Model>,
}

impl Ear {
    fn open(job: &mut Job, models: &Path, kind: Kind) -> Result<Ear, Trouble> {
        let names = match kind {
            Kind::Video => &[SPLIT, VIDEO][..],
            Kind::Song => &[SONG][..],
        };
        let models = names.iter().map(|n| job.load_part(models, n)).collect::<Result<_, _>>()?;
        Ok(Ear { kind, way: Way::new(kind), models })
    }

    fn hear(&self, job: &mut Job, sound: &[Sample]) -> Result<Vec<Vec<Sample>>, Trouble> {
        // Nothing is heard in a silence.
        if sound.iter().all(|s| s.iter().all(|v| v.abs() < 1e-7)) {
            return Ok(vec![sound.to_vec(); 1].into_iter().chain(vec![vec![[0.0; 2]; sound.len()]; self.kind.parts().len() - 1]).collect());
        }
        match self.kind {
            Kind::Video => self.video(job, sound),
            Kind::Song => self.song(job, sound),
        }
    }

    fn song(&self, job: &mut Job, sound: &[Sample]) -> Result<Vec<Vec<Sample>>, Trouble> {
        let tones = self.way.there(sound);
        // Both sides, real then imaginary, as loud as what the network learned from.
        let lines = |side: usize, part: usize| tones[side].iter().map(move |t| &t[part]);
        let all = lines(0, 0).chain(lines(0, 1)).chain(lines(1, 0)).chain(lines(1, 1));
        let (mean, wide) = spread(all.clone(), 1);
        let by = 1.0 / (wide + 1e-5);
        let given: Vec<f32> = all.map(|v| ((f64::from(*v) - mean) * by) as f32).collect();
        let given = Tensor::f32(&[1, 4, scnet::TONES, scnet::FRAMES], &given);
        let names: [&str; 4] = ["voice", "drums", "bass", "others"];
        let got = job.run(&self.models[0], &[("sound", Feed::Data(&given))], &names.map(|n| (n, Want::Back)))?;
        let (mean, wide, n) = (mean as f32, wide as f32, scnet::TONES * scnet::FRAMES);
        let got = got.into_iter().map(|got| {
            got.data().map(|t| t.floats()).filter(|v| v.len() == 4 * n && v.iter().all(|v| v.is_finite())).ok_or_else(|| refused("numbers that are none"))
        }).collect::<Result<Vec<_>, _>>()?;
        answered(got.iter().flatten())?;
        Ok(got.into_iter().map(|v| {
            let side = |s: usize| -> Vec<Tone> { v[2 * s * n..][..n].iter().zip(&v[(2 * s + 1) * n..][..n]).map(|(re, im)| [re * wide + mean, im * wide + mean]).collect() };
            let (left, right) = (side(0), side(1));
            self.way.back([&left, &right], sound.len())
        }).collect())
    }

    fn video(&self, job: &mut Job, sound: &[Sample]) -> Result<Vec<Vec<Sample>>, Trouble> {
        let [left, right] = &self.way.there(sound);
        // What is between both sides says as much as each of them, in half the time, unless they have little in common.
        let middle: Vec<Tone> = left.iter().zip(right).map(|(a, b)| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]).collect();
        let power = |t: &[Tone]| t.iter().flatten().map(|v| f64::from(v * v)).sum::<f64>();
        let sides = [power(left), power(right)];
        let parts = if power(&middle) > 0.3 * (sides[0] + sides[1]) {
            self.keep(job, &middle, &[left, right])?
        } else if sides[0].min(sides[1]) < 1e-6 * sides[0].max(sides[1]) {
            self.keep(job, if sides[0] > sides[1] { left } else { right }, &[left, right])?
        } else {
            let mut parts = self.keep(job, left, &[left])?;
            parts.extend(self.keep(job, right, &[right])?);
            parts
        };
        // The network gives the music, the effects and the voice.
        Ok([2, 0, 1].iter().map(|k| self.way.back([&parts[0][*k], &parts[1][*k]], sound.len())).collect())
    }

    /// Hears `tones`, and takes `each` of these apart as it says: the frequencies of its parts ([`dbs::PARTS`]).
    fn keep(&self, job: &mut Job, tones: &[Tone], each: &[&[Tone]]) -> Result<Vec<Vec<Vec<Tone>>>, Trouble> {
        let (count, frames) = (dbs::TONES, dbs::FRAMES);
        let flat = |t: &[Tone]| -> Vec<f32> { (0..2).flat_map(|p| t.iter().map(move |t| t[p])).collect() };
        // Each region as loud as the others.
        let mut level = vec![[0.0; 2]; tones.len()];
        for r in 0..4 {
            let region = dbs::REGIONS[r] * frames..dbs::REGIONS[r + 1] * frames;
            let (mean, wide) = spread(tones[region.clone()].iter().flatten(), 0);
            let by = 1.0 / (wide * wide + 1e-8).sqrt();
            for (l, t) in level[region.clone()].iter_mut().zip(&tones[region]) {
                *l = t.map(|v| ((f64::from(v) - mean) * by) as f32);
            }
        }
        let shape = [1, 2, count, frames];
        let hints = Hints::of(tones, &level);
        let sound = Tensor::f32(&shape, &flat(tones));
        let along = |v: &[f32]| Tensor::f32(&[count], v);
        let (apart, turns, peak, change) = (along(&hints.apart), along(&hints.turns), along(&hints.peak), along(&hints.change));
        let (strength, mean) = (Tensor::f32(&[count, 3], hints.strength.as_flattened()), Tensor::f32(&[count, 2], hints.mean.as_flattened()));
        let given = [("sound", &sound), ("apart", &apart), ("turns", &turns), ("peak", &peak), ("strength", &strength), ("change", &change), ("mean", &mean)];
        let got = job.run(&self.models[0], &given.map(|(n, t)| (n, Feed::Data(t))), &["chance", "first", "next"].map(|n| (n, Want::Back)))?;
        let mut got = got.into_iter().map(|g| g.data().map(|t| t.floats()).filter(|v| v.len() == count && v.iter().all(|v| v.is_finite())));
        let mut next = || got.next().flatten().ok_or_else(|| refused("numbers that are none"));
        let (chance, first, others) = (next()?, next()?, next()?);

        let sound = Tensor::f32(&shape, &flat(&level));
        let mut tables = Vec::new();
        for r in 0..4 {
            let region = dbs::REGIONS[r]..dbs::REGIONS[r + 1];
            let bands = Bands::of(&chance[region.clone()], &first[region.clone()], &others[region.clone()]);
            tables.push((format!("into {r}"), Tensor::f32(&[dbs::EACH, region.len()], &bands.into)));
            tables.push((format!("out {r}"), Tensor::f32(&[region.len(), dbs::EACH], &bands.out)));
        }
        let mut given = vec![("sound", Feed::Data(&sound))];
        given.extend(tables.iter().map(|(n, t)| (n.as_str(), Feed::Data(t))));
        let got = job.run(&self.models[1], &given, &[("keeps", Want::Back)])?.pop().and_then(Got::data);
        let n = count * frames;
        let keeps = got.map(|t| t.floats()).filter(|v| v.len() == 6 * n && v.iter().all(|v| v.is_finite())).ok_or_else(|| refused("numbers that are none"))?;
        answered(keeps.iter())?;
        // All parts together are the sound.
        let part = |k: usize, tones: &[Tone]| -> Vec<Tone> {
            tones.iter().enumerate().map(|(i, [re, im])| {
                let sum = |p: usize| (0..3).map(|k| keeps[(2 * k + p) * n + i]).sum::<f32>();
                let (a, b) = (keeps[2 * k * n + i] - (sum(0) - 1.0) / 3.0, keeps[(2 * k + 1) * n + i] - sum(1) / 3.0);
                [re * a - im * b, re * b + im * a]
            }).collect()
        };
        Ok(each.iter().map(|tones| (0..3).map(|k| part(k, tones)).collect()).collect())
    }
}

/// What is measured of each frequency, for the network to say where to cut.
struct Hints {
    /// How it lives apart from the one before it, and how its turns differ from its own.
    apart: Vec<f32>,
    turns: Vec<f32>,
    /// How far it stands out.
    peak: Vec<f32>,
    /// How strong it is, at most, and how much that moves.
    strength: Vec<[f32; 3]>,
    /// How that differs from the one before it.
    change: Vec<f32>,
    /// The mean of what the network is given of it.
    mean: Vec<[f32; 2]>,
}

impl Hints {
    fn of(tones: &[Tone], level: &[Tone]) -> Hints {
        let (count, frames) = (dbs::TONES, dbs::FRAMES);
        let mut h = Hints { apart: vec![1.0; count], turns: vec![1.0; count], peak: vec![0.0; count], strength: vec![[0.0; 3]; count], change: vec![0.0; count], mean: vec![[0.0; 2]; count] };
        let mut before: Option<(Vec<f32>, Vec<f32>)> = None;
        let mut means = vec![0.0; count];
        for f in 0..count {
            let row = &tones[f * frames..][..frames];
            let strong: Vec<f32> = row.iter().map(|[re, im]| (re * re + im * im).sqrt()).collect();
            let angle: Vec<f32> = row.iter().map(|[re, im]| im.atan2(*re)).collect();
            let (mean, wide) = spread(strong.iter(), 0);
            let most = strong.iter().fold(0.0f32, |m, v| m.max(*v));
            let least = mean.max(1e-6);
            h.strength[f] = [mean.ln_1p() as f32, (f64::from(most) / least).ln_1p() as f32, (wide / least).ln_1p() as f32];
            means[f] = mean as f32 + 1e-6;
            let given = &level[f * frames..][..frames];
            h.mean[f] = [0, 1].map(|p| (given.iter().map(|v| f64::from(v[p])).sum::<f64>() / frames as f64) as f32);
            // Its life, of length 1.
            let long = (wide * wide * frames as f64).sqrt().max(1e-12);
            let life: Vec<f32> = strong.iter().map(|v| ((f64::from(*v) - mean) / long) as f32).collect();
            if let Some((old, turned)) = before.replace((life, angle)).filter(|_| !dbs::REGIONS.contains(&f)) {
                let (life, angle) = before.as_ref().map_or((&old, &turned), |b| (&b.0, &b.1));
                h.apart[f] = 1.0 - life.iter().zip(&old).map(|(a, b)| a * b).sum::<f32>();
                let turns: Vec<f32> = angle.iter().zip(&turned).map(|(a, b)| {
                    let (s, c) = (a - b).sin_cos();
                    s.atan2(c)
                }).collect();
                h.turns[f] = spread(turns.iter(), 1).1 as f32;
                let more: f32 = (0..3).map(|k| (h.strength[f][k] - h.strength[f - 1][k]).abs()).sum::<f32>() / 3.0;
                h.change[f] = if f < dbs::REGIONS[2] { 1.0 / (1.0 + (-more).exp()) } else { 0.0 };
            }
        }
        for r in 0..4 {
            let (from, to) = (dbs::REGIONS[r], dbs::REGIONS[r + 1]);
            for f in from..to {
                h.peak[f] = (2.0 * means[f] - means[f.max(from + 1) - 1] - means[(f + 1).min(to - 1)]).max(0.0);
            }
        }
        h
    }
}

/// The bands of a region.
struct Bands {
    /// For each band, how much of each frequency is in it.
    into: Vec<f32>,
    /// For each frequency, how much of each band it takes.
    out: Vec<f32>,
}

impl Bands {
    fn of(chance: &[f32], first: &[f32], next: &[f32]) -> Bands {
        let (count, each) = (chance.len(), dbs::EACH);
        // The likeliest places, and the first one.
        let mut order: Vec<usize> = (1..count).collect();
        order.sort_by(|a, b| chance[*b].total_cmp(&chance[*a]));
        let mut starts = vec![false; count];
        starts[0] = true;
        order[..each - 1].iter().for_each(|f| starts[*f] = true);
        let mut from: Vec<usize> = (0..count).filter(|f| starts[*f]).collect();
        from.push(count);
        let (mut into, mut out) = (vec![0.0; each * count], vec![0.0; count * each]);
        // A band is as sure as its start and what is in it; the less it is, the more it takes after the one before.
        let mut after = vec![0.0; each];
        for (b, w) in from.windows(2).enumerate() {
            let inside = w[0]..w[1];
            let of = |f: usize| if f == w[0] { first[f] } else { next[f] };
            let most = inside.clone().map(of).fold(f32::MIN, f32::max);
            let sum: f32 = inside.clone().map(|f| (of(f) - most).exp()).sum();
            inside.clone().for_each(|f| into[b * count + f] = (of(f) - most).exp() / sum);
            let sure = inside.clone().map(|f| if f == w[0] { chance[f] } else { 1.0 - chance[f] }).sum::<f32>() / inside.len() as f32;
            let sure = if b == 0 { 1.0 } else { (chance[w[0]] + sure) / 2.0 };
            after.iter_mut().for_each(|v| *v *= 1.0 - sure);
            after[b] = sure;
            inside.for_each(|f| out[f * each..][..each].copy_from_slice(&after));
        }
        Bands { into, out }
    }
}

/// Samples between two looks at what is heard.
const LOOK: usize = (ears::EVERY * RATE as f64) as usize;
/// Samples a look needs after its start.
const SEEN: usize = LOOK * 2 + LOOK / 4;
/// Looks around one where music that plays is still music, and voices still voices.
const PLAYS: usize = 5;
const SPEAKS: usize = 1;

/// Puts back where it belongs what the network of the videos put elsewhere.
#[derive(Default)]
struct Sorter {
    /// The voice, the music and the effects not given yet, from the look `first`.
    held: Vec<Vec<Sample>>,
    first: usize,
    /// For each look: how likely there is music in the music, and a voice in the effects.
    heard: Vec<[f32; 2]>,
}

/// From 0 below `a` to 1 above `b`.
fn between(x: f32, a: f32, b: f32) -> f32 {
    ((x - a) / (b - a)).clamp(0.0, 1.0)
}

impl Sorter {
    /// Takes the next samples; gives those that are sorted. `end`: there are no more.
    fn sort(&mut self, parts: &[Vec<Sample>], end: bool) -> Vec<Vec<Sample>> {
        self.held.resize(3, Vec::new());
        self.held.iter_mut().zip(parts).for_each(|(h, p)| h.extend(p));
        let len = self.held[0].len();
        // The looks there are samples for.
        let known = self.heard.len() - self.first;
        let looks = if end { len.div_ceil(LOOK) } else { (len + LOOK).saturating_sub(SEEN) / LOOK };
        if looks > known {
            let [music, effects] = [1, 2].map(|k| self.listen(k, known, looks));
            self.heard.extend(music.iter().zip(&effects).map(|(m, e)| [m.music, if e.shots.max(e.blast) > 0.1 { 0.0 } else { e.speech }]));
        }
        let all = self.heard.len();
        let ready = if end { len } else { all.saturating_sub(self.first + PLAYS + 1) * LOOK };
        let near = |j: usize, by: usize| self.heard[j.saturating_sub(by)..(j + by + 1).min(all)].iter();
        // How much of the music is effects, and of the effects voice, in the middle of a look.
        let moved: Vec<[f32; 2]> = (self.first..all).map(|j| {
            let music = near(j, PLAYS).map(|h| h[0]).fold(0.0, f32::max);
            let voice = near(j, SPEAKS).map(|h| h[1]).fold(1.0, f32::min);
            [1.0 - between(music, 0.1, 0.25), between(voice, 0.35, 0.6)]
        }).collect();
        // The one before the first look held.
        let last = |j: usize| moved.get(j).or(moved.last()).copied().unwrap_or_default();
        let mut out: Vec<Vec<Sample>> = self.held.iter_mut().map(|h| {
            let rest = h.split_off(ready);
            std::mem::replace(h, rest)
        }).collect();
        let [voice, music, effects] = &mut out[..] else { return out };
        for (i, ((v, m), e)) in voice.iter_mut().zip(music).zip(effects).enumerate() {
            let (j, k) = (i / LOOK, (i % LOOK) as f32 / LOOK as f32);
            let (a, b) = (last(j), last(j + 1));
            let [to_effects, to_voice] = [0, 1].map(|n| a[n] * (1.0 - k) + b[n] * k);
            for s in 0..2 {
                let spoken = e[s] * to_voice;
                let noise = m[s] * to_effects;
                v[s] += spoken;
                m[s] -= noise;
                e[s] += noise - spoken;
            }
        }
        self.first += ready / LOOK;
        out
    }

    fn listen(&self, part: usize, from: usize, to: usize) -> Vec<ears::Heard> {
        let v = &self.held[part][(from * LOOK).min(self.held[part].len())..];
        let data = AudioBuffer::from_channels((0..2).map(|s| v.iter().map(|v| v[s]).collect()).collect());
        let clip = Clip { sample_rate: RATE, data };
        ears::listen(&clip, Time::ZERO, Time::from_seconds((to - from) as f64 * ears::EVERY), &|_| true).unwrap_or_default()
    }
}

/// Gets the next samples of each part ([`Kind::parts`]).
pub type Taker<'a> = dyn FnMut(&[Vec<Sample>]) -> Result<(), Trouble> + 'a;

/// A sound being taken apart. It goes on from where it was if the engine has to start again.
pub struct Apart {
    kind: Kind,
    len: usize,
    /// Samples already heard.
    done: usize,
    sorter: Sorter,
    /// What the last window says of those that come next, and how much it counts there.
    said: Vec<Vec<Sample>>,
}

impl Apart {
    pub fn new(kind: Kind, len: usize) -> Apart {
        Apart { kind, len, done: 0, sorter: Sorter::default(), said: Vec::new() }
    }

    /// How many samples it takes apart.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_done(&self) -> bool {
        self.done >= self.len
    }

    /// Goes to the end: `read` gives the samples from one to another, `take` gets those of each part
    /// ([`Kind::parts`]), as they are ready, one stretch after the other. It stops when `take` says so.
    pub fn go(&mut self, job: &mut Job, models: &Path, read: &mut dyn FnMut(usize, usize) -> Vec<Sample>, take: &mut Taker<'_>) -> Result<(), Trouble> {
        if self.is_done() {
            return Ok(());
        }
        let ear = Ear::open(job, models, self.kind)?;
        let (window, hop) = (self.kind.window(), self.kind.hop());
        while !self.is_done() {
            let end = (self.done + window).min(self.len);
            let mut sound = read(self.done, end);
            sound.resize(window, [0.0; 2]);
            let mut parts = ear.hear(job, &sound)?;
            // From what the last window said to what this one says.
            for (part, said) in parts.iter_mut().zip(&self.said) {
                for (i, (new, old)) in part.iter_mut().zip(said).enumerate() {
                    let k = (i as f32 + 0.5) / said.len() as f32;
                    *new = [0, 1].map(|s| old[s] * (1.0 - k) + new[s] * k);
                }
            }
            let ready = if end == self.len { end - self.done } else { hop };
            let rest: Vec<Vec<Sample>> = parts.iter_mut().map(|p| p.split_off(ready)).collect();
            self.done += ready;
            self.said = rest;
            if self.kind == Kind::Video {
                parts = self.sorter.sort(&parts, self.is_done());
            }
            take(&parts)?;
        }
        Ok(())
    }
}

/// The file of the models, from the weights their authors publish (`model.safetensors` of DBS-TIGER-DnR, and
/// `checkpoint.th` of SCNet).
pub fn pack_apart(video: &[u8], song: &[u8]) -> Result<Vec<u8>, String> {
    use crate::weights::Weights;
    let (video, song) = (Weights::safe(video)?, Weights::torch(song)?);
    crate::packed::pack([(SPLIT, dbs::split(&video, dbs::FRAMES)?), (VIDEO, dbs::graph(&video, dbs::FRAMES)?), (SONG, scnet::graph(&song)?)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize) -> Vec<Sample> {
        let mut n = 1u32;
        let mut next = || {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (n >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        (0..len).map(|_| [next(), next()]).collect()
    }

    #[test]
    fn a_sound_goes_to_its_frequencies_and_back() {
        for kind in [Kind::Video, Kind::Song] {
            let (way, sound) = (Way::new(kind), noise(kind.window()));
            let [left, right] = way.there(&sound);
            let back = way.back([&left, &right], sound.len());
            assert_eq!(back.len(), sound.len());
            let worst = back.iter().flatten().zip(sound.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-5, "{kind:?}: {worst}");
        }
    }

    #[test]
    fn shots_taken_for_music_go_to_the_effects() {
        let len = 20 * RATE as usize;
        let shots: Vec<Sample> = noise(len).iter().enumerate().map(|(i, s)| {
            // Bursts of three shots.
            let t = i as f32 / RATE as f32 % 1.7;
            let since = if t < 0.3 { t % 0.1 } else { t - 0.2 };
            s.map(|v| v * 1.8 * (-since * 25.0).exp())
        }).collect();
        // Chords, one after the other, each note with its overtones.
        let song: Vec<Sample> = (0..len).map(|i| {
            let t = i as f32 / RATE as f32;
            let (beat, since) = ((t * 2.0) as usize, (t * 2.0).fract() / 2.0);
            let root = [220.0, 174.61, 130.81, 196.0][beat / 4 % 4];
            let v: f32 = [1.0, 1.26, 1.498, 2.0].iter().flat_map(|k| (1..6).map(move |n| (k * root * n as f32 * t * std::f32::consts::TAU).sin() / (n * n) as f32)).sum();
            [v * 0.08 * (-since * 3.0).exp(); 2]
        }).collect();
        let none = vec![[0.0; 2]; len];
        let power = |v: &[Sample]| v.iter().flatten().map(|v| f64::from(v * v)).sum::<f64>();
        for (music, stays) in [(&shots, false), (&song, true)] {
            let mut sorter = Sorter::default();
            let mut out = vec![Vec::new(); 3];
            // Whatever the size of what comes.
            let mut at = 0;
            for piece in [4, 3, 6, 1, 20] {
                let to = (at + piece * RATE as usize + 123).min(len);
                let cut = |v: &[Sample]| v[at..to].to_vec();
                let parts = sorter.sort(&[cut(&none), cut(music), cut(&none)], to == len);
                out.iter_mut().zip(parts).for_each(|(all, more): (&mut Vec<Sample>, _)| all.extend(more));
                at = to;
            }
            assert!(out.iter().all(|p| p.len() == len));
            let [voice, kept, effects] = [0, 1, 2].map(|k| power(&out[k]) / power(music));
            assert!(voice < 0.02 && if stays { kept > 0.95 } else { effects > 0.95 }, "{stays}: {voice} {kept} {effects}");
            // Nothing is lost on the way.
            let worst = (0..len).map(|i| (out[0][i][0] + out[1][i][0] + out[2][i][0] - music[i][0]).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-6);
        }
    }

    #[test]
    fn an_answer_of_zeros_is_none() {
        assert!(matches!(answered([0.0, -0.0].iter()), Err(Trouble::Fallen(_))));
        assert!(answered([0.0, 1e-9].iter()).is_ok());
    }

    #[test]
    fn bands_share_their_frequencies() {
        let chance: Vec<f32> = (0..100).map(|f| if f % 3 == 0 { 0.9 - f as f32 / 1000.0 } else { 0.1 }).collect();
        let bands = Bands::of(&chance, &vec![0.3; 100], &vec![0.1; 100]);
        for (b, line) in bands.into.chunks_exact(100).enumerate() {
            assert!((line.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            assert!(line[3 * b] > 0.0 && (b == 0 || line[3 * b - 1] == 0.0), "band {b} starts at {}", 3 * b);
        }
        for (f, line) in bands.out.chunks_exact(dbs::EACH).enumerate() {
            assert!((line.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            let own = (f / 3).min(dbs::EACH - 1);
            assert!(line[own] > 0.5 && line[own + 1..].iter().all(|v| *v == 0.0), "{f}: {line:?}");
        }
    }
}
