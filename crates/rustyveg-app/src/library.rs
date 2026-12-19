//! Transitions library: a grid of animated thumbnails, with search, favorites and presets.
//!
//! Each tile is a transition, a built-in preset (a transition with ready-made settings) or one of
//! the user's presets (saved from the Properties panel). Hovering a tile plays it; dragging it
//! onto a cut or an overlap of two video clips applies it; double-clicking applies it at the
//! cursor. Favorites and the user's presets are kept in `%APPDATA%\Rustyveg\transitions.json`
//! (not in capture mode: automated checks always start from the same library).
//!
//! The thumbnails are computed in the background by the processor, from two built-in pictures:
//! the test landscape, then the plasma.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::{ParamValues, Params, PluginRef, Time, tr};
use rveg_engine::edit::{self, Cut};
use rveg_video::fx::FxContext;
use rveg_video::transition::{CROSSFADE_ID, PRESETS, TransitionFx};
use rveg_video::{Frame, Rgba};

use crate::app::{Payload, State};

/// Size of a thumbnail frame, and number of frames of its animation.
const THUMB: (u32, u32) = (128, 72);
const FRAMES: u32 = 24;
/// Progress shown while the tile is not hovered.
const STILL: f32 = 0.42;
/// One loop of the animation on hover: a pause on each picture, the transition in between.
const PERIOD: f64 = 1.9;
const PAUSE: f64 = 0.3;
/// Length of the overlap made when a transition is dropped on a cut.
pub const CUT_OVERLAP: Time = Time(rveg_core::FLICKS_PER_SECOND);

/// A transition picked in the library: what is dragged onto the timeline.
#[derive(Clone, Debug)]
pub struct Pick {
    pub plugin: PluginRef,
    pub name: String,
}

/// Preset saved by the user.
#[derive(Clone, Debug)]
pub struct UserPreset {
    pub name: String,
    pub transition: PluginRef,
}

/// One tile of the grid.
struct Entry {
    /// Plugin id, built-in preset id, or `user:` followed by the name of a user preset.
    key: String,
    name: String,
    /// Untranslated category (`None`: a user preset).
    category: Option<&'static str>,
    /// Name of the transition it is made from (presets), to be found by it.
    base: Option<&'static str>,
    plugin: PluginRef,
    fx: Arc<dyn TransitionFx>,
}

/// A computed thumbnail: its key and its frames side by side.
type Strip = (String, egui::ColorImage);

struct Job {
    key: String,
    fx: Arc<dyn TransitionFx>,
    values: ParamValues,
    ctx: egui::Context,
}

#[derive(Default)]
pub struct Library {
    loaded: bool,
    persist: bool,
    search: String,
    favorites: Vec<String>,
    pub presets: Vec<UserPreset>,
    /// Name typed in "Save as preset…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
    textures: HashMap<String, egui::TextureHandle>,
    /// Thumbnail strips requested and not arrived yet, with what they were made from.
    pending: HashMap<String, PluginRef>,
    /// Thumbnails made from settings that have changed since (user presets saved again).
    stale: HashSet<String>,
    worker: Option<(Sender<Job>, Receiver<Strip>)>,
    /// Tile under the mouse, and since when (start of its animation).
    hover: Option<(String, f64)>,
}

fn saved_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("transitions.json")
}

impl Library {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.persist = std::env::var_os("RUSTYVEG_CAPTURE").is_none();
        if !self.persist {
            return;
        }
        let Some(json) = std::fs::read_to_string(saved_path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
        if let Some(list) = json["favorites"].as_array() {
            self.favorites = list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        }
        if let Some(list) = json["presets"].as_array() {
            self.presets = list
                .iter()
                .filter_map(|v| Some(UserPreset { name: v["name"].as_str()?.to_owned(), transition: serde_json::from_value(v["transition"].clone()).ok()? }))
                .collect();
        }
    }

