//! From a rate to another, for a tool that only hears one: a sound read there wherever it is ([`Rates`]), then what
//! the tool made of it, which comes piece by piece, brought back ([`Flow`]).

use crate::ears::Sinc;
use crate::{AudioBuffer, AudioSource};

/// Turns of the sinc on each side: true up to 0.95 of the lowest of the two rates.
const TURNS: f64 = 32.0;

/// Reads sounds at another rate than theirs.
pub struct Rates {
    way: Sinc,
}

impl Rates {
    pub fn new(from: u32, to: u32) -> Rates {
        Rates { way: Sinc::new(from, to, TURNS) }
    }

    /// `len` samples from the number `at` at the new rate, number 0 being the sample `start` of `source`.
    pub fn read(&self, source: &dyn AudioSource, start: i64, at: i64, len: usize) -> AudioBuffer {
        let channels = source.channels().max(1);
        let Sinc { up, down, half, .. } = self.way;
        let mut out = AudioBuffer::new(channels, len);
        if (up, down) == (1, 1) {
            source.read(start + at, &mut out);
            return out;
        }
        let place = |n: i64| ((at + n) * down).div_euclid(up);
        let first = place(0) + 1 - half;
        let mut own = AudioBuffer::new(channels, (place(len as i64) + half + 1 - first) as usize);
        source.read(start + first, &mut own);
        for ch in 0..channels {
            for (n, v) in out.channel_mut(ch).iter_mut().enumerate() {
                *v = self.way.at((at + n as i64) * down, own.channel(ch), first);
            }
        }
        out
    }
}

/// A sound that comes piece by piece, given back at another rate.
pub struct Flow {
    way: Sinc,
    /// What may still be needed of each channel, from the sample `first`.
    held: Vec<Vec<f32>>,
    first: i64,
    /// Samples given back, and how many it will give in all.
    done: i64,
    len: i64,
}

impl Flow {
    pub fn new(from: u32, to: u32, channels: usize, len: i64) -> Flow {
        let way = Sinc::new(from, to, TURNS);
        // Nothing is heard before its start.
        let held = vec![vec![0.0; way.half as usize]; channels];
        Flow { first: -way.half, way, held, done: 0, len }
    }

    /// The next piece: what is known at the new rate thanks to it.
    pub fn give(&mut self, piece: &AudioBuffer) -> AudioBuffer {
        self.held.iter_mut().enumerate().for_each(|(ch, held)| held.extend(piece.channel(ch)));
        let Sinc { up, down, half, .. } = self.way;
        let there = self.first + self.held.first().map_or(0, Vec::len) as i64;
        // The last one whose neighbors are all there.
        let ready = (((there - half) * up - 1).div_euclid(down) + 1).clamp(self.done, self.len);
        let mut out = AudioBuffer::new(self.held.len(), (ready - self.done) as usize);
        for (ch, held) in self.held.iter().enumerate() {
            for (n, v) in out.channel_mut(ch).iter_mut().enumerate() {
                *v = self.way.at((self.done + n as i64) * down, held, self.first);
            }
        }
        self.done = ready;
        let past = ((ready * down).div_euclid(up) + 1 - half - self.first).clamp(0, there - self.first);
        self.held.iter_mut().for_each(|held| drop(held.drain(..past as usize)));
        self.first += past;
        out
    }

    /// Nothing follows: the rest.
    pub fn end(&mut self) -> AudioBuffer {
        let Sinc { up, down, half, .. } = self.way;
        let there = self.first + self.held.first().map_or(0, Vec::len) as i64;
        let more = ((self.len * down).div_euclid(up) + half + 1 - there).max(0);
        self.give(&AudioBuffer::new(self.held.len(), more as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Clip;

    fn tone(rate: u32, len: usize, ch: usize) -> Vec<f32> {
        (0..len).map(|i| (i as f64 / f64::from(rate) * [900.0, 15_000.0][ch] * std::f64::consts::TAU).sin() as f32 * 0.5).collect()
    }

    #[test]
    fn a_sound_goes_to_another_rate_and_comes_back() {
        for rate in [44_100, 48_000, 96_000, 32_000] {
            let len = rate as usize / 2;
            let mut data = AudioBuffer::new(2, len);
            (0..2).for_each(|ch| data.channel_mut(ch).copy_from_slice(&tone(rate, len, ch)));
            if rate == 32_000 {
                // Above what this rate holds without loss.
                data.channel_mut(1).fill(0.0);
            }
            let clip = Clip { sample_rate: rate, data };
            let start = 1000;
            let there = Rates::new(rate, 44_100);
            let total = (len as i64 - start) * 44_100 / i64::from(rate) + 1;
            let mut back = Flow::new(44_100, rate, 2, len as i64 - start);
            let mut got: Vec<Vec<f32>> = vec![Vec::new(); 2];
            let mut at = 0;
            for piece in [0, 1, 40, 5000, i64::MAX] {
                let n = piece.min(total - at);
                let heard = there.read(&clip, start, at, n as usize);
                let out = back.give(&heard);
                got.iter_mut().enumerate().for_each(|(ch, g)| g.extend(out.channel(ch)));
                at += n;
            }
            let out = back.end();
            got.iter_mut().enumerate().for_each(|(ch, g)| g.extend(out.channel(ch)));
            for (ch, got) in got.iter().enumerate() {
                assert_eq!(got.len(), len - start as usize);
                // Its ends are cut sharply: a sinc rings there.
                let inside = 200..got.len() - 200;
                let worst = got[inside.clone()].iter().zip(&clip.data.channel(ch)[start as usize..][inside]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(worst < 2e-3, "{rate} {ch}: {worst}");
            }
        }
    }
}
