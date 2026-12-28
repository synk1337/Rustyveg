//! The "Vertical version" window: the project in another shape, its frame going after whoever is
//! filmed ([`rveg_engine::vertical`]). On the left what was filmed, on which one points at whom to
//! follow and draws the player's camera; on the right what it will look like; below, the layouts, as
//! they are on this very picture.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use rveg_core::{Time, tr};
use rveg_core::i18n::{n_, tr};
use rveg_engine::facecam::Part;
use rveg_engine::timelines;
use rveg_engine::vertical::{self, Eyes, Layout, Shown, Wish};
use rveg_engine::watch::{Seen, watch};
use rveg_engine::{Id, Project, Quality, Runtime, event_graded, plan_frame};
use serde_json::{Value, json};

use crate::app::State;
use crate::{gpu, icons, theme, timelines_ui, user_file};

const FILE: &str = "vertical.json";
/// The room for what was filmed, and for the result.
const SOURCE: Vec2 = vec2(560.0, 315.0);
const RESULT: Vec2 = vec2(262.0, 466.0);
/// The picture of a layout.
const TILE: Vec2 = vec2(54.0, 96.0);
/// How near an edge is grabbed (px).
const GRAB: f32 = 8.0;
/// The smallest camera that can be drawn, of the width and of the height.
const LEAST: f32 = 0.04;
/// Where a camera that was not found is put, to be moved.
const SOMEWHERE: Part = [0.02, 0.68, 0.27, 0.97];

const SHAPES: [(f64, &str, &str); 4] = [
    (9.0 / 16.0, "9:16", n_("TikTok, YouTube Shorts, Instagram Reels")),
    (4.0 / 5.0, "4:5", n_("Posts of Instagram and Facebook")),
    (1.0, "1:1", n_("Square")),
    (16.0 / 9.0, "16:9", n_("YouTube, television")),
];

const LAYOUTS: [(Layout, &str, &str, &str); 6] = [
    (Layout::Follow, "follow", n_("Subject"), n_("The frame follows whoever is filmed; without anyone, it stays in the middle")),
    (Layout::Two, "two", n_("Two people"), n_("The same, but two people too far apart are shown one above the other")),
    (Layout::CamAbove, "above", n_("Camera above"), n_("The camera of the player above the game")),
    (Layout::CamBelow, "below", n_("Camera below"), n_("The camera of the player below the game")),
    (Layout::CamOver, "over", n_("Camera over"), n_("The game on the whole height, the camera of the player over it")),
    (Layout::Whole, "whole", n_("Whole picture"), n_("Nothing is cut: the picture over itself, enlarged and blurred")),
];