    fn save(&self) {
        if !self.persist {
            return;
        }
        let presets: Vec<serde_json::Value> = self.presets.iter().map(|p| serde_json::json!({ "name": p.name, "transition": p.transition })).collect();
        let json = serde_json::json!({ "favorites": self.favorites, "presets": presets });
        let path = saved_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, serde_json::to_string_pretty(&json).unwrap_or_default());
    }

    /// Automated checks: searches for `text`.
    pub fn search_for(&mut self, text: &str) {
        self.search = text.to_owned();
    }

    /// Automated checks: adds `key` to the favorites.
    pub fn favorite(&mut self, key: &str) {
        self.load();
        if !self.is_favorite(key) {
            self.toggle_favorite(key);
        }
    }

    fn is_favorite(&self, key: &str) -> bool {
        self.favorites.iter().any(|f| f == key)
    }

    fn toggle_favorite(&mut self, key: &str) {
        if self.is_favorite(key) {
            self.favorites.retain(|f| f != key);
        } else {
            self.favorites.push(key.to_owned());
        }
        self.save();
    }

    /// Saves `plugin` as a user preset named `name` (replacing one of the same name).
    pub fn add_preset(&mut self, name: &str, plugin: &PluginRef) {
        self.load();
        let name = name.trim().to_owned();
        let key = format!("user:{name}");
        self.presets.retain(|p| p.name != name);
        self.presets.push(UserPreset { name, transition: plugin.clone() });
        self.textures.remove(&key);
        if self.pending.contains_key(&key) {
            self.stale.insert(key);
        }
        self.save();
    }

    fn remove_preset(&mut self, name: &str) {
        self.presets.retain(|p| p.name != name);
        let key = format!("user:{name}");
        self.favorites.retain(|f| *f != key);
        self.textures.remove(&key);
        self.save();
    }

    /// The "Save as preset…" menu of the Properties panel. Returns the name saved.
    pub fn save_menu(&mut self, ui: &mut egui::Ui, plugin: &PluginRef, suggestion: &str) -> Option<String> {
        // Just opened: the name of the transition is proposed, selected, ready to be typed over.
        let frame = ui.ctx().cumulative_frame_nr();
        let fresh = self.menu_frame + 1 < frame;
        self.menu_frame = frame;
        if fresh {
            self.draft = suggestion.to_owned();
        }
        ui.label(tr!("Name of the preset:"));
        let output = egui::TextEdit::singleline(&mut self.draft).desired_width(180.0).show(ui);
        if fresh {
            output.response.request_focus();
            let mut state = output.state.clone();
            let all = egui::text_selection::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(self.draft.chars().count()));
            state.cursor.set_char_range(Some(all));
            state.store(ui.ctx(), output.response.id);
        }
        let edit = output.response;
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let name = self.draft.trim().to_owned();
        if self.presets.iter().any(|p| p.name == name) {
            ui.label(RichText::new(tr!("A preset of this name exists: it will be replaced")).size(11.0).color(Color32::from_rgb(240, 190, 90)));
        }
        let save = ui.add_enabled(!name.is_empty(), egui::Button::new(tr!("Save"))).clicked() || (enter && !name.is_empty());
        if save {
            self.add_preset(&name, plugin);
            ui.close();
            return Some(name);
        }
        None
    }

    /// Takes the thumbnails computed since the last frame.
    fn receive(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.worker else { return };
        while let Ok((key, image)) = rx.try_recv() {
            self.pending.remove(&key);
            if self.stale.remove(&key) {
                continue;
            }
            let texture = ctx.load_texture(format!("transition {key}"), image, egui::TextureOptions::LINEAR);
            self.textures.insert(key, texture);
        }
    }

    /// Asks the background thread for the thumbnail of `entry` if it has none.
    fn request(&mut self, st_rt: &rveg_engine::Runtime, entry: &Entry, ctx: &egui::Context) {
        if self.textures.contains_key(&entry.key) || self.pending.get(&entry.key).is_some_and(|p| *p == entry.plugin) {
            return;
        }
        if self.worker.is_none() {
            let samples = [("rveg.gen.landscape", 0), ("rveg.gen.plasma", 40)].map(|(id, frame)| st_rt.registry.video_generator(id).map(|g| (g.clone(), frame)));
            let (jobs, rx_jobs) = channel::<Job>();
            let (tx, done) = channel();
            std::thread::Builder::new()
                .name("transition thumbnails".into())
                .spawn(move || {
                    let picture = |s: &Option<(Arc<dyn rveg_video::generator::VideoGenerator>, i64)>, fallback: Rgba| match s {
                        Some((g, frame)) => {
                            let values = rveg_core::params::defaults(g.info().params);
                            let src = g.create(&Params::new(g.info().params, &values), THUMB.0 * 2, THUMB.1 * 2, rveg_core::FrameRate::FPS_30);
                            src.frame(*frame).downscale(THUMB.0, THUMB.1)
                        }
                        None => Frame::filled(THUMB.0, THUMB.1, fallback),
                    };
                    let a = picture(&samples[0], Rgba::rgb(0.8, 0.3, 0.2));
                    let b = picture(&samples[1], Rgba::rgb(0.2, 0.4, 0.8));
                    while let Ok(job) = rx_jobs.recv() {
                        let params = Params::new(job.fx.info().params, &job.values);
                        let fx_ctx = FxContext::at(Time::ZERO);
                        let (w, h) = (THUMB.0 as usize, THUMB.1 as usize);
                        let mut strip = vec![0u8; w * FRAMES as usize * h * 3];
                        for k in 0..FRAMES {
                            let frame = job.fx.apply(&a, &b, k as f32 / (FRAMES - 1) as f32, &params, &fx_ctx);
                            let rgb = frame.to_rgb8(Rgba::BLACK);
                            for y in 0..h {
                                let row = (y * w * FRAMES as usize + k as usize * w) * 3;
                                strip[row..row + w * 3].copy_from_slice(&rgb[y * w * 3..(y + 1) * w * 3]);
                            }
                        }
                        let image = egui::ColorImage::from_rgb([w * FRAMES as usize, h], &strip);
                        if tx.send((job.key, image)).is_err() {
                            return;
                        }
                        job.ctx.request_repaint();
                    }
                })
                .ok();
            self.worker = Some((jobs, done));
        }
        if let Some((jobs, _)) = &self.worker {
            let job = Job { key: entry.key.clone(), fx: entry.fx.clone(), values: entry.plugin.params.clone(), ctx: ctx.clone() };
            if jobs.send(job).is_ok() {
                self.pending.insert(entry.key.clone(), entry.plugin.clone());
            }
        }
    }
}

