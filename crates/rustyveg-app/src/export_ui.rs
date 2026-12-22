//! "Export video" window: format, quality, file, then progress.
//!
//! The export runs on a separate thread on a copy of the project: the interface stays smooth and you
//! can keep editing (changes do not touch the movie being exported).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use rveg_engine::export::{EncodeOptions, Progress, Report, VideoCodec};
use rveg_core::i18n::{decimal, n_, tr};
use rveg_core::{Time, tr, trn};
use rveg_engine::{Project, Quality, Runtime};

use crate::app::{State, fps_label};
use crate::gpu;
use crate::{icons, theme};

struct Job {
    progress: Arc<Progress>,
    handle: JoinHandle<Result<Report, String>>,
    path: PathBuf,
    started: Instant,
    /// Engine at the start of the export ("GPU" or "CPU").
    engine: &'static str,
}

pub struct ExportDialog {
    pub open: bool,
    codec: VideoCodec,
    crf: u8,
    path: Option<PathBuf>,
    /// Export only the render region drawn on the timeline.
    only_region: bool,
    job: Option<Job>,
    result: Option<Result<(PathBuf, Report), String>>,
    /// The editor's GPU: the export uses it when it is chosen.
    pub gpu: gpu::Shared,
}

impl Default for ExportDialog {
    fn default() -> Self {
        ExportDialog { open: false, codec: VideoCodec::H264, crf: 18, path: None, only_region: false, job: None, result: None, gpu: gpu::Shared::default() }
    }
}

fn quality_label(crf: u8) -> &'static str {
    tr(match crf {
        0..=15 => n_("very high"),
        16..=20 => n_("high (recommended)"),
        21..=24 => n_("normal"),
        _ => n_("low"),
    })
}

