//! Tampon audio planaire : `channels` canaux de `frames` échantillons `f32` chacun.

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

    /// Tous les canaux en même temps, modifiables (traitements stéréo liés).
    pub fn channels_mut(&mut self) -> Vec<&mut [f32]> {
        if self.frames == 0 {
            return (0..self.channels).map(|_| &mut [] as &mut [f32]).collect();
        }
        self.data.chunks_mut(self.frames).collect()
    }

    /// Change la taille (contenu remis à zéro) ; ne réalloue que si nécessaire.
    pub fn resize(&mut self, channels: usize, frames: usize) {
        self.channels = channels;
        self.frames = frames;
        self.data.clear();
        self.data.resize(channels * frames, 0.0);
    }

    pub fn clear(&mut self) {
        self.data.fill(0.0);
    }

    /// Ajoute `other × gain` (mêmes dimensions).
    pub fn add_from(&mut self, other: &AudioBuffer, gain: f32) {
        assert_eq!((self.channels, self.frames), (other.channels, other.frames));
        for (d, s) in self.data.iter_mut().zip(&other.data) {
            *d += s * gain;
        }
    }

    /// Crête absolue, tous canaux confondus.
    pub fn peak(&self) -> f32 {
        self.data.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    /// Valeur efficace (RMS), tous canaux confondus.
    pub fn rms(&self) -> f32 {
        if self.data.is_empty() {
            return 0.0;
        }
        (self.data.iter().map(|s| s * s).sum::<f32>() / self.data.len() as f32).sqrt()
    }

    /// Échantillons entrelacés (L R L R…), pour l'export WAV.
    pub fn interleaved(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.data.len());
        for i in 0..self.frames {
            for ch in 0..self.channels {
                out.push(self.data[ch * self.frames + i]);
            }
        }
        out
    }

    /// Copie `src` (même nombre de canaux) à partir de l'échantillon `offset` de ce tampon.
    pub fn write_at(&mut self, offset: usize, src: &AudioBuffer) {
        assert_eq!(self.channels, src.channels);
        let n = src.frames.min(self.frames.saturating_sub(offset));
        for ch in 0..self.channels {
            self.channel_mut(ch)[offset..offset + n].copy_from_slice(&src.channel(ch)[..n]);
        }
    }
}
