//! The "Export" window: what the export is for on the left, its settings and what it will look like
//! on the right, the exports asked for below ([`crate::export_queue`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use rveg_core::i18n::{decimal, n_, tr, trc};
use rveg_core::{FrameRate, Time, tr, trn};
use rveg_engine::export::{self, Device, Grade, Report, VideoCodec, cards};
use rveg_engine::loud::Loudness;
use rveg_engine::parts::Part;
use rveg_engine::order::{Framing, GIF_RATES, Lines, Order, Parts, Shape, SoundCodec, What};
use rveg_engine::{Project, ProjectSettings, Runtime, plugins};
use rveg_media::convert;
use rveg_video::Coding;

use crate::app::{State, fps_label};
use crate::export_presets::{LIMITS, MB, Place, Presets, QUALITY};
use crate::export_queue::{self, Job, Queue};
use crate::{gpu, icons, theme};

const WIDTH: f32 = 780.0;
/// The list of places.
const LEFT: f32 = 206.0;
/// The same whatever is chosen: the window does not jump.
const HEIGHT: f32 = 484.0;
/// Room for the picture.
const PICTURE: Vec2 = vec2(216.0, 124.0);
/// The menus, one under the other.
const CHOICE: f32 = 178.0;
/// An export in the list.
const JOB: f32 = 26.0;

/// What a format is for.
fn codec_note(codec: VideoCodec) -> &'static str {
    tr(match codec {
        VideoCodec::H264 => n_("plays everywhere"),
        VideoCodec::Hevc => n_("smaller files, 4K and HDR"),
        VideoCodec::Av1 => n_("the smallest files, recent devices"),
        VideoCodec::WebM => n_("web and streams, can be transparent"),
        VideoCodec::ProRes => n_("to go on editing, can be transparent"),
        VideoCodec::DnxHr => n_("to go on editing, in any program"),
        VideoCodec::Pictures => n_("one file for each picture, no sound"),
    })
}

