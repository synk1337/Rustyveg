//! Fenêtre « Exporter la vidéo » : format, qualité, fichier, puis avancement.
//!
//! L'export tourne dans un fil à part sur une copie du projet : l'interface reste fluide et on
//! peut continuer à monter (les changements ne touchent pas le film en cours d'export).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use rveg_engine::export::{EncodeOptions, Progress, Report, VideoCodec};
use rveg_core::Time;
use rveg_engine::{Project, Quality, Runtime};

use crate::app::{State, fps_label};
use crate::gpu;

struct Job {
    progress: Arc<Progress>,
    handle: JoinHandle<Result<Report, String>>,
    path: PathBuf,
    started: Instant,
    /// Moteur au départ de l'export (« carte graphique » ou « processeur »).
    engine: &'static str,
}

pub struct ExportDialog {
    pub open: bool,
    codec: VideoCodec,
    crf: u8,
    path: Option<PathBuf>,
    /// N'exporter que la région de rendu tracée sur la timeline.
    only_region: bool,
    job: Option<Job>,
    result: Option<Result<(PathBuf, Report), String>>,
    /// Carte graphique de l'éditeur : l'export s'en sert quand elle est choisie.
    pub gpu: gpu::Shared,
}

impl Default for ExportDialog {
    fn default() -> Self {
        ExportDialog { open: false, codec: VideoCodec::H264, crf: 18, path: None, only_region: false, job: None, result: None, gpu: gpu::Shared::default() }
    }
}

fn quality_label(crf: u8) -> &'static str {
    match crf {
        0..=15 => "très haute",
        16..=20 => "haute (conseillée)",
        21..=24 => "normale",
        _ => "légère",
    }
}

