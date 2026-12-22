//! Loudness of the media's sounds, computed in the background: the waveforms of the media panel
//! and of the source viewer. A long recording takes a moment to read; the interface never waits.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Weak};

use eframe::egui;
use rveg_audio::{AudioBuffer, AudioSource};

/// Peaks per second.
const PER_SECOND: usize = 100;
/// Peaks grouped to draw a long sound quickly.
const GROUP: usize = 32;

/// The loudest sample (0..1) of each hundredth of a second of a sound.
pub struct Wave {
    peaks: Vec<f32>,
    /// The loudest of each group of [`GROUP`] peaks.
    groups: Vec<f32>,
}

impl Wave {
    pub fn new(src: &dyn AudioSource) -> Wave {
        let step = (src.sample_rate() as usize / PER_SECOND).max(1);
        let total = src.duration().map_or(0, |d| (d.seconds() * f64::from(src.sample_rate())) as usize);
        let mut peaks = Vec::with_capacity(total / step + 1);
        let mut buf = AudioBuffer::new(src.channels(), step * 256);
        for start in (0..total).step_by(step * 256) {
            src.read(start as i64, &mut buf);
            for bin in 0..(total - start).div_ceil(step).min(256) {
                let loudest = |ch| buf.channel(ch)[bin * step..(bin + 1) * step].iter().fold(0.0f32, |m, s| m.max(s.abs()));
                peaks.push((0..buf.channels()).map(loudest).fold(0.0, f32::max));
            }
        }
        let groups = peaks.chunks(GROUP).map(|c| c.iter().copied().fold(0.0, f32::max)).collect();
        Wave { peaks, groups }
    }

    /// The loudest sample between `from` and `to` (s).
    pub fn peak(&self, from: f64, to: f64) -> f32 {
        let index = |t: f64| (t.max(0.0) * PER_SECOND as f64) as usize;
        let (a, b) = (index(from), index(to).max(index(from) + 1).min(self.peaks.len()));
        if a >= b {
            return 0.0;
        }
        let loudest = |v: &[f32]| v.iter().copied().fold(0.0, f32::max);
        if b - a > 4 * GROUP { loudest(&self.groups[a / GROUP..b.div_ceil(GROUP)]) } else { loudest(&self.peaks[a..b]) }
    }
}

type Known = (Weak<dyn AudioSource>, Option<Arc<Wave>>);
type Job = (usize, Arc<dyn AudioSource>, egui::Context);
type Done = (usize, Wave);

pub struct Waves {
    /// By the address of the sound: the weak reference keeps it from being given to another one.
    known: HashMap<usize, Known>,
    jobs: Option<Sender<Job>>,
    done: (Sender<Done>, Receiver<Done>),
}

impl Default for Waves {
    fn default() -> Self {
        Waves { known: HashMap::new(), jobs: None, done: channel() }
    }
}

impl Waves {
    /// Takes in the waveforms that have arrived, forgets those of closed media; once per frame.
    pub fn receive(&mut self) {
        while let Ok((key, wave)) = self.done.1.try_recv() {
            if let Some(known) = self.known.get_mut(&key) {
                known.1 = Some(Arc::new(wave));
            }
        }
        self.known.retain(|_, (src, _)| src.strong_count() > 0);
    }

    /// The waveform of a sound if it is ready; otherwise it is asked for. `None` too for an
    /// endless sound.
    pub fn get(&mut self, ctx: &egui::Context, src: &Arc<dyn AudioSource>) -> Option<Arc<Wave>> {
        src.duration()?;
        let key = Arc::as_ptr(src) as *const () as usize;
        if let Some((_, wave)) = self.known.get(&key) {
            return wave.clone();
        }
        self.known.insert(key, (Arc::downgrade(src), None));
        let done = &self.done.0;
        let jobs = self.jobs.get_or_insert_with(|| {
            let (tx, rx) = channel::<Job>();
            let done = done.clone();
            let _ = std::thread::Builder::new().name("waveforms".into()).spawn(move || {
                while let Ok((key, src, ctx)) = rx.recv() {
                    if done.send((key, Wave::new(src.as_ref()))).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
            tx
        });
        let _ = jobs.send((key, src.clone(), ctx.clone()));
        None
    }
}

/// Draws the sound heard between `from` and `to` (s) across `rect`, both sides of its middle.
pub fn paint(painter: &egui::Painter, rect: egui::Rect, wave: &Wave, (from, to): (f64, f64), color: egui::Color32) {
    let columns = (rect.width() / 2.0).floor().max(1.0) as usize;
    let per_column = (to - from) / columns as f64;
    let mid = rect.center().y.round();
    for i in 0..columns {
        let t = from + i as f64 * per_column;
        if t < 0.0 {
            continue;
        }
        // Whole pixels, two at least: thinner lines are not drawn everywhere.
        let h = (wave.peak(t, t + per_column) * rect.height() / 2.0).round().max(1.0);
        let x = (rect.left() + i as f32 * 2.0).round();
        painter.rect_filled(egui::Rect::from_min_max(egui::pos2(x, mid - h), egui::pos2(x + 1.0, mid + h)), 0.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_follow_the_sound() {
        // Half a second of silence, then half a second at 0.5.
        let mut data = AudioBuffer::new(2, 48_000);
        data.channel_mut(1)[24_000..].fill(-0.5);
        let wave = Wave::new(&rveg_audio::source::Clip { sample_rate: 48_000, data });
        assert_eq!((wave.peaks.len(), wave.groups.len()), (100, 4));
        assert_eq!((wave.peak(0.0, 0.49), wave.peak(0.5, 0.51), wave.peak(0.0, 1.0)), (0.0, 0.5, 0.5));
        assert_eq!((wave.peak(0.0, 9.0), wave.peak(3.0, 4.0), wave.peak(-1.0, 0.2)), (0.5, 0.0, 0.0));
    }
}
