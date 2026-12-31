//! Sound on six speakers around who listens (5.1): in front on the left, on the right and in the middle, the one of
//! the lowest sounds, then behind on the left and on the right. It is the order of the files and of the sound cards.
//!
//! A sound for two speakers that is laid on six is in front, as it was: heard on two speakers again ([`lay`]), it is
//! the same, wherever its middle comes from ([`Place::center`]).

use std::collections::VecDeque;
use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2};

use rveg_core::Params;

use crate::fx::{BandKind, Biquad, EqBand};
use crate::{AudioBuffer, AudioContext, AudioProcessor};

/// So many channels.
pub const AROUND: usize = 6;
/// The middle, in front.
pub const CENTER: usize = 2;
/// The one of the lowest sounds.
pub const LOW: usize = 3;
/// The left and the right, behind.
pub const BACK: [usize; 2] = [4, 5];

/// Up to where the speaker of the lowest sounds goes (Hz).
pub const LOWEST: f32 = 120.0;

/// Plays `from` on the speakers of `to`, whatever those it was made for. The six are folded into two as televisions
/// and players do: the middle and what is behind come from both sides or from theirs, a little lower, without the
/// lowest sounds. One or two only come from the front of six.
pub fn lay(from: &AudioBuffer, to: &mut AudioBuffer) {
    assert_eq!(from.frames(), to.frames(), "the same length");
    const HALF: f32 = 0.5 * FRAC_1_SQRT_2;
    let [left, right] = BACK;
    let (came, speakers) = (from.channels(), to.channels());
    if came == speakers {
        return (0..came).for_each(|ch| to.channel_mut(ch).copy_from_slice(from.channel(ch)));
    }
    to.clear();
    let mut add = |ways: &[(usize, usize, f32)]| {
        for (into, ch, gain) in ways {
            to.channel_mut(*into).iter_mut().zip(from.channel(*ch)).for_each(|(x, s)| *x += gain * s);
        }
    };
    match (came, speakers) {
        // Heard on one: as much as the average of the two sides.
        (AROUND, 1) => add(&[(0, 0, 0.5), (0, 1, 0.5), (0, CENTER, FRAC_1_SQRT_2), (0, left, HALF), (0, right, HALF)]),
        (_, 1) => (0..came).for_each(|ch| add(&[(0, ch, 1.0 / came as f32)])),
        // One in each corner of the room.
        (AROUND, 4) => add(&[(0, 0, 1.0), (1, 1, 1.0), (0, CENTER, FRAC_1_SQRT_2), (1, CENTER, FRAC_1_SQRT_2), (2, left, 1.0), (3, right, 1.0)]),
        // Two more, behind who listens: what comes from the sides stays there.
        (AROUND, 8..) => add(&[(0, 0, 1.0), (1, 1, 1.0), (CENTER, CENTER, 1.0), (LOW, LOW, 1.0), (6, left, 1.0), (7, right, 1.0)]),
        (AROUND, _) => add(&[(0, 0, 1.0), (1, 1, 1.0), (0, CENTER, FRAC_1_SQRT_2), (1, CENTER, FRAC_1_SQRT_2), (0, left, FRAC_1_SQRT_2), (1, right, FRAC_1_SQRT_2)]),
        // A sound of one channel is on both sides.
        (1, _) => add(&[(0, 0, 1.0), (1, 0, 1.0)]),
        _ => (0..came.min(speakers)).for_each(|ch| add(&[(ch, ch, 1.0)])),
    }
}

/// All of a sound together, as one speaker would play it.
pub fn mono(sound: &AudioBuffer) -> Vec<f32> {
    let mut out = AudioBuffer::new(1, sound.frames());
    if sound.channels() > 0 {
        lay(sound, &mut out);
    }
    out.channel(0).to_vec()
}