impl ExportDialog {
    pub fn with_gpu(gpu: gpu::Shared) -> ExportDialog {
        ExportDialog { gpu, ..ExportDialog::default() }
    }

    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// Ouvre la fenêtre, avec un nom de fichier proposé d'après le projet.
    pub fn open(&mut self, st: &State) {
        self.open = true;
        if self.job.is_none() {
            self.result = None;
            // Une région tracée sur la timeline : c'est elle qu'on veut exporter, a priori.
            self.only_region = st.region.is_some();
        }
        self.fit_output(st);
        if self.path.is_none() {
            let stem = st.doc.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| st.doc.title(), |s| s.to_string_lossy().into_owned());
            let dir = st.doc.path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Videos")));
            self.path = dir.map(|d| d.join(format!("{stem}.{}", self.codec.extension())));
        }
    }

    /// Un projet HDR ne s'exporte pas en H.264 : on passe en HEVC.
    fn fit_output(&mut self, st: &State) {
        if st.doc.project.settings.hdr.is_some() && !self.codec.supports_hdr() {
            self.codec = VideoCodec::Hevc;
            if let Some(p) = &mut self.path {
                p.set_extension(self.codec.extension());
            }
        }
    }

    /// Lance l'export vers `path` (utilisé aussi par le mode de vérification automatique).
    pub fn start(&mut self, path: PathBuf, project: Arc<Project>, rt: Arc<Runtime>, range: Option<(Time, Time)>) {
        if self.job.is_some() {
            return;
        }
        if project.settings.hdr.is_some() && !self.codec.supports_hdr() {
            self.codec = VideoCodec::Hevc;
        }
        let progress = Arc::new(Progress::default());
        let opts = EncodeOptions { codec: self.codec, crf: self.crf, ..Default::default() };
        let (p, out, gpu) = (progress.clone(), path.clone(), self.gpu.clone());
        let engine = if gpu.get().is_some() { "carte graphique" } else { "processeur" };
        // Chaque image passe par la carte si elle est choisie et prête, sinon par le processeur.
        let render = move || rveg_engine::export::export_with(&project, &rt, &out, &opts, range, &p, &|i| gpu.render_frame(&project, &rt, i, Quality::FULL).0);
        let handle = std::thread::Builder::new().name("export".into()).spawn(render).expect("fil d'export");
        self.result = None;
        self.path = Some(path.clone());
        self.job = Some(Job { progress, handle, path, started: Instant::now(), engine });
    }

    /// Affiche la fenêtre ; `snapshot` fournit la copie du projet à exporter.
    pub fn show(&mut self, ctx: &egui::Context, st: &mut State, snapshot: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        // Fin de l'export ?
        if self.job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            let job = self.job.take().expect("export en cours");
            let result = job.handle.join().unwrap_or_else(|_| Err("le rendu a planté".into()));
            st.status = match &result {
                Ok(r) => format!("Export terminé en {:.1} s ({}) → {}", r.seconds, job.engine, job.path.display()),
                Err(e) => format!("Export : {e}"),
            };
            self.result = Some(result.map(|r| (job.path, r)));
        }
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if !self.open {
            return;
        }
        let mut open = true;
        let mut start = false;
        let running = self.job.is_some();
        if st.region.is_none() {
            self.only_region = false;
        }
        let range = st.region.filter(|_| self.only_region);
        if !running {
            self.fit_output(st);
        }
        let mut window = egui::Window::new("Exporter la vidéo").id(egui::Id::unique("export")).collapsible(false).resizable(false).default_width(420.0);
        if !running {
            window = window.open(&mut open);
        }
        window.show(ctx, |ui| {
            let s = &st.doc.project.settings;
            let length = range.map_or(st.doc.project.duration(), |(a, b)| b - a);
            ui.label(format!("{}×{} à {} im/s · {} · son {} Hz", s.width, s.height, fps_label(s.frame_rate), s.frame_rate.timecode(length), s.sample_rate));
            let hdr = s.hdr;
            match &hdr {
                Some(h) => ui.label(RichText::new(format!("Sortie : {}, Rec.2020, 10 bits", h.label())).color(Color32::from_rgb(255, 196, 120))),
                None => ui.label(RichText::new("Sortie SDR : Rec.709").color(Color32::GRAY)),
            }
            .on_hover_text("Se règle dans les propriétés du projet (Alt+Entrée).");
            ui.add_space(6.0);
            ui.add_enabled_ui(!running, |ui| {
                egui::Grid::new("export_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    let rate = st.doc.project.settings.frame_rate;
                    ui.label("Partie");
                    ui.vertical(|ui| {
                        ui.radio_value(&mut self.only_region, false, format!("Tout le projet ({})", rate.timecode(st.doc.project.duration())));
                        match st.region {
                            Some((a, b)) => {
                                ui.radio_value(&mut self.only_region, true, format!("Région de rendu : {} → {}", rate.timecode(a), rate.timecode(b)));
                            }
                            None => {
                                ui.add_enabled(false, egui::RadioButton::new(false, "Région de rendu"))
                                    .on_disabled_hover_text("Glissez dans la bande au-dessus de la règle de la timeline pour la tracer.");
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("Format");
                    let before = self.codec;
                    egui::ComboBox::from_id_salt("export_codec").selected_text(self.codec.label()).width(240.0).show_ui(ui, |ui| {
                        for c in VideoCodec::ALL {
                            let ok = hdr.is_none() || c.supports_hdr();
                            ui.add_enabled_ui(ok, |ui| ui.selectable_value(&mut self.codec, c, c.label())).response.on_disabled_hover_text("H.264 ne porte pas le HDR : HEVC ou ProRes.");
                        }
                    });
                    if self.codec != before {
                        if let Some(p) = &mut self.path {
                            p.set_extension(self.codec.extension());
                        }
                    }
                    ui.end_row();
                    if self.codec != VideoCodec::ProRes {
                        ui.label("Qualité");
                        let label = quality_label(self.crf);
                        // Plage inversée voulue : vers la droite, meilleure qualité (CRF plus bas).
                        #[allow(clippy::reversed_empty_ranges)]
                        let range = 30..=12;
                        ui.add(egui::Slider::new(&mut self.crf, range).text(label))
                            .on_hover_text("Facteur de qualité constante (CRF) : plus il est bas, plus l'image est fidèle et le fichier lourd.");
                        ui.end_row();
                    }
                    ui.label("Fichier");
                    ui.horizontal(|ui| {
                        let shown = self.path.as_ref().map_or("(aucun)".to_owned(), |p| p.display().to_string());
                        ui.add(egui::Label::new(RichText::new(shown).monospace().size(11.5)).truncate()).on_hover_text("Fichier de sortie");
                    });
                    ui.end_row();
                    ui.label("");
                    if ui.button("Choisir…").clicked() {
                        let mut dialog = rfd::FileDialog::new().set_title("Exporter la vidéo").add_filter(self.codec.label(), &[self.codec.extension()]);
                        if let Some(p) = &self.path {
                            if let Some(dir) = p.parent() {
                                dialog = dialog.set_directory(dir);
                            }
                            if let Some(name) = p.file_name() {
                                dialog = dialog.set_file_name(name.to_string_lossy());
                            }
                        }
                        if let Some(mut p) = dialog.save_file() {
                            p.set_extension(self.codec.extension());
                            self.path = Some(p);
                        }
                    }
                    ui.end_row();
                });
            });
            ui.add_space(8.0);
            if let Some(job) = &self.job {
                let fraction = job.progress.fraction();
                let (done, total) = (job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
                let elapsed = job.started.elapsed().as_secs_f32();
                let remaining = if fraction > 0.02 { format!(" — encore ~{:.0} s", elapsed / fraction - elapsed) } else { String::new() };
                let text = if done == 0 { "Mixage du son…".to_owned() } else { format!("{done} / {total} images{remaining}") };
                ui.add(egui::ProgressBar::new(fraction).text(text).animate(true));
                ui.add_space(4.0);
                if ui.button("Annuler").clicked() {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
            } else {
                match &self.result {
                    Some(Ok((path, r))) => {
                        ui.label(RichText::new(format!("✔ Terminé : {} images en {:.1} s ({:.1} Mo)", r.frames, r.seconds, r.bytes as f64 / 1e6)).color(Color32::from_rgb(130, 210, 140)));
                        if ui.button("Afficher dans l'explorateur").clicked() {
                            let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
                        }
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(format!("⚠ {e}")).color(Color32::from_rgb(240, 130, 100)));
                    }
                    None => {}
                }
                ui.add_space(4.0);
                if rveg_media::tools().is_none() {
                    ui.label(RichText::new(rveg_media::NO_FFMPEG).color(Color32::from_rgb(240, 130, 100)));
                } else {
                    let can = self.path.is_some() && range.map_or(st.doc.project.duration(), |(a, b)| b - a) > Time::ZERO;
                    if ui.add_enabled(can, egui::Button::new(RichText::new("Exporter").strong())).clicked() {
                        start = true;
                    }
                }
            }
        });
        if start {
            if let Some(path) = self.path.clone() {
                let (project, rt) = snapshot();
                self.start(path, project, rt, range);
            }
        }
        if !open {
            self.open = false;
        }
    }
}
