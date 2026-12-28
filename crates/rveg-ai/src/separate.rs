//! A sound of the editor taken apart ([`crate::apart`]), whatever its rate: what comes out of it is at the same rate,
//! sample for sample at the same place, and adds up to it exactly.
//!
//! The networks hear 44 100 samples per second. The parts are brought back from there, but for the last one: it is
//! what is left of the sound once the others are taken from it. Nothing is lost, not even what is too high for them.

use std::path::Path;
use std::sync::Arc;

use rveg_audio::rates::{Flow, Rates};
use rveg_audio::{AudioBuffer, AudioSource};

use crate::apart::{Apart, Kind, RATE, Sample};
use crate::client::{Job, Trouble};

/// Samples read at once to find the loudest.
const BLOCK: usize = 1 << 16;

/// Gets how far it is, and the next samples of each part ([`Kind::tracks`]).
pub type Taker<'a> = dyn FnMut(f32, &[AudioBuffer]) -> Result<(), Trouble> + 'a;

pub struct Separation {
    kind: Kind,
    source: Arc<dyn AudioSource>,
    /// Its first sample, and how many.
    from: i64,
    len: i64,
    apart: Apart,
    there: Rates,
    /// The voice, then the parts that are not what is left.
    back: Vec<Flow>,
    done: i64,
    loudest: f32,
    peaks: Vec<f32>,
}

impl Separation {
    /// `len` samples of `source`, from the sample `from`.
    pub fn new(kind: Kind, source: Arc<dyn AudioSource>, from: i64, len: i64) -> Separation {
        let len = len.max(0);
        let (rate, channels) = (source.sample_rate(), source.channels().clamp(1, 2));
        let total = (len as u64 * u64::from(RATE)).div_ceil(u64::from(rate));
        Separation {
            loudest: loudest(source.as_ref(), from, len),
            apart: Apart::new(kind, total as usize),
            there: Rates::new(rate, RATE),
            back: (1..kind.parts().len()).map(|_| Flow::new(RATE, rate, channels, len)).collect(),
            peaks: vec![0.0; kind.tracks().len()],
            kind,
            source,
            from,
            len,
            done: 0,
        }
    }

    /// How far it is, from 0 to 1.
    pub fn share(&self) -> f32 {
        self.done as f32 / self.len.max(1) as f32
    }

    /// The parts are given this many times quieter: none is louder than 1.
    pub fn gain(&self) -> f32 {
        self.loudest.max(1.0)
    }

    /// The loudest sample of each part, as it is given.
    pub fn peaks(&self) -> &[f32] {
        &self.peaks
    }

    /// Goes to the end, from where it was. `take` gets the next samples of each part ([`Kind::tracks`]).
    pub fn go(&mut self, job: &mut Job, models: &Path, take: &mut Taker<'_>) -> Result<(), Trouble> {
        let Separation { source, there, apart, from, .. } = self;
        let (source, start) = (source.clone(), *from);
        let there = std::mem::replace(there, Rates::new(1, 1));
        let mut apart = std::mem::replace(apart, Apart::new(self.kind, 0));
        let result = apart.go(
            job,
            models,
            &mut |a, b| {
                let heard = there.read(source.as_ref(), start, a as i64, b - a);
                let side = |s: usize| heard.channel(s.min(heard.channels() - 1));
                side(0).iter().zip(side(1)).map(|(l, r)| [*l, *r]).collect()
            },
            &mut |parts| self.give(parts, take),
        );
        (self.there, self.apart) = (there, apart);
        result?;
        // What was still waiting for its neighbors.
        if self.done < self.len {
            let rest: Vec<AudioBuffer> = self.back.iter_mut().map(Flow::end).collect();
            self.add_up(rest, take)?;
        }
        Ok(())
    }

    fn give(&mut self, parts: &[Vec<Sample>], take: &mut Taker<'_>) -> Result<(), Trouble> {
        let channels = self.source.channels().clamp(1, 2);
        let known = self.back.iter_mut().zip(parts).map(|(flow, part)| {
            let sides = if channels == 1 { vec![part.iter().map(|s| (s[0] + s[1]) / 2.0).collect()] } else { (0..2).map(|s| part.iter().map(|v| v[s]).collect()).collect() };
            flow.give(&AudioBuffer::from_channels(sides))
        }).collect();
        self.add_up(known, take)
    }

    /// With the parts that are known, what is left of the sound.
    fn add_up(&mut self, mut known: Vec<AudioBuffer>, take: &mut Taker<'_>) -> Result<(), Trouble> {
        let frames = known[0].frames();
        if frames == 0 {
            return Ok(());
        }
        let (channels, most) = (known[0].channels(), self.gain());
        let mut whole = AudioBuffer::new(self.source.channels().max(1), frames);
        self.source.read(self.from + self.done, &mut whole);
        let mut left = AudioBuffer::new(channels, frames);
        let mut all = left.clone();
        for ch in 0..channels {
            let (left, all) = (left.channel_mut(ch), all.channel_mut(ch));
            for (i, v) in whole.channel(ch).iter().enumerate() {
                let sound = v / most;
                let mut rest = sound;
                for (k, part) in known.iter_mut().enumerate() {
                    let v = &mut part.channel_mut(ch)[i];
                    *v = (*v / most).clamp(-1.0, 1.0);
                    rest -= *v;
                    // All that is not the voice.
                    if k == 0 {
                        all[i] = rest;
                    }
                }
                left[i] = rest;
            }
        }
        if self.kind == Kind::Song {
            known.insert(1, all);
        }
        known.push(left);
        for (peak, part) in self.peaks.iter_mut().zip(&known) {
            *peak = (0..channels).flat_map(|ch| part.channel(ch)).fold(*peak, |m, v| m.max(v.abs()));
        }
        self.done += frames as i64;
        take(self.share(), &known)
    }
}

