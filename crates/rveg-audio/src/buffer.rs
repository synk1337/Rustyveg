//! Planar audio buffer: `channels` channels of `frames` `f32` samples each.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioBuffer {
    channels: usize,
    frames: usize,
    data: Vec<f32>,
}

impl AudioBuffer {
    pub fn new(channels: usize, frames: usize) -> AudioBuffer {
        AudioBuffer { channels, frames, data: vec![0.0; channels * frames] }
    }

    /// From its channels, of the same length each (the shortest, otherwise). The first one is
    /// extended with the others: with room for them, it does not move.
    pub fn from_channels(mut channels: Vec<Vec<f32>>) -> AudioBuffer {
        let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
        let count = channels.len();
        let mut rest = channels.drain(..);
        let mut data = rest.next().unwrap_or_default();
        data.truncate(frames);
        for ch in rest {
            data.extend_from_slice(&ch[..frames]);
        }
        AudioBuffer { channels: count, frames, data }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn channel(&self, ch: usize) -> &[f32] {
        &self.data[ch * self.frames..(ch + 1) * self.frames]
    }

    pub fn channel_mut(&mut self, ch: usize) -> &mut [f32] {
        &mut self.data[ch * self.frames..(ch + 1) * self.frames]
    }

    /// All the channels at once, mutable (linked stereo processing).
    pub fn channels_mut(&mut self) -> Vec<&mut [f32]> {
        if self.frames == 0 {
            return (0..self.channels).map(|_| &mut [] as &mut [f32]).collect();
        }
        self.data.chunks_mut(self.frames).collect()
    }

    /// Resizes (content reset to zero); only reallocates when needed.
    pub fn resize(&mut self, channels: usize, frames: usize) {
        self.channels = channels;
        self.frames = frames;
        self.data.clear();
        self.data.resize(channels * frames, 0.0);
    }

    pub fn clear(&mut self) {
        self.data.fill(0.0);
    }

    /// Adds `other × gain` (same dimensions).
    pub fn add_from(&mut self, other: &AudioBuffer, gain: f32) {
        assert_eq!((self.channels, self.frames), (other.channels, other.frames));
        for (d, s) in self.data.iter_mut().zip(&other.data) {
            *d += s * gain;
        }
    }

    /// Absolute peak, all channels combined.
    pub fn peak(&self) -> f32 {
        self.data.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    /// Root-mean-square (RMS) value, all channels combined.
    pub fn rms(&self) -> f32 {
        if self.data.is_empty() {
            return 0.0;
        }
        (self.data.iter().map(|s| s * s).sum::<f32>() / self.data.len() as f32).sqrt()
    }

    /// Interleaved samples (L R L R…), for WAV export.
    pub fn interleaved(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.data.len());
        for i in 0..self.frames {
            for ch in 0..self.channels {
                out.push(self.data[ch * self.frames + i]);
            }
        }
        out
    }

    /// Copies `src` (same number of channels) starting at sample `offset` of this buffer.
    pub fn write_at(&mut self, offset: usize, src: &AudioBuffer) {
        assert_eq!(self.channels, src.channels);
        let n = src.frames.min(self.frames.saturating_sub(offset));
        for ch in 0..self.channels {
            self.channel_mut(ch)[offset..offset + n].copy_from_slice(&src.channel(ch)[..n]);
        }
    }
}
