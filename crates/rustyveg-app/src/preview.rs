//! Aperçu vidéo : des fils de rendu en arrière-plan, un cache d'images et du pré-calcul.
//!
//! L'interface ne rend jamais elle-même : elle demande des numéros d'image (celle du curseur,
//! plus les suivantes pendant la lecture) et affiche la plus récente disponible. Une
//! modification du projet ouvre une nouvelle « génération » : les images obsolètes sortent du
//! cache, mais restent affichées jusqu'à l'arrivée des nouvelles (pas de clignotement). Pendant
//! un glisser, le projet change à chaque mouvement de souris : la dernière image terminée, même
//! d'une génération à peine dépassée, s'affiche aussitôt, pour que l'aperçu suive le geste.
//!
//! Projet HDR : l'écran de l'éditeur est SDR, les hautes lumières au-delà du blanc y sont donc
//! ramenées en douceur ([`Hdr::to_sdr`]). Chaque image rendue garde en plus son « signal » —
//! la luminance de chaque composante sur l'échelle PQ —, que lisent les oscilloscopes et les
//! zébras : ils mesurent l'image exportée, pas l'aperçu adouci.
//!
//! Les images sont calculées sur la carte graphique quand elle est disponible ([`crate::gpu`]),
//! sinon sur le processeur : le résultat est le même.
//!
//! Aperçu en RAM (Maj+B, comme Vegas) : toutes les images d'un passage sont calculées d'avance,
//! à la qualité de l'aperçu, et gardées en mémoire ; la lecture les reprend telles quelles, sans
//! à-coups même quand une image prend plus que sa durée à calculer. La moindre modification du
//! projet (ou de la qualité) les efface.

use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use rveg_engine::{Project, Quality, Runtime};
use rveg_video::color::Hdr;
use rveg_video::{Frame, Rgba};
use eframe::egui;

struct Snapshot {
    project: Arc<Project>,
    rt: Arc<Runtime>,
    quality: Quality,
    generation: u64,
}

#[derive(Default)]
struct Jobs {
    snapshot: Option<Arc<Snapshot>>,
    wanted: Vec<i64>,
    in_flight: HashSet<i64>,
    quit: bool,
}

struct Shared {
    jobs: Mutex<Jobs>,
    cv: Condvar,
}

use crate::gpu::{self, Picture};

struct Done {
    generation: u64,
    frame: i64,
    image: Picture,
    millis: f32,
    on_gpu: bool,
}

/// Pixels RVB 8 bits à montrer sur l'écran (SDR) de l'éditeur : en HDR, hautes lumières adoucies.
pub fn display_rgb(frame: &Frame, hdr: Option<&Hdr>) -> Vec<u8> {
    let Some(h) = hdr else { return frame.to_rgb8(Rgba::BLACK) };
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let mut out = Vec::with_capacity(frame.pixels().len() * 3);
    for p in frame.pixels() {
        // Composé sur du noir : les couleurs prémultipliées telles quelles.
        let c = h.to_sdr([p.r, p.g, p.b]);
        out.extend_from_slice(&[q(c[0]), q(c[1]), q(c[2])]);
    }
    out
}

/// Image affichable (8 bits) d'une image rendue.
pub fn display_image(frame: &Frame, hdr: Option<&Hdr>) -> egui::ColorImage {
    egui::ColorImage::from_rgb([frame.width() as usize, frame.height() as usize], &display_rgb(frame, hdr))
}

/// Signal d'une image HDR pour les oscilloscopes : la luminance de chaque composante (cd/m²)
/// sur l'échelle PQ (0..255 = 0..10 000 cd/m²), écrêtée à la crête comme à l'export.
pub fn signal_image(frame: &Frame, h: &Hdr) -> egui::ColorImage {
    const N: usize = 2048;
    let top = h.peak_value();
    let lut: Vec<u8> = (0..N).map(|i| (Hdr::pq_signal(Hdr::nits(i as f32 / (N - 1) as f32 * top)) * 255.0 + 0.5) as u8).collect();
    let code = |v: f32| lut[((v / top).clamp(0.0, 1.0) * (N - 1) as f32 + 0.5) as usize];
    let pixels = frame.pixels().iter().map(|p| egui::Color32::from_rgb(code(p.r), code(p.g), code(p.b))).collect();
    egui::ColorImage::new([frame.width() as usize, frame.height() as usize], pixels)
}

