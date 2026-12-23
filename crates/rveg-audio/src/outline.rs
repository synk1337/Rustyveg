//! The waveform of a sound, whatever the scale it is drawn at.
//!
//! The lowest and the highest sample of every [`CELL`] samples, then the same of 16 cells, of 256…
//! A pixel that covers an hour is as quick to draw as one that covers a second, and nothing is
//! missed: the peak shown is the real one.

use crate::{AudioBuffer, AudioSource};

/// Samples in a cell: 5 ms.
pub const CELL: usize = 256;
/// Cells of a level in one of the next.
const GROUP: usize = 16;
/// Whole numbers in a unit: up to twice full scale.
const UNIT: f32 = 16384.0;

/// The lowest and the highest sample of a cell, all channels together ([`cell`]).
pub type Cell = [i16; 2];

/// The outline of a sound; 2.7 MB for an hour.
#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    sample_rate: u32,
    /// The cells, then the levels made from them, coarser and coarser.
    levels: Vec<Vec<Cell>>,
}

/// The cell of the samples between `lo` and `hi`, zero included. Rounded outward: a sound that is
/// there is never drawn as silence.
pub fn cell(lo: f32, hi: f32) -> Cell {
    [(lo.min(0.0) * UNIT).floor() as i16, (hi.max(0.0) * UNIT).ceil() as i16]
}

/// The lowest and the highest of these samples, zero included.
pub fn extent(samples: &[f32]) -> (f32, f32) {
    // Side by side: the processor does eight at once.
    let (mut lo, mut hi) = ([0.0f32; 8], [0.0f32; 8]);
    let mut eights = samples.chunks_exact(8);
    for eight in &mut eights {
        for i in 0..8 {
            lo[i] = if eight[i] < lo[i] { eight[i] } else { lo[i] };
            hi[i] = if eight[i] > hi[i] { eight[i] } else { hi[i] };
        }
    }
    let rest = eights.remainder().iter();
    (rest.clone().chain(&lo).fold(0.0, |m, s| m.min(*s)), rest.chain(&hi).fold(0.0, |m, s| m.max(*s)))
}

fn both(a: Cell, b: &Cell) -> Cell {
    [a[0].min(b[0]), a[1].max(b[1])]
}

impl Outline {
    pub fn new(sample_rate: u32, cells: Vec<Cell>) -> Outline {
        let mut levels = vec![cells];
        while let Some(last) = levels.last().filter(|l| l.len() > GROUP) {
            let next = last.chunks(GROUP).map(|c| c.iter().fold([0, 0], both)).collect();
            levels.push(next);
        }
        Outline { sample_rate, levels }
    }

    /// By reading the whole sound; `None` if it is endless.
    pub fn of(src: &dyn AudioSource) -> Option<Outline> {
        const CELLS: usize = 256;
        let total = (src.duration()?.seconds() * f64::from(src.sample_rate())).round() as usize;
        let mut cells = Vec::with_capacity(total.div_ceil(CELL));
        let mut buf = AudioBuffer::new(src.channels(), CELL * CELLS);
        for from in (0..total).step_by(CELL * CELLS) {
            src.read(from as i64, &mut buf);
            cells.extend((0..(total - from).div_ceil(CELL).min(CELLS)).map(|i| {
                let of = |ch: usize| extent(&buf.channel(ch)[i * CELL..(i + 1) * CELL]);
                let (lo, hi) = (0..buf.channels()).map(of).fold((0.0f32, 0.0f32), |m, c| (m.0.min(c.0), m.1.max(c.1)));
                cell(lo, hi)
            }));
        }
        Some(Outline::new(src.sample_rate(), cells))
    }

    /// Its cells, from the start of the sound.
    pub fn cells(&self) -> &[Cell] {
        &self.levels[0]
    }

    /// The lowest and the highest sample of the cells `from..to`; zeros outside the sound.
    pub fn extent(&self, from: usize, to: usize) -> (f32, f32) {
        let (mut from, mut to) = (from, to.min(self.levels[0].len()));
        let mut found = [0, 0];
        for level in &self.levels {
            if to.saturating_sub(from) <= 2 * GROUP {
                found = level.get(from..to).unwrap_or(&[]).iter().fold(found, both);
                break;
            }
            // Both ends at this scale, what is between them at the next one.
            let (a, b) = (from.next_multiple_of(GROUP), to / GROUP * GROUP);
            found = level[from..a].iter().chain(&level[b..to]).fold(found, both);
            (from, to) = (a / GROUP, b / GROUP);
        }
        (f32::from(found[0]) / UNIT, f32::from(found[1]) / UNIT)
    }

    /// The loudest sample between `from` and `to` (s), from 0.
    pub fn peak(&self, from: f64, to: f64) -> f32 {
        let at = |t: f64| (t.max(0.0) * f64::from(self.sample_rate) / CELL as f64) as usize;
        let (lo, hi) = self.extent(at(from), at(to).max(at(from) + 1));
        hi.max(-lo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Clip;

    #[test]
    fn the_extent_is_the_same_at_every_scale() {
        // A sound that never repeats, 90 s long: four levels.
        let n = 48_000 * 90 + 777;
        let mut data = AudioBuffer::new(2, n);
        let mut seed = 7u32;
        for ch in 0..2 {
            for s in data.channel_mut(ch) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *s = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
                *s = s.powi(3);
            }
        }
        let clip = Clip { sample_rate: 48_000, data };
        let outline = Outline::of(&clip).unwrap();
        assert_eq!((outline.cells().len(), outline.levels.len()), (n.div_ceil(CELL), 4));
        let slow = |a: usize, b: usize| (0..2).map(|ch| extent(&clip.data.channel(ch)[(a * CELL).min(n)..(b * CELL).min(n)])).fold((0.0f32, 0.0f32), |m, c| (m.0.min(c.0), m.1.max(c.1)));
        for (a, b) in [(0, 1), (3, 40), (15, 17), (0, 16_000), (1, 16_878), (255, 4097), (16_870, 99_999), (4096, 8192)] {
            let ((lo, hi), (l, h)) = (outline.extent(a, b), slow(a, b));
            assert!(lo <= l && l - lo < 1e-4 && hi >= h && hi - h < 1e-4, "{a}..{b}: {lo} {hi} for {l} {h}");
        }
        assert_eq!((outline.extent(99_999, 100_010), outline.extent(5, 5), outline.extent(9, 3)), ((0.0, 0.0), (0.0, 0.0), (0.0, 0.0)));
    }

    #[test]
    fn peaks_follow_the_sound() {
        // Half a second of silence, then half a second at −0.5.
        let mut data = AudioBuffer::new(2, 48_000);
        data.channel_mut(1)[24_000..].fill(-0.5);
        let outline = Outline::of(&Clip { sample_rate: 48_000, data }).unwrap();
        assert_eq!((outline.peak(0.0, 0.49), outline.peak(0.5, 0.51), outline.peak(0.0, 1.0)), (0.0, 0.5, 0.5));
        assert_eq!((outline.peak(0.0, 9.0), outline.peak(3.0, 4.0), outline.peak(-1.0, 0.2)), (0.5, 0.0, 0.0));
        assert_eq!(Outline::new(48_000, Vec::new()).extent(0, 10), (0.0, 0.0));
        // Louder than full scale, up to twice.
        assert_eq!((cell(-1.5, 0.2), cell(0.1, 9.0)[1]), ([-24576, 3277], i16::MAX));
    }
}
