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

pub struct Preview {
    shared: Arc<Shared>,
    rx: Receiver<Done>,
    generation: u64,
    key: Option<(u64, Quality)>,
    cache: BTreeMap<i64, Picture>,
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
        Preview { shared, rx, generation: 0, key: None, cache: BTreeMap::new(), late: None, texture: None, shown: None, shown_image: None, stamp: 0, last_ms: 0.0, last_gpu: false, workers }
    }

    /// Indique le contenu à rendre ; `revision` change à chaque modification du projet.
    pub fn set_content(&mut self, revision: u64, quality: Quality, project: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        if self.key == Some((revision, quality)) {
            return;
        }
        self.key = Some((revision, quality));
        self.generation += 1;
        self.cache.clear();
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

    /// Récupère les images terminées et demande `frames` (dans l'ordre de priorité).
    pub fn request(&mut self, frames: &[i64]) {
        while let Ok(done) = self.rx.try_recv() {
            self.last_ms = done.millis;
            self.last_gpu = done.on_gpu;
            if done.generation == self.generation {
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
        let wanted: Vec<i64> = frames.iter().copied().filter(|f| !self.cache.contains_key(f)).collect();
        let mut jobs = self.shared.jobs.lock().expect("file de rendu");
        if jobs.wanted != wanted {
            jobs.wanted = wanted;
            self.shared.cv.notify_all();
        }
    }

    /// Texture de l'image `frame`, ou à défaut de la plus proche déjà rendue avant elle.
    pub fn texture(&mut self, ctx: &egui::Context, frame: i64) -> Option<&egui::TextureHandle> {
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
                self.shown_image = Some(image.clone());
                self.stamp += 1;
                match &mut self.texture {
                    Some(t) => t.set(image.0, egui::TextureOptions::LINEAR),
                    None => self.texture = Some(ctx.load_texture("apercu", image.0, egui::TextureOptions::LINEAR)),
                }
                self.shown = Some((g, k));
            }
        }
        self.texture.as_ref()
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
        self.cache.contains_key(&frame)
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
