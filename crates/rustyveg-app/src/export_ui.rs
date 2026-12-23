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
use rveg_engine::export::{Device, EncodeOptions, Progress, Report, VideoCodec, cards};
use rveg_core::i18n::{decimal, n_, tr, trc};
use rveg_core::{Time, tr, trn};
use rveg_engine::{Project, Runtime};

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

/// The settings of an export, kept for the next ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chosen {
    pub codec: VideoCodec,
    /// Encoded by the graphics card if one can.
    pub fast: bool,
    pub crf: u8,
}

impl Default for Chosen {
    fn default() -> Chosen {
        Chosen { codec: VideoCodec::H264, fast: true, crf: 18 }
    }
}

impl Chosen {
    const NAMES: [&str; VideoCodec::ALL.len()] = ["h264", "hevc", "av1", "prores"];

    /// As written in the preferences ("h264,1,18"); what is missing or unreadable is as at first.
    pub fn parse(text: &str) -> Chosen {
        let (mut parts, first) = (text.trim().split(','), Chosen::default());
        let codec = parts.next().and_then(|n| Chosen::NAMES.iter().position(|k| *k == n)).map_or(first.codec, |i| VideoCodec::ALL[i]);
        let fast = parts.next().map_or(first.fast, |v| v != "0");
        let crf = parts.next().and_then(|v| v.parse().ok()).filter(|v| QUALITY.contains(v)).unwrap_or(first.crf);
        Chosen { codec, fast, crf }
    }

    pub fn serialize(&self) -> String {
        let name = VideoCodec::ALL.iter().position(|c| *c == self.codec).map_or("", |i| Chosen::NAMES[i]);
        format!("{name},{},{}", u8::from(self.fast), self.crf)
    }

    /// The codec for this output: an HDR project does not go to H.264.
    fn codec(&self, hdr: bool) -> VideoCodec {
        if hdr && !self.codec.supports_hdr() { VideoCodec::Hevc } else { self.codec }
    }
}

/// Quality settings, from the most faithful to the lightest.
const QUALITY: std::ops::RangeInclusive<u8> = 12..=30;

/// What a format is for.
fn codec_note(codec: VideoCodec) -> &'static str {
    tr(match codec {
        VideoCodec::H264 => n_("plays everywhere"),
        VideoCodec::Hevc => n_("smaller files, 4K and HDR"),
        VideoCodec::Av1 => n_("the smallest files, recent devices"),
        VideoCodec::ProRes => n_("to go on editing, large files"),
    })
}

/// "NVIDIA graphics card", "processor".
fn device_name(device: Device) -> String {
    match device.maker() {
        Some(maker) => tr!("{maker} graphics card", maker = maker),
        None => tr!("processor").into(),
    }
}

#[derive(Default)]
pub struct ExportDialog {
    pub open: bool,
    chosen: Chosen,
    /// The settings changed: to be kept.
    pub changed: Option<Chosen>,
    path: Option<PathBuf>,
    /// Export only the render region drawn on the timeline.
    only_region: bool,
    job: Option<Job>,
    result: Option<Result<(PathBuf, Report), String>>,
    /// The editor's GPU: the export uses it when it is chosen.
    pub gpu: gpu::Shared,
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
    pub fn new(gpu: gpu::Shared, chosen: Chosen) -> ExportDialog {
        ExportDialog { gpu, chosen, ..ExportDialog::default() }
    }