/// The pan of a stereo sample, `pan` from −1 (left) to +1 (right).
///
/// As in Vegas ("add channels" mode, the default), the side being left folds
/// into the other instead of disappearing: a lone guitar on the right stays audible when you
/// pull the track left. Vegas adds without compensating, so a centered (mono) sound rises
/// +6 dB at full left and clips quickly (measured on Vegas Pro 2026); here everything is divided by
/// `√(1 + pan²)`, which keeps the power of a centered sound exactly (+3 dB on the chosen side,
/// same perceived loudness). At center, unity gain.
#[inline]
pub fn balance(l: f32, r: f32, pan: f32) -> (f32, f32) {
    let u = pan.abs().min(1.0);
    let g = 1.0 / (1.0 + u * u).sqrt();
    if pan < 0.0 { ((l + u * r) * g, (1.0 - u) * r * g) } else { ((1.0 - u) * l * g, (r + u * l) * g) }
}

/// By how much each channel of a sound goes to each speaker: `[speaker][channel]`.
pub type Ways = [[f32; AROUND]; AROUND];

/// Where a sound is, around who listens.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Place {
    /// −1 (left) … 1 (right).
    pub pan: f32,
    /// 0 (in front) … 1 (behind).
    pub depth: f32,
    /// How much of what is in front comes from the speaker in the middle: 0 … 1.
    pub center: f32,
}

impl Place {
    /// Where a sound of `channels` channels, two or six, goes. Its power stays the same from the front to the back.
    /// Shared with the speaker in the middle, it is what two speakers play of it that stays the same: most people
    /// listen on two, and a voice must not get louder there because of what they do not have. The lowest sounds of
    /// one that has some of its own are not from anywhere: they stay.
    pub fn ways(&self, channels: usize) -> Ways {
        let mut ways = Ways::default();
        let (pan, depth, center) = (self.pan.clamp(-1.0, 1.0), self.depth.clamp(0.0, 1.0), self.center.clamp(0.0, 1.0));
        let ((back, front), (middle, sides)) = ((depth * FRAC_PI_2).sin_cos(), (center, 1.0 - center));
        // At the end, nothing is left of the other.
        let front = if depth == 1.0 { 0.0 } else { front };
        // By how much a sound at (left, right), in front, goes to the five.
        let mut go = |from: usize, (l, r): (f32, f32)| {
            ways[0][from] += l * front * sides;
            ways[1][from] += r * front * sides;
            ways[CENTER][from] += (l + r) * FRAC_1_SQRT_2 * front * middle;
            ways[BACK[0]][from] += l * back;
            ways[BACK[1]][from] += r * back;
        };
        go(0, balance(1.0, 0.0, pan));
        go(1, balance(0.0, 1.0, pan));
        if channels == AROUND {
            // What was made for the middle leaves it as the sound goes to a side, or behind.
            let (gone, stays) = (pan.abs() * FRAC_PI_2).sin_cos();
            let stays = if pan.abs() == 1.0 { 0.0 } else { stays };
            go(CENTER, if pan < 0.0 { (gone, 0.0) } else { (0.0, gone) });
            ways[CENTER][CENTER] += stays * front;
            ways[BACK[0]][CENTER] += stays * back * FRAC_1_SQRT_2;
            ways[BACK[1]][CENTER] += stays * back * FRAC_1_SQRT_2;
            ways[LOW][LOW] = 1.0;
            for (ch, (l, r)) in [(BACK[0], balance(1.0, 0.0, pan)), (BACK[1], balance(0.0, 1.0, pan))] {
                ways[BACK[0]][ch] += l;
                ways[BACK[1]][ch] += r;
            }
        }
        ways
    }
}

/// The left and the right of the peaks of the six speakers: what is in the middle is on both.
pub fn sides(peaks: &[f32; AROUND]) -> [f32; 2] {
    [0, 1].map(|side| peaks[side].max(peaks[CENTER]).max(peaks[BACK[side]]))
}

/// What the speaker of the lowest sounds is given of a sound that has none of its own: all that is under
/// [`LOWEST`], falling fast above.
#[derive(Clone, Debug)]
pub struct Lows {
    pass: Biquad,
    state: [[f32; 2]; 2],
}

