//! How the channels of the project meet those of a plug-in: one or two on one side, any number of inputs
//! and outputs of any size on the other.

use rveg_audio::AudioBuffer;

/// The most samples a plug-in is given at once.
pub const MOST: usize = 1024;
/// The most channels one side of a plug-in may have: more is a mistake.
const MOST_CHANNELS: usize = 256;

/// One side of a plug-in: its inputs or its outputs, each with room for its channels.
#[derive(Debug)]
pub struct Side {
    /// The one that has the sound of the project; the others are beside it (a side-chain).
    pub main: usize,
    /// How many channels each one has.
    pub sizes: Vec<usize>,
    room: Vec<f32>,
    /// Where each channel is, all of them in a row.
    places: Vec<*mut f32>,
}

// SAFETY: its pointers are to its own room.
unsafe impl Send for Side {}

impl Side {
    pub fn new(sizes: Vec<usize>, main: usize) -> Result<Side, String> {
        let all: usize = sizes.iter().sum();
        if sizes.get(main).is_none_or(|n| *n == 0) || all > MOST_CHANNELS {
            return Err(format!("not an effect: {sizes:?} channels"));
        }
        let mut room = vec![0.0; all * MOST];
        let places = room.chunks_exact_mut(MOST).map(<[f32]>::as_mut_ptr).collect();
        Ok(Side { main, sizes, room, places })
    }

    /// The channels of each one: how many, and where they are.
    pub fn ports(&mut self) -> impl Iterator<Item = (usize, *mut *mut f32)> {
        let mut from = 0;
        let places = &mut self.places;
        self.sizes.iter().map(move |n| {
            let first = if *n == 0 { std::ptr::null_mut() } else { places[from..].as_mut_ptr() };
            from += n;
            (*n, first)
        })
    }

    pub fn silence(&mut self) {
        self.room.fill(0.0);
    }

    /// The first channel of the main one.
    fn first(&self) -> usize {
        self.sizes[..self.main].iter().sum()
    }

    fn channel(&mut self, ch: usize) -> &mut [f32] {
        let from = (self.first() + ch) * MOST;
        &mut self.room[from..from + MOST]
    }
}

/// How many of a plug-in it takes for all the channels of the project: one that only hears one channel
/// is there once for each.
pub fn copies(inputs: usize, outputs: usize, channels: usize) -> usize {
    if inputs == 1 && outputs == 1 { channels.max(1) } else { 1 }
}

/// Gives the samples `at..at + n` of the project to the main input. `only`: one channel, for a copy that has
/// no other ([`copies`]).
pub fn give(sound: &AudioBuffer, at: usize, n: usize, only: Option<usize>, to: &mut Side) {
    let (channels, size) = (sound.channels(), to.sizes[to.main]);
    for ch in 0..size {
        let into = &mut to.channel(ch)[..n];
        match only {
            Some(one) => into.copy_from_slice(&sound.channel(one)[at..at + n]),
            None if size == 1 && channels > 1 => {
                into.fill(0.0);
                for ch in 0..channels {
                    into.iter_mut().zip(&sound.channel(ch)[at..at + n]).for_each(|(x, s)| *x += s / channels as f32);
                }
            }
            // A sound of one channel is on both sides; beyond them, it is quiet.
            None if ch < channels || (channels == 1 && ch < 2) => into.copy_from_slice(&sound.channel(ch.min(channels - 1))[at..at + n]),
            None => into.fill(0.0),
        }
    }
}

/// Takes them back from the main output.
pub fn take(from: &mut Side, at: usize, n: usize, only: Option<usize>, sound: &mut AudioBuffer) {
    let (channels, size) = (sound.channels(), from.sizes[from.main]);
    // What is not a number would go through all that follows, for ever.
    let clean = |x: &f32| if x.is_finite() { *x } else { 0.0 };
    match only {
        Some(one) => sound.channel_mut(one)[at..at + n].iter_mut().zip(&from.channel(0)[..n]).for_each(|(to, x)| *to = clean(x)),
        None if channels == 1 && size > 1 => {
            sound.channel_mut(0)[at..at + n].fill(0.0);
            for ch in 0..2 {
                sound.channel_mut(0)[at..at + n].iter_mut().zip(&from.channel(ch)[..n]).for_each(|(to, x)| *to += clean(x) / 2.0);
            }
        }
        None => {
            for ch in 0..channels {
                sound.channel_mut(ch)[at..at + n].iter_mut().zip(&from.channel(ch.min(size - 1))[..n]).for_each(|(to, x)| *to = clean(x));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What comes back from a plug-in that gives what it is given, of `size` channels on both sides, its
    /// main ones after another.
    fn through(sound: &AudioBuffer, size: usize) -> AudioBuffer {
        let (mut ins, mut outs) = (Side::new(vec![2, size], 1).unwrap(), Side::new(vec![1, size], 1).unwrap());
        let (n, mut back) = (sound.frames(), AudioBuffer::new(sound.channels(), sound.frames()));
        let copies = copies(size, size, sound.channels());
        for k in 0..copies {
            let only = (copies > 1).then_some(k);
            give(sound, 0, n, only, &mut ins);
            let (_, from) = ins.ports().nth(1).unwrap();
            let (_, to) = outs.ports().nth(1).unwrap();
            for ch in 0..size {
                // SAFETY: the channels of the two sides, which have room for `MOST` samples.
                unsafe { std::ptr::copy(*from.add(ch), *to.add(ch), n) };
            }
            take(&mut outs, 0, n, only, &mut back);
        }
        back
    }

    #[test]
    fn sound_comes_back_as_it_was_whatever_the_channels() {
        let stereo = AudioBuffer::from_channels(vec![vec![0.5, -1.0, 0.25], vec![0.0, 0.75, -0.125]]);
        let mono = AudioBuffer::from_channels(vec![vec![0.5, -1.0, 0.25]]);
        for size in [1, 2, 6] {
            assert_eq!(through(&stereo, size), stereo, "{size} channels");
            assert_eq!(through(&mono, size), mono, "{size} channels");
        }
    }

    #[test]
    fn what_is_not_a_number_is_silence() {
        let odd = AudioBuffer::from_channels(vec![vec![f32::NAN, 1.0], vec![f32::INFINITY, -1.0]]);
        assert_eq!(through(&odd, 2), AudioBuffer::from_channels(vec![vec![0.0, 1.0], vec![0.0, -1.0]]));
    }

    #[test]
    fn a_plug_in_without_input_is_not_an_effect() {
        assert!(Side::new(vec![], 0).is_err());
        assert!(Side::new(vec![0], 0).is_err());
        assert!(Side::new(vec![usize::MAX / 4], 0).is_err());
    }
}