/// "NVIDIA graphics card", "processor".
fn device_name(device: Device) -> String {
    match device.maker() {
        Some(maker) => tr!("{maker} graphics card", maker = maker),
        None => tr!("processor").into(),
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

fn size_label((w, h): (u32, u32)) -> String {
    format!("{w}×{h}")
}

/// "1.6 GB per minute".
fn pace_label(bytes_a_second: f64) -> String {
    let mb = bytes_a_second * 60.0 / MB as f64;
    if mb < 1000.0 { tr!("{size} MB per minute", size = decimal(mb, 0)) } else { tr!("{size} GB per minute", size = decimal(mb / 1000.0, 1)) }
}

/// "20 MB", "3.5 MB".
fn weight_label(bytes: u64) -> String {
    let mb = bytes as f64 / MB as f64;
    tr!("{size} MB", size = decimal(mb, if mb < 100.0 && (mb - mb.round()).abs() > 0.05 { 1 } else { 0 }))
}

/// `order` as this project can have it: HDR does not go to H.264.
fn settled(order: &Order, s: &ProjectSettings) -> Order {
    match order.what {
        What::Video(codec) if order.is_hdr(s) && !codec.supports_hdr() => Order { what: What::Video(VideoCodec::Hevc), ..*order },
        _ => *order,
    }
}

/// Where the file goes: the name comes from the project, unless it was typed.
#[derive(Default)]
struct Target {
    /// The project it is about (`None` inside: not saved yet).
    of: Option<(Option<PathBuf>, Option<String>)>,
    folder: PathBuf,
    stem: String,
    /// The name was typed, for exports with this suffix: it is taken as it is.
    typed: Option<String>,
    /// Whether a file is there, looked at now and then.
    seen: Option<(PathBuf, Instant, bool)>,
}

impl Target {
    /// Named after the project of `st`, and its timeline that is open unless it is the first one, when
    /// they are not the same any more.
    fn follow(&mut self, st: &State) {
        let p = &st.doc.project;
        let timeline = p.timeline_names().iter().skip(1).find(|t| Some(t.0) == p.open_timeline).map(|t| t.1.to_owned());
        let of = (st.doc.path.clone(), timeline);
        if self.of.as_ref() == Some(&of) {
            return;
        }
        let own = |p: &PathBuf| Some((p.parent()?.to_path_buf(), p.file_stem()?.to_string_lossy().into_owned()));
        let videos = || std::env::var_os("USERPROFILE").map_or_else(std::env::temp_dir, |h| PathBuf::from(h).join("Videos"));
        let folder = self.of.as_ref().filter(|was| was.0 == of.0).map(|_| self.folder.clone());
        (self.folder, self.stem) = of.0.as_ref().and_then(own).unwrap_or_else(|| (videos(), tr!("Untitled").to_owned()));
        // Another timeline of the same project goes beside the last one.
        self.folder = folder.unwrap_or_else(|| self.folder.clone());
        if let Some(name) = &of.1 {
            self.stem = format!("{} - {}", self.stem, rveg_engine::template::clean(name.trim()));
        }
        (self.of, self.typed) = (Some(of), None);
    }

    fn path(&self, suffix: &str, extension: &str) -> PathBuf {
        let suffix = if self.typed.as_deref() == Some(suffix) { "" } else { suffix };
        self.folder.join(format!("{}{suffix}.{extension}", self.stem))
    }

    /// Whether there is a file at `path`, or a folder.
    fn is_there(&mut self, path: &Path) -> bool {
        match &self.seen {
            Some((p, at, there)) if p == path && at.elapsed() < Duration::from_secs(1) => *there,
            _ => {
                let there = path.exists();
                self.seen = Some((path.to_path_buf(), Instant::now(), there));
                there
            }
        }
    }
}

/// What a glimpse shows: the instant, the project, the shape of its picture, and whether it is transparent.
type Seen = (Time, u64, Option<(Shape, Framing)>, bool);

/// The picture at the cursor as it will come out, made on a thread.
#[derive(Default)]
struct Glimpse {
    texture: Option<egui::TextureHandle>,
    shown: Option<Seen>,
    /// Nothing shows through it.
    full: bool,
    job: Option<(Seen, Receiver<egui::ColorImage>)>,
}

impl Glimpse {
    fn refresh(&mut self, ctx: &egui::Context, st: &State, gpu: &gpu::Shared, order: &Order) {
        if let Some((seen, rx)) = &self.job {
            match rx.try_recv() {
                Ok(image) => {
                    // But for its edges, that a smaller size softens.
                    self.full = image.pixels().iter().filter(|c| c.a() < 250).count() * 100 < image.pixels().len();
                    self.texture = Some(ctx.load_texture("export picture", image, egui::TextureOptions::LINEAR));
                    (self.shown, self.job) = (Some(*seen), None);
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(30)),
                Err(TryRecvError::Disconnected) => self.job = None,
            }
        }
        let s = &st.doc.project.settings;
        // Cut: the whole picture is shown, with what is kept of it.
        let reshaped = order.reshapes(s) && order.framing != Framing::Fill;
        let clear = order.is_clear();
        let seen = (st.cursor, st.content(), reshaped.then_some((order.shape, order.framing)), clear);
        if self.shown == Some(seen) || self.job.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let what = if clear { order.what } else { What::Video(VideoCodec::Hevc) };
        let small = Order { shape: if reshaped { order.shape } else { Shape::Project }, what, limit: None, hdr: true, ..*order };
        let (w, h) = small.size(s);
        // Sharp on a dense screen.
        let k = (PICTURE.x / w as f32).min(PICTURE.y / h as f32) * ctx.pixels_per_point().max(1.0) * 1.25;
        let lines = ((w.min(h) as f32 * k).round() as u32).max(16);
        let (project, rt, gpu, at) = (st.doc.project.clone(), st.rt.clone(), gpu.clone(), st.cursor);
        let work = move || {
            let plan = || small.glimpse(&project, &rt, at, lines);
            if clear {
                let (w, h) = Order { lines: Lines::Exactly(lines), ..small }.size(&project.settings);
                let pixels: Vec<u8> = gpu.render_coded(&plan, &Coding::CLEAR).chunks_exact(2).map(|v| v[1]).collect();
                let size = [w as usize, h as usize];
                if pixels.len() == 4 * size[0] * size[1] {
                    let _ = tx.send(egui::ColorImage::from_rgba_unmultiplied(size, &pixels));
                }
                return;
            }
            let hdr = project.settings.hdr;
            let _ = tx.send(gpu.picture(&plan, hdr.as_ref()));
        };
        if std::thread::Builder::new().name("export picture".into()).spawn(work).is_ok() {
            self.job = Some((seen, rx));
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    /// Shows it; what is kept of it can be moved. Returns whether it was.
    fn show(&self, ui: &mut egui::Ui, order: &mut Order, s: &ProjectSettings) -> bool {
        let (room, _) = ui.allocate_exact_size(PICTURE, Sense::hover());
        let p = ui.painter_at(room);
        p.rect_filled(room, theme::ROUND, theme::STAGE);
        let cut = order.reshapes(s) && order.framing == Framing::Fill;
        let out = order.size(s);
        let (w, h) = if cut { (s.width, s.height) } else { out };
        let k = (room.width() / w.max(1) as f32).min(room.height() / h.max(1) as f32);
        let image = Rect::from_center_size(room.center(), vec2(w as f32 * k, h as f32 * k));
        if order.is_clear() {
            theme::checker(&p, image);
        }
        if let Some(texture) = &self.texture {
            p.image(texture.id(), image, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else if self.job.is_some() {
            // Some take seconds: effects that look around each frame, under motion blur.
            p.text(image.center(), Align2::CENTER_CENTER, format!("{}…", tr!("Computing")), theme::font(theme::SMALL), theme::DIM);
        }
        if !cut {
            p.rect_stroke(image, 0.0, Stroke::new(1.0, Color32::from_white_alpha(22)), StrokeKind::Inside);
            return false;
        }
        let aspect = out.0 as f32 / out.1.max(1) as f32;
        let kept = vec2(image.width().min(image.height() * aspect), image.height().min(image.width() / aspect));
        let free = image.size() - kept;
        let resp = ui.interact(image, ui.scope_id().with("kept"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Grab).on_hover_text(tr!("Drag: what is kept of the picture · double-click: the middle"));
        let mut moved = false;
        let (id, now) = (resp.id.with("taken beside"), Rect::from_min_size(image.min + free * order.at, kept));
        if let Some(q) = crate::grip::pressed(&resp) {
            // Beside it, its middle comes under the mouse.
            ui.data_mut(|d| d.insert_temp(id, if now.contains(q) { now.center() - q } else { Vec2::ZERO }));
        }
        if resp.double_clicked() {
            (order.at, moved) = (0.5, true);
        } else if let Some(at) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.is_pointer_button_down_on()) {
            let to = at + ui.data(|d| d.get_temp::<Vec2>(id)).unwrap_or_default() - image.min - kept / 2.0;
            let v = if free.x > free.y { to.x / free.x.max(1.0) } else { to.y / free.y.max(1.0) }.clamp(0.0, 1.0);
            moved = v != order.at;
            order.at = v;
        }
        let frame = Rect::from_min_size(image.min + free * order.at, kept);
        for dark in [
            Rect::from_min_max(image.min, pos2(frame.left(), image.bottom())),
            Rect::from_min_max(pos2(frame.right(), image.top()), image.max),
            Rect::from_min_max(image.min, pos2(image.right(), frame.top())),
            Rect::from_min_max(pos2(image.left(), frame.bottom()), image.max),
        ] {
            p.rect_filled(dark, 0.0, Color32::from_black_alpha(170));
        }
        p.rect_stroke(frame, 0.0, Stroke::new(2.0, if resp.hovered() || resp.dragged() { theme::MARK } else { theme::ACCENT }), StrokeKind::Inside);
        moved
    }
}

pub struct ExportDialog {
    pub open: bool,
    presets: Presets,
    /// The settings changed, and are not written yet (a slider being dragged).
    unsaved: bool,
    target: Target,
    /// Export only the render region drawn on the timeline.
    only_region: bool,
    glimpse: Glimpse,
    pub queue: Queue,
    /// Name typed in "Save as preset…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
}

impl ExportDialog {
    /// `former`: the settings of the last export, from before the presets.
    pub fn new(gpu: gpu::Shared, former: &str) -> ExportDialog {
        ExportDialog {
            open: false,
            presets: Presets::load(former),
            unsaved: false,
            target: Target::default(),
            only_region: false,
            glimpse: Glimpse::default(),
            queue: Queue::new(gpu),
            draft: String::new(),
            menu_frame: 0,
        }
    }

    /// Settings other than the usual ones, for the automatic verification mode ("discord,3000000").
    pub fn choose(&mut self, text: &str) {
        self.presets.apply(text);
    }

    /// Another project is open: its exports have its name.
    pub fn forget_file(&mut self) {
        self.target = Target::default();
    }

    pub fn is_running(&self) -> bool {
        self.queue.left() > 0
    }

    /// Opens the window.
    pub fn open(&mut self, ctx: &egui::Context, st: &State) {
        if !self.open {
            // A region drawn on the timeline: that is what we want to export, presumably.
            self.only_region = st.region.is_some();
        }
        self.open = true;
        let hdr = st.doc.project.settings.hdr.is_some();
        if VideoCodec::ALL.into_iter().any(|c| cards::known(c, hdr && c.supports_hdr()).is_none()) {
            let first = match settled(&self.presets.order, &st.doc.project.settings).what {
                What::Video(codec) => codec,
                _ => VideoCodec::H264,
            };
            let ctx = ctx.clone();
            let look = move || {
                cards::look(first, hdr && first.supports_hdr());
                ctx.request_repaint();
                if hdr {
                    // Their SDR side too: a site may want it.
                    cards::look(VideoCodec::H264, false);
                    ctx.request_repaint();
                }
            };
            let _ = std::thread::Builder::new().name("encoders".into()).spawn(look);
        }
    }

    /// Exports to `path` (also used by the automatic verification mode).
    pub fn start(&mut self, path: PathBuf, project: Arc<Project>, rt: Arc<Runtime>, range: Option<(Time, Time)>) {
        let order = settled(&self.presets.order, &project.settings);
        self.queue.add(path, order, project, rt, range);
    }

    /// In the bar at the bottom of the editor, while there are exports: how far they are.
    pub fn progress(&mut self, ui: &mut egui::Ui) {
        let Some(job) = self.queue.current() else { return };
        let waiting = self.queue.left() - 1;
        let percent = tr!("Export: {percent}%", percent = format!("{:.0}", (job.progress.fraction() * 100.0).floor()));
        let text = if waiting > 0 { format!("{percent} · {}", trn!("{n} waiting", "{n} waiting", waiting)) } else { percent };
        let resp = theme::progress_chip(ui, &text, job.progress.fraction());
        let tip = format!("{}\n{}", job.path.display(), job.text());
        if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.open = true;
        }
    }

    /// Shows the window; `snapshot` provides the copy of the project to export.
    pub fn show(&mut self, ctx: &egui::Context, st: &mut State, snapshot: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        while let Some(said) = self.queue.poll() {
            st.status = said;
        }
        if self.is_running() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.unsaved && !crate::windows::any_down(ctx) {
            self.unsaved = false;
            self.presets.save();
        }
        if !self.open {
            return;
        }
        self.target.follow(st);
        self.only_region &= st.region.is_some();
        let range = st.region.filter(|_| self.only_region);
        let (mut closed, mut start, mut loudness) = (false, false, None);
        let window = egui::Window::new(tr!("Export")).id(egui::Id::unique("export")).title_bar(false).resizable(false).pivot(Align2::CENTER_CENTER).default_pos(ctx.viewport_rect().center());
        window.show(ctx, |ui| {
            ui.set_width(WIDTH);
            let title = crate::timelines_ui::open_name(&st.doc.project).map_or_else(|| tr!("Export").to_owned(), |name| tr!("Export “{name}”", name = name));
            closed = theme::window_head(ui, icons::EXPORT, &title, true);
            let (area, _) = ui.allocate_exact_size(vec2(WIDTH, HEIGHT + if st.doc.project.settings.is_around() { theme::ROW + 6.0 } else { 0.0 }), Sense::hover());
            let side = |ui: &mut egui::Ui, rect: Rect, id: &str| ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
            let line = area.left() + LEFT + 10.0;
            self.places(&mut side(ui, Rect::from_min_max(area.min, pos2(area.left() + LEFT, area.bottom())), "places"));
            theme::vline(ui.painter(), line, area.y_range(), 1.0, theme::LINE);
            self.settings(&mut side(ui, Rect::from_min_max(pos2(line + 12.0, area.top()), area.max), "settings"), st, range, &mut loudness);
            self.jobs(ui);
            start = self.footer(ui, st, range);
        });
        if let Some(l) = loudness {
            st.doc.edit(crate::loud_ui::LABEL, |p| p.loudness = Some(l.clone()));
        }
        if start {
            let (project, rt) = snapshot();
            self.start(self.path(&st.doc.project.settings), project, rt, range);
        }
        if closed {
            self.open = false;
        }
    }

    /// Added to the name of the file.
    fn suffix(&self) -> String {
        self.presets.named.as_ref().map_or_else(|| self.presets.place.suffix().to_owned(), |n| format!(" - {}", n.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "-")))
    }

    fn path(&self, s: &ProjectSettings) -> PathBuf {
        self.target.path(&self.suffix(), settled(&self.presets.order, s).what.extension())
    }

    /// What the export is for, and the user's presets.
    fn places(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        let row = |ui: &mut egui::Ui, icon: &str, name: &str, on: bool, tip: &str| {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 27.0), Sense::click());
            let p = ui.painter();
            if on || resp.hovered() {
                p.rect_filled(rect, theme::ROUND, if on { theme::CHOSEN } else { theme::RAISED });
            }
            let color = if on || resp.hovered() { theme::BRIGHT } else { theme::TEXT };
            p.text(pos2(rect.left() + 14.0, rect.center().y), Align2::CENTER_CENTER, icon, theme::font(14.0), if on { theme::BRIGHT } else { theme::DIM });
            let text = theme::cut(p, name, theme::font(theme::BODY), color, rect.width() - 34.0);
            let tip = if text.elided { format!("{name}\n{tip}") } else { tip.to_owned() };
            p.galley(pos2(rect.left() + 28.0, rect.center().y - text.size().y / 2.0), text, color);
            if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
        };
        let chosen = |p: &Presets| (p.place, p.named.clone());
        let before = chosen(&self.presets);
        for place in Place::ALL {
            let on = self.presets.named.is_none() && self.presets.place == place;
            if row(ui, place.icon(), place.name(), on, place.about()).clicked() {
                self.presets.choose(place);
            }
        }
        ui.add_space(6.0);
        ui.label(theme::strong(tr!("My presets")));
        let (mut picked, mut delete) = (None, None);
        let room = (ui.available_height() - 34.0).max(40.0);
        ui.allocate_ui(vec2(ui.available_width(), room), |ui| {
            ui.set_min_height(room);
            if self.presets.own.is_empty() {
                ui.add(egui::Label::new(theme::note(tr!("Settings you save here serve in every project."))).wrap());
            }
            egui::ScrollArea::vertical().id_salt("own exports").max_height(room).auto_shrink(false).show(ui, |ui| {
                for own in &self.presets.own {
                    let on = self.presets.named.as_ref() == Some(&own.name);
                    let resp = row(ui, own.place.icon(), &own.name, on, tr!("Click: use it · right-click: delete it"));
                    if resp.clicked() {
                        picked = Some(own.name.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button(icons::with(icons::TRASH, tr!("Delete this preset"))).clicked() {
                            delete = Some(own.name.clone());
                            ui.close();
                        }
                    });
                }
            });
        });
        if let Some(name) = picked {
            self.presets.choose_own(&name);
        }
        if let Some(name) = delete {
            self.presets.remove(&name);
        }
        let save = ui.add(egui::Button::new(tr!("Save as preset…")).min_size(vec2(ui.available_width(), theme::ROW)).truncate());
        let mut name = None;
        egui::Popup::menu(&save).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            let own = &self.presets.own;
            name = theme::name_menu(ui, &mut self.draft, &mut self.menu_frame, &self.presets.suggestion(), |name| own.iter().any(|o| o.name == name));
        });
        if let Some(name) = name {
            self.presets.keep(&name);
        }
        if chosen(&self.presets) != before {
            self.unsaved = true;
        }
    }

    /// `loudness`: that of the project, once changed here.
    fn settings(&mut self, ui: &mut egui::Ui, st: &State, range: Option<(Time, Time)>, loudness: &mut Option<Loudness>) {
        let s = &st.doc.project.settings;
        let before = self.presets.order;
        let length = range.map_or(st.doc.project.ends(), |(a, b)| b - a);
        let is_sound = matches!(before.what, What::Sound(_));
        let parts = export::parts_of(&st.doc.project, &before, range);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if is_sound {
                let (rect, _) = ui.allocate_exact_size(PICTURE, Sense::hover());
                ui.painter().rect_filled(rect, theme::ROUND, theme::STAGE);
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::MUSIC, theme::font(34.0), theme::FAINT);
            } else {
                self.glimpse.refresh(ui.ctx(), st, &self.queue.gpu, &before);
                self.glimpse.show(ui, &mut self.presets.order, s);
            }
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.set_height(PICTURE.y);
                self.summary(ui, s, length);
            });
        });
        ui.add_space(8.0);
        theme::grid(ui, "export_grid", |ui| {
            self.range_row(ui, st);
            let order = &mut self.presets.order;
            match order.what {
                What::Video(_) => format_row(ui, order, s),
                What::Sound(codec) => sound_rows(ui, order, s, codec),
                What::Gif => {}
            }
            if matches!(order.what, What::Video(c) if c.supports_clear()) {
                background_row(ui, order);
            }
            if !is_sound {
                shape_rows(ui, order, s, self.presets.place);
                rate_row(ui, order, s);
            }
            if let What::Video(codec) = settled(order, s).what {
                encoding_rows(ui, order, codec, s);
            }
            if order.what != What::Gif && order.what != What::Video(VideoCodec::Pictures) {
                if s.is_around() {
                    speakers_row(ui, order, s);
                }
                *loudness = crate::loud_ui::row(ui, &st.doc.project);
                parts_row(ui, order, &st.doc.project, &parts);
            }
            // Even if it is not set: what else is chosen may forbid it.
            if (Order { limit: Some(MB), ..*order }).limit().is_some() {
                limit_row(ui, order, self.presets.place);
            }
            self.file_row(ui, st, length, &parts);
        });
        if self.presets.order != before {
            self.presets.changed();
            self.unsaved = true;
        }
    }

    /// What comes out, in a few words, and what to know about it.
    fn summary(&self, ui: &mut egui::Ui, s: &ProjectSettings, length: Time) {
        let order = settled(&self.presets.order, s);
        let rate = order.frame_rate(s);
        ui.spacing_mut().item_spacing.y = 3.0;
        let time = s.frame_rate.timecode(length);
        let head = match order.what {
            What::Sound(codec) => format!("{} · {time}", codec.label()),
            _ => format!("{} · {} · {time}", size_label(order.size(s)), tr!("{fps} fps", fps = fps_label(rate))),
        };
        ui.add(egui::Label::new(theme::strong(head)).truncate());
        let about = match (order.what, &s.hdr) {
            (What::Sound(codec), _) if codec.is_exact() => tr!("{rate} Hz, 24-bit: nothing is lost", rate = s.sample_rate),
            (What::Sound(_), _) => tr!("{rate} Hz, {kbps} kb/s", rate = s.sample_rate, kbps = order.kbps(s)),
            (_, Some(h)) if order.is_hdr(s) => tr!("{hdr}, Rec.2020, 10-bit", hdr = h.label()),
            (_, Some(_)) => tr!("SDR, Rec.709 (the project is in HDR)").into(),
            (What::Gif, None) => tr!("256 colors, no sound").into(),
            _ => tr!("SDR, Rec.709").into(),
        };
        ui.add(egui::Label::new(theme::note(about)).truncate());
        ui.add_space(3.0);
        let seconds = length.seconds();
        let warning = match (self.presets.place, order.limit()) {
            _ if seconds <= 0.0 => None,
            (_, Some(l)) if order.what != What::Gif && !convert::can_fit(l, seconds) => Some(tr!("Too long for {size}: export a shorter part, or allow a larger file.", size = weight_label(l))),
            (_, Some(l)) if order.what != What::Gif && (l as f64) * 8.0 / seconds < 900e3 => Some(tr!("Long for {size}: the picture will be small. A shorter part would look better.", size = weight_label(l))),
            (Place::Upright, _) if seconds > 180.0 => Some(tr!("Over 3 minutes: YouTube will not take it as a Short.").into()),
            _ if order.is_clear() && self.glimpse.full && self.glimpse.shown.is_some_and(|seen| seen.3) => Some(tr!("At the cursor, clips cover the whole picture: nothing would show through. Mute the tracks of the background first.").into()),
            (Place::Gif, _) if seconds > 20.0 => Some(tr!("Very heavy at this length: draw a render region of a few seconds.").into()),
            _ => None,
        };
        let text = warning.map_or_else(|| theme::note(self.presets.place.about()), |w: String| theme::warning(w).size(theme::SMALL));
        ui.add(egui::Label::new(text).wrap());
    }

    fn range_row(&mut self, ui: &mut egui::Ui, st: &State) {
        let rate = st.doc.project.settings.frame_rate;
        theme::name(ui, tr!("Range"));
        ui.horizontal(|ui| {
            let region = st.region.map(|(a, b)| tr!("{start} → {end}", start = rate.timecode(a), end = rate.timecode(b)));
            let tip = region.clone().unwrap_or_default();
            let options = [(false, tr!("Whole project"), ""), (true, tr!("Render region"), tip.as_str())];
            ui.add_enabled_ui(region.is_some(), |ui| theme::choice(ui, &mut self.only_region, &options)).response.on_disabled_hover_text(tr!("Drag in the strip above the timeline ruler to draw one."));
            if let Some(region) = region.filter(|_| self.only_region) {
                ui.add(egui::Label::new(theme::note(region)).truncate());
            }
        });
        ui.end_row();
    }

    fn file_row(&mut self, ui: &mut egui::Ui, st: &State, length: Time, parts: &[Part]) {
        let s = &st.doc.project.settings;
        theme::name(ui, tr!("File"));
        let path = self.path(s);
        let order = self.presets.order;
        let pictures = order.what == What::Video(VideoCodec::Pictures);
        let mut browse = false;
        ui.horizontal(|ui| {
            browse = ui.button(icons::with(icons::FOLDER, tr!("Browse…"))).clicked();
            let shown = if pictures { export::folder_of(&path) } else { path.clone() };
            let name = shown.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let there = self.target.is_there(&shown);
            let mut tip = format!("{}\n{}", if pictures { tr!("Output folder") } else { tr!("Output file") }, shown.display());
            let text = match (pictures, there) {
                (true, false) => {
                    let n = order.frame_rate(s).frame_at(length).max(1);
                    theme::note(trn!("{name}: a folder of {n} picture", "{name}: a folder of {n} pictures", n, name = name))
                }
                // Nothing is ever taken out of a folder.
                (true, true) => theme::note(tr!("{name} is there already: a new folder goes beside it", name = name)),
                (_, true) => theme::note(tr!("{name} (will be replaced)", name = name)).color(theme::WARN),
                (_, false) => theme::note(name),
            };
            if matches!(order.what, What::Sound(_)) {
                parts.iter().for_each(|part| tip += &format!("\n{}", export::file_of(&path, part).display()));
            }
            ui.add(egui::Label::new(text).truncate()).on_hover_text(tip);
        });
        ui.end_row();
        if !browse {
            return;
        }
        let extension = path.extension().unwrap_or_default().to_string_lossy().into_owned();
        let dialog = rfd::FileDialog::new().set_title(tr!("Export")).add_filter(extension.to_uppercase(), &[&extension]).set_directory(&self.target.folder).set_file_name(path.file_name().unwrap_or_default().to_string_lossy());
        if let Some(p) = crate::outside::save_file(dialog, &extension)
            && let (Some(folder), Some(name)) = (p.parent(), p.file_name())
        {
            let name = name.to_string_lossy();
            let stem = name.strip_suffix(&format!(".{extension}")).unwrap_or(&name).to_owned();
            // The name offered, kept as it was: it still follows the place.
            if path.file_stem().is_some_and(|s| s.to_string_lossy() != stem) {
                (self.target.stem, self.target.typed) = (stem, Some(self.suffix()));
            }
            self.target.folder = folder.to_path_buf();
        }
    }

    /// The exports asked for.
    fn jobs(&mut self, ui: &mut egui::Ui) {
        if self.queue.jobs.is_empty() {
            return;
        }
        ui.add_space(8.0);
        let mut remove = None;
        let shown = self.queue.jobs.len().min(3) as f32;
        egui::ScrollArea::vertical().id_salt("exports").max_height(shown * (JOB + 3.0)).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            for job in self.queue.in_view() {
                if job_row(ui, job) {
                    remove = Some(job.id);
                }
            }
        });
        if let Some(id) = remove {
            self.queue.remove(id);
        }
    }

    /// The buttons. Returns whether to export.
    fn footer(&mut self, ui: &mut egui::Ui, st: &State, range: Option<(Time, Time)>) -> bool {
        if rveg_media::tools().is_none() {
            ui.add_space(6.0);
            ui.label(theme::warning(tr(rveg_media::NO_FFMPEG)));
            return false;
        }
        let (order, first) = (self.presets.order, self.presets.first());
        if let Some(text) = plugins::warning(&st.doc.project).filter(|_| order.what != What::Gif && order.what != What::Video(VideoCodec::Pictures)) {
            ui.add_space(6.0);
            ui.add(egui::Label::new(theme::warning(text)).wrap());
        }
        let length = range.map_or(st.doc.project.ends(), |(a, b)| b - a);
        let opening = st.rt.opening() > 0;
        let fits = order.what == What::Gif || order.limit().is_none_or(|l| convert::can_fit(l, length.seconds()));
        let text = if self.is_running() { tr!("Add to the queue") } else { tr!("Export") };
        theme::buttons(ui, |ui| {
            let button = theme::main_button(ui, !opening && fits && length > Time::ZERO, &icons::with(icons::EXPORT, text));
            let button = if opening { button.on_disabled_hover_text(tr!("The media of the project are still being opened.")) } else { button };
            ui.add_space(4.0);
            if order != first && theme::tool(ui, icons::RESET, tr!("Back to the settings of the preset")).clicked() {
                self.presets.order = first;
                self.presets.changed();
                self.unsaved = true;
            }
            button.clicked()
        })
    }
}

