//! The waveforms shown: on the timeline, in the media panel, in the source viewer. A sound kept on
//! the disk has its own there; the others are read in the background. The interface never waits.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

use eframe::egui;
use rveg_audio::{AudioSource, Outline};

struct Wave {
    /// Held weakly: its address is not given to another sound as long as its waveform is here.
    src: Weak<dyn AudioSource>,
    outline: Option<Arc<Outline>>,
    /// Being read, for the first time or again.
    waiting: bool,
}

/// What to read: the sound, and whether what it keeps is to be ignored.
type Job = (Arc<dyn AudioSource>, bool, egui::Context);

/// By the address of the sound.
static WAVES: LazyLock<Mutex<HashMap<usize, Wave>>> = LazyLock::new(Mutex::default);

fn waves() -> MutexGuard<'static, HashMap<usize, Wave>> {
    WAVES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Two at a time: a long one does not hold the others back.
static JOBS: LazyLock<Sender<Job>> = LazyLock::new(|| {
    let (tx, rx) = channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..2 {
        let rx: Arc<Mutex<Receiver<Job>>> = rx.clone();
        let _ = std::thread::Builder::new().name(format!("waveforms-{i}")).spawn(move || {
            loop {
                let job = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                let Ok((src, afresh, ctx)) = job else { return };
                let outline = src.outline().filter(|_| !afresh).or_else(|| Outline::of(src.as_ref()));
                if let Some(wave) = waves().get_mut(&key(&src)) {
                    (wave.outline, wave.waiting) = (outline.map(Arc::new), false);
                }
                ctx.request_repaint();
            }
        });
    }
    tx
});

fn key(src: &Arc<dyn AudioSource>) -> usize {
    Arc::as_ptr(src) as *const () as usize
}

/// The waveform of a sound if it is ready; otherwise it is asked for. `None` too for an endless
/// sound, or one of several days.
pub fn get(ctx: &egui::Context, src: &Arc<dyn AudioSource>) -> Option<Arc<Outline>> {
    const LONGEST: f64 = 48.0 * 3600.0;
    if src.duration()?.seconds() > LONGEST {
        return None;
    }
    let mut waves = waves();
    if let Some(wave) = waves.get(&key(src)) {
        return wave.outline.clone();
    }
    waves.retain(|_, w| w.src.strong_count() > 0);
    waves.insert(key(src), Wave { src: Arc::downgrade(src), outline: None, waiting: true });
    let _ = JOBS.send((src.clone(), false, ctx.clone()));
    None
}

/// Waveforms are still being read.
pub fn are_waited_for() -> bool {
    waves().values().any(|w| w.waiting && w.src.strong_count() > 0)
}

/// Makes them all again from their sounds, whatever these keep.
pub fn rebuild(ctx: &egui::Context) {
    for wave in waves().values_mut() {
        if let Some(src) = wave.src.upgrade() {
            wave.waiting = true;
            let _ = JOBS.send((src, true, ctx.clone()));
        }
    }
}

/// Draws the sound heard between `from` and `to` (s) across `rect`, both sides of its middle.
pub fn paint(painter: &egui::Painter, rect: egui::Rect, wave: &Outline, (from, to): (f64, f64), color: egui::Color32) {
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

    /// A sound that keeps a waveform, which is not its own.
    #[derive(Debug)]
    struct Kept(rveg_audio::source::Clip);

    impl AudioSource for Kept {
        fn sample_rate(&self) -> u32 {
            self.0.sample_rate
        }
        fn channels(&self) -> usize {
            self.0.channels()
        }
        fn duration(&self) -> Option<rveg_core::Time> {
            self.0.duration()
        }
        fn read(&self, start: i64, out: &mut rveg_audio::AudioBuffer) {
            self.0.read(start, out);
        }
        fn outline(&self) -> Option<Outline> {
            Some(Outline::new(48_000, vec![[-8192, 8192]; 10]))
        }
    }

    #[test]
    fn a_waveform_kept_with_the_sound_is_taken_until_it_is_rebuilt() {
        let ctx = egui::Context::default();
        let mut data = rveg_audio::AudioBuffer::new(1, 2560);
        data.channel_mut(0).fill(0.25);
        let src: Arc<dyn AudioSource> = Arc::new(Kept(rveg_audio::source::Clip { sample_rate: 48_000, data }));
        let wait = || {
            // Those of the other tests may come first.
            for _ in 0..6000 {
                if waves().get(&key(&src)).is_some_and(|w| !w.waiting) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            get(&ctx, &src).expect("read").extent(0, 10)
        };
        assert!(get(&ctx, &src).is_none());
        assert_eq!(wait(), (-0.5, 0.5));
        rebuild(&ctx);
        assert_eq!(wait(), (0.0, 0.25));
    }
}