impl Lows {
    pub fn new(sample_rate: u32) -> Lows {
        Lows { pass: Biquad::design(&EqBand { kind: BandKind::LowPass, freq: LOWEST, gain_db: 0.0, q: FRAC_1_SQRT_2 }, sample_rate), state: [[0.0; 2]; 2] }
    }

    pub fn reset(&mut self) {
        self.state = [[0.0; 2]; 2];
    }

    /// Those of `sound`, all its channels together, that goes on from the last one.
    pub fn of(&mut self, sound: &AudioBuffer, out: &mut [f32]) {
        for (x, s) in out.iter_mut().zip(mono(sound)) {
            let once = self.pass.tick(&mut self.state[0], s);
            *x = self.pass.tick(&mut self.state[1], once);
        }
    }
}

/// An effect that only knows two sides, for a sound of `channels` channels. On six speakers it is there three times:
/// for what is in front, for the middle, and for what is behind. The lowest sounds go past it.
pub fn by_sides(channels: usize, make: impl Fn(usize) -> Box<dyn AudioProcessor>) -> Box<dyn AudioProcessor> {
    if channels != AROUND {
        return make(channels);
    }
    let part = |own: &'static [usize]| Part { own, proc: make(own.len()), sound: AudioBuffer::default() };
    Box::new(Sides { parts: [part(&[0, 1]), part(&[CENTER]), part(&BACK)], low: VecDeque::new() })
}

struct Part {
    own: &'static [usize],
    proc: Box<dyn AudioProcessor>,
    sound: AudioBuffer,
}

struct Sides {
    parts: [Part; 3],
    /// The lowest sounds that wait: they are to be as late as the others.
    low: VecDeque<f32>,
}