fn format_row(ui: &mut egui::Ui, order: &mut Order, s: &ProjectSettings) {
    let What::Video(codec) = settled(order, s).what else { return };
    theme::name(ui, tr!("Format"));
    ui.horizontal(|ui| {
        theme::combo("export_codec").selected_text(codec.label()).width(CHOICE).show_ui(ui, |ui| {
            for c in VideoCodec::ALL {
                let text = theme::entry(&format!("{}\t{}", c.label(), codec_note(c)));
                let ok = c != VideoCodec::H264 || !order.is_hdr(s);
                let entry = ui.add_enabled_ui(ok, |ui| ui.add(egui::Button::selectable(codec == c, text).min_size(vec2(380.0, 0.0)))).inner;
                if entry.on_disabled_hover_text(tr!("H.264 can't carry HDR: use HEVC, AV1, ProRes or DNxHR.")).clicked() {
                    order.what = What::Video(c);
                    if !c.grades().is_empty() {
                        // It weighs what it weighs.
                        order.limit = None;
                    }
                }
            }
        });
        if s.hdr.is_some() && codec.supports_hdr() && order.limit().is_none() {
            theme::choice(ui, &mut order.hdr, &[(true, "HDR", tr!("The range of light of the project, for the screens that have it")), (false, "SDR", tr!("The usual range, for every screen"))]);
        } else {
            ui.add(egui::Label::new(theme::note(codec_note(codec))).truncate());
        }
    });
    ui.end_row();
}

