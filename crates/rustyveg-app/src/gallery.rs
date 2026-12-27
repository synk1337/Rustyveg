//! Reference image gallery ("Gallery" panel, Ctrl+Alt+G to capture the preview into it).
//!
//! An image comes from the preview (with the grade of the clip it comes from) or from a file (a
//! photo, a frame of a film you like). It is used to:
//! - compare: it takes the place of the curtain's "before" in the preview;
//! - match clips to it (`rveg_video::matching`);
//! - reuse its grade on other clips.
//!
//! Images are kept across projects in `%APPDATA%\Rustyveg\galerie`: for each one, a
//! `.json` (name, origin, grade) and a `.rgb` (8-bit pixels, at most 960 pixels on a side).
//! Captures, imports and matching run outside the interface, on a separate thread.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, Sense, vec2};
use rveg_core::i18n::{decimal, n_};
use rveg_core::{Time, tr, trn};
use rveg_engine::{Id, Project, Quality, Runtime, VideoEvent, edit};
use rveg_video::color::Grade;
use rveg_video::matching::{ColorStats, Matched, SAMPLE, reduce};
use rveg_video::{Frame, Rgba};

use crate::keys::{self, Cmd};
use crate::app::{FxTarget, State};
use crate::color_ui;
use crate::inspector::{half_frame, set_at};
use crate::timeline::snap_to_frame;
use crate::{icons, theme};

/// Longest side of a kept image.
const STILL_SIDE: u32 = 960;
/// Width of a thumbnail in the panel.
const THUMB_W: f32 = 128.0;

/// What another panel asks of the gallery (handled on the next frame).
#[derive(Clone, Debug, PartialEq)]
pub enum GalleryRequest {
    /// Add the preview frame at the cursor.
    Capture,
    /// Match clips to another one ("Match selection to this shot").
    MatchToEvent { reference: Id, targets: Vec<Id> },
}

/// Gallery image compared in the preview (left of the curtain).
#[derive(Clone)]
pub struct CompareRef {
    pub id: String,
    pub texture: egui::TextureHandle,
    pub size: [usize; 2],
}

/// A gallery image.
pub struct Still {
    id: String,
    label: String,
    origin: String,
    grade: Option<Grade>,
    size: [usize; 2],
    rgb: Vec<u8>,
    stats: Option<ColorStats>,
    texture: Option<egui::TextureHandle>,
}

impl Still {
    /// `hdr`: the project's HDR output, whose image is kept as the preview shows it.
    fn from_frame(frame: &Frame, label: String, origin: String, grade: Option<Grade>, hdr: Option<&rveg_video::color::Hdr>) -> Still {
        let small = reduce(frame, STILL_SIDE);
        let size = [small.width() as usize, small.height() as usize];
        let rgb = crate::preview::display_rgb(&small, hdr);
        let mut s = Still { id: new_id(), label, origin, grade, size, rgb, stats: None, texture: None };
        s.stats = ColorStats::of(&s.frame());
        s
    }

    /// The (opaque) image, to measure it.
    fn frame(&self) -> Frame {
        let w = self.size[0];
        Frame::from_fn(self.size[0] as u32, self.size[1] as u32, |x, y| {
            let i = (y as usize * w + x as usize) * 3;
            Rgba::from_straight([0, 1, 2].map(|k| self.rgb[i + k] as f32 / 255.0), 1.0)
        })
    }

    fn texture(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        self.texture
            .get_or_insert_with(|| ctx.load_texture(format!("galerie-{}", self.id), egui::ColorImage::from_rgb(self.size, &self.rgb), egui::TextureOptions::LINEAR))
            .clone()
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let meta = serde_json::json!({
            "version": 1,
            "label": self.label,
            "origin": self.origin,
            "width": self.size[0],
            "height": self.size[1],
            "grade": self.grade,
        });
        std::fs::write(dir.join(format!("{}.rgb", self.id)), &self.rgb).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(format!("{}.json", self.id)), serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }

    fn load(json: &Path) -> Option<Still> {
        let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(json).ok()?).ok()?;
        let text = |k: &str| meta[k].as_str().unwrap_or_default().to_owned();
        let (width, height) = (meta["width"].as_u64()? as usize, meta["height"].as_u64()? as usize);
        // An unreadable grade (file from a future version…) does not prevent keeping the image.
        let grade = serde_json::from_value::<Option<Grade>>(meta["grade"].clone()).ok().flatten();
        let id = json.file_stem()?.to_string_lossy().into_owned();
        let rgb = std::fs::read(json.with_extension("rgb")).ok()?;
        if rgb.is_empty() || width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len()) {
            return None;
        }
        let mut s = Still { id, label: text("label"), origin: text("origin"), grade, size: [width, height], rgb, stats: None, texture: None };
        s.stats = ColorStats::of(&s.frame());
        Some(s)
    }
}

/// Identifier of a new image: the time in milliseconds (most recent first).
fn new_id() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{ms:015}-{}", COUNT.fetch_add(1, Ordering::Relaxed))
}

fn gallery_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("galerie")
}

/// Result of work done outside the interface.
enum Done {
    Loaded(Vec<Still>),
    Added(Result<Box<Still>, String>),
    Matched { label: String, results: Vec<(Id, Time, Matched)>, failed: usize },
}

/// Automatic action of the test screenshots (`RUSTYVEG_SETUP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auto {
    /// Compare with the first image that arrives.
    Compare,
    /// Match the Color panel's clip to the first image that arrives.
    Match,
}

pub struct Gallery {
    stills: Vec<Still>,
    selected: Option<String>,
    /// Folder where the images are kept (none during test captures).
    dir: Option<PathBuf>,
    done: Arc<Mutex<Vec<Done>>>,
    busy: Arc<AtomicUsize>,
    pub auto: Vec<Auto>,
}