/// Every tile, in the order of the library: each transition followed by its presets, then the
/// user's presets.
fn entries(st: &State) -> Vec<Entry> {
    let registry = &st.rt.registry;
    let mut out = Vec::new();
    for fx in &registry.transitions {
        let info = fx.info();
        out.push(Entry { key: info.id.to_owned(), name: tr(info.name).to_owned(), category: Some(info.category), base: None, plugin: PluginRef::with_defaults(info), fx: fx.clone() });
        for preset in PRESETS.iter().filter(|p| p.transition == info.id) {
            let mut plugin = PluginRef::with_defaults(info);
            for (id, value) in preset.values {
                plugin.params.insert((*id).to_owned(), (*value).into());
            }
            out.push(Entry { key: preset.id.to_owned(), name: tr(preset.name).to_owned(), category: Some(info.category), base: Some(info.name), plugin, fx: fx.clone() });
        }
    }
    for preset in &st.library.presets {
        let Some(fx) = registry.transition(&preset.transition.plugin) else { continue };
        out.push(Entry { key: format!("user:{}", preset.name), name: preset.name.clone(), category: None, base: Some(fx.info().name), plugin: preset.transition.clone(), fx: fx.clone() });
    }
    out
}

/// What a tile asks for.
enum Action {
    Apply(Pick),
    Favorite(String),
    Delete(String),
}