/// A part of a media being watched.
struct Job {
    media: Id,
    pictures: f32,
    seen: Receiver<Option<Seen>>,
    share: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

/// The project in its new shape, kept from a picture to the next.
struct Trial {
    key: u64,
    project: Project,
    rt: Runtime,
    shown: Vec<Shown>,
}

/// What the pictures of the window show: what is wished for, and the instant.
#[derive(Clone, Copy, PartialEq)]
struct Asked {
    key: u64,
    at: Time,
    tiles: bool,
}

/// The pictures of an instant, made on a thread.
struct Made {
    asked: Asked,
    trial: Arc<Trial>,
    result: egui::ColorImage,
    source: Option<egui::ColorImage>,
    tiles: Vec<egui::ColorImage>,
    /// What was filmed: the media, its picture, and the parts of it that are shown.
    filmed: Option<(Id, i64)>,
    parts: Vec<[f64; 4]>,
}

/// What is dragged on the picture: which sides of the camera (left, top, right, bottom), from where,
/// and what it was.
type Hold = ([bool; 4], Pos2, Part);

#[derive(Default)]
pub struct Vertical {
    open: bool,
    loaded: bool,
    wish: Wish,
    /// The layout was chosen, rather than suggested.
    decided: bool,
    copy: bool,
    /// For these clips only, when the project already has the shape.
    clips: Vec<Id>,
    all: bool,
    eyes: Arc<Eyes>,
    /// Changes with all that is known.
    known: u64,
    job: Option<Job>,
    /// Pictures already watched since it started, and those still to come after the job.
    pace: (f32, f32),
    /// The state of the project in which nothing was missing.
    complete: Option<(u64, u64)>,
    /// Media that could not be watched.
    failed: Vec<Id>,
    at: Time,
    /// Since when it plays, and from where.
    playing: Option<(f64, Time)>,
    work: Option<Receiver<Made>>,
    made: Option<Made>,
    textures: Vec<egui::TextureHandle>,
    hold: Option<Hold>,
    /// To be made as soon as everything was watched (automated checks).
    go: bool,
}

impl Vertical {
    /// Opens the window; `clips`: those chosen, for a project that already has its shape.
    pub fn show_for(&mut self, st: &State, clips: Vec<Id>) {
        if !std::mem::replace(&mut self.loaded, true) {
            (self.copy, self.wish.calm) = (true, 0.5);
            if let Some(v) = user_file::read(FILE).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                self.copy = v["copy"].as_bool().unwrap_or(true);
                self.wish.calm = v["calm"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0);
                self.wish.shape = SHAPES.iter().find(|s| v["shape"].as_str() == Some(s.1)).map_or(self.wish.shape, |s| s.0);
            }
        }
        let s = &st.doc.project.settings;
        let own = f64::from(s.width) / f64::from(s.height);
        if let Some(same) = SHAPES.iter().find(|x| (own / x.0 - 1.0).abs() < 0.01).filter(|x| x.0 <= 1.0) {
            self.wish.shape = same.0;
        } else if self.wish.shape > 1.0 && own > 1.0 {
            self.wish.shape = SHAPES[0].0;
        }
        let whole = |id: &Id| rveg_engine::edit::video_event(&st.doc.project, *id).is_some();
        self.clips = clips.into_iter().filter(whole).collect();
        self.all = self.clips.is_empty();
        if !self.open {
            // On something that was filmed, whatever is under the cursor.
            let p = &st.doc.project;
            let first = || p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| vertical::filmed(p, e.media)).map(|e| e.start).min();
            self.at = if vertical::main_clip(p, &st.rt, st.cursor).is_some() { st.cursor } else { first().unwrap_or(st.cursor) };
            (self.playing, self.made) = (None, None);
            self.learn(|eyes| eyes.forget_timelines(p));
        }
        self.open = true;
    }

    /// Automated checks: `open` or `clips`, a shape (`4:5` as `4x5`), a layout, `at=SECONDS`, `calm=0..1`,
    /// `zoom=1..2`, `cam=L/T/R/B` in percent, `copy`, `here`, then `go`.
    pub fn automate(&mut self, st: &State, text: &str) {
        for word in text.split(',').map(str::trim) {
            let (name, value) = word.split_once('=').unwrap_or((word, ""));
            let number = value.parse::<f64>().unwrap_or(0.0);
            if let Some(l) = LAYOUTS.iter().find(|l| l.1 == name) {
                self.pick(st, l.0);
            } else if let Some(s) = SHAPES.iter().find(|s| s.1.replace(':', "x") == name) {
                self.wish.shape = s.0;
            } else {
                match name {
                    "open" => self.show_for(st, Vec::new()),
                    "clips" => self.show_for(st, st.selection.clone()),
                    "at" => self.at = Time::from_seconds(number),
                    "calm" => self.wish.calm = number,
                    "zoom" => self.wish.zoom = number,
                    "cam" => {
                        let v: Vec<f32> = value.split('/').filter_map(|v| v.parse().ok()).collect();
                        if let (&[l, t, r, b], Some(e)) = (&v[..], vertical::main_clip(&st.doc.project, &st.rt, self.at)) {
                            let media = e.media;
                            self.learn(|eyes| eyes.drawn.insert(media, Some([l, t, r, b].map(|v| v / 100.0))));
                        }
                    }
                    "copy" => self.copy = true,
                    "here" => self.copy = false,
                    "go" => self.go = true,
                    _ => {}
                }
            }
        }
    }

    /// Another project is opened: what was seen was in the videos of the last one.
    pub fn elsewhere(&mut self) {
        self.stop();
        let (loaded, wish, copy) = (self.loaded, self.wish, self.copy);
        *self = Vertical { loaded, copy, wish: Wish { calm: wish.calm, shape: wish.shape, ..Wish::default() }, known: self.known + 1, ..Vertical::default() };
    }

    fn stop(&mut self) {
        if let Some(j) = self.job.take() {
            j.stop.store(true, Ordering::Relaxed);
        }
    }

    fn learn<R>(&mut self, change: impl FnOnce(&mut Eyes) -> R) -> R {
        self.known += 1;
        change(Arc::make_mut(&mut self.eyes))
    }

    /// The clips it is for: all of them, but in a project that already has this shape.
    fn ids(&self, p: &Project) -> Option<Vec<Id>> {
        (!self.all && !self.reshapes(p)).then(|| self.clips.clone())
    }

    fn reshapes(&self, p: &Project) -> bool {
        (f64::from(p.settings.width) / f64::from(p.settings.height) / self.wish.shape - 1.0).abs() > 0.01
    }

    fn pick(&mut self, st: &State, layout: Layout) {
        (self.wish.layout, self.decided) = (layout, true);
        self.wish.share = None;
        // A camera that was not found is drawn somewhere, to be put in its place.
        if layout.has_camera()
            && let Some(media) = vertical::main_clip(&st.doc.project, &st.rt, self.at).map(|e| e.media)
            && self.eyes.cam(media).is_none()
        {
            self.learn(|eyes| eyes.drawn.insert(media, Some(SOMEWHERE)));
        }
    }

    /// Everything that is needed was watched.
    fn ready(&self) -> bool {
        self.complete.is_some() && self.job.is_none()
    }

    fn progress_share(&self) -> f32 {
        let share = self.job.as_ref().map_or((0.0, 0.0), |j| (j.pictures, f32::from_bits(j.share.load(Ordering::Relaxed))));
        (self.pace.0 + share.0 * share.1) / (self.pace.0 + share.0 + self.pace.1).max(1.0)
    }

    /// Follows what goes on in the background, called at every frame. The version asked for in advance
    /// is made when it is ready.
    pub fn poll(&mut self, st: &mut State, ctx: &egui::Context) {
        if let Some(clips) = st.upright.take() {
            self.show_for(st, clips);
        }
        if let Some(j) = &self.job {
            match j.seen.try_recv() {
                Ok(seen) => {
                    let (media, pictures) = (j.media, j.pictures);
                    self.job = None;
                    self.pace.0 += pictures;
                    match seen {
                        Some(seen) => self.learn(|eyes| learn(eyes, media, seen)),
                        None => self.failed.push(media),
                    }
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(TryRecvError::Disconnected) => {
                    self.failed.push(j.media);
                    self.job = None;
                }
            }
        }
        let state = (st.content(), self.known);
        if self.open && self.job.is_none() && self.complete != Some(state) {
            self.look(st, ctx, state);
        }
        if self.go && self.ready() {
            self.go = false;
            self.make(st);
        }
    }

    /// Starts watching what is missing.
    fn look(&mut self, st: &State, ctx: &egui::Context, state: (u64, u64)) {
        let p = &st.doc.project;
        let ids = self.ids(p);
        let missing = self.eyes.missing(p, &st.rt, ids.as_deref());
        let mut todo = missing.into_iter().filter(|m| !self.failed.contains(&m.0));
        let Some((media, first, last)) = todo.next() else {
            self.complete = Some(state);
            self.pace = (0.0, 0.0);
            if !self.decided {
                self.wish.layout = self.eyes.suggest(p, ids.as_deref());
            }
            return;
        };
        self.pace.1 = todo.map(|(_, a, b)| (b - a + 1) as f32).sum();
        self.complete = None;
        let src = st.rt.video(media);
        let (say, seen) = channel();
        let (share, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        self.job = Some(Job { media, pictures: (last - first + 1) as f32, seen, share: share.clone(), stop: stop.clone() });
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let each = |s: f32| {
                share.store(s.to_bits(), Ordering::Relaxed);
                !stop.load(Ordering::Relaxed)
            };
            let _ = say.send(watch(src.as_ref(), first, last, &each));
            ctx.request_repaint();
        });
    }

    /// Makes the version, in a timeline of its own or in the one that is open.
    fn make(&mut self, st: &mut State) {
        self.open = false;
        self.playing = None;
        let shape = SHAPES.iter().find(|s| (s.0 - self.wish.shape).abs() < 1e-9).map(|s| s.1);
        user_file::save(FILE, &json!({ "copy": self.copy, "calm": self.wish.calm, "shape": shape }).to_string());
        let ids = self.ids(&st.doc.project);
        let (rt, eyes, wish, above) = (st.rt.clone(), self.eyes.clone(), self.wish, self.above());
        if self.copies(&st.doc.project) {
            let (mut p, mut new) = (st.doc.project.clone(), None);
            vertical::apply(&mut p, &rt, &eyes, &wish, ids.as_deref(), above);
            st.doc.edit(n_("Vertical version"), |project| {
                let name = timelines_ui::open_name(project).unwrap_or_else(|| tr!("Main timeline").to_owned());
                new = Some(timelines::version(project, &format!("{name} {}", shape.unwrap_or("9:16")), p));
            });
            if let Some(new) = new {
                timelines_ui::open_version(st, None, new);
                let s = &st.doc.project.settings;
                st.status = tr!("Its own timeline, {width} × {height}: the other one stays as it was", width = s.width, height = s.height);
            }
            return;
        }
        st.doc.edit(n_("Vertical version"), |p| {
            vertical::apply(p, &rt, &eyes, &wish, ids.as_deref(), above);
        });
        let s = &st.doc.project.settings;
        st.status = tr!("The project is now {width} × {height}", width = s.width, height = s.height);
    }

    /// The name of the track it adds.
    fn above(&self) -> &'static str {
        if self.wish.layout == Layout::Two { tr!("Second person") } else { tr!("Camera") }
    }

    /// Whether a timeline of its own is made.
    fn copies(&self, p: &Project) -> bool {
        self.copy && self.reshapes(p)
    }

    /// In the bar at the bottom of the editor, while the pictures are watched and the window closed.
    pub fn progress(&mut self, ui: &mut egui::Ui) {
        if self.open || self.job.is_none() {
            return;
        }
        let share = self.progress_share();
        let text = tr!("Vertical version: {percent}%", percent = format!("{:.0}", share * 100.0));
        if theme::progress_chip(ui, &text, share).on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.open = true;
        }
    }

    // ---- Pictures ---------------------------------------------------------------------------------

    /// Asks for the pictures of what is shown now, one at a time.
    fn refresh(&mut self, ctx: &egui::Context, st: &State, gpu: &gpu::Shared) {
        if let Some(rx) = &self.work {
            match rx.try_recv() {
                Ok(mut made) => {
                    self.work = None;
                    // Nothing filmed: a black point, a texture cannot be empty.
                    let nothing = || egui::ColorImage::filled([1, 1], Color32::BLACK);
                    let mut images = vec![std::mem::take(&mut made.result), made.source.take().unwrap_or_else(nothing)];
                    images.append(&mut made.tiles);
                    for (i, image) in images.into_iter().enumerate() {
                        match self.textures.get_mut(i) {
                            Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                            None => self.textures.push(ctx.load_texture("vertical", image, egui::TextureOptions::LINEAR)),
                        }
                    }
                    self.made = Some(made);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.work = None,
            }
        }
        let p = &st.doc.project;
        let ids = self.ids(p);
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (st.content(), self.known, self.wish.layout as u8, ids.as_ref()).hash(&mut h);
            [self.wish.shape, self.wish.zoom, self.wish.calm, self.wish.share.unwrap_or(-1.0)].map(f64::to_bits).hash(&mut h);
            h.finish()
        };
        let asked = Asked { key, at: self.at, tiles: self.playing.is_none() && self.hold.is_none() };
        let shown = self.made.as_ref().map(|m| m.asked);
        if shown == Some(asked) || shown.is_some_and(|s| s.tiles && Asked { tiles: false, ..s } == asked) {
            return;
        }
        let (tx, rx) = channel();
        self.work = Some(rx);
        let trial = self.made.as_ref().map(|m| m.trial.clone()).filter(|t| t.key == key);
        let (project, rt, eyes, wish, gpu, above) = (p.clone(), st.rt.clone(), self.eyes.clone(), self.wish, gpu.clone(), self.above());
        let sharp = ctx.pixels_per_point().clamp(1.0, 2.0);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let trial = trial.unwrap_or_else(|| Arc::new(Trial::new(key, project.clone(), &rt, &eyes, &wish, ids.as_deref(), above)));
            let _ = tx.send(pictures(asked, trial, &project, &rt, &eyes, &wish, &gpu, sharp));
            ctx.request_repaint();
        });
    }

    // ---- The window -------------------------------------------------------------------------------

    pub fn show(&mut self, ctx: &egui::Context, st: &mut State, gpu: &gpu::Shared) {
        if !self.open {
            return;
        }
        let end = st.doc.project.duration();
        if let Some((since, from)) = self.playing {
            self.at = from + Time::from_seconds(ctx.input(|i| i.time) - since);
            if self.at >= end {
                (self.at, self.playing) = (Time::ZERO, Some((ctx.input(|i| i.time), Time::ZERO)));
            }
            ctx.request_repaint_after(Duration::from_millis(15));
        }
        self.at = self.at.min((end - st.doc.project.settings.frame_rate.frame_duration()).max(Time::ZERO));
        self.refresh(ctx, st, gpu);
        let (mut closed, mut make) = (false, false);
        let window = egui::Window::new(tr!("Vertical version")).id(egui::Id::unique("vertical")).title_bar(false).resizable(false).pivot(Align2::CENTER_CENTER).default_pos(ctx.viewport_rect().center());
        window.show(ctx, |ui| {
            ui.set_width(SOURCE.x + 14.0 + RESULT.x);
            closed = theme::window_head(ui, icons::PHONE, tr!("Vertical version"), true);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                ui.vertical(|ui| {
                    ui.set_width(SOURCE.x);
                    self.source(ui, st);
                    self.time_bar(ui, st, end);
                    ui.add_space(4.0);
                    self.layouts(ui, st);
                    ui.add_space(4.0);
                    self.settings(ui, st);
                });
                self.result(ui, st);
            });
            make = self.footer(ui, st);
        });
        if closed {
            (self.open, self.playing) = (false, None);
        }
        if make {
            self.make(st);
        }
    }

    /// What was filmed, with what is kept of it.
    fn source(&mut self, ui: &mut egui::Ui, st: &State) {
        let (rect, resp) = ui.allocate_exact_size(SOURCE, Sense::click_and_drag());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, theme::ROUND, theme::STAGE);
        let (Some(made), Some(texture)) = (&self.made, self.textures.get(1)) else { return };
        let Some((media, frame)) = made.filmed else {
            p.text(rect.center(), Align2::CENTER_CENTER, tr!("Nothing was filmed here"), theme::font(theme::BODY), theme::DIM);
            return;
        };
        let size = texture.resolution_vec2();
        let img = Rect::from_center_size(rect.center(), size * (rect.width() / size.x).min(rect.height() / size.y));
        p.image(texture.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        let on = |[l, t, r, b]: [f32; 4]| Rect::from_min_max(img.min + vec2(l, t) * img.size(), img.min + vec2(r, b) * img.size());
        let camera = self.eyes.cam(media).filter(|_| self.wish.layout.has_camera());
        let mut kept: Vec<Rect> = made.parts.iter().map(|p| on(p.map(|v| v as f32))).collect();
        let shown = kept.len();
        kept.extend(camera.map(on));
        shade(&p, img, &kept);
        for r in &kept[..shown] {
            p.rect_stroke(*r, 0, Stroke::new(2.0, theme::BRIGHT), StrokeKind::Inside);
        }

        // Whom to follow.
        let under = resp.hover_pos().filter(|h| img.contains(*h));
        let part = |h: Pos2| [((h.x - img.left()) / img.width()).clamp(0.0, 1.0), ((h.y - img.top()) / img.height()).clamp(0.0, 1.0)];
        let mut held = [false; 4];
        if let Some(r) = camera.map(on) {
            held = resp.hover_pos().map_or(held, |h| grip(r, h));
            let holding = self.hold.is_some();
            p.rect_stroke(r, 0, Stroke::new(2.0, if holding || held.contains(&true) { theme::MARK } else { theme::ACCENT }), StrokeKind::Outside);
            theme::badge(&p, r.left_top() + vec2(4.0, 4.0), Align2::LEFT_TOP, tr!("Camera"), theme::BRIGHT);
            for c in [r.left_top(), r.right_top(), r.left_bottom(), r.right_bottom()] {
                p.rect_filled(Rect::from_center_size(c, Vec2::splat(7.0)), 1, theme::BRIGHT);
            }
        }
        let follows = !matches!(self.wish.layout, Layout::Whole);
        let mut hot = None;
        if follows {
            for f in self.eyes.faces(media, frame) {
                let r = on([f.x - f.w / 2.0, f.y - f.h / 2.0, f.x + f.w / 2.0, f.y + f.h / 2.0]);
                if camera.is_some_and(|c| on(c).contains(r.center())) {
                    continue;
                }
                let over = !held.contains(&true) && under.is_some_and(|h| r.expand(3.0).contains(h));
                if over {
                    hot = Some(*f);
                }
                p.rect_stroke(r, 2, Stroke::new(if over { 2.0 } else { 1.0 }, if over { theme::MARK } else { theme::BRIGHT.gamma_multiply(0.6) }), StrokeKind::Outside);
            }
        }
        let chosen = self.eyes.chosen_at(media, frame);
        if let Some(c) = chosen.filter(|_| follows) {
            let at = img.min + vec2(c.at[0], c.at[1]) * img.size();
            p.circle(at, 5.0, theme::MARK, Stroke::new(1.5, theme::STAGE));
        }

        // The camera is dragged; anything else is pointed at.
        if let (Some(cam), Some(q)) = (camera, crate::grip::pressed(&resp))
            && grip(on(cam), q).contains(&true)
        {
            crate::grip::point(&resp);
        }
        if resp.drag_started()
            && let (Some(cam), Some(from)) = (camera, ui.input(|i| i.pointer.press_origin()))
        {
            let sides = grip(on(cam), from);
            if sides.contains(&true) {
                self.hold = Some((sides, from, cam));
            }
        }
        if let (Some((sides, from, was)), Some(now)) = (self.hold, resp.interact_pointer_pos()) {
            let cam = pulled(was, sides, (now - from) / img.size());
            if self.eyes.cam(media) != Some(cam) {
                self.learn(|eyes| eyes.drawn.insert(media, Some(cam)));
            }
        }
        if resp.drag_stopped() {
            self.hold = None;
        }
        if let Some(h) = under.filter(|_| follows && resp.clicked() && !held.contains(&true)) {
            let at = hot.map_or(part(h), |f| [f.x, f.y]);
            let near = chosen.is_some_and(|c| hot.is_some_and(|f| (f.x - c.at[0]).abs() < f.w && (f.y - c.at[1]).abs() < f.h) || (h - (img.min + vec2(c.at[0], c.at[1]) * img.size())).length() < 9.0);
            self.learn(|eyes| if near { eyes.forget(media, frame); } else { eyes.choose(media, frame, at) });
        }
        let cursor = match (self.hold.map_or(held, |h| h.0), hot) {
            ([true, true, true, true], _) => CursorIcon::Move,
            ([true, true, ..] | [_, _, true, true], _) => CursorIcon::ResizeNwSe,
            ([_, true, true, _] | [true, _, _, true], _) => CursorIcon::ResizeNeSw,
            ([true, ..] | [_, _, true, _], _) => CursorIcon::ResizeHorizontal,
            ([_, true, ..] | [.., true], _) => CursorIcon::ResizeVertical,
            (_, Some(_)) => CursorIcon::PointingHand,
            _ => CursorIcon::Default,
        };
        let resp = resp.on_hover_cursor(cursor);
        if self.hold.is_none() && follows && !st.doc.project.media.is_empty() {
            let tip = if held.contains(&true) {
                tr!("Drag the camera of the player, or its edges, to where it is in the picture")
            } else if chosen.is_some() && hot.is_some() {
                tr!("Click again to let the frame choose by itself")
            } else {
                tr!("Click on someone, or on a place, for the frame to follow in this shot")
            };
            resp.on_hover_text_at_pointer(tip);
        }
    }

    /// The instant shown, and the button that plays.
    fn time_bar(&mut self, ui: &mut egui::Ui, st: &State, end: Time) {
        ui.horizontal(|ui| {
            let on = self.playing.is_some();
            if theme::toggle(ui, if on { icons::PAUSE } else { icons::PLAY }, on, tr!("Play here, without sound")).clicked() {
                self.playing = if on { None } else { Some((ui.input(|i| i.time), self.at)) };
            }
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag());
            let long = end.seconds().max(1e-3);
            let x = |t: Time| rect.left() + 6.0 + (rect.width() - 12.0) * (t.seconds() / long) as f32;
            let p = ui.painter_at(rect);
            let bar = Rect::from_min_max(pos2(rect.left() + 6.0, rect.center().y - 2.0), pos2(rect.right() - 6.0, rect.center().y + 2.0));
            p.rect_filled(bar, 2, theme::RAISED);
            p.rect_filled(Rect::from_min_max(bar.min, pos2(x(self.at), bar.bottom())), 2, theme::CHOSEN);
            // Where the clips start, as long as they can be told apart.
            let starts = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.start);
            for t in starts.take(400) {
                p.vline(x(t), (bar.top() - 3.0)..=(bar.bottom() + 3.0), Stroke::new(1.0, theme::FAINT));
            }
            p.circle_filled(pos2(x(self.at), rect.center().y), if resp.hovered() || resp.dragged() { 6.0 } else { 5.0 }, theme::BRIGHT);
            if let Some(h) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked() || resp.is_pointer_button_down_on()) {
                let rate = st.doc.project.settings.frame_rate;
                let t = f64::from((h.x - bar.left()) / bar.width()).clamp(0.0, 1.0) * long;
                self.at = rate.time_of_frame(rate.frame_at(Time::from_seconds(t)));
                self.playing = self.playing.map(|_| (ui.input(|i| i.time), self.at));
            }
        });
    }

    /// The layouts, as they look on this picture.
    fn layouts(&mut self, ui: &mut egui::Ui, st: &State) {
        let mut picked = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
            let width = ((SOURCE.x - 5.0 * theme::TILE_GAP) / 6.0).floor();
            for (i, (layout, _, name, tip)) in LAYOUTS.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(width, TILE.y + 26.0), Sense::click());
                let (hot, chosen) = (resp.hovered(), self.wish.layout == *layout);
                let p = ui.painter();
                let tile = Rect::from_min_size(rect.min, vec2(width, TILE.y + 6.0));
                p.rect_filled(tile, 2, if hot { theme::HOVER } else { theme::RAISED });
                if let Some(texture) = self.textures.get(2 + i) {
                    let size = texture.resolution_vec2();
                    let img = Rect::from_center_size(tile.center(), size * (TILE.y / size.y).min((width - 8.0) / size.x));
                    p.image(texture.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
                theme::tile_outline(p, tile, hot, chosen);
                let color = if hot || chosen { theme::BRIGHT } else { theme::TEXT };
                let text = theme::cut(p, tr(name), theme::font(12.0), color, width);
                p.galley(pos2(rect.center().x - text.size().x / 2.0, tile.bottom() + 3.0), text, color);
                if resp.on_hover_text(tr(tip)).clicked() {
                    picked = Some(*layout);
                }
            }
        });
        if let Some(layout) = picked {
            self.pick(st, layout);
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui, st: &State) {
        theme::grid(ui, "vertical_grid", |ui| {
            theme::name(ui, tr!("Format"));
            ui.horizontal(|ui| {
                let shapes = SHAPES.map(|(s, name, tip)| (s, name, tr(tip)));
                theme::choice(ui, &mut self.wish.shape, &shapes);
                if !self.clips.is_empty() && !self.reshapes(&st.doc.project) {
                    ui.add_space(10.0);
                    theme::choice(ui, &mut self.all, &[(false, tr!("Selected clips"), ""), (true, tr!("Whole project"), "")]);
                }
            });
            ui.end_row();

            let layout = self.wish.layout;
            if layout == Layout::Whole {
                // Nothing to choose: the window keeps its size.
                for _ in 0..2 {
                    ui.label("");
                    ui.allocate_space(vec2(1.0, theme::ROW));
                    ui.end_row();
                }
                return;
            }
            theme::name(ui, tr!("Framing"));
            ui.spacing_mut().slider_width = 180.0;
            let mut zoom = 100.0 * self.wish.zoom;
            if crate::grip::slider(ui, &mut zoom, 100.0..=250.0, |s| s.step_by(1.0).fixed_decimals(0).suffix(" %")).on_hover_text(tr!("How close the frame is: at 100 %, it takes the whole height of what was filmed")).changed() {
                self.wish.zoom = zoom / 100.0;
            }
            ui.end_row();

            if !layout.has_camera() {
                theme::name(ui, tr!("Movement"));
                let calm = [
                    (1.0, tr!("Calm"), tr!("The frame moves as little as it can")),
                    (0.5, tr!("Balanced"), tr!("The frame rests, then goes with whoever leaves it")),
                    (0.0, tr!("Lively"), tr!("The frame stays close to whoever moves")),
                ];
                let mut now = (2.0 * self.wish.calm).round() / 2.0;
                if theme::choice(ui, &mut now, &calm) {
                    self.wish.calm = now;
                }
                ui.end_row();
                return;
            }
            theme::name(ui, tr!("Camera"));
            ui.horizontal(|ui| {
                let over = layout == Layout::CamOver;
                let mut auto = self.wish.share.is_none();
                let mut share = 100.0 * self.wish.share.unwrap_or_else(|| self.usual_share(st));
                let tip = if over { tr!("The width of the camera, of that of the picture") } else { tr!("The height of the camera, of that of the picture") };
                // The slider rounds what it is given, even when it cannot be moved.
                if crate::grip::slider_if(ui, !auto, &mut share, 15.0..=if over { 100.0 } else { 70.0 }, |s| s.step_by(1.0).fixed_decimals(0).suffix(" %")).on_hover_text(tip).changed() && !auto {
                    self.wish.share = Some(share / 100.0);
                }
                if ui.checkbox(&mut auto, tr!("Automatic")).on_hover_text(tr!("As large as its own proportions ask")).changed() {
                    self.wish.share = (!auto).then_some(share / 100.0);
                }
            });
            ui.end_row();
        });
    }

    /// The share the camera of the clip shown takes by itself.
    fn usual_share(&self, st: &State) -> f64 {
        let (p, rt) = (&st.doc.project, &st.rt);
        let shape = vertical::main_clip(p, rt, self.at).and_then(|e| {
            let ([l, t, r, b], (w, h)) = (self.eyes.cam(e.media)?, rt.shown(e).size());
            Some(f64::from((r - l) * w as f32 / ((b - t) * h as f32)))
        });
        vertical::usual_share(self.wish.layout, self.wish.shape, shape.unwrap_or(16.0 / 9.0))
    }

    /// What it will look like.
    fn result(&self, ui: &mut egui::Ui, st: &State) {
        let (rect, _) = ui.allocate_exact_size(RESULT, Sense::hover());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, theme::ROUND, theme::STAGE);
        let Some(texture) = self.textures.first() else { return };
        let size = texture.resolution_vec2();
        let img = Rect::from_center_size(rect.center(), size * (rect.width() / size.x).min(rect.height() / size.y));
        p.image(texture.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        let s = &st.doc.project.settings;
        let (w, h) = if self.reshapes(&st.doc.project) { self.wish.size((s.width, s.height)) } else { (s.width, s.height) };
        if img.height() < rect.height() - 24.0 {
            p.text(pos2(rect.center().x, img.bottom() + 12.0), Align2::CENTER_CENTER, format!("{w} × {h}"), theme::font(theme::SMALL), theme::DIM);
        } else {
            theme::badge(&p, img.right_top() + vec2(-6.0, 6.0), Align2::RIGHT_TOP, &format!("{w} × {h}"), theme::DIM);
        }
    }

    /// The buttons, and how far it is. Returns whether to make it.
    fn footer(&mut self, ui: &mut egui::Ui, st: &State) -> bool {
        let p = &st.doc.project;
        let filmed = p.video_tracks.iter().flat_map(|t| &t.events).any(|e| vertical::filmed(p, e.media));
        let why = if !filmed {
            Some(tr!("There is no video in the project"))
        } else if !self.ready() && self.wish.layout != Layout::Whole {
            Some(tr!("The pictures are still being watched"))
        } else {
            None
        };
        let mut stop = false;
        let make = theme::buttons(ui, |ui| {
            let button = theme::main_button(ui, why.is_none(), &icons::with(icons::PHONE, tr!("Create")));
            let button = match why {
                Some(why) => button.on_disabled_hover_text(why),
                None => button,
            };
            if self.job.is_some() {
                stop = theme::other_button(ui, tr!("Cancel")).clicked();
                ui.add_space(6.0);
                let share = self.progress_share();
                let room = vec2(ui.available_width(), 26.0);
                ui.allocate_ui_with_layout(room, egui::Layout::left_to_right(egui::Align::Center), |ui| theme::progress_bar(ui, &tr!("Looking for who is filmed… {percent}%", percent = format!("{:.0}", share * 100.0)), share));
            } else {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if self.reshapes(p) {
                        ui.checkbox(&mut self.copy, tr!("In a timeline of its own")).on_hover_text(tr!("The one that is open stays as it is; both are in the project, each in its tab"));
                    }
                });
            }
            button.clicked()
        });
        if stop {
            self.stop();
            self.open = false;
        }
        make
    }
}