impl Gallery {
    /// `persist`: restore and keep the images in the user's folder.
    pub fn new(ctx: &egui::Context, persist: bool) -> Gallery {
        let mut g = Gallery { stills: Vec::new(), selected: None, dir: persist.then(gallery_dir), done: Arc::default(), busy: Arc::default(), auto: Vec::new() };
        if let Some(dir) = g.dir.clone() {
            g.spawn(ctx, move || {
                let mut stills: Vec<Still> = std::fs::read_dir(&dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .filter_map(|p| Still::load(&p))
                    .collect();
                stills.sort_by(|a, b| b.id.cmp(&a.id));
                Done::Loaded(stills)
            });
        }
        g
    }

    /// Starts a job on a separate thread; its result is picked up by [`Gallery::poll`].
    fn spawn(&mut self, ctx: &egui::Context, job: impl FnOnce() -> Done + Send + 'static) {
        let (done, busy, ctx) = (self.done.clone(), self.busy.clone(), ctx.clone());
        busy.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let result = job();
            done.lock().expect("gallery").push(result);
            busy.fetch_sub(1, Ordering::SeqCst);
            ctx.request_repaint();
        });
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst) > 0
    }

    /// Handles a request from another panel.
    pub fn request(&mut self, r: GalleryRequest, st: &mut State, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        match r {
            GalleryRequest::Capture => self.capture(st, project, rt, ctx),
            GalleryRequest::MatchToEvent { reference, targets } => {
                let Some(e) = edit::video_event(&project, reference).cloned() else { return };
                let name = event_name(&project, &e);
                let t = shot_time(&e, st.cursor);
                let shots = shots(&project, &targets, st.cursor);
                let hdr = project.settings.hdr;
                st.status = tr!("Matching to “{name}”…", name = name);
                self.spawn(ctx, move || {
                    let target = ColorStats::of(&rveg_engine::event_graded(&rt, &e, t, SAMPLE, hdr.as_ref()));
                    let label = tr!("Match to “{name}”", name = name);
                    match target {
                        Some(target) => match_all(&rt, shots, &target, label),
                        None => Done::Matched { label, failed: shots.len(), results: Vec::new() },
                    }
                });
            }
        }
    }

    /// Preview frame at the cursor, rendered separately (without curtain or mask), with the grade of
    /// the Color panel's target.
    fn capture(&mut self, st: &mut State, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        let rate = project.settings.frame_rate;
        let t = snap_to_frame(st.cursor, rate);
        let target = color_ui::color_target(st);
        let grade = target.and_then(|tg| color_ui::grade_of(&project, tg)).cloned();
        let tc = rate.timecode(t);
        let label = match target {
            Some(FxTarget::Event(id)) => edit::video_event(&project, id).map_or(tc.clone(), |e| format!("{} · {tc}", event_name(&project, e))),
            _ => tc,
        };
        let origin = st.doc.title().trim_end_matches(" *").to_owned();
        let side = project.settings.width.max(project.settings.height).max(1) as f32;
        let quality = Quality::preview((STILL_SIDE as f32 / side).min(1.0));
        st.status = tr!("Capturing the preview into the gallery…").into();
        self.spawn(ctx, move || Done::Added(Ok(Box::new(Still::from_frame(&rveg_engine::render_at(&project, &rt, t, quality), label, origin, grade, project.settings.hdr.as_ref())))));
    }

    /// Adds an image taken from a file (its first frame, for a video).
    pub fn import(&mut self, path: PathBuf, st: &State, ctx: &egui::Context) {
        let rate = st.doc.project.settings.frame_rate;
        self.spawn(ctx, move || {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            let opened = rveg_media::open(&path, 48_000, 2, rate).and_then(|o| o.video.ok_or_else(|| tr!("no image in this file").to_owned()));
            Done::Added(opened.map(|v| Box::new(Still::from_frame(&v.frame(0), name, tr!("Imported image").into(), None, None))).map_err(|e| format!("{}: {e}", path.display())))
        });
    }

    /// Picks up finished jobs: images added, matchings to apply to the project.
    pub fn poll(&mut self, st: &mut State, ctx: &egui::Context) {
        let done = std::mem::take(&mut *self.done.lock().expect("gallery"));
        for d in done {
            match d {
                Done::Loaded(mut stills) => {
                    stills.retain(|s| !self.stills.iter().any(|x| x.id == s.id));
                    self.stills.extend(stills);
                    self.stills.sort_by(|a, b| b.id.cmp(&a.id));
                }
                Done::Added(Ok(still)) => {
                    let still = *still;
                    if let Some(dir) = &self.dir {
                        if let Err(e) = still.save(dir) {
                            st.status = tr!("Image kept for this session only: {error}", error = e);
                        }
                    }
                    st.status = tr!("Added to the gallery: {name}", name = still.label);
                    self.selected = Some(still.id.clone());
                    self.stills.insert(0, still);
                    self.run_auto(st, ctx);
                }
                Done::Added(Err(e)) => st.status = tr!("Unreadable image: {error}", error = e),
                Done::Matched { label, results, failed } => apply_matches(st, &label, &results, failed),
            }
        }
    }

    fn run_auto(&mut self, st: &mut State, ctx: &egui::Context) {
        for a in std::mem::take(&mut self.auto) {
            match a {
                Auto::Compare => {
                    if let Some(id) = self.selected.clone() {
                        self.toggle_compare(st, &id, ctx);
                    }
                }
                Auto::Match => {
                    if let Some(i) = self.selected_index() {
                        self.match_to(i, st, ctx);
                    }
                }
            }
        }
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected.as_ref().and_then(|id| self.stills.iter().position(|s| &s.id == id))
    }

    fn toggle_compare(&mut self, st: &mut State, id: &str, ctx: &egui::Context) {
        if st.compare_ref.as_ref().is_some_and(|c| c.id == id) {
            st.compare_ref = None;
            st.compare = None;
            return;
        }
        if let Some(s) = self.stills.iter_mut().find(|s| s.id == id) {
            st.compare_ref = Some(CompareRef { id: s.id.clone(), texture: s.texture(ctx), size: s.size });
            st.compare = Some(st.compare.unwrap_or(0.5));
        }
    }

    /// Matches the chosen clips (see [`targets`]) to image `i`.
    fn match_to(&mut self, i: usize, st: &mut State, ctx: &egui::Context) {
        let ids = targets(st);
        let s = &self.stills[i];
        let Some(target) = s.stats.clone() else {
            st.status = tr!("This image can't be used as a reference.").into();
            return;
        };
        if ids.is_empty() {
            st.status = tr!("Select the clips to match (or put the cursor on a clip).").into();
            return;
        }
        let shots = shots(&st.doc.project, &ids, st.cursor);
        let rt = st.rt.clone();
        let label = tr!("Match to “{name}”", name = s.label);
        st.status = tr!("Matching to “{name}”…", name = s.label);
        self.spawn(ctx, move || match_all(&rt, shots, &target, label));
    }

    /// Contents of the panel.
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let ctx = ui.ctx().clone();
        theme::flow(ui, |ui| {
            if ui.button(icons::with(icons::CAMERA, tr!("Capture preview"))).on_hover_text(keys::with_key(tr!("Adds the frame at the cursor, with the clip's grade"), Cmd::GalleryCapture)).clicked() {
                st.gallery_requests.push(GalleryRequest::Capture);
            }
            if ui.button(icons::with(icons::FOLDER, tr!("Import image…"))).on_hover_text(tr!("A reference image: a photo, a frame from a film…")).clicked() {
                let ext: Vec<&str> = crate::app::IMAGE_EXT.iter().chain(&crate::app::VIDEO_EXT).copied().collect();
                if let Some(path) = crate::outside::pick_file(rfd::FileDialog::new().set_title(tr!("Reference image")).add_filter(tr!("Images and videos"), &ext)) {
                    self.import(path, st, &ctx);
                }
            }
            if self.is_busy() {
                ui.spinner();
            }
        });
        ui.add_space(4.0);
        if self.stills.is_empty() {
            theme::empty(ui, icons::CAMERA, &tr!("No images. Capture the preview ({key}) or import a reference image: you can then compare your shots with it, match them to it, or reuse its grade.", key = keys::said(Cmd::GalleryCapture)));
            return;
        }

        let mut action: Option<(usize, Action)> = None;
        let (columns, thumb_w) = theme::columns(ui, THUMB_W * 0.8, THUMB_W * 1.4);
        let thumb_h = (thumb_w * 9.0 / 16.0).round();
        egui::Grid::new("gallery").num_columns(columns).spacing(vec2(theme::TILE_GAP, 4.0)).show(ui, |ui| {
            for (i, s) in self.stills.iter_mut().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(thumb_w, thumb_h + 17.0), Sense::click());
                let frame = egui::Rect::from_min_size(rect.min, vec2(thumb_w, thumb_h));
                let painter = ui.painter();
                painter.rect_filled(frame, 2.0, Color32::BLACK);
                let (w, h) = (s.size[0] as f32, s.size[1] as f32);
                let k = (thumb_w / w).min(thumb_h / h);
                let fit = egui::Rect::from_center_size(frame.center(), vec2(w * k, h * k));
                let tex = s.texture(&ctx);
                painter.image(tex.id(), fit, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                let compared = st.compare_ref.as_ref().is_some_and(|c| c.id == s.id);
                let selected = self.selected.as_deref() == Some(&s.id);
                theme::tile_outline(painter, frame, resp.hovered(), selected);
                if compared {
                    theme::badge(painter, frame.min + vec2(4.0, 4.0), egui::Align2::LEFT_TOP, icons::COMPARE, theme::MARK);
                }
                let color = if selected || resp.hovered() { theme::BRIGHT } else { theme::TEXT };
                let label = theme::cut(painter, &s.label, theme::font(theme::SMALL), color, thumb_w - 2.0);
                painter.galley(egui::pos2(rect.left() + 1.0, frame.bottom() + 1.0), label, color);
                let resp = resp.on_hover_text(format!("{}\n{}\n{}", s.label, s.origin, tr!("Double-click: compare in the preview")));
                if resp.clicked() {
                    self.selected = Some(s.id.clone());
                }
                if resp.double_clicked() {
                    action = Some((i, Action::Compare));
                }
                resp.context_menu(|ui| {
                    if let Some(a) = actions(ui, s, st, compared) {
                        action = Some((i, a));
                        ui.close();
                    }
                });
                if (i + 1) % columns == 0 {
                    ui.end_row();
                }
            }
        });

        if let Some(i) = self.selected_index() {
            let s = &self.stills[i];
            theme::section(ui, &s.label);
            theme::line(ui, theme::note(&s.origin));
            let compared = st.compare_ref.as_ref().is_some_and(|c| c.id == s.id);
            theme::flow(ui, |ui| {
                if let Some(a) = actions(ui, s, st, compared) {
                    action = Some((i, a));
                }
            });
        }

        if let Some((i, a)) = action {
            self.selected = Some(self.stills[i].id.clone());
            match a {
                Action::Compare => {
                    let id = self.stills[i].id.clone();
                    self.toggle_compare(st, &id, &ctx);
                }
                Action::Match => self.match_to(i, st, &ctx),
                Action::ApplyGrade => {
                    let s = &self.stills[i];
                    let ids = targets(st);
                    let grade = s.grade.clone();
                    st.doc.edit(n_("Apply gallery grade"), |p| {
                        for id in &ids {
                            if let Some(e) = edit::video_event_mut(p, *id) {
                                e.grade = grade.clone();
                            }
                        }
                    });
                    st.status = trn!("Grade of “{name}” applied to {n} clip.", "Grade of “{name}” applied to {n} clips.", ids.len(), name = s.label);
                }
                Action::Delete => {
                    let s = self.stills.remove(i);
                    if let Some(dir) = &self.dir {
                        std::fs::remove_file(dir.join(format!("{}.json", s.id))).ok();
                        std::fs::remove_file(dir.join(format!("{}.rgb", s.id))).ok();
                    }
                    if st.compare_ref.as_ref().is_some_and(|c| c.id == s.id) {
                        st.compare_ref = None;
                        st.compare = None;
                    }
                    self.selected = None;
                    st.status = tr!("Removed from the gallery: {name}", name = s.label);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Compare,
    Match,
    ApplyGrade,
    Delete,
}

/// Buttons of an image (under the grid, or in its menu).
fn actions(ui: &mut egui::Ui, s: &Still, st: &State, compared: bool) -> Option<Action> {
    let n = targets(st).len();
    let mut out = None;
    if theme::switch(ui, icons::COMPARE, tr!("Compare"), compared).on_hover_text(tr!("In the preview: this image left of the divider, the shot on the right")).clicked() {
        out = Some(Action::Compare);
    }
    let what = if n > 1 { trn!("Match {n} clip", "Match the {n} clips", n) } else { tr!("Match the clip").to_owned() };
    let tip = tr!("Brings the colors of the clip (or the selected clips) closer to this image: lift, gamma and gain wheels and saturation in the Color panel");
    if ui.add_enabled(n > 0 && s.stats.is_some(), egui::Button::new(what)).on_hover_text(tip).on_disabled_hover_text(tr!("Select a video clip, or put the cursor on one")).clicked() {
        out = Some(Action::Match);
    }
    if ui
        .add_enabled(n > 0 && s.grade.is_some(), egui::Button::new(tr!("Apply its grade")))
        .on_hover_text(tr!("Applies the grade of the captured shot to the clip (or the selected clips)"))
        .on_disabled_hover_text(tr!("An imported image, or one captured without a grade, has none"))
        .clicked()
    {
        out = Some(Action::ApplyGrade);
    }
    if ui.button(icons::TRASH).on_hover_text(tr!("Remove from the gallery")).clicked() {
        out = Some(Action::Delete);
    }
    out
}

/// Clips to match: the selected video clips, otherwise the Color panel's.
fn targets(st: &State) -> Vec<Id> {
    let p = &st.doc.project;
    let selected: Vec<Id> = st.selection.iter().copied().filter(|id| edit::video_event(p, *id).is_some()).collect();
    if !selected.is_empty() {
        return selected;
    }
    match color_ui::color_target(st) {
        Some(FxTarget::Event(id)) => vec![id],
        _ => Vec::new(),
    }
}

/// Measured instant of a clip: the cursor if it is over it, otherwise its middle.
fn shot_time(e: &VideoEvent, cursor: Time) -> Time {
    if e.start <= cursor && cursor < e.end() { cursor } else { e.start + e.length.scale(0.5) }
}

fn shots(p: &Project, ids: &[Id], cursor: Time) -> Vec<(VideoEvent, Time)> {
    ids.iter().filter_map(|id| edit::video_event(p, *id)).map(|e| (e.clone(), shot_time(e, cursor))).collect()
}

fn event_name(p: &Project, e: &VideoEvent) -> String {
    p.media_item(e.media).map_or_else(|| tr!("clip").to_owned(), |m| m.name.clone())
}

fn match_all(rt: &Runtime, shots: Vec<(VideoEvent, Time)>, target: &ColorStats, label: String) -> Done {
    let mut results = Vec::new();
    let mut failed = 0;
    for (e, t) in shots {
        match rveg_engine::match_event(rt, &e, t, target) {
            Some((local, m)) => results.push((e.id, local, m)),
            None => failed += 1,
        }
    }
    Done::Matched { label, results, failed }
}

/// Applies the settings found (a single history step): at the measured instant if the setting
/// is animated, otherwise as a fixed value.
fn apply_matches(st: &mut State, label: &str, results: &[(Id, Time, Matched)], failed: usize) {
    let tol = half_frame(st.doc.project.settings.frame_rate);
    if !results.is_empty() {
        st.doc.edit(label, |p| {
            for (id, local, m) in results {
                if let Some(e) = edit::video_event_mut(p, *id) {
                    let g = e.grade.get_or_insert_with(Grade::default);
                    g.enabled = true;
                    set_at(&mut g.lift, *local, tol, m.lift);
                    set_at(&mut g.gamma, *local, tol, m.gamma);
                    set_at(&mut g.gain, *local, tol, m.gain);
                    set_at(&mut g.saturation, *local, tol, m.saturation);
                }
            }
        });
    }
    let n = results.len() as f32;
    let (before, after) = results.iter().fold((0.0, 0.0), |(b, a), (_, _, m)| (b + m.before / n, a + m.after / n));
    let (before, after) = (decimal(f64::from(before), 3), decimal(f64::from(after), 3));
    st.status = match (results.len(), failed) {
        (0, _) => tr!("Can't match: the clip's image is empty or transparent.").to_owned(),
        (k, 0) => trn!(
            "{label}: {n} clip, difference {before} → {after}. Fine-tune the wheels in the Color panel if needed.",
            "{label}: {n} clips, difference {before} → {after}. Fine-tune the wheels in the Color panel if needed.",
            k,
            label = label,
            before = before,
            after = after
        ),
        (k, f) => trn!("{label}: {n} clip ({failed} without image), difference {before} → {after}.", "{label}: {n} clips ({failed} without image), difference {before} → {after}.", k, label = label, failed = f, before = before, after = after),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Envelope;

    #[test]
    fn stills_are_kept_on_disk_with_their_grade() {
        let dir = std::env::temp_dir().join(format!("rustyveg-galerie-essai-{}", std::process::id()));
        let frame = Frame::from_fn(1920, 1080, |x, y| Rgba::from_straight([x as f32 / 1919.0, y as f32 / 1079.0, 0.3], 1.0));
        let grade = Grade { saturation: Envelope::constant(1.4), ..Grade::default() };
        let s = Still::from_frame(&frame, "Shot · 00:00:01:00".into(), "Project".into(), Some(grade), None);
        assert_eq!(s.size, [960, 540], "reduced to 960 pixels on its longest side");
        assert!(s.stats.is_some());
        s.save(&dir).unwrap();
        let json = dir.join(format!("{}.json", s.id));
        let back = Still::load(&json).unwrap();
        assert_eq!((&back.id, &back.label, &back.origin, &back.grade, back.size), (&s.id, &s.label, &s.origin, &s.grade, s.size));
        assert_eq!(back.rgb, s.rgb);
        assert_eq!(back.stats, s.stats);
        // Truncated pixels: the image is ignored instead of crashing the gallery.
        std::fs::write(json.with_extension("rgb"), [0u8; 10]).unwrap();
        assert!(Still::load(&json).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn newer_stills_sort_first() {
        let (a, b) = (new_id(), new_id());
        assert!(b > a, "{a} then {b}");
    }

    #[test]
    fn a_shot_is_measured_under_the_cursor_or_in_its_middle() {
        let mut p = Project::new(Default::default());
        let (id, media) = (p.new_id(), p.new_id());
        let s = Time::from_seconds;
        let e = VideoEvent::new(id, media, s(2.0), s(4.0));
        assert_eq!(shot_time(&e, s(3.0)), s(3.0));
        assert_eq!(shot_time(&e, s(9.0)), s(4.0));
        assert_eq!(shot_time(&e, s(6.0)), s(4.0), "the end of the event is no longer part of it");
    }
}