/// What there is where the project shows nothing.
fn background_row(ui: &mut egui::Ui, order: &mut Order) {
    theme::name(ui, tr!("Background"));
    let options = [
        (false, trc("background", "Black"), tr!("Where nothing is on the timeline, the movie is black")),
        (true, trc("background", "Transparent"), tr!("Where nothing is on the timeline, what the movie is laid over shows through")),
    ];
    if theme::choice(ui, &mut order.clear, &options) && order.clear {
        order.limit = None;
    }
    ui.end_row();
}

/// The sounds that go with the mix.
fn parts_row(ui: &mut egui::Ui, order: &mut Order, p: &Project, parts: &[Part]) {
    theme::name(ui, tr!("Sounds"));
    let alone = matches!(order.what, What::Sound(_));
    let can = Order { parts: Parts::Tracks, ..*order }.parts() != Parts::None;
    let several = p.audio_tracks.len() > 1;
    ui.horizontal(|ui| {
        let tip = if alone { tr!("Beside the mix, each part of it in a file of its own, as loud as it is in the mix") } else { tr!("In the same movie, after the mix, each part of it apart, as loud as it is in the mix. Players play the mix; an editing program opens them all") };
        let options = [
            (Parts::None, trc("sounds", "The mix"), tr!("Everything together")),
            (Parts::Buses, trc("sounds", "+ each bus"), tip),
            (Parts::Tracks, trc("sounds", "+ each track"), tip),
        ];
        let why = if several { tr!("Not in a file of a limited size: the picture needs the room") } else { tr!("There is only one audio track") };
        let mut chosen = order.parts();
        ui.add_enabled_ui(can && several, |ui| {
            if theme::choice(ui, &mut chosen, &options) {
                order.parts = chosen;
            }
        })
        .response
        .on_disabled_hover_text(why);
        if !parts.is_empty() {
            let names = parts.iter().map(|part| part.name.as_str()).collect::<Vec<_>>().join(", ");
            let text = trn!("and {n} more: {names}", "and {n} more: {names}", parts.len(), names = names);
            ui.add(egui::Label::new(theme::note(&text)).truncate()).on_hover_text(names);
        }
    });
    ui.end_row();
}