impl ExportDialog {
    pub fn with_gpu(gpu: gpu::Shared) -> ExportDialog {
        ExportDialog { gpu, ..ExportDialog::default() }
    }

    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// Opens the window, with a file name suggested from the project.
    pub fn open(&mut self, st: &State) {
        self.open = true;
        if self.job.is_none() {
            self.result = None;
            // A region drawn on the timeline: that is what we want to export, presumably.
            self.only_region = st.region.is_some();
        }
        self.fit_output(st);
        if self.path.is_none() {
            let stem = st.doc.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| st.doc.title(), |s| s.to_string_lossy().into_owned());
            let dir = st.doc.path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Videos")));
            self.path = dir.map(|d| d.join(format!("{stem}.{}", self.codec.extension())));
        }
    }

    /// An HDR project is not exported as H.264: we switch to HEVC.
    fn fit_output(&mut self, st: &State) {
        if st.doc.project.settings.hdr.is_some() && !self.codec.supports_hdr() {
            self.codec = VideoCodec::Hevc;
            if let Some(p) = &mut self.path {
                p.set_extension(self.codec.extension());
            }
        }
    }

    /// Starts the export to `path` (also used by the automatic verification mode).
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
        let engine = if gpu.get().is_some() { n_("GPU") } else { n_("CPU") };
        // Each frame goes through the GPU if it is chosen and ready, otherwise through the CPU.
        let render = move || rveg_engine::export::export_with(&project, &rt, &out, &opts, range, &p, &|i| gpu.render_frame(&project, &rt, i, Quality::FULL).0);
        let handle = std::thread::Builder::new().name("export".into()).spawn(render).expect("export thread");
        self.result = None;
        self.path = Some(path.clone());
        self.job = Some(Job { progress, handle, path, started: Instant::now(), engine });
    }

    /// Shows the window; `snapshot` provides the copy of the project to export.
    pub fn show(&mut self, ctx: &egui::Context, st: &mut State, snapshot: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        // End of the export?
        if self.job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            let job = self.job.take().expect("export running");
            let result = job.handle.join().unwrap_or_else(|_| Err(tr!("the render crashed").into()));
            st.status = match &result {
                Ok(r) => tr!("Export finished in {secs} s ({engine}) → {path}", secs = decimal(r.seconds, 1), engine = tr(job.engine), path = job.path.display()),
                Err(e) => tr!("Export: {error}", error = e),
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
        let window = egui::Window::new(tr!("Export video")).id(egui::Id::unique("export")).title_bar(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.viewport_rect().center());
        window.show(ctx, |ui| {
            ui.set_width(540.0);
            open = !theme::window_head(ui, icons::EXPORT, tr!("Export video"), !running);
            let s = &st.doc.project.settings;
            let length = range.map_or(st.doc.project.duration(), |(a, b)| b - a);
            ui.label(tr!("{width}×{height} at {fps} fps · {length} · audio {rate} Hz", width = s.width, height = s.height, fps = fps_label(s.frame_rate), length = s.frame_rate.timecode(length), rate = s.sample_rate));
            let hdr = s.hdr;
            match &hdr {
                Some(h) => ui.label(theme::note(tr!("Output: {hdr}, Rec.2020, 10-bit", hdr = h.label())).color(theme::MARK)),
                None => ui.label(theme::note(tr!("SDR output: Rec.709"))),
            }
            .on_hover_text(tr!("Set in the project properties (Alt+Enter)."));
            ui.add_space(6.0);
            ui.add_enabled_ui(!running, |ui| {
                theme::grid(ui, "export_grid", |ui| {
                    let rate = st.doc.project.settings.frame_rate;
                    theme::name(ui, tr!("Range"));
                    ui.vertical(|ui| {
                        ui.radio_value(&mut self.only_region, false, tr!("Whole project ({length})", length = rate.timecode(st.doc.project.duration())));
                        match st.region {
                            Some((a, b)) => {
                                ui.radio_value(&mut self.only_region, true, tr!("Render region: {start} → {end}", start = rate.timecode(a), end = rate.timecode(b)));
                            }
                            None => {
                                ui.add_enabled(false, egui::RadioButton::new(false, tr!("Render region")))
                                    .on_disabled_hover_text(tr!("Drag in the strip above the timeline ruler to draw one."));
                            }
                        }
                    });
                    ui.end_row();
                    theme::name(ui, tr!("Format"));
                    let before = self.codec;
                    theme::combo("export_codec").selected_text(self.codec.label()).width(240.0).show_ui(ui, |ui| {
                        for c in VideoCodec::ALL {
                            let ok = hdr.is_none() || c.supports_hdr();
                            ui.add_enabled_ui(ok, |ui| ui.selectable_value(&mut self.codec, c, c.label())).response.on_disabled_hover_text(tr!("H.264 can't carry HDR: use HEVC or ProRes."));
                        }
                    });
                    if self.codec != before {
                        if let Some(p) = &mut self.path {
                            p.set_extension(self.codec.extension());
                        }
                    }
                    ui.end_row();
                    if self.codec != VideoCodec::ProRes {
                        theme::name(ui, tr!("Quality"));
                        let label = quality_label(self.crf);
                        // Reversed range wanted: to the right, better quality (lower CRF).
                        #[allow(clippy::reversed_empty_ranges)]
                        let range = 30..=12;
                        ui.spacing_mut().slider_width = 170.0;
                        ui.add(egui::Slider::new(&mut self.crf, range).text(label))
                            .on_hover_text(tr!("Constant rate factor (CRF): the lower it is, the more faithful the image and the larger the file."));
                        ui.end_row();
                    }
                    theme::name(ui, tr!("File"));
                    let browse = ui
                        .horizontal(|ui| {
                            let button = ui.button(icons::with(icons::FOLDER, tr!("Browse…"))).clicked();
                            let shown = self.path.as_ref().map_or(tr!("(none)").to_owned(), |p| p.display().to_string());
                            ui.add(egui::Label::new(theme::note(&shown)).truncate()).on_hover_text(format!("{}\n{shown}", tr!("Output file")));
                            button
                        })
                        .inner;
                    if browse {
                        let mut dialog = rfd::FileDialog::new().set_title(tr!("Export video")).add_filter(self.codec.label(), &[self.codec.extension()]);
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
                let text = if done == 0 {
                    tr!("Mixing audio…").to_owned()
                } else if fraction > 0.02 {
                    trn!("{done} / {total} frame — about {secs} s left", "{done} / {total} frames — about {secs} s left", total, done = done, total = total, secs = format!("{:.0}", elapsed / fraction - elapsed))
                } else {
                    trn!("{done} / {total} frame", "{done} / {total} frames", total, done = done, total = total)
                };
                ui.add(egui::ProgressBar::new(fraction).text(text).animate(true));
                ui.add_space(4.0);
                if ui.button(tr!("Cancel")).clicked() {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
            } else {
                match &self.result {
                    Some(Ok((path, r))) => {
                        ui.label(RichText::new(icons::with(icons::CHECK, tr!("Done: {frames} frames in {secs} s ({size} MB)", frames = r.frames, secs = decimal(r.seconds, 1), size = decimal(r.bytes as f64 / 1e6, 1)))).color(theme::GOOD));
                        if ui.button(tr!("Show in Explorer")).clicked() {
                            crate::app::show_in_explorer(path);
                        }
                    }
                    Some(Err(e)) => {
                        ui.label(theme::warning(e));
                    }
                    None => {}
                }
                ui.add_space(4.0);
                if rveg_media::tools().is_none() {
                    ui.label(theme::warning(tr(rveg_media::NO_FFMPEG)));
                } else {
                    let can = self.path.is_some() && range.map_or(st.doc.project.duration(), |(a, b)| b - a) > Time::ZERO;
                    theme::buttons(ui, |ui| {
                        start = theme::main_button(ui, can, &icons::with(icons::EXPORT, tr!("Export"))).clicked();
                    });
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