/// The loudest sample.
fn loudest(source: &dyn AudioSource, from: i64, len: i64) -> f32 {
    let mut most = 0.0f32;
    let mut at = from;
    let mut block = AudioBuffer::new(source.channels().max(1), 0);
    while at < from + len {
        let n = (from + len - at).min(BLOCK as i64);
        block.resize(source.channels().max(1), n as usize);
        source.read(at, &mut block);
        most = (0..block.channels()).flat_map(|ch| block.channel(ch)).fold(most, |m, v| m.max(v.abs()));
        at += n;
    }
    most
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_audio::source::Clip;

    /// What a network would say, without one: a tenth of the sound for the first part, two for the next…
    fn taken(kind: Kind, rate: u32, channels: usize, loud: f32) -> (AudioBuffer, Vec<AudioBuffer>, Separation) {
        let len = rate as usize * 2;
        let mut data = AudioBuffer::new(channels, len);
        for ch in 0..channels {
            data.channel_mut(ch).iter_mut().enumerate().for_each(|(i, v)| *v = (i as f32 * (0.03 + 0.05 * ch as f32)).sin() * loud);
        }
        let source: Arc<dyn AudioSource> = Arc::new(Clip { sample_rate: rate, data: data.clone() });
        let from = 777;
        let mut s = Separation::new(kind, source.clone(), from, len as i64 - from);
        let mut out: Vec<Vec<Vec<f32>>> = vec![vec![Vec::new(); channels]; kind.tracks().len()];
        let mut take = |share: f32, parts: &[AudioBuffer]| {
            assert!((0.0..=1.0).contains(&share) && parts.len() == out.len());
            for (out, part) in out.iter_mut().zip(parts) {
                (0..channels).for_each(|ch| out[ch].extend(part.channel(ch)));
            }
            Ok(())
        };
        let total = s.apart.len();
        for (a, b) in [(0, 10), (10, 30_000), (30_000, 30_000), (30_000, total)] {
            let heard = s.there.read(source.as_ref(), from, a as i64, b - a);
            let part = |k: usize| (0..b - a).map(|i| [0, 1].map(|c| heard.channel(c.min(channels - 1))[i] * (k + 1) as f32 / 10.0)).collect::<Vec<Sample>>();
            let parts: Vec<Vec<Sample>> = (0..kind.parts().len()).map(part).collect();
            s.give(&parts, &mut take).unwrap();
        }
        let rest: Vec<AudioBuffer> = s.back.iter_mut().map(Flow::end).collect();
        s.add_up(rest, &mut take).unwrap();
        let mut sound = AudioBuffer::new(channels, len - from as usize);
        source.read(from, &mut sound);
        (sound, out.into_iter().map(AudioBuffer::from_channels).collect(), s)
    }

    #[test]
    fn the_parts_add_up_to_the_sound() {
        for (kind, rate, channels, loud) in [(Kind::Video, 48_000, 2, 0.8), (Kind::Video, 44_100, 1, 0.5), (Kind::Song, 48_000, 2, 1.9), (Kind::Song, 96_000, 1, 0.3)] {
            let (sound, parts, s) = taken(kind, rate, channels, loud);
            assert_eq!((s.share(), s.gain() > 1.0), (1.0, loud > 1.0));
            // The instruments of a song are the parts after them.
            let alone: Vec<&AudioBuffer> = parts.iter().enumerate().filter(|(k, _)| kind == Kind::Video || *k != 1).map(|p| p.1).collect();
            for ch in 0..channels {
                assert_eq!(alone[0].channel(ch).len(), sound.channel(ch).len());
                for (i, v) in sound.channel(ch).iter().enumerate() {
                    let sum: f32 = alone.iter().map(|p| p.channel(ch)[i]).sum();
                    assert!((sum * s.gain() - v).abs() < 1e-5, "{kind:?} {rate} {ch} {i}");
                    if kind == Kind::Song {
                        assert!((parts[1].channel(ch)[i] + parts[0].channel(ch)[i] - v / s.gain()).abs() < 1e-6);
                    }
                    if (300..sound.channel(ch).len() - 300).contains(&i) {
                        assert!((alone[1].channel(ch)[i] - 0.2 * v / s.gain()).abs() < 2e-3, "{kind:?} {rate} {ch} {i}");
                    }
                }
            }
            assert!(s.peaks().iter().all(|p| *p > 0.0 && *p <= 1.0), "{:?}", s.peaks());
        }
    }
}