/// On which speakers it plays: for a project on six.
fn speakers_row(ui: &mut egui::Ui, order: &mut Order, s: &ProjectSettings) {
    theme::name(ui, tr!("Speakers"));
    let can = Order { around: true, ..*order }.channels(s) > 2;
    ui.horizontal(|ui| {
        let options = [(true, "5.1", tr!("The six speakers of a home cinema")), (false, tr!("Stereo"), tr!("What two speakers play of it: nothing is lost but the low one"))];
        let mut around = order.around && can;
        ui.add_enabled_ui(can, |ui| {
            if theme::choice(ui, &mut around, &options) {
                order.around = around;
            }
        })
        .response
        .on_disabled_hover_text(if order.what == What::Sound(SoundCodec::Mp3) { tr!("An MP3 only has two channels") } else { tr!("Not in a file of a limited size: the picture needs the room") });
        // The formats made to go on editing, and those of web pages, have a sound of their own.
        if around && matches!(order.what, What::Video(VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Av1)) {
            ui.add_space(8.0);
            let options = [(false, "AAC", tr!("What the web and computers read")), (true, "AC-3", tr!("Dolby Digital: what televisions and home cinema amplifiers read through their cable"))];
            theme::choice(ui, &mut order.ac3, &options);
        }
    });
    ui.end_row();
}

