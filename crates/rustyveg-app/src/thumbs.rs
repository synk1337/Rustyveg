//! Thumbnails of the timeline and of the media panel, computed in the background.
//!
//! A thumbnail of a video file requires decoding (launching FFmpeg): on the interface thread,
//! every scroll would make it stutter. Requests go onto a stack (most recent first: what is on
//! screen now), handled by two threads; the interface shows the thumbnails as they arrive.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, Weak};

use rveg_video::{Rgba, VideoSource};
use eframe::egui;

/// (source, frame): the source is identified by the address of its `Arc`.
pub type Key = (usize, i64);

struct Job {
    key: Key,
    src: Arc<dyn VideoSource>,
    size: (u32, u32),
    ctx: egui::Context,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    quit: bool,
}

pub struct Thumbs {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    done: Receiver<(Key, u32, egui::ColorImage)>,
    /// With the height that was asked for.
    textures: HashMap<Key, (egui::TextureHandle, u32)>,
    pending: HashSet<Key>,
    /// The sources met: as long as this reference is kept, no other source gets their address.
    sources: HashMap<usize, Weak<dyn VideoSource>>,
}

/// Pending requests beyond which the oldest ones (off screen) are dropped.
const MAX_QUEUE: usize = 64;
const MAX_TEXTURES: usize = 3000;

impl Default for Thumbs {
    fn default() -> Self {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, done) = channel();
        for i in 0..2 {
            let (queue, tx): (_, Sender<_>) = (queue.clone(), tx.clone());
            let _ = std::thread::Builder::new().name(format!("thumbnails-{i}")).spawn(move || work(&queue, &tx));
        }
        Thumbs { queue, done, textures: HashMap::new(), pending: HashSet::new(), sources: HashMap::new() }
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
        cv.notify_all();
    }
}

fn work(queue: &(Mutex<Queue>, Condvar), tx: &Sender<(Key, u32, egui::ColorImage)>) {
    let (lock, cv) = queue;
    loop {
        let job = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if q.quit {
                    return;
                }
                if let Some(job) = q.jobs.pop() {
                    break job;
                }
                q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let (w, h) = job.size;
        let f = job.src.thumbnail(job.key.1, w, h);
        let rgb = f.to_rgb8(Rgba::BLACK);
        let img = egui::ColorImage::from_rgb([f.width() as usize, f.height() as usize], &rgb);
        if tx.send((job.key, h, img)).is_err() {
            return;
        }
        job.ctx.request_repaint();
    }
}

impl Thumbs {
    /// Stores the thumbnails that have arrived; call once per displayed frame.
    pub fn receive(&mut self, ctx: &egui::Context) {
        while let Ok((key, height, img)) = self.done.try_recv() {
            self.pending.remove(&key);
            self.textures.insert(key, (ctx.load_texture("thumbnail", img, egui::TextureOptions::LINEAR), height));
        }
        if self.textures.len() > MAX_TEXTURES {
            self.textures.clear();
        }
        // The thumbnails of the media closed since.
        if self.sources.values().any(|s| s.strong_count() == 0) {
            self.sources.retain(|_, s| s.strong_count() > 0);
            let sources = &self.sources;
            self.textures.retain(|(source, _), _| sources.contains_key(source));
        }
    }

    /// The thumbnail if it is ready; otherwise it is requested. One that has become too small (a track
    /// made taller) is shown until its larger one is there.
    pub fn get(&mut self, ctx: &egui::Context, src: &Arc<dyn VideoSource>, index: i64, size: (u32, u32)) -> Option<&egui::TextureHandle> {
        let key = (Arc::as_ptr(src) as *const () as usize, index);
        self.sources.entry(key.0).or_insert_with(|| Arc::downgrade(src));
        if self.textures.get(&key).is_none_or(|(_, height)| height * 4 < size.1 * 3) && self.pending.insert(key) {
            let (lock, cv) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.jobs.push(Job { key, src: src.clone(), size, ctx: ctx.clone() });
            if q.jobs.len() > MAX_QUEUE {
                let excess = q.jobs.len() - MAX_QUEUE;
                let stale: Vec<Job> = q.jobs.drain(..excess).collect();
                for j in stale {
                    self.pending.remove(&j.key);
                }
            }
            cv.notify_one();
        }
        self.textures.get(&key).map(|t| &t.0)
    }

    /// The thumbnail, or while it is computed, the nearest one already there.
    pub fn nearest(&mut self, ctx: &egui::Context, src: &Arc<dyn VideoSource>, index: i64, size: (u32, u32)) -> Option<&egui::TextureHandle> {
        let mut key = (Arc::as_ptr(src) as *const () as usize, index);
        if self.get(ctx, src, index, size).is_none() {
            key = self.textures.keys().filter(|k| k.0 == key.0).min_by_key(|k| k.1.abs_diff(index)).copied()?;
        }
        self.textures.get(&key).map(|t| &t.0)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_thumbnail_becomes_larger_with_its_track() {
        let (ctx, mut thumbs) = (egui::Context::default(), Thumbs::default());
        let p = rveg_engine::demo::build();
        let media = p.video_tracks.iter().flat_map(|t| &t.events).next().unwrap().media;
        let rt = rveg_engine::Runtime::for_project(&p);
        let src = rt.video(media);
        let mut height = |asked: u32, wanted: usize| {
            let start = Instant::now();
            loop {
                thumbs.receive(&ctx);
                let there = thumbs.get(&ctx, &src, 0, (asked * 16 / 9, asked)).map(|t| t.resolution()[1]);
                if there == Some(wanted) || start.elapsed() > Duration::from_secs(20) {
                    return (there, thumbs.pending.len());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        assert_eq!(height(40, 40), (Some(40), 0));
        // Hardly taller, or shorter: the same one.
        assert_eq!(height(50, 40), (Some(40), 0));
        assert_eq!(height(20, 40), (Some(40), 0));
        assert_eq!(height(160, 160), (Some(160), 0));
    }
}