impl Trial {
    fn new(key: u64, mut project: Project, rt: &Runtime, eyes: &Eyes, wish: &Wish, ids: Option<&[Id]>, above: &str) -> Trial {
        let shown = vertical::apply(&mut project, rt, eyes, wish, ids, above);
        let mut rt = rt.clone();
        // The titles at their new size; the files are already open, or not.
        rt.sync_but_files(&project);
        Trial { key, project, rt, shown }
    }

    /// The picture at `at`, `lines` high.
    fn picture(&self, gpu: &gpu::Shared, at: Time, lines: f32) -> egui::ColorImage {
        let s = &self.project.settings;
        let q = Quality::preview(lines / s.height as f32);
        gpu.picture(&|| plan_frame(&self.project, &self.rt, s.frame_rate.frame_at(at), q), s.hdr.as_ref())
    }
}

#[allow(clippy::too_many_arguments)]
fn pictures(asked: Asked, trial: Arc<Trial>, p: &Project, rt: &Runtime, eyes: &Eyes, wish: &Wish, gpu: &gpu::Shared, sharp: f32) -> Made {
    let at = asked.at;
    let s = &trial.project.settings;
    let lines = |room: Vec2| room.y.min(room.x * s.height as f32 / s.width as f32) * sharp;
    let result = trial.picture(gpu, at, lines(RESULT));
    let main = vertical::main_clip(p, rt, at);
    let source = main.map(|e| crate::preview::display_image(&event_graded(rt, e, at, (SOURCE.x * sharp) as u32, p.settings.hdr.as_ref()), p.settings.hdr.as_ref()));
    let filmed = main.map(|e| (e.media, vertical::picture_of(rt, e, at)));
    let clips = || trial.project.video_tracks.iter().flat_map(|t| &t.events);
    let mut parts = Vec::new();
    for x in trial.shown.iter().filter(|x| x.from <= at && at < x.to) {
        if let Some(e) = clips().find(|e| e.id == x.clip && Some(e.media) == main.map(|m| m.media)) {
            parts.extend(x.part(e, rt.shown(e).size(), (s.width, s.height), at));
        }
    }
    let mut tiles = Vec::new();
    if asked.tiles {
        // What is there at this instant is enough.
        let mut few = p.clone();
        few.video_tracks.iter_mut().for_each(|t| t.events.retain(|e| e.start <= at && at < e.end()));
        for (layout, ..) in LAYOUTS {
            let mut eyes = std::borrow::Cow::Borrowed(eyes);
            if let Some(e) = main.filter(|e| layout.has_camera() && eyes.cam(e.media).is_none()) {
                eyes.to_mut().drawn.insert(e.media, Some(SOMEWHERE));
            }
            let own = Wish { layout, share: wish.share.filter(|_| layout == wish.layout), ..*wish };
            let trial = Trial::new(0, few.clone(), rt, &eyes, &own, None, "");
            tiles.push(trial.picture(gpu, at, lines(TILE)));
        }
    }
    Made { asked, trial, result, source, tiles, filmed, parts }
}