fn sound_rows(ui: &mut egui::Ui, order: &mut Order, s: &ProjectSettings, codec: SoundCodec) {
    theme::name(ui, tr!("Format"));
    let mut chosen = codec;
    let tip = |c: SoundCodec| match c {
        SoundCodec::Mp3 => tr!("Plays everywhere"),
        SoundCodec::Aac => tr!("Better than MP3 at the same size"),
        SoundCodec::Wav => tr!("Nothing is lost: to go on working on it"),
        SoundCodec::Flac => tr!("Nothing is lost, and half the size of a WAV"),
    };
    let options = SoundCodec::ALL.map(|c| (c, c.label(), tip(c)));
    if theme::choice(ui, &mut chosen, &options) {
        order.what = What::Sound(chosen);
    }
    ui.end_row();
    if !chosen.is_exact() {
        theme::name(ui, tr!("Bitrate"));
        let label = |k: u32| tr!("{kbps} kb/s", kbps = Order { audio_kbps: k, ..*order }.kbps(s));
        theme::combo("export_bitrate").selected_text(label(order.audio_kbps)).show_ui(ui, |ui| {
            for k in [320, 256, 192, 128, 96] {
                ui.selectable_value(&mut order.audio_kbps, k, label(k));
            }
        });
        ui.end_row();
    }
}

fn shape_rows(ui: &mut egui::Ui, order: &mut Order, s: &ProjectSettings, place: Place) {
    theme::name(ui, tr!("Shape"));
    let tip = |shape| match shape {
        Shape::Project => tr!("The shape of the project"),
        Shape::Tall => tr!("Upright: TikTok, Shorts, Reels, stories"),
        Shape::Portrait => tr!("Portrait: the largest in the feed of Instagram"),
        Shape::Square => tr!("Square"),
        Shape::Wide => tr!("Wide: YouTube, televisions"),
    };
    let name = |shape: Shape| shape.ratio().map_or_else(|| trc("shape", "Original").to_owned(), |(w, h)| format!("{w}:{h}"));
    let names = Shape::ALL.map(name);
    let options: Vec<(Shape, &str, &str)> = Shape::ALL.into_iter().zip(&names).map(|(shape, n)| (shape, n.as_str(), tip(shape))).collect();
    theme::choice(ui, &mut order.shape, &options);
    ui.end_row();
    if order.reshapes(s) {
        theme::name(ui, tr!("Framing"));
        let options = [
            (Framing::Blur, trc("framing", "Blurred edges"), tr!("The whole picture, over itself enlarged and blurred")),
            (Framing::Fill, trc("framing", "Fill"), tr!("The picture covers everything: drag it above to choose what is kept")),
            if order.is_clear() { (Framing::Black, trc("framing", "Transparent bars"), tr!("The whole picture, and nothing around it")) } else { (Framing::Black, trc("framing", "Black bars"), tr!("The whole picture, over black")) },
        ];
        theme::choice(ui, &mut order.framing, &options);
        ui.end_row();
    }
    theme::name(ui, tr!("Size"));
    let size = |lines| size_label(Order { lines, ..*order }.size(s));
    let named = |n: u32| match n {
        2160 => "4K".to_owned(),
        n => format!("{n}p"),
    };
    let name = |lines| match lines {
        Lines::Project => tr!("As in the project").to_owned(),
        Lines::Exactly(n) => named(n),
        Lines::AtLeast(_) | Lines::AtMost(_) => trc("size", "Automatic").to_owned(),
    };
    let automatic = place.order().lines;
    let mut all = vec![Lines::Project];
    if !matches!(automatic, Lines::Exactly(_) | Lines::Project) {
        all.insert(0, automatic);
    }
    let exact: &[u32] = if order.what == What::Gif { &[720, 540, 480, 360, 240, 180] } else { &[2160, 1440, 1080, 720, 480, 360] };
    all.extend(exact.iter().map(|n| Lines::Exactly(*n)));
    let mut chosen = order.lines;
    ui.horizontal(|ui| {
        theme::combo("export_size").selected_text(name(chosen)).width(CHOICE).show_ui(ui, |ui| {
            for lines in all {
                let text = theme::entry(&format!("{}\t{}", name(lines), size(lines)));
                if ui.add(egui::Button::selectable(chosen == lines, text).min_size(vec2(250.0, 0.0))).clicked() {
                    chosen = lines;
                }
            }
        });
        ui.label(theme::note(size(order.lines)));
    });
    order.lines = chosen;
    ui.end_row();
}

/// The frame rates worth offering for a project at `own`.
fn rates(own: FrameRate, gif: bool) -> Vec<FrameRate> {
    let all: Vec<FrameRate> = match (gif, own.den) {
        (true, _) => GIF_RATES.iter().rev().map(|r| FrameRate::new(*r, 1)).collect(),
        (_, 1001) => vec![FrameRate::FPS_59_94, FrameRate::FPS_29_97, FrameRate::FPS_23_976],
        _ => vec![FrameRate::FPS_60, FrameRate::FPS_50, FrameRate::FPS_30, FrameRate::FPS_25, FrameRate::FPS_24],
    };
    all.into_iter().filter(|r| r.fps() < own.fps() - 0.01).collect()
}

