//! Vignettes de la timeline, calculées en arrière-plan.
//!
//! Une vignette d'un fichier vidéo demande un décodage (un lancement de FFmpeg) : sur le fil de
//! l'interface, chaque défilement la ferait saccader. Les demandes vont dans une pile (la plus
//! récente d'abord : ce qui est à l'écran maintenant) traitée par deux fils ; l'interface affiche
//! les vignettes à mesure qu'elles arrivent.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use rveg_video::{Rgba, VideoSource};
use eframe::egui;

/// (source, image) : la source est identifiée par l'adresse de son `Arc`.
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
    done: Receiver<(Key, egui::ColorImage)>,
    textures: HashMap<Key, egui::TextureHandle>,
    pending: HashSet<Key>,
}

/// Demandes en attente au-delà desquelles les plus anciennes (hors écran) sont oubliées.
const MAX_QUEUE: usize = 64;
const MAX_TEXTURES: usize = 3000;

impl Default for Thumbs {
    fn default() -> Self {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, done) = channel();
        for i in 0..2 {
            let (queue, tx): (_, Sender<_>) = (queue.clone(), tx.clone());
            let _ = std::thread::Builder::new().name(format!("vignettes-{i}")).spawn(move || work(&queue, &tx));
        }
        Thumbs { queue, done, textures: HashMap::new(), pending: HashSet::new() }
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
        cv.notify_all();
    }
}

fn work(queue: &(Mutex<Queue>, Condvar), tx: &Sender<(Key, egui::ColorImage)>) {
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
        if tx.send((job.key, img)).is_err() {
            return;
        }
        job.ctx.request_repaint();
    }
}

impl Thumbs {
    /// Range les vignettes arrivées ; à appeler une fois par image affichée.
    pub fn receive(&mut self, ctx: &egui::Context) {
        while let Ok((key, img)) = self.done.try_recv() {
            self.pending.remove(&key);
            self.textures.insert(key, ctx.load_texture("vignette", img, egui::TextureOptions::LINEAR));
        }
        if self.textures.len() > MAX_TEXTURES {
            self.textures.clear();
        }
    }

    /// La vignette si elle est prête ; sinon elle est demandée.
    pub fn get(&mut self, ctx: &egui::Context, src: &Arc<dyn VideoSource>, index: i64, size: (u32, u32)) -> Option<&egui::TextureHandle> {
        let key = (Arc::as_ptr(src) as *const () as usize, index);
        if !self.textures.contains_key(&key) && self.pending.insert(key) {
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
        self.textures.get(&key)
    }
}