/// Content of the "Transitions" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    st.library.load();
    st.library.receive(ui.ctx());
    ui.add_space(4.0);
    ui.label(
        RichText::new(tr!("Drag a transition onto a cut or an overlap of two video clips, or double-click it to apply it at the cursor. Right-click: favorites."))
            .size(11.5)
            .color(Color32::GRAY),
    );
    ui.add_space(4.0);
    ui.add(egui::TextEdit::singleline(&mut st.library.search).hint_text(format!("🔍 {}", tr!("Search transitions"))).desired_width(f32::INFINITY));
    ui.add_space(6.0);

    let all = entries(st);
    let query = st.library.search.trim().to_lowercase();
    let now = ui.input(|i| i.time);
    let mut actions = Vec::new();
    let mut hovered = None;
    // As many columns as the panel holds; the tiles share the width.
    let (gap, min_width) = (8.0, 112.0);
    let columns = ((ui.available_width() + gap) / (min_width + gap)).floor().max(1.0) as usize;
    let width = ((ui.available_width() - gap * (columns - 1) as f32) / columns as f32).clamp(60.0, 200.0);
    let mut grid = |ui: &mut egui::Ui, items: &[&Entry], lib: &mut Library| {
        for row in items.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for e in row {
                    lib.request(&st.rt, e, ui.ctx());
                    let (hot, action) = tile(ui, lib, e, now, width);
                    if hot {
                        hovered = Some(e.key.clone());
                    }
                    actions.extend(action);
                }
            });
            ui.add_space(gap);
        }
    };
    let lib = &mut st.library;
    if !query.is_empty() {
        let found: Vec<&Entry> = all.iter().filter(|e| matches(e, &query)).collect();
        if found.is_empty() {
            ui.label(RichText::new(tr!("No transition matches “{query}”", query = lib.search.trim())).color(Color32::GRAY));
        } else {
            grid(ui, &found, lib);
        }
    } else {
        let favorites: Vec<&Entry> = lib.favorites.iter().filter_map(|k| all.iter().find(|e| e.key == *k)).collect();
        if !favorites.is_empty() {
            heading(ui, &format!("★ {}", tr!("Favorites")));
            grid(ui, &favorites, lib);
        }
        let mut categories: Vec<&'static str> = Vec::new();
        for c in all.iter().filter_map(|e| e.category) {
            if !categories.contains(&c) {
                categories.push(c);
            }
        }
        for c in categories {
            heading(ui, tr(c));
            let items: Vec<&Entry> = all.iter().filter(|e| e.category == Some(c)).collect();
            grid(ui, &items, lib);
        }
        let mine: Vec<&Entry> = all.iter().filter(|e| e.category.is_none()).collect();
        if !mine.is_empty() {
            heading(ui, tr!("My presets"));
            grid(ui, &mine, lib);
        }
    }

    // Animation of the hovered tile: it starts over when another tile is hovered.
    match (&hovered, &st.library.hover) {
        (Some(k), Some((h, _))) if k == h => {}
        (Some(k), _) => st.library.hover = Some((k.clone(), now)),
        (None, _) => st.library.hover = None,
    }
    if hovered.is_some() {
        ui.ctx().request_repaint();
    }
    for action in actions {
        match action {
            Action::Apply(pick) => apply_at_cursor(st, &pick),
            Action::Favorite(key) => st.library.toggle_favorite(&key),
            Action::Delete(name) => {
                st.library.remove_preset(&name);
                st.status = tr!("Preset “{name}” deleted", name = name);
            }
        }
    }
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).strong().color(Color32::from_rgb(150, 170, 220)));
    ui.add_space(2.0);
}

/// Whether a tile answers the search `query` (lowercase): by its name, its category, the
/// transition it comes from, in the current language or in English.
fn matches(e: &Entry, query: &str) -> bool {
    let info = e.fx.info();
    let words = [Some(e.name.as_str()), Some(tr(info.name)), Some(info.name), e.category.map(tr), e.category, e.base.map(tr), e.base];
    words.into_iter().flatten().any(|w| w.to_lowercase().contains(query))
}