    /// Settings other than the usual ones, for the automatic verification mode ("av1,1,18").
    pub fn choose(&mut self, text: &str) {
        self.chosen = Chosen::parse(text);
    }

    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// Opens the window, with a file name suggested from the project.
    pub fn open(&mut self, ctx: &egui::Context, st: &State) {
        self.open = true;
        let hdr = st.doc.project.settings.hdr.is_some();
        let codec = self.chosen.codec(hdr);
        if VideoCodec::ALL.into_iter().any(|c| (!hdr || c.supports_hdr()) && cards::known(c, hdr).is_none()) {
            let ctx = ctx.clone();
            let look = move || {
                cards::look(codec, hdr);
                ctx.request_repaint();
            };
            let _ = std::thread::Builder::new().name("encoders".into()).spawn(look);
        }
        if self.job.is_none() {
            self.result = None;
            // A region drawn on the timeline: that is what we want to export, presumably.
            self.only_region = st.region.is_some();
        }
        let extension = codec.extension();
        if let Some(p) = &mut self.path {
            p.set_extension(extension);
        } else {
            let stem = st.doc.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| st.doc.title(), |s| s.to_string_lossy().into_owned());
            let dir = st.doc.path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Videos")));
            self.path = dir.map(|d| d.join(format!("{stem}.{extension}")));
        }
    }

    /// Starts the export to `path` (also used by the automatic verification mode).
    pub fn start(&mut self, path: PathBuf, project: Arc<Project>, rt: Arc<Runtime>, range: Option<(Time, Time)>) {
        if self.job.is_some() {
            return;
        }
        let progress = Arc::new(Progress::default());
        let codec = self.chosen.codec(project.settings.hdr.is_some());
        let opts = EncodeOptions { codec, crf: self.chosen.crf, fast: self.chosen.fast, ..Default::default() };
        let (p, out, gpu) = (progress.clone(), path.clone(), self.gpu.clone());
        let engine = if gpu.get().is_some() || gpu.opening() { n_("GPU") } else { n_("CPU") };
        // Each frame goes through the GPU if it is chosen and ready, otherwise through the CPU.
        let render = move || {
            // Right after the editor opens: waiting for the card is shorter than doing without it.
            while gpu.opening() && !p.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            rveg_engine::export::export_with(&project, &rt, &out, &opts, range, &p, &|i, coding| gpu.render_coded(&project, &rt, i, coding))
        };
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
                    let before = self.chosen;
                    let codec = self.chosen.codec(hdr.is_some());
                    ui.horizontal(|ui| {
                        theme::combo("export_codec").selected_text(codec.label()).width(168.0).show_ui(ui, |ui| {
                            for c in VideoCodec::ALL {
                                let ok = hdr.is_none() || c.supports_hdr();
                                let text = theme::entry(&format!("{}\t{}", c.label(), codec_note(c)));
                                let entry = ui.add_enabled_ui(ok, |ui| ui.add(egui::Button::selectable(codec == c, text).min_size(egui::vec2(380.0, 0.0)))).inner;
                                if entry.on_disabled_hover_text(tr!("H.264 can't carry HDR: use HEVC, AV1 or ProRes.")).clicked() {
                                    self.chosen.codec = c;
                                }
                            }
                        });
                        ui.add(egui::Label::new(theme::note(codec_note(codec))).truncate());
                    });
                    let codec = self.chosen.codec(hdr.is_some());
                    if let Some(p) = self.path.as_mut().filter(|_| self.chosen.codec != before.codec) {
                        p.set_extension(codec.extension());
                    }
                    ui.end_row();
                    if codec != VideoCodec::ProRes {
                        theme::name(ui, tr!("Encoding"));
                        let known = cards::known(codec, hdr.is_some());
                        ui.horizontal(|ui| {
                            let options = [
                                (true, trc("encoding", "Fast"), tr!("The graphics card encodes: several times faster, for a file of about the same size.")),
                                (false, trc("encoding", "Best"), tr!("The processor encodes: slower, and a little better in what moves the most.")),
                            ];
                            // With only one able to do it, there is nothing to choose.
                            let mut fast = match known {
                                Some((card, processor)) => card.is_some() && (self.chosen.fast || !processor),
                                None => self.chosen.fast,
                            };
                            let both = known.is_none_or(|(card, processor)| card.is_some() && processor);
                            ui.add_enabled_ui(both, |ui| {
                                if theme::choice(ui, &mut fast, &options) {
                                    self.chosen.fast = fast;
                                }
                            });
                            let who = match known {
                                None => tr!("looking for the graphics card…").to_owned(),
                                Some((None, false)) => tr(cards::NO_AV1).to_owned(),
                                Some((None, true)) => tr!("processor: no graphics card here encodes this format").to_owned(),
                                Some((Some(card), _)) => device_name(if fast { card } else { Device::Processor }),
                            };
                            ui.add(egui::Label::new(theme::note(&who)).truncate()).on_hover_text(who);
                        });
                        ui.end_row();
                        theme::name(ui, tr!("Quality"));
                        let label = quality_label(self.chosen.crf);
                        // To the right, better quality (lower CRF).
                        let label_width = ui.painter().layout_no_wrap(label.to_owned(), theme::font(theme::BODY), theme::TEXT).size().x;
                        ui.spacing_mut().slider_width = (ui.available_width() - 86.0 - label_width).clamp(80.0, 170.0);
                        ui.add(egui::Slider::new(&mut self.chosen.crf, *QUALITY.end()..=*QUALITY.start()).text(label))
                            .on_hover_text(tr!("Constant quality, on the CRF scale: the lower it is, the more faithful the image and the larger the file. The same number gives the same picture in every format."));
                        ui.end_row();
                    }
                    if self.chosen != before {
                        self.changed = Some(self.chosen);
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
                        let mut dialog = rfd::FileDialog::new().set_title(tr!("Export video")).add_filter(codec.label(), &[codec.extension()]);
                        if let Some(p) = &self.path {
                            if let Some(dir) = p.parent() {
                                dialog = dialog.set_directory(dir);
                            }
                            if let Some(name) = p.file_name() {
                                dialog = dialog.set_file_name(name.to_string_lossy());
                            }
                        }
                        if let Some(mut p) = dialog.save_file() {
                            p.set_extension(codec.extension());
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
                ui.horizontal(|ui| {
                    if ui.button(tr!("Cancel")).clicked() {
                        job.progress.cancel.store(true, Ordering::Relaxed);
                    }
                    if done > 0 && elapsed > 1.0 {
                        ui.label(theme::note(tr!("{fps} fps", fps = format!("{:.0}", done as f32 / elapsed))));
                    }
                });
            } else {
                match &self.result {
                    Some(Ok((path, r))) => {
                        ui.label(RichText::new(icons::with(icons::CHECK, tr!("Done: {frames} frames in {secs} s ({size} MB)", frames = r.frames, secs = decimal(r.seconds, 1), size = decimal(r.bytes as f64 / 1e6, 1)))).color(theme::GOOD));
                        ui.horizontal(|ui| {
                            if ui.button(tr!("Show in Explorer")).clicked() {
                                crate::app::show_in_explorer(path);
                            }
                            let fps = format!("{:.0}", r.frames as f64 / r.seconds.max(1e-3));
                            ui.label(theme::note(tr!("{fps} fps, encoded by: {device}", fps = fps, device = device_name(r.device))));
                        });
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
                    let opening = st.rt.opening() > 0;
                    let can = !opening && self.path.is_some() && range.map_or(st.doc.project.duration(), |(a, b)| b - a) > Time::ZERO;
                    theme::buttons(ui, |ui| {
                        let button = theme::main_button(ui, can, &icons::with(icons::EXPORT, tr!("Export")));
                        let button = if opening { button.on_disabled_hover_text(tr!("The media of the project are still being opened.")) } else { button };
                        start = button.clicked();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_settings_are_kept() {
        for codec in VideoCodec::ALL {
            let c = Chosen { codec, fast: codec != VideoCodec::Av1, crf: 23 };
            assert_eq!(Chosen::parse(&c.serialize()), c);
        }
        assert_eq!(Chosen::parse(""), Chosen::default());
        assert_eq!(Chosen::parse("vp9,0,99"), Chosen { fast: false, ..Chosen::default() });
        assert_eq!(Chosen::default().codec(true), VideoCodec::Hevc);
    }
}