/// Images d'un aperçu en RAM : celles de `first..=last` sur une grille de `step` images (une
/// sur 9 à 1000 im/s : l'écran n'en montre pas plus), comme pendant la lecture.
struct Ram {
    first: i64,
    /// Dernière image du passage (comprise) ; avancée si la mémoire allouée ne suffit pas.
    last: i64,
    step: i64,
    frames: BTreeMap<i64, Picture>,
    bytes: usize,
    budget: usize,
    /// La mémoire allouée a manqué : le passage a été raccourci.
    full: bool,
    /// Arrêté avant la fin (Maj+B pendant le calcul).
    stopped: bool,
}

/// Où en est l'aperçu en RAM.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RamStatus {
    pub first: i64,
    pub last: i64,
    /// Images prêtes, sur combien.
    pub ready: usize,
    pub total: usize,
    pub bytes: usize,
    /// Calcul en cours.
    pub building: bool,
    /// Passage raccourci faute de mémoire.
    pub full: bool,
    /// Passage raccourci : mémoire pleine, ou calcul arrêté avant la fin.
    pub cut: bool,
}

/// Mémoire d'une image prête (pixels affichés, et signal HDR s'il y en a un).
fn picture_bytes(p: &Picture) -> usize {
    let size = |i: &egui::ColorImage| i.pixels().len() * 4;
    size(&p.0) + p.1.as_ref().map_or(0, size)
}

impl Ram {
    fn new(first: i64, last: i64, step: i64, budget: usize) -> Ram {
        let step = step.max(1);
        let first = first.div_euclid(step) * step;
        Ram { first, last: last.max(first), step, frames: BTreeMap::new(), bytes: 0, budget, full: false, stopped: false }
    }

    /// Les images du passage, dans l'ordre.
    fn grid(&self) -> impl Iterator<Item = i64> + use<> {
        (self.first..=self.last).step_by(self.step as usize)
    }

    fn total(&self) -> usize {
        ((self.last - self.first) / self.step + 1) as usize
    }

    fn add(&mut self, frame: i64, image: &Picture) {
        if frame < self.first || frame > self.last || (frame - self.first) % self.step != 0 || self.frames.contains_key(&frame) {
            return;
        }
        let size = picture_bytes(image);
        if self.bytes + size > self.budget {
            // Mémoire pleine : on garde le début d'un seul tenant.
            self.full = true;
            self.cut_to_ready();
            return;
        }
        self.bytes += size;
        self.frames.insert(frame, image.clone());
    }

    /// Le passage s'arrête à sa dernière image prête d'un seul tenant depuis le début.
    fn cut_to_ready(&mut self) {
        let mut end = self.first - self.step;
        while end + self.step <= self.last && self.frames.contains_key(&(end + self.step)) {
            end += self.step;
        }
        self.last = end;
        self.frames.retain(|f, _| *f <= end);
        self.bytes = self.frames.values().map(picture_bytes).sum();
    }

    fn building(&self) -> bool {
        !self.stopped && !self.full && self.frames.len() < self.total()
    }

    /// Image à montrer pour `frame` : celle de la grille juste avant (ou elle-même).
    fn get(&self, frame: i64) -> Option<(i64, &Picture)> {
        if frame < self.first || frame >= self.last + self.step {
            return None;
        }
        self.frames.range(..=frame).next_back().filter(|(k, _)| frame - **k < self.step).map(|(k, p)| (*k, p))
    }
}

/// Mémoire allouée à l'aperçu en RAM : la moitié de la mémoire libre, entre 256 Mo et 16 Go.
pub fn ram_budget() -> usize {
    (os::available_memory().unwrap_or(4 << 30) / 2).clamp(256 << 20, 16 << 30)
}

#[cfg(windows)]
mod os {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }

    /// Mémoire physique libre (octets).
    pub fn available_memory() -> Option<usize> {
        let mut s = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, memory_load: 0, total_phys: 0, avail_phys: 0, total_page_file: 0, avail_page_file: 0, total_virtual: 0, avail_virtual: 0, avail_extended_virtual: 0 };
        // SAFETY : MEMORYSTATUSEX valide, sa taille renseignée comme l'exige Windows.
        (unsafe { GlobalMemoryStatusEx(&mut s) } != 0).then_some(s.avail_phys as usize)
    }
}