/// What was seen in a media. A camera that nobody moved from where it was put for want of better
/// goes where one was found.
fn learn(eyes: &mut Eyes, media: Id, seen: Seen) {
    eyes.learn(media, seen);
    if eyes.drawn.get(&media) == Some(&Some(SOMEWHERE)) {
        eyes.drawn.remove(&media);
        if eyes.cam(media).is_none() {
            eyes.drawn.insert(media, Some(SOMEWHERE));
        }
    }
}

/// Which sides of the camera `r` are grabbed at `h`: all of them inside, none outside.
fn grip(r: Rect, h: Pos2) -> [bool; 4] {
    if !r.expand(GRAB).contains(h) {
        return [false; 4];
    }
    let near = |a: f32, b: f32| (a - b).abs() <= GRAB;
    let sides = [near(h.x, r.left()), near(h.y, r.top()), near(h.x, r.right()), near(h.y, r.bottom())];
    if sides.contains(&true) { sides } else { [true; 4] }
}

/// The camera `was`, some of its sides moved by `by` (of the picture), still in the picture.
fn pulled(was: Part, sides: [bool; 4], by: Vec2) -> Part {
    let [l, t, r, b] = was;
    if sides == [true; 4] {
        let (x, y) = (by.x.clamp(-l, 1.0 - r), by.y.clamp(-t, 1.0 - b));
        return [l + x, t + y, r + x, b + y];
    }
    let mut now = was;
    if sides[0] {
        now[0] = (l + by.x).clamp(0.0, r - LEAST);
    } else if sides[2] {
        now[2] = (r + by.x).clamp(l + LEAST, 1.0);
    }
    if sides[1] {
        now[1] = (t + by.y).clamp(0.0, b - LEAST);
    } else if sides[3] {
        now[3] = (b + by.y).clamp(t + LEAST, 1.0);
    }
    now
}