impl AudioProcessor for Sides {
    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        for part in &mut self.parts {
            part.sound.resize(part.own.len(), buf.frames());
            part.own.iter().enumerate().for_each(|(i, ch)| part.sound.channel_mut(i).copy_from_slice(buf.channel(*ch)));
            part.proc.process(&mut part.sound, p, ctx);
            part.own.iter().enumerate().for_each(|(i, ch)| buf.channel_mut(*ch).copy_from_slice(part.sound.channel(i)));
        }
        let late = self.latency();
        if late == 0 && self.low.is_empty() {
            return;
        }
        // It became more, or less, late.
        while self.low.len() > late {
            self.low.pop_front();
        }
        while self.low.len() < late {
            self.low.push_front(0.0);
        }
        for x in buf.channel_mut(LOW) {
            self.low.push_back(*x);
            *x = self.low.pop_front().unwrap_or(0.0);
        }
    }

    fn prepare(&mut self, p: &Params, ctx: &AudioContext) {
        self.parts.iter_mut().for_each(|part| part.proc.prepare(p, ctx));
    }

    /// The window of a plug-in shows the one in front.
    fn placed(&mut self, owner: u64, index: usize) {
        self.parts[0].proc.placed(owner, index);
    }

    fn reset(&mut self) {
        self.parts.iter_mut().for_each(|part| part.proc.reset());
        self.low.clear();
    }

    fn latency(&self) -> usize {
        self.parts[0].proc.latency()
    }

    fn habit(&self) -> usize {
        self.parts.iter().map(|part| part.proc.habit()).max().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::Time;

    use super::*;

    fn noise(channels: usize, frames: usize) -> AudioBuffer {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 23) as f32 - 1.0
        };
        AudioBuffer::from_channels((0..channels).map(|_| (0..frames).map(|_| next()).collect()).collect())
    }

    fn power(b: &AudioBuffer, ch: usize) -> f32 {
        b.channel(ch).iter().map(|x| x * x).sum::<f32>() / b.frames() as f32
    }

    /// `sound`, placed on six speakers.
    fn placed(sound: &AudioBuffer, place: Place) -> AudioBuffer {
        let (ways, mut out) = (place.ways(sound.channels()), AudioBuffer::new(AROUND, sound.frames()));
        for (to, ways) in ways.iter().enumerate() {
            for (from, gain) in ways.iter().enumerate().take(sound.channels()) {
                out.channel_mut(to).iter_mut().zip(sound.channel(from)).for_each(|(x, s)| *x += gain * s);
            }
        }
        out
    }

    fn apart(a: &AudioBuffer, b: &AudioBuffer) -> f32 {
        assert_eq!((a.channels(), a.frames()), (b.channels(), b.frames()));
        (0..a.channels()).flat_map(|c| a.channel(c).iter().zip(b.channel(c))).fold(0.0, |m, (a, b)| m.max((a - b).abs()))
    }

    #[test]
    fn a_sound_laid_around_is_the_same_on_two_speakers() {
        let sound = noise(2, 500);
        for pan in [-1.0, -0.3, 0.0, 0.6, 1.0] {
            let around = placed(&sound, Place { pan, ..Place::default() });
            assert!([CENTER, LOW, BACK[0], BACK[1]].iter().all(|c| power(&around, *c) == 0.0));
            let mut two = AudioBuffer::new(2, 500);
            lay(&around, &mut two);
            let expected: Vec<(f32, f32)> = (0..500).map(|i| balance(sound.channel(0)[i], sound.channel(1)[i], pan)).collect();
            assert!(apart(&two, &AudioBuffer::from_channels(vec![expected.iter().map(|e| e.0).collect(), expected.iter().map(|e| e.1).collect()])) < 1e-6);
            // Not placed anywhere, not a digit changes.
            assert!(pan != 0.0 || two == sound);
        }
        // A voice from the speaker in the middle too, whatever its share.
        let voice = AudioBuffer::from_channels(vec![sound.channel(0).to_vec(), sound.channel(0).to_vec()]);
        let mut two = AudioBuffer::new(2, 500);
        for center in [0.2, 0.5, 1.0] {
            lay(&placed(&voice, Place { center, ..Place::default() }), &mut two);
            assert!(apart(&two, &voice) < 1e-6, "{center}");
        }
    }

    #[test]
    fn a_sound_is_as_strong_wherever_it_is() {
        let one = noise(1, 4000);
        let voice = AudioBuffer::from_channels(vec![one.channel(0).to_vec(), one.channel(0).to_vec()]);
        let all = |b: &AudioBuffer| (0..b.channels()).map(|c| power(b, c)).sum::<f32>();
        for pan in [-1.0, -0.5, 0.0, 0.25, 1.0] {
            for depth in [0.0, 0.3, 0.5, 1.0] {
                for center in [0.0, 1.0] {
                    let place = Place { pan, depth, center };
                    let is = all(&placed(&voice, place)) / all(&voice);
                    // Between a side and the middle, two speakers that say the same are heard as more.
                    let most = if center == 0.0 || depth == 1.0 || pan == 0.0 { 1.001 } else { 2.01 };
                    assert!((0.49..most).contains(&is), "{place:?}: {is}");
                }
            }
        }
        let behind = placed(&voice, Place { depth: 1.0, ..Place::default() });
        assert!((0..4).all(|c| power(&behind, c) == 0.0));
        let left = placed(&voice, Place { pan: -1.0, depth: 1.0, ..Place::default() });
        assert!(power(&left, BACK[1]) == 0.0 && power(&left, BACK[0]) > 0.0);
    }

    #[test]
    fn what_was_made_for_six_speakers_stays_as_it_is_until_it_is_moved() {
        let film = noise(AROUND, 300);
        assert_eq!(placed(&film, Place::default()), film);
        let left = placed(&film, Place { pan: -1.0, ..Place::default() });
        assert!([1, CENTER, BACK[1]].iter().all(|c| power(&left, *c) == 0.0) && power(&left, LOW) == power(&film, LOW));
        let behind = placed(&film, Place { depth: 1.0, ..Place::default() });
        assert!([0, 1, CENTER].iter().all(|c| power(&behind, *c) == 0.0));
    }

    #[test]
    fn a_sound_is_played_by_the_speakers_there_are() {
        let film = AudioBuffer::from_channels([0.1, 0.2, 0.3, 0.4, 0.5, 0.6].map(|v| vec![v; 4]).to_vec());
        let on = |from: &AudioBuffer, n: usize| {
            let mut to = AudioBuffer::new(n, 4);
            lay(from, &mut to);
            (0..n).map(|c| (to.channel(c)[0] * 1000.0).round() / 1000.0).collect::<Vec<_>>()
        };
        assert_eq!(on(&film, 2), [0.666, 0.836]);
        assert_eq!(on(&film, 1), [0.751]);
        assert_eq!(on(&film, 4), [0.312, 0.412, 0.5, 0.6]);
        assert_eq!(on(&film, 6), [0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        assert_eq!(on(&film, 8), [0.1, 0.2, 0.3, 0.4, 0.0, 0.0, 0.5, 0.6]);
        let two = AudioBuffer::from_channels(vec![vec![0.4; 4], vec![0.2; 4]]);
        assert_eq!(on(&two, 6), [0.4, 0.2, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(on(&AudioBuffer::from_channels(vec![vec![0.4; 4]]), 6), [0.4, 0.4, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!((on(&two, 1), mono(&two)[0]), (vec![0.3], 0.3));
    }

    #[test]
    fn the_lowest_sounds_are_kept_and_the_others_left() {
        let tone = |hz: f32| AudioBuffer::from_channels(vec![(0..48_000).map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin()).collect(); 2]);
        let level = |hz: f32| {
            let mut out = vec![0.0; 48_000];
            Lows::new(48_000).of(&tone(hz), &mut out);
            out[24_000..].iter().fold(0.0f32, |m, x| m.max(x.abs()))
        };
        assert!((level(40.0) - 1.0).abs() < 0.03 && (level(120.0) - 0.5).abs() < 0.02 && level(1000.0) < 0.001, "{} {} {}", level(40.0), level(120.0), level(1000.0));
    }

    #[test]
    fn an_effect_for_two_sides_works_on_all_of_them_and_the_lowest_sounds_keep_time() {
        /// Gives the other side, 5 samples late.
        struct Swap(Vec<VecDeque<f32>>);
        impl AudioProcessor for Swap {
            fn process(&mut self, buf: &mut AudioBuffer, _: &Params, _: &AudioContext) {
                for i in 0..buf.frames() {
                    let came: Vec<f32> = (0..buf.channels()).map(|c| buf.channel(c)[i]).collect();
                    let last = came.len() - 1;
                    for (c, line) in self.0.iter_mut().enumerate() {
                        line.push_back(came[last - c]);
                        buf.channel_mut(c)[i] = line.pop_front().unwrap_or(0.0);
                    }
                }
            }
            fn reset(&mut self) {
                self.0.iter_mut().for_each(|l| *l = vec![0.0; 5].into());
            }
            fn latency(&self) -> usize {
                5
            }
        }
        let film = noise(AROUND, 200);
        let mut fx = by_sides(AROUND, |n| Box::new(Swap(vec![vec![0.0; 5].into(); n])));
        assert_eq!(fx.latency(), 5);
        for _ in 0..2 {
            let mut at = 0;
            for size in [64, 1, 100, 35] {
                let mut block = AudioBuffer::from_channels((0..AROUND).map(|c| film.channel(c)[at..at + size].to_vec()).collect());
                fx.process(&mut block, &Params::new(&[], &rveg_core::ParamValues::default()), &AudioContext::new(48_000, Time::ZERO));
                for (to, from) in [(0, 1), (1, 0), (CENTER, CENTER), (LOW, LOW), (BACK[0], BACK[1]), (BACK[1], BACK[0])] {
                    for i in 0..size {
                        assert_eq!(block.channel(to)[i], if at + i < 5 { 0.0 } else { film.channel(from)[at + i - 5] }, "{to} {}", at + i);
                    }
                }
                at += size;
            }
            fx.reset();
        }
    }
}