/// One tile: thumbnail, name, star of the favorites.
/// Returns whether the mouse is over it, and what it asks for.
fn tile(ui: &mut egui::Ui, lib: &Library, e: &Entry, now: f64, width: f32) -> (bool, Option<Action>) {
    let thumb_h = width * THUMB.1 as f32 / THUMB.0 as f32;
    let size = vec2(width, thumb_h + 20.0);
    let pick = Pick { plugin: e.plugin.clone(), name: e.name.clone() };
    let id = egui::Id::unique(("transition tile", &e.key));
    let dragged = ui.ctx().is_being_dragged(id);
    let inner = ui.dnd_drag_source(id, Payload::Transition(pick.clone()), |ui| {
        if dragged {
            // Under the mouse, only a label: the cut or overlap aimed at stays visible.
            let galley = ui.painter().layout_no_wrap(format!("⇄ {}", e.name), FontId::proportional(12.0), Color32::WHITE);
            let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(14.0, 8.0), Sense::hover());
            ui.painter().rect(rect, CornerRadius::same(4), Color32::from_rgba_unmultiplied(40, 34, 20, 230), Stroke::new(1.0, Color32::from_rgb(255, 196, 90)), StrokeKind::Inside);
            ui.painter().galley(rect.min + vec2(7.0, 4.0), galley, Color32::WHITE);
            return false;
        }
        let (rect, _) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect.expand(1.0));
        let thumb = Rect::from_min_size(rect.min, vec2(width, thumb_h));
        // The drag area lies over the tile: hovering is read from the pointer itself.
        let hot = ui.rect_contains_pointer(rect);
        match lib.textures.get(&e.key) {
            Some(texture) => {
                let progress = match &lib.hover {
                    Some((k, since)) if hot && *k == e.key => {
                        let t = (now - since) % PERIOD;
                        ((t - PAUSE) / (PERIOD - 2.0 * PAUSE)).clamp(0.0, 1.0) as f32
                    }
                    _ => STILL,
                };
                let k = (progress * (FRAMES - 1) as f32).round();
                let uv = Rect::from_min_max(pos2(k / FRAMES as f32, 0.0), pos2((k + 1.0) / FRAMES as f32, 1.0));
                painter.image(texture.id(), thumb, uv, Color32::WHITE);
            }
            None => {
                painter.rect_filled(thumb, CornerRadius::same(3), Color32::from_rgb(40, 43, 52));
            }
        }
        let border = if hot { Stroke::new(2.0, Color32::from_rgb(255, 196, 90)) } else { Stroke::new(1.0, Color32::from_white_alpha(28)) };
        painter.rect_stroke(thumb, CornerRadius::same(3), border, StrokeKind::Inside);
        if lib.is_favorite(&e.key) {
            painter.text(thumb.right_top() + vec2(-5.0, 3.0), egui::Align2::RIGHT_TOP, "★", FontId::proportional(14.0), Color32::from_rgb(255, 205, 60));
        }
        if e.category.is_none() {
            painter.text(thumb.left_top() + vec2(5.0, 3.0), egui::Align2::LEFT_TOP, "✎", FontId::proportional(12.0), Color32::WHITE);
        }
        let mut job = egui::text::LayoutJob::simple_singleline(e.name.clone(), FontId::proportional(12.0), if hot { Color32::WHITE } else { Color32::from_rgb(205, 210, 222) });
        job.wrap = egui::text::TextWrapping { max_width: width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let galley = painter.layout_job(job);
        painter.galley(pos2(rect.center().x - galley.size().x / 2.0, thumb.bottom() + 3.0), galley, Color32::WHITE);
        hot
    });
    let (hot, resp) = (inner.inner, inner.response);
    let mut action = None;
    if resp.double_clicked() {
        action = Some(Action::Apply(pick.clone()));
    }
    let hint = tr!("Drag it onto a cut or an overlap of two video clips · double-click: apply it at the cursor");
    let resp = resp.on_hover_text(format!("{}\n{hint}", e.name));
    resp.context_menu(|ui| {
        if ui.button(tr!("Apply at the cursor")).clicked() {
            action = Some(Action::Apply(pick.clone()));
            ui.close();
        }
        let favorite = if lib.is_favorite(&e.key) { tr!("Remove from favorites") } else { tr!("Add to favorites") };
        if ui.button(format!("★ {favorite}")).clicked() {
            action = Some(Action::Favorite(e.key.clone()));
            ui.close();
        }
        if e.category.is_none() && ui.button(tr!("Delete preset")).clicked() {
            action = Some(Action::Delete(e.name.clone()));
            ui.close();
        }
    });
    (hot, action)
}