#[cfg(not(windows))]
mod os {
    pub fn available_memory() -> Option<usize> {
        None
    }
}

pub struct Preview {
    shared: Arc<Shared>,
    rx: Receiver<Done>,
    generation: u64,
    key: Option<(u64, Quality)>,
    cache: BTreeMap<i64, Picture>,
    /// Aperçu en RAM (Maj+B) de la génération courante.
    ram: Option<Ram>,
    /// Dernière image terminée d'une génération dépassée : (génération, image, pixels).
    late: Option<(u64, i64, Picture)>,
    texture: Option<egui::TextureHandle>,
    shown: Option<(u64, i64)>,
    /// Copie de l'image affichée (oscilloscopes, pipette) et son numéro, qui change avec elle.
    shown_image: Option<Picture>,
    stamp: u64,
    /// Durée du dernier rendu (ms), pour l'affichage.
    pub last_ms: f32,
    /// Le dernier rendu s'est-il fait sur la carte graphique ?
    pub last_gpu: bool,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Preview {
    pub fn new(ctx: &egui::Context, gpu: gpu::Shared) -> Preview {
        let shared = Arc::new(Shared { jobs: Mutex::new(Jobs::default()), cv: Condvar::new() });
        let (tx, rx) = channel();
        let n = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        let workers = (0..n)
            .map(|i| {
                let (shared, tx, ctx, gpu) = (shared.clone(), tx.clone(), ctx.clone(), gpu.clone());
                std::thread::Builder::new().name(format!("apercu-{i}")).spawn(move || worker(&shared, &tx, &ctx, &gpu)).expect("fil de rendu")
            })
            .collect();
        Preview { shared, rx, generation: 0, key: None, cache: BTreeMap::new(), ram: None, late: None, texture: None, shown: None, shown_image: None, stamp: 0, last_ms: 0.0, last_gpu: false, workers }
    }

    /// Indique le contenu à rendre ; `revision` change à chaque modification du projet.
    pub fn set_content(&mut self, revision: u64, quality: Quality, project: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        if self.key == Some((revision, quality)) {
            return;
        }
        self.key = Some((revision, quality));
        self.generation += 1;
        self.cache.clear();
        self.ram = None;
        let (project, rt) = project();
        let mut jobs = self.shared.jobs.lock().expect("file de rendu");
        jobs.snapshot = Some(Arc::new(Snapshot { project, rt, quality, generation: self.generation }));
        jobs.in_flight.clear();
        self.shared.cv.notify_all();
    }

    /// Recalcule les images (même contenu : celles à l'écran restent jusqu'aux nouvelles).
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Aperçu en RAM des images `first..=last`, une toutes les `step` (au plus `budget` octets),
    /// à calculer avec la qualité courante ; celles déjà prêtes sont reprises.
    pub fn build_ram(&mut self, first: i64, last: i64, step: i64, budget: usize) {
        let mut ram = Ram::new(first, last, step, budget);
        for (f, image) in self.cache.range(ram.first..=ram.last) {
            ram.add(*f, image);
        }
        self.ram = Some(ram);
    }

    /// Arrête le calcul de l'aperçu en RAM : le début prêt d'un seul tenant reste.
    pub fn stop_ram(&mut self) {
        if let Some(ram) = &mut self.ram {
            ram.stopped = true;
            ram.cut_to_ready();
        }
    }

    /// Libère l'aperçu en RAM.
    pub fn clear_ram(&mut self) {
        self.ram = None;
    }

    pub fn ram_status(&self) -> Option<RamStatus> {
        self.ram.as_ref().map(|r| RamStatus { first: r.first, last: r.last, ready: r.frames.len(), total: r.total(), bytes: r.bytes, building: r.building(), full: r.full, cut: r.full || r.stopped })
    }

    /// Récupère les images terminées et demande `frames` (dans l'ordre de priorité).
    pub fn request(&mut self, frames: &[i64]) {
        while let Ok(done) = self.rx.try_recv() {
            self.last_ms = done.millis;
            self.last_gpu = done.on_gpu;
            if done.generation == self.generation {
                if let Some(ram) = &mut self.ram {
                    ram.add(done.frame, &done.image);
                }
                self.cache.insert(done.frame, done.image);
            } else if self.late.as_ref().is_none_or(|(g, _, _)| done.generation >= *g) {
                self.late = Some((done.generation, done.frame, done.image));
            }
        }
        // On garde un peu d'avance et de recul autour des images demandées (espacées à haute
        // cadence : une sur 9 à 1000 im/s).
        if let (Some(&first), Some(&last)) = (frames.first(), frames.last()) {
            let span = last - first;
            let keep = (first - 30.max(span / 4))..=(first + 120.max(span + 1));
            self.cache.retain(|k, _| keep.contains(k));
        }
        let ram = self.ram.as_ref();
        let in_ram = |f: &i64| ram.is_some_and(|r| r.get(*f).is_some());
        let mut wanted: Vec<i64> = frames.iter().copied().filter(|f| !self.cache.contains_key(f) && !in_ram(f)).collect();
        // Aperçu en RAM : après les images demandées, la suite du passage, quelques-unes
        // d'avance pour chaque fil de rendu.
        if let Some(r) = ram.filter(|r| r.building()) {
            let ahead: Vec<i64> = r.grid().filter(|f| !r.frames.contains_key(f) && !wanted.contains(f)).take(2 * self.workers.len()).collect();
            wanted.extend(ahead);
        }
        let mut jobs = self.shared.jobs.lock().expect("file de rendu");
        if jobs.wanted != wanted {
            jobs.wanted = wanted;
            self.shared.cv.notify_all();
        }
    }

    /// Texture de l'image `frame`, ou à défaut de la plus proche déjà rendue avant elle.
    pub fn texture(&mut self, ctx: &egui::Context, frame: i64) -> Option<&egui::TextureHandle> {
        // Aperçu en RAM : l'image déjà prête.
        if let Some((k, image)) = self.ram.as_ref().and_then(|r| r.get(frame)) {
            if self.shown != Some((self.generation, k)) {
                let image = image.clone();
                self.show_image(ctx, image, (self.generation, k));
            }
            return self.texture.as_ref();
        }
        let best = self.cache.range(..=frame).next_back().map(|(k, _)| *k).or_else(|| self.cache.keys().next().copied());
        // L'image exacte de la génération courante d'abord ; sinon une image juste dépassée de
        // cette position, si elle est plus récente que celle à l'écran (glisser en cours).
        let late = self.late.as_ref().filter(|(g, f, _)| *f == frame && self.shown.is_none_or(|(sg, _)| *g > sg)).map(|(g, f, _)| (*g, *f));
        let pick = match (best, late) {
            (Some(k), _) if k == frame => Some((self.generation, k)),
            (_, Some(l)) => Some(l),
            (Some(k), None) => Some((self.generation, k)),
            (None, None) => None,
        };
        if let Some((g, k)) = pick {
            if self.shown != Some((g, k)) {
                let image = if g == self.generation { self.cache[&k].clone() } else { self.late.as_ref().map(|(_, _, i)| i.clone()).expect("image tardive") };
                self.show_image(ctx, image, (g, k));
            }
        }
        self.texture.as_ref()
    }

    /// Met `image` à l'écran ; `key` : sa génération et son numéro.
    fn show_image(&mut self, ctx: &egui::Context, image: Picture, key: (u64, i64)) {
        self.shown_image = Some(image.clone());
        self.stamp += 1;
        match &mut self.texture {
            Some(t) => t.set(image.0, egui::TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("apercu", image.0, egui::TextureOptions::LINEAR)),
        }
        self.shown = Some(key);
    }

    /// Image affichée et son numéro (il change à chaque nouvelle image).
    pub fn shown(&self) -> Option<(u64, &egui::ColorImage)> {
        self.shown_image.as_ref().map(|i| (self.stamp, &i.0))
    }

    /// Signal HDR de l'image affichée (luminances sur l'échelle PQ) ; `None` en SDR.
    pub fn shown_signal(&self) -> Option<&egui::ColorImage> {
        self.shown_image.as_ref().and_then(|i| i.1.as_ref())
    }

    /// L'image `frame` de la génération courante est-elle prête ?
    pub fn is_ready(&self, frame: i64) -> bool {
        self.cache.contains_key(&frame) || self.ram.as_ref().is_some_and(|r| r.frames.contains_key(&frame))
    }

    /// L'image `frame` est-elle dans l'aperçu en RAM (lecture sans calcul) ?
    pub fn in_ram(&self, frame: i64) -> bool {
        self.ram.as_ref().is_some_and(|r| r.get(frame).is_some())
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.shared.jobs.lock().expect("file de rendu").quit = true;
        self.shared.cv.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn worker(shared: &Shared, tx: &Sender<Done>, ctx: &egui::Context, gpu: &gpu::Shared) {
    loop {
        let (snap, frame) = {
            let mut jobs = shared.jobs.lock().expect("file de rendu");
            loop {
                if jobs.quit {
                    return;
                }
                let next = jobs.wanted.iter().copied().find(|f| !jobs.in_flight.contains(f));
                if let (Some(f), Some(snap)) = (next, jobs.snapshot.clone()) {
                    jobs.in_flight.insert(f);
                    break (snap, f);
                }
                jobs = shared.cv.wait(jobs).expect("file de rendu");
            }
        };
        let t0 = Instant::now();
        // Le flou de mouvement est appliqué quand la qualité le demande.
        let (image, on_gpu) = gpu.render_display(&snap.project, &snap.rt, frame, snap.quality);
        let millis = t0.elapsed().as_secs_f32() * 1000.0;
        // Envoyer avant de libérer la place : l'interface ne redemandera pas une image en route.
        if tx.send(Done { generation: snap.generation, frame, image, millis, on_gpu }).is_err() {
            return;
        }
        {
            let mut jobs = shared.jobs.lock().expect("file de rendu");
            if jobs.snapshot.as_ref().is_some_and(|s| s.generation == snap.generation) {
                jobs.in_flight.remove(&frame);
                jobs.wanted.retain(|f| *f != frame);
            }
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Image de 10 × 10 : 400 octets.
    fn picture() -> Picture {
        (egui::ColorImage::filled([10, 10], egui::Color32::WHITE), None)
    }

    #[test]
    fn ram_fills_its_span_and_serves_every_frame_of_the_grid() {
        // 1000 im/s : une image sur 9, la grille partant d'un multiple de 9.
        let mut ram = Ram::new(20, 60, 9, usize::MAX);
        assert_eq!(ram.first, 18);
        assert_eq!(ram.grid().collect::<Vec<_>>(), [18, 27, 36, 45, 54]);
        assert_eq!(ram.total(), 5);
        for f in ram.grid().collect::<Vec<_>>() {
            assert!(ram.building());
            ram.add(f, &picture());
        }
        assert!(!ram.building());
        // Hors grille ou hors passage : rien n'est gardé.
        ram.add(19, &picture());
        ram.add(90, &picture());
        assert_eq!(ram.frames.len(), 5);
        assert_eq!(ram.bytes, 5 * 400);
        // Chaque image lue prend celle de la grille juste avant.
        assert_eq!(ram.get(18).map(|(k, _)| k), Some(18));
        assert_eq!(ram.get(26).map(|(k, _)| k), Some(18));
        assert_eq!(ram.get(62).map(|(k, _)| k), Some(54));
        assert_eq!(ram.get(63).map(|(k, _)| k), None);
        assert_eq!(ram.get(17).map(|(k, _)| k), None);
    }

    #[test]
    fn ram_full_keeps_the_ready_start_of_the_span() {
        // Place pour 3 images : la 4e déborde.
        let mut ram = Ram::new(0, 9, 1, 3 * 400);
        // Les fils de rendu finissent dans le désordre : 0, 1, 3, puis 2 ne tient plus.
        for f in [0, 1, 3] {
            ram.add(f, &picture());
        }
        ram.add(2, &picture());
        assert!(ram.full);
        assert!(!ram.building());
        assert_eq!(ram.last, 1, "le passage s'arrête à la dernière image prête d'un seul tenant");
        assert_eq!(ram.frames.keys().copied().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(ram.bytes, 2 * 400);
        assert!(ram.get(2).is_none());
    }

    #[test]
    fn stopped_ram_keeps_what_is_ready() {
        let mut ram = Ram::new(0, 99, 1, usize::MAX);
        for f in [0, 1, 2, 5] {
            ram.add(f, &picture());
        }
        ram.stopped = true;
        ram.cut_to_ready();
        assert!(!ram.building());
        assert_eq!(ram.last, 2);
        assert_eq!(ram.total(), 3);
        assert_eq!(ram.frames.len(), 3);
    }
}