fn rate_row(ui: &mut egui::Ui, order: &mut Order, s: &ProjectSettings) {
    theme::name(ui, tr!("Frame rate"));
    let own = tr!("As in the project ({fps})", fps = fps_label(s.frame_rate));
    let label = |r: FrameRate| tr!("{fps} fps", fps = fps_label(r));
    // One asked for that the project does not reach: the project's.
    let mut chosen = order.rate.filter(|_| order.frame_rate(s) != s.frame_rate);
    let before = chosen;
    theme::combo("export_rate").selected_text(chosen.map_or(own.clone(), label)).width(CHOICE).show_ui(ui, |ui| {
        ui.selectable_value(&mut chosen, None, own);
        for r in rates(s.frame_rate, order.what == What::Gif) {
            ui.selectable_value(&mut chosen, Some(r), label(r));
        }
    });
    if chosen != before {
        order.rate = chosen;
    }
    ui.end_row();
}

fn encoding_rows(ui: &mut egui::Ui, order: &mut Order, codec: VideoCodec, s: &ProjectSettings) {
    if !codec.grades().is_empty() {
        return grade_row(ui, order, codec, s);
    }
    if codec.on_cards() {
        maker_row(ui, order, codec, s);
    }
    theme::name(ui, tr!("Quality"));
    if order.limit().is_some() {
        ui.label(theme::note(tr!("the best that fits in the size below")));
    } else {
        let label = quality_label(order.quality);
        // To the right, better quality (lower CRF).
        let label_width = ui.painter().layout_no_wrap(label.to_owned(), theme::font(theme::BODY), theme::TEXT).size().x;
        ui.spacing_mut().slider_width = (ui.available_width() - 86.0 - label_width).clamp(80.0, 170.0);
        crate::grip::slider(ui, &mut order.quality, *QUALITY.end()..=*QUALITY.start(), |s| s.text(label))
            .on_hover_text(tr!("Constant quality, on the CRF scale: the lower it is, the more faithful the image and the larger the file. The same number gives the same picture in every format."));
    }
    ui.end_row();
}

/// What is kept of the picture in a format made to go on editing.
fn grade_note(codec: VideoCodec, grade: Grade) -> &'static str {
    tr(match (codec, grade) {
        (VideoCodec::Pictures, Grade::Full) => n_("for color grading"),
        (VideoCodec::Pictures, _) => n_("enough most of the time"),
        (_, Grade::Proxy) => n_("a draft, to edit on a slow computer"),
        (_, Grade::Light) => n_("good, half the size"),
        (_, Grade::Normal) => n_("very good"),
        (VideoCodec::DnxHr, Grade::High) => n_("nothing lost to the eye, 10-bit"),
        (_, Grade::High) => n_("nothing lost to the eye"),
        (_, Grade::Full) => n_("all the colors: titles, effects"),
    })
}

fn grade_row(ui: &mut egui::Ui, order: &mut Order, codec: VideoCodec, s: &ProjectSettings) {
    theme::name(ui, tr!("Quality"));
    let (hdr, clear, size, fps) = (order.is_hdr(s), order.is_clear(), order.size(s), order.frame_rate(s).fps());
    let now = codec.grade(order.grade, hdr, clear);
    let name = |g: Grade| codec.grades().iter().find(|(own, _)| *own == g).map_or("", |(_, name)| *name);
    let weight = |g: Grade| codec.weight(g, size, fps).map(pace_label);
    ui.horizontal(|ui| {
        theme::combo("export_grade").selected_text(name(now)).width(CHOICE).show_ui(ui, |ui| {
            for (g, name) in codec.grades() {
                let can = codec.grade(*g, hdr, clear) == *g;
                let text = weight(*g).map_or_else(|| format!("{name}\t{}", grade_note(codec, *g)), |w| format!("{name}\t{} · {w}", grade_note(codec, *g)));
                let entry = ui.add_enabled_ui(can, |ui| ui.add(egui::Button::selectable(now == *g, theme::entry(&text)).min_size(vec2(400.0, 0.0)))).inner;
                let why = if clear { tr!("This one has no transparency") } else { tr!("HDR needs 10 bits") };
                if entry.on_disabled_hover_text(why).clicked() {
                    order.grade = *g;
                }
            }
        });
        let text = weight(now).unwrap_or_else(|| grade_note(codec, now).to_owned());
        ui.add(egui::Label::new(theme::note(text)).truncate());
    });
    ui.end_row();
}