/// Where a transition goes on the timeline.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The overlap that ends with this (incoming) video event.
    Overlap(rveg_engine::Id),
    /// A cut, which becomes an overlap.
    Cut(Cut),
}

/// Puts `pick` on `target`, as one undo step.
pub fn apply(st: &mut State, target: Target, pick: &Pick) {
    let chosen = (pick.plugin.plugin != CROSSFADE_ID).then(|| pick.plugin.clone());
    match target {
        Target::Overlap(incoming) => {
            st.doc.edit(n_("Choose transition"), |p| {
                if let Some(e) = edit::video_event_mut(p, incoming) {
                    e.transition = chosen;
                }
            });
            st.selection = vec![incoming];
        }
        Target::Cut(cut) => {
            let rt = st.rt.clone();
            let frame = st.doc.project.settings.frame_rate.frame_duration();
            if edit::cut_overlap(&st.doc.project, &rt, &cut, CUT_OVERLAP, frame).is_none() {
                st.status = tr!("Neither clip has pictures left beyond the cut: trim one of them to make room for a transition").into();
                return;
            }
            st.doc.edit(n_("Add transition"), |p| {
                if edit::overlap_cut(p, &rt, &cut, CUT_OVERLAP, frame).is_some()
                    && let Some(e) = edit::video_event_mut(p, cut.incoming)
                {
                    e.transition = chosen;
                }
            });
            st.selection = vec![cut.incoming];
        }
    }
    st.status = tr!("Transition “{name}” applied  ·  right-click inside it for its curve", name = pick.name);
}

/// Automated checks: applies the tile `key` at the cursor.
pub fn apply_key(st: &mut State, key: &str) {
    st.library.load();
    if let Some(e) = entries(st).into_iter().find(|e| e.key == key) {
        apply_at_cursor(st, &Pick { plugin: e.plugin, name: e.name });
    }
}

/// Double-click in the library: the overlap under the cursor, or the nearest cut (half a second
/// at most), on the selected video track first, then from the top.
fn apply_at_cursor(st: &mut State, pick: &Pick) {
    let t = st.cursor;
    let p = &st.doc.project;
    let mut tracks: Vec<usize> = (0..p.video_tracks.len()).collect();
    if let Some((edit::Kind::Video, sel)) = st.selected_track {
        tracks.retain(|&i| i != sel);
        tracks.insert(0, sel);
    }
    let overlap = tracks.iter().find_map(|&i| {
        let events = &p.video_tracks[i].events;
        events.iter().zip(events.iter().skip(1)).find(|(e, n)| n.start < e.end() && t >= n.start && t < e.end().min(n.end())).map(|(_, n)| n.id)
    });
    let target = overlap.map(Target::Overlap).or_else(|| tracks.iter().find_map(|&i| edit::video_cut_near(p, i, t, Time::from_seconds(0.5))).map(Target::Cut));
    match target {
        Some(target) => apply(st, target, pick),
        None => st.status = tr!("Place the cursor on a cut or in an overlap of two video clips, then double-click the transition").into(),
    }
}