/// Darkens what is outside of `kept`.
fn shade(p: &egui::Painter, img: Rect, kept: &[Rect]) {
    let cuts = |of: fn(&Rect) -> [f32; 2], from: f32, to: f32| {
        let mut v: Vec<f32> = kept.iter().flat_map(of).map(|x| x.clamp(from, to)).chain([from, to]).collect();
        v.sort_by(f32::total_cmp);
        v.dedup();
        v
    };
    let xs = cuts(|r| [r.left(), r.right()], img.left(), img.right());
    let ys = cuts(|r| [r.top(), r.bottom()], img.top(), img.bottom());
    for y in ys.windows(2) {
        for x in xs.windows(2) {
            let cell = Rect::from_min_max(pos2(x[0], y[0]), pos2(x[1], y[1]));
            if !kept.iter().any(|r| r.contains(cell.center())) {
                p.rect_filled(cell, 0, Color32::from_black_alpha(150));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::watch::Look;
    use rveg_engine::{Document, MediaSource, VideoEvent};
    use rveg_video::faces::Face;

    /// Two clips of a film that is nowhere, 4 s then 6 s.
    fn state() -> State {
        let mut p = Project::new(Default::default());
        let film = p.add_media("film.mp4", MediaSource::File { path: "nowhere/film.mp4".into() });
        let s = Time::from_seconds;
        let events: Vec<_> = [(0.0, 4.0), (4.0, 6.0)].iter().map(|(a, b)| VideoEvent::new(p.new_id(), film, s(*a), s(*b))).collect();
        p.add_video_track("V").events = events;
        State::new(Document::new(p))
    }

    #[test]
    fn the_camera_is_dragged_by_its_sides_and_stays_in_the_picture() {
        let r = Rect::from_min_max(pos2(100.0, 100.0), pos2(200.0, 180.0));
        assert_eq!(grip(r, pos2(150.0, 140.0)), [true; 4]);
        assert_eq!(grip(r, pos2(98.0, 102.0)), [true, true, false, false]);
        assert_eq!(grip(r, pos2(203.0, 140.0)), [false, false, true, false]);
        assert_eq!(grip(r, pos2(230.0, 140.0)), [false; 4]);
        let was = [0.1, 0.5, 0.3, 0.9];
        let near = |a: Part, b: Part| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5);
        assert!(near(pulled(was, [true; 4], vec2(-0.5, 0.05)), [0.0, 0.55, 0.2, 0.95]));
        assert!(near(pulled(was, [true, true, false, false], vec2(0.5, -0.1)), [0.3 - LEAST, 0.4, 0.3, 0.9]));
        assert!(near(pulled(was, [false, false, true, true], vec2(0.9, 0.02)), [0.1, 0.5, 1.0, 0.92]));
    }

    #[test]
    fn the_project_is_changed_at_once_or_copied() {
        let mut st = state();
        let mut v = Vertical::default();
        v.show_for(&st, Vec::new());
        assert!(v.open && v.copy && v.wish.shape < 1.0 && v.reshapes(&st.doc.project));
        let before = st.doc.project.clone();
        v.copy = false;
        v.make(&mut st);
        let framed = |p: &Project| (p.settings.width, p.settings.height) == (1080, 1920) && p.video_tracks[0].events.iter().all(|e| e.pan_crop.is_some());
        assert!(!v.open && framed(&st.doc.project) && st.doc.project.timelines.is_empty());
        assert!(st.doc.undo().is_some() && st.doc.project == before);
        // In a timeline of its own: the other one stays as it was, titles included.
        v.copy = true;
        v.show_for(&st, Vec::new());
        v.make(&mut st);
        assert!(framed(&st.doc.project) && timelines_ui::open_name(&st.doc.project).is_some_and(|n| n.ends_with(" 9:16")));
        timelines_ui::next(&mut st, true);
        let p = &st.doc.project;
        assert_eq!((p.settings.width, &p.video_tracks, &p.audio_tracks), (1920, &before.video_tracks, &before.audio_tracks));
        assert!(before.media.iter().all(|m| p.media_item(m.id) == Some(m)));
        p.validate().unwrap();
    }

    #[test]
    fn in_a_vertical_project_the_chosen_clips_are_framed() {
        let mut st = state();
        (st.doc.project.settings.width, st.doc.project.settings.height) = (1080, 1920);
        let second = st.doc.project.video_tracks[0].events[1].id;
        let mut v = Vertical::default();
        v.wish.shape = 1.0;
        v.show_for(&st, vec![second]);
        assert!(!v.reshapes(&st.doc.project) && v.ids(&st.doc.project) == Some(vec![second]));
        v.make(&mut st);
        let framed: Vec<bool> = st.doc.project.video_tracks[0].events.iter().map(|e| e.pan_crop.is_some()).collect();
        assert_eq!(framed, [false, true]);
        // Another shape is for all of them.
        v.show_for(&st, vec![second]);
        v.wish.shape = 1.0;
        assert_eq!(v.ids(&st.doc.project), None);
    }

    #[test]
    fn a_camera_that_was_not_found_is_put_somewhere() {
        let st = state();
        let mut v = Vertical::default();
        v.show_for(&st, Vec::new());
        v.pick(&st, Layout::Two);
        assert!(v.eyes.drawn.is_empty() && v.decided);
        v.pick(&st, Layout::CamAbove);
        let media = st.doc.project.media[0].id;
        assert_eq!(v.eyes.cam(media), Some(SOMEWHERE));
        // It stays where it was put.
        v.learn(|eyes| eyes.drawn.insert(media, Some([0.5, 0.0, 1.0, 0.5])));
        v.pick(&st, Layout::CamBelow);
        assert_eq!(v.eyes.cam(media), Some([0.5, 0.0, 1.0, 0.5]));
        assert!((v.usual_share(&st) - 9.0 / 16.0 / (16.0 / 9.0)).abs() < 1e-6);
        // Put there for want of better, it goes where one is found; moved by hand, it stays.
        let seen = |there: bool| {
            let face = Face::upright(0.12, 0.8, 0.06, 0.14, 0.9);
            let looks = (0..40).map(|k| Look { frame: 5 * k, faces: if there { vec![face] } else { vec![] }, action: [0.5, 0.5, 0.0] }).collect();
            Seen { last: 199, step: 5, looks, ..Seen::default() }
        };
        v.learn(|eyes| learn(eyes, media, seen(true)));
        assert_eq!(v.eyes.cam(media), Some([0.5, 0.0, 1.0, 0.5]));
        for there in [false, true] {
            v.learn(|eyes| eyes.drawn.insert(media, Some(SOMEWHERE)));
            v.learn(|eyes| learn(eyes, media, seen(there)));
            assert_eq!(v.eyes.cam(media) == Some(SOMEWHERE), !there);
            assert!(v.eyes.cam(media).is_some());
        }
        v.elsewhere();
        assert!(!v.open && v.eyes.drawn.is_empty() && v.wish.layout == Layout::Follow);
    }
}