/// Who encodes.
fn maker_row(ui: &mut egui::Ui, order: &mut Order, codec: VideoCodec, s: &ProjectSettings) {
    theme::name(ui, tr!("Encoding"));
    let known = cards::known(codec, order.is_hdr(s));
    ui.horizontal(|ui| {
        let options = [
            (true, trc("encoding", "Fast"), tr!("The graphics card encodes: several times faster, for a file of about the same size.")),
            (false, trc("encoding", "Best"), tr!("The processor encodes: slower, and a little better in what moves the most.")),
        ];
        // With only one able to do it, there is nothing to choose.
        let mut fast = match known {
            Some((card, processor)) => card.is_some() && (order.fast || !processor),
            None => order.fast,
        };
        let both = known.is_none_or(|(card, processor)| card.is_some() && processor);
        ui.add_enabled_ui(both, |ui| {
            if theme::choice(ui, &mut fast, &options) {
                order.fast = fast;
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
}

/// What the file may weigh.
fn limit_row(ui: &mut egui::Ui, order: &mut Order, place: Place) {
    theme::name(ui, tr!("File size"));
    ui.horizontal(|ui| {
        let mut on = order.limit.is_some();
        let tip = tr!("The file never weighs more than this: the picture is made as good as it can be within it");
        if ui.checkbox(&mut on, tr!("At most")).on_hover_text(tip).changed() {
            order.limit = on.then(|| place.order().limit.unwrap_or(20 * MB));
        }
        let mut mb = order.limit.unwrap_or(20 * MB) as f64 / MB as f64;
        ui.add_enabled_ui(on, |ui| {
            let value = egui::DragValue::new(&mut mb).range(0.5..=10_000.0).speed(0.2).custom_formatter(|v, _| decimal(v, if (v - v.round()).abs() > 0.05 { 1 } else { 0 })).custom_parser(|t| t.trim().replace(',', ".").parse().ok()).suffix(format!(" {}", tr!("MB")));
            if ui.add(value).changed() {
                order.limit = Some((mb * MB as f64) as u64);
            }
            theme::menu(ui, icons::CHEVRON_DOWN, tr!("The sizes Discord allows"), |ui| {
                for (what, mb) in LIMITS {
                    let text = theme::entry(&format!("{}\t{}", weight_label(mb * MB), tr(what)));
                    if ui.add(egui::Button::selectable(order.limit == Some(mb * MB), text).min_size(vec2(260.0, 0.0))).clicked() {
                        order.limit = Some(mb * MB);
                    }
                }
            });
        });
    });
    ui.end_row();
}

/// What is said of a file, with the loudness its sound was brought to.
fn level(text: String, r: &Report) -> String {
    r.loud.as_ref().map_or(text.clone(), |l| format!("{text} · {}", crate::loud_ui::lufs(l.after.loudness)))
}

/// An export of the list, with how far it is. Returns whether it is to be stopped, or taken away.
fn job_row(ui: &mut egui::Ui, job: &Job) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), JOB), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, theme::ROUND, theme::FIELD);
    let (icon, color) = match &job.state {
        export_queue::State::Done(Ok(_)) => (icons::CHECK, theme::GOOD),
        export_queue::State::Done(Err(_)) => (icons::WARNING, theme::WARN),
        export_queue::State::Running(..) => (icons::EXPORT, theme::BRIGHT),
        export_queue::State::Waiting => (icons::EXPORT, theme::FAINT),
    };
    if matches!(job.state, export_queue::State::Running(..)) {
        let done = Rect::from_min_size(rect.min, vec2(rect.width() * job.progress.fraction(), rect.height()));
        p.with_clip_rect(done).rect_filled(rect, theme::ROUND, theme::faded(theme::CHOSEN, 0.75));
    }
    p.rect_stroke(rect, theme::ROUND, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
    p.text(pos2(rect.left() + 14.0, rect.center().y), Align2::CENTER_CENTER, icon, theme::font(13.0), color);
    let mut tip = job.path.display().to_string();
    let (text, color) = match &job.state {
        export_queue::State::Done(Ok(r)) => {
            let weight = weight_label(r.bytes);
            let took = decimal(r.seconds, 1);
            tip = r.path.display().to_string();
            r.others.iter().for_each(|other| tip += &format!("\n{}", other.display()));
            if r.frames == 0 {
                (level(tr!("{size} in {secs} s", size = weight, secs = took), r), theme::TEXT)
            } else {
                tip += &format!("\n{}", tr!("{fps} fps, encoded by: {device}", fps = format!("{:.0}", r.frames as f64 / r.seconds.max(1e-3)), device = device_name(r.device)));
                if let Some(but) = r.but() {
                    tip += &format!("\n{but}");
                }
                (level(tr!("{picture} · {fps} fps · {size} in {secs} s", picture = size_label(r.size), fps = fps_label(r.rate), size = weight, secs = took), r), theme::TEXT)
            }
        }
        export_queue::State::Done(Err(e)) => {
            tip += &format!("\n{e}");
            (e.clone(), theme::WARN)
        }
        _ => (job.text(), theme::BRIGHT),
    };
    resp.on_hover_text(tip);
    let buttons = if matches!(job.state, export_queue::State::Done(Ok(_))) { 54.0 } else { 28.0 };
    let (left, right) = (rect.left() + 28.0, rect.right() - buttons - 4.0);
    let text = theme::cut(&p, &text, theme::font(theme::SMALL), color, (right - left) * 0.62);
    let name = job.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let name = theme::cut(&p, &name, theme::font(theme::BODY), theme::BRIGHT, right - left - text.size().x - 14.0);
    p.galley(pos2(left, rect.center().y - name.size().y / 2.0), name, theme::BRIGHT);
    p.galley(pos2(right - text.size().x, rect.center().y - text.size().y / 2.0), text, color);
    let mut remove = false;
    let place = Rect::from_min_max(pos2(right + 4.0, rect.top()), rect.max - vec2(2.0, 0.0));
    let mut ui = ui.new_child(egui::UiBuilder::new().id_salt(job.id).max_rect(place).layout(egui::Layout::right_to_left(egui::Align::Center)));
    ui.spacing_mut().item_spacing.x = 2.0;
    let what = if job.is_done() { tr!("Take off the list") } else { tr!("Cancel this export") };
    if theme::tool(&mut ui, icons::CLOSE, what).clicked() {
        remove = true;
    }
    if let export_queue::State::Done(Ok(r)) = &job.state
        && theme::tool(&mut ui, icons::FOLDER, tr!("Show in Explorer")).clicked()
    {
        crate::outside::show_in_explorer(&r.path);
    }
    remove
}

#[cfg(test)]
mod tests {
    use rveg_video::color::Hdr;

    use super::*;

    #[test]
    fn a_file_is_named_after_the_project_and_what_it_is_for() {
        let mut t = Target { folder: PathBuf::from("D:/films"), stem: "Trip".into(), ..Target::default() };
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/films/Trip.mp4"));
        assert_eq!(t.path(" - YouTube", "mp4"), PathBuf::from("D:/films/Trip - YouTube.mp4"));
        // A name with dots stays whole.
        t.stem = "Trip v1.2".into();
        assert_eq!(t.path("", "mov"), PathBuf::from("D:/films/Trip v1.2.mov"));
        // Typed: as it is, for that place only.
        t.typed = Some(" - Discord".into());
        assert_eq!((t.path(" - Discord", "mp4"), t.path(" - YouTube", "mp4")), (PathBuf::from("D:/films/Trip v1.2.mp4"), PathBuf::from("D:/films/Trip v1.2 - YouTube.mp4")));
    }

    #[test]
    fn a_timeline_gives_its_name_to_its_file() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        st.doc.path = Some("D:/films/Trip.rveg".into());
        let mut t = Target::default();
        t.follow(&st);
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/films/Trip.mp4"));
        t.folder = "D:/exports".into();
        crate::timelines_ui::create(&mut st);
        t.follow(&st);
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/exports/Trip - Timeline 2.mp4"));
        // The main one keeps the name of the project.
        crate::timelines_ui::next(&mut st, true);
        t.follow(&st);
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/exports/Trip.mp4"));
    }

    #[test]
    fn hdr_goes_to_a_format_that_carries_it() {
        let mut s = ProjectSettings::default();
        let order = Place::YouTube.order();
        assert_eq!(settled(&order, &s).what, What::Video(VideoCodec::H264));
        s.hdr = Some(Hdr::default());
        assert_eq!(settled(&order, &s).what, What::Video(VideoCodec::Hevc));
        assert_eq!(settled(&Place::Discord.order(), &s).what, What::Video(VideoCodec::H264), "made in SDR");
        let overlay = Order { hdr: true, ..Place::Overlay.order() };
        assert!(settled(&overlay, &s) == overlay && !overlay.is_hdr(&s), "transparent before all");
    }

    #[test]
    fn frame_rates_are_those_a_project_can_give() {
        assert_eq!(rates(FrameRate::FPS_60, false), [FrameRate::FPS_50, FrameRate::FPS_30, FrameRate::FPS_25, FrameRate::FPS_24]);
        assert_eq!(rates(FrameRate::FPS_59_94, false), [FrameRate::FPS_29_97, FrameRate::FPS_23_976]);
        assert_eq!(rates(FrameRate::FPS_30, true), [FrameRate::FPS_25, FrameRate::new(20, 1), FrameRate::new(10, 1)]);
        assert_eq!(weight_label(20 * MB), "20 MB");
        assert_eq!(weight_label(3_460_000), "3.5 MB");
        assert_eq!((pace_label(28e6), pace_label(5.6e6)), ("1.7 GB per minute".into(), "336 MB per minute".into()));
    }
}
