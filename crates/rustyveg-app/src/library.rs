//! Transitions library: a grid of animated thumbnails, with search, favorites and presets.
//!
//! Each tile is a transition, a built-in preset (a transition with ready-made settings) or one of
//! the user's presets (saved from the Properties panel). Hovering a tile plays it; dragging it
//! onto a cut or an overlap of two video clips applies it; double-clicking applies it at the
//! cursor. Favorites and the user's presets are kept in `%APPDATA%\Rustyveg\transitions.json`
//! (not in capture mode: automated checks always start from the same library).
//!
//! The thumbnails are computed in the background by the processor, from two built-in pictures
//! (the test landscape, then the plasma) or, with "Preview on: the cut at the cursor", from the
//! two clips of the cut nearest the timeline cursor: every transition is seen on the user's own
//! footage, as it will look there. The cut is followed once the cursor has rested a moment
//! (playing through the timeline does not recompute the library at every cut).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Color32, CornerRadius, Rect, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::{ParamValues, Params, PluginRef, Time, tr, trn};
use rveg_engine::edit::{self, Cut, EditPoint};
use rveg_engine::{Project, Quality, Runtime, VideoEvent};
use rveg_video::fx::FxContext;
use rveg_video::transition::{CROSSFADE_ID, PRESETS, TransitionFx};
use rveg_video::{Frame, Rgba};

use crate::{icons, theme};
use crate::keys::{self, Cmd};
use crate::app::{Payload, State};

/// Size of a thumbnail frame, and number of frames of its animation.
const THUMB: (u32, u32) = (128, 72);
const FRAMES: u32 = 24;
/// Progress shown while the tile is not hovered.
const STILL: f32 = 0.42;
/// One loop of the animation on hover: a pause on each picture, the transition in between.
const PERIOD: f64 = 1.9;
const PAUSE: f64 = 0.3;
/// Length of a transition made on a cut or a free end, until the user chooses another one.
pub const CUT_OVERLAP: Time = Time(rveg_core::FLICKS_PER_SECOND);
/// How long the cursor rests near another cut before the thumbnails follow it (seconds).
const SETTLE: f64 = 0.35;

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

struct Job {
    key: String,
    fx: Arc<dyn TransitionFx>,
    values: ParamValues,
    /// The pictures it is made from (see [`Pictures`]).
    generation: u64,
    ctx: egui::Context,
}

/// The two pictures the thumbnails play between.
enum Pictures {
    /// The built-in landscape and plasma.
    Samples,
    /// The two clips of a cut, each alone at its own instant.
    Cut { project: Box<Project>, rt: Arc<Runtime>, outgoing: Box<VideoEvent>, at_a: Time, incoming: Box<VideoEvent>, at_b: Time },
}

/// What the thumbnail thread is asked: new pictures (numbered), or a thumbnail.
enum Msg {
    Pictures(u64, Pictures),
    Job(Job),
}

/// A computed thumbnail: its key, the pictures it was made from, its frames side by side.
type Made = (String, u64, egui::ColorImage);

/// A cut found near the cursor: its two clips and the instants they are seen at.
struct NearCut {
    outgoing: VideoEvent,
    at_a: Time,
    incoming: VideoEvent,
    at_b: Time,
}

#[derive(Default)]
pub struct Library {
    loaded: bool,
    persist: bool,
    search: String,
    favorites: Vec<String>,
    pub presets: Vec<UserPreset>,
    /// Tile that T adds (`None`: the crossfade).
    default: Option<String>,
    /// Length of a transition made on a cut or a free end, in seconds (0: [`CUT_OVERLAP`]).
    seconds: f64,
    /// How many transitions are picked on the timeline: a tile applied goes to them.
    picked: usize,
    /// How many times different transitions were drawn.
    draws: u64,
    /// Name typed in "Save as preset…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
    /// Each thumbnail, with the pictures it was made from: shown until its replacement arrives.
    textures: HashMap<String, (egui::TextureHandle, u64)>,
    /// Thumbnail strips requested and not arrived yet, with what they were made from.
    pending: HashMap<String, (PluginRef, u64)>,
    /// Thumbnails made from settings that have changed since (user presets saved again).
    stale: HashSet<String>,
    worker: Option<(Sender<Msg>, Receiver<Made>)>,
    /// "Preview on: the cut at the cursor".
    on_cut: bool,
    /// Number of the pictures the thumbnails are made from now, and which ones (0: the samples,
    /// otherwise a fingerprint of the cut).
    generation: u64,
    shown: u64,
    /// The pictures wanted, since when (they are taken once the cursor has rested).
    wanted: (u64, f64),
    /// Names of the clips of the cut shown.
    cut_names: Option<(String, String)>,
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
        self.persist = crate::user_file::kept();
        if !self.persist {
            return;
        }
        let Some(mut json) = std::fs::read_to_string(saved_path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
        // Those that the flares of its presets lay.
        json.as_object_mut().into_iter().for_each(crate::shelf::bring_pictures);
        if let Some(list) = json["favorites"].as_array() {
            self.favorites = list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        }
        if let Some(list) = json["presets"].as_array() {
            self.presets = list
                .iter()
                .filter_map(|v| Some(UserPreset { name: v["name"].as_str()?.to_owned(), transition: serde_json::from_value(v["transition"].clone()).ok()? }))
                .collect();
        }
        self.default = json["default"].as_str().map(str::to_owned);
        self.seconds = json["length"].as_f64().unwrap_or(0.0);
        self.on_cut = json["preview"].as_str() == Some("cut");
    }

    fn save(&self) {
        if !self.persist {
            return;
        }
        let presets: Vec<serde_json::Value> = self.presets.iter().map(|p| serde_json::json!({ "name": p.name, "transition": p.transition })).collect();
        let preview = if self.on_cut { "cut" } else { "samples" };
        let json = serde_json::json!({ "favorites": self.favorites, "presets": presets, "default": self.default, "length": self.seconds, "preview": preview });
        let serde_json::Value::Object(json) = json else { return };
        let path = saved_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, crate::shelf::with_pictures(json));
    }

    /// Automated checks: the thumbnails play on the cut at the cursor.
    pub fn preview_on_cut(&mut self) {
        self.load();
        self.on_cut = true;
    }

    /// Automated checks: searches for `text`.
    pub fn search_for(&mut self, text: &str) {
        self.search = text.to_owned();
    }

    /// Length of a transition made on a cut or a free end (the panel's setting).
    pub fn length(&mut self) -> Time {
        self.load();
        if self.seconds > 0.0 { Time::from_seconds(self.seconds) } else { CUT_OVERLAP }
    }

    /// The tile that T adds.
    pub fn set_default(&mut self, key: &str) {
        self.load();
        self.default = (key != CROSSFADE_ID).then(|| key.to_owned());
        self.save();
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
        if self.default.as_ref() == Some(&key) {
            self.default = None;
        }
        self.textures.remove(&key);
        self.save();
    }

    fn is_default(&self, key: &str) -> bool {
        self.default.as_deref().unwrap_or(CROSSFADE_ID) == key
    }

    /// The "Save as preset…" menu of the Properties panel. Returns the name saved.
    pub fn save_menu(&mut self, ui: &mut egui::Ui, plugin: &PluginRef, suggestion: &str) -> Option<String> {
        let presets = &self.presets;
        let name = theme::name_menu(ui, &mut self.draft, &mut self.menu_frame, suggestion, |name| presets.iter().any(|p| p.name == name))?;
        self.add_preset(&name, plugin);
        Some(name)
    }

    /// Takes the thumbnails computed since the last frame (those made from other pictures than
    /// the current ones are dropped).
    fn receive(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.worker else { return };
        while let Ok((key, generation, image)) = rx.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.pending.remove(&key);
            if self.stale.remove(&key) {
                continue;
            }
            let texture = ctx.load_texture(format!("transition {key}"), image, egui::TextureOptions::LINEAR);
            self.textures.insert(key, (texture, generation));
        }
    }

    /// The thumbnail thread, started the first time.
    fn worker(&mut self, st_rt: &Runtime) -> Option<&Sender<Msg>> {
        if self.worker.is_none() {
            let samples = [("rveg.gen.landscape", 0), ("rveg.gen.plasma", 40)].map(|(id, frame)| st_rt.registry.video_generator(id).map(|g| (g.clone(), frame)));
            let (jobs, rx_jobs) = channel::<Msg>();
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
                    let samples = (picture(&samples[0], Rgba::rgb(0.8, 0.3, 0.2)), picture(&samples[1], Rgba::rgb(0.2, 0.4, 0.8)));
                    let (mut generation, mut a, mut b) = (0, samples.0.clone(), samples.1.clone());
                    while let Ok(msg) = rx_jobs.recv() {
                        let job = match msg {
                            Msg::Pictures(number, pictures) => {
                                generation = number;
                                (a, b) = match pictures {
                                    Pictures::Samples => samples.clone(),
                                    Pictures::Cut { project, rt, outgoing, at_a, incoming, at_b } => (clip_picture(&project, &rt, &outgoing, at_a), clip_picture(&project, &rt, &incoming, at_b)),
                                };
                                continue;
                            }
                            // Asked for older pictures: the panel asks again.
                            Msg::Job(job) if job.generation != generation => continue,
                            Msg::Job(job) => job,
                        };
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
                        if tx.send((job.key, generation, image)).is_err() {
                            return;
                        }
                        job.ctx.request_repaint();
                    }
                })
                .ok();
            self.worker = Some((jobs, done));
        }
        self.worker.as_ref().map(|w| &w.0)
    }

    /// Asks the background thread for the thumbnail of `entry` if it has none made from the
    /// current pictures.
    fn request(&mut self, st_rt: &Runtime, entry: &Entry, ctx: &egui::Context) {
        let current = self.generation;
        if self.textures.get(&entry.key).is_some_and(|t| t.1 == current) || self.pending.get(&entry.key).is_some_and(|p| p.0 == entry.plugin && p.1 == current) {
            return;
        }
        let job = Job { key: entry.key.clone(), fx: entry.fx.clone(), values: entry.plugin.params.clone(), generation: current, ctx: ctx.clone() };
        if self.worker(st_rt).is_some_and(|w| w.send(Msg::Job(job)).is_ok()) {
            self.pending.insert(entry.key.clone(), (entry.plugin.clone(), current));
        }
    }

    /// Follows the cut at the cursor (or goes back to the samples): once the pictures wanted have
    /// stayed the same for [`SETTLE`], every thumbnail is made again from them.
    fn follow(&mut self, st_rt: &Arc<Runtime>, project: &Project, near: Option<NearCut>, now: f64, ctx: &egui::Context) {
        let wanted = match (&near, self.on_cut) {
            (Some(cut), true) => cut.fingerprint(project),
            _ => 0,
        };
        if wanted != self.wanted.0 {
            self.wanted = (wanted, now);
        }
        if wanted == self.shown {
            return;
        }
        // Back to the samples at once; to a cut once the cursor rests.
        if wanted != 0 && now - self.wanted.1 < SETTLE {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SETTLE));
            return;
        }
        let pictures = match near.filter(|_| wanted != 0) {
            Some(c) => {
                let name = |e: &VideoEvent| project.media.iter().find(|m| m.id == e.media).map_or_else(String::new, |m| m.name.clone());
                self.cut_names = Some((name(&c.outgoing), name(&c.incoming)));
                Pictures::Cut { project: Box::new(project.clone()), rt: st_rt.clone(), outgoing: Box::new(c.outgoing), at_a: c.at_a, incoming: Box::new(c.incoming), at_b: c.at_b }
            }
            None => {
                self.cut_names = None;
                Pictures::Samples
            }
        };
        let number = self.generation + 1;
        if self.worker(st_rt).is_some_and(|w| w.send(Msg::Pictures(number, pictures)).is_ok()) {
            self.generation = number;
            self.shown = wanted;
            self.pending.clear();
            self.stale.clear();
        }
    }
}

impl NearCut {
    /// The transition picked, or the cut of a video track nearest the cursor: on the selected video
    /// track, or else on any.
    fn find(st: &State) -> Option<NearCut> {
        let p = &st.doc.project;
        let frame = p.settings.frame_rate.frame_duration();
        let on = |tracks: Vec<usize>| {
            let mut best: Option<(i64, NearCut)> = None;
            for i in tracks {
                let events = &p.video_tracks[i].events;
                let find = |id| events.iter().find(|e| e.id == id).cloned();
                for point in edit::track_cuts(p, i) {
                    let (outgoing, incoming, at_a, at_b) = match point {
                        EditPoint::Cut(Cut { outgoing, incoming, at }) => (find(outgoing), find(incoming), at - frame, at),
                        EditPoint::Overlap { outgoing, incoming } => {
                            let (a, b) = (find(outgoing), find(incoming));
                            // Both clips halfway through their overlap.
                            let mid = match (&a, &b) {
                                (Some(a), Some(b)) => Time((b.start.0 + a.end().0) / 2),
                                _ => continue,
                            };
                            (a, b, mid, mid)
                        }
                        _ => continue,
                    };
                    let (Some(outgoing), Some(incoming)) = (outgoing, incoming) else { continue };
                    let distance = (at_b - st.cursor).0.abs();
                    if best.as_ref().is_none_or(|b| distance < b.0) {
                        best = Some((distance, NearCut { outgoing, at_a, incoming, at_b }));
                    }
                }
            }
            best.map(|b| b.1)
        };
        // The transition picked on the timeline, wherever the cursor is.
        let picked = st.picked_transitions().first().and_then(|o| {
            let mid = o.start + Time(o.length().0 / 2);
            let find = |id| edit::video_event(p, id).cloned();
            Some(NearCut { outgoing: find(o.outgoing)?, at_a: mid, incoming: find(o.incoming)?, at_b: mid })
        });
        if picked.is_some() {
            return picked;
        }
        let selected = match st.selected_track {
            Some((edit::Kind::Video, i)) if i < p.video_tracks.len() => on(vec![i]),
            _ => None,
        };
        selected.or_else(|| on((0..p.video_tracks.len()).collect()))
    }

    /// Changes when the pictures would: another cut, or an edit of one of its clips (never 0).
    fn fingerprint(&self, project: &Project) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for e in [&self.outgoing, &self.incoming] {
            serde_json::to_string(e).unwrap_or_default().hash(&mut h);
            project.media.iter().find(|m| m.id == e.media).map(|m| format!("{:?}", m.source)).hash(&mut h);
        }
        (self.at_a.0, self.at_b.0, project.settings.width, project.settings.height).hash(&mut h);
        h.finish() | 1
    }
}

/// A clip alone at an instant, fitted to the thumbnail (bars if the project is not 16:9).
fn clip_picture(project: &Project, rt: &Runtime, e: &VideoEvent, t: Time) -> Frame {
    let s = &project.settings;
    let scale = (2.0 * THUMB.0 as f32 / s.width.max(1) as f32).min(2.0 * THUMB.1 as f32 / s.height.max(1) as f32).min(1.0);
    let frame = rveg_engine::render_event(project, rt, e, t, Quality::preview(scale));
    let (w, h) = frame.size();
    let k = (THUMB.0 as f32 / w as f32).min(THUMB.1 as f32 / h as f32);
    let (fw, fh) = (((w as f32 * k).round() as u32).clamp(1, THUMB.0), ((h as f32 * k).round() as u32).clamp(1, THUMB.1));
    let mut out = Frame::filled(THUMB.0, THUMB.1, Rgba::BLACK);
    out.blit(&frame.downscale(fw, fh), ((THUMB.0 - fw) / 2) as i64, ((THUMB.1 - fh) / 2) as i64);
    out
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
    ApplyToSelection(Pick),
    ApplyToEveryCut(Pick),
    /// Key and name of the tile that T will add.
    MakeDefault(String, String),
    Favorite(String),
    Delete(String),
}

/// What a draw takes the transitions from ([`different_menu`]).
enum Pool {
    Favorites,
    /// A family of the library.
    Family(&'static str),
    All,
}

/// Content of the "Transitions" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    st.library.load();
    st.library.receive(ui.ctx());
    st.library.picked = st.picked_transitions().len();
    let all = entries(st);
    let default_name = all.iter().find(|e| st.library.is_default(&e.key)).map_or_else(|| tr!("Crossfade").to_owned(), |e| e.name.clone());
    ui.horizontal(|ui| {
        let width = theme::beside(ui, 2);
        theme::search(ui, &mut st.library.search, tr!("Search transitions"), width);
        theme::menu(ui, icons::DICE, tr!("A different transition on each cut"), |ui| {
            if different_menu(ui, st) {
                ui.close();
            }
        });
        let more = tr!("On both ends of the selected video clips, or at the cursor. Right-click a transition to make it the default");
        theme::help(ui, &format!("{}\n\n{}\n{more}", tr!("Drag a transition onto a cut, an overlap or the free end of a video clip, or double-click it to apply it at the cursor. Right-click: more."), tr!("{key} adds “{name}”", name = default_name, key = keys::said(Cmd::AddTransition))));
    });
    ui.horizontal(|ui| {
        // What the thumbnails play on: the samples, or the user's own cut.
        let lib = &mut st.library;
        let hint = tr!("Every transition plays on the two clips of the cut nearest the timeline cursor (on the selected video track, if it has one)");
        let room = ui.available_width() - 60.0;
        let changed = ui.vertical(|ui| {
            // On two rows rather than under the length.
            ui.set_max_width(room);
            theme::choice(ui, &mut lib.on_cut, &[(false, tr!("Samples"), tr!("Preview on")), (true, tr!("The cut at the cursor"), hint)])
        });
        if changed.inner {
            lib.save();
        }
        // The length of a new transition, and the one T adds.
        let frame = st.doc.project.settings.frame_rate.frame_duration().seconds();
        let mut seconds = lib.length().seconds();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let drag = ui
                .add(egui::DragValue::new(&mut seconds).range(frame..=10.0).speed(0.01).suffix(" s").fixed_decimals(2))
                .on_hover_text(tr!("Length of a transition dropped on a cut or on the free end of a clip, or added with {key}", key = keys::said(Cmd::AddTransition)));
            if drag.changed() {
                lib.seconds = seconds;
            }
            if drag.drag_stopped() || drag.lost_focus() {
                lib.save();
            }
        });
    });
    let near = if st.library.on_cut { NearCut::find(st).filter(|c| ![&c.outgoing, &c.incoming].iter().any(|e| st.rt.awaits_picture(e.media))) } else { None };
    let found_cut = near.is_some();
    let rt = st.rt.clone();
    st.library.follow(&rt, &st.doc.project, near, ui.input(|i| i.time), ui.ctx());
    if st.library.on_cut {
        let hint = match &st.library.cut_names {
            _ if !found_cut => tr!("No cut between video clips: sample pictures").to_owned(),
            Some((a, b)) if st.library.shown != 0 => format!("“{a}” → “{b}”"),
            _ => String::new(),
        };
        if !hint.is_empty() {
            theme::line(ui, theme::note(hint));
        }
    }
    ui.add_space(3.0);
    theme::scroll(ui, "transitions", |ui| tiles(ui, st, &all));
}

/// The tiles, by category, or those the search finds.
fn tiles(ui: &mut egui::Ui, st: &mut State, all: &[Entry]) {
    let query = folded(st.library.search.trim());
    let now = ui.input(|i| i.time);
    let mut actions = Vec::new();
    let mut hovered = None;
    let (columns, width) = theme::columns(ui, 112.0, 200.0);
    let mut grid = |ui: &mut egui::Ui, items: &[&Entry], lib: &mut Library| {
        for row in items.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                for e in row {
                    lib.request(&st.rt, e, ui.ctx());
                    let (hot, action) = tile(ui, lib, e, now, width);
                    if hot {
                        hovered = Some(e.key.clone());
                    }
                    actions.extend(action);
                }
            });
            ui.add_space(2.0);
        }
    };
    let lib = &mut st.library;
    if !query.is_empty() {
        let found: Vec<&Entry> = all.iter().filter(|e| matches(e, &query)).collect();
        if found.is_empty() {
            theme::empty(ui, icons::SEARCH, &tr!("No transition matches “{query}”", query = lib.search.trim()));
        } else {
            grid(ui, &found, lib);
        }
    } else {
        let favorites: Vec<&Entry> = lib.favorites.iter().filter_map(|k| all.iter().find(|e| e.key == *k)).collect();
        if !favorites.is_empty()
            && theme::fold(ui, ("transitions", "favorites"), &icons::with(icons::STAR, tr!("Favorites")), Some(&favorites.len().to_string()), true) {
                grid(ui, &favorites, lib);
            }
        let mut categories: Vec<&'static str> = Vec::new();
        for c in all.iter().filter_map(|e| e.category) {
            if !categories.contains(&c) {
                categories.push(c);
            }
        }
        for c in categories {
            let items: Vec<&Entry> = all.iter().filter(|e| e.category == Some(c)).collect();
            if theme::fold(ui, ("transitions", c), tr(c), Some(&items.len().to_string()), true) {
                grid(ui, &items, lib);
            }
        }
        let mine: Vec<&Entry> = all.iter().filter(|e| e.category.is_none()).collect();
        if !mine.is_empty()
            && theme::fold(ui, ("transitions", "mine"), tr!("My presets"), Some(&mine.len().to_string()), true) {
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
            Action::ApplyToSelection(pick) => apply_to_selection(st, &pick),
            Action::ApplyToEveryCut(pick) => {
                let points = every_cut(st);
                if points.is_empty() {
                    st.status = tr!("No cut between video clips there").into();
                } else {
                    apply(st, &points, &pick);
                }
            }
            Action::MakeDefault(key, name) => {
                st.library.set_default(&key);
                st.status = tr!("“{name}” is the default transition: {key} adds it", name = name, key = keys::said(Cmd::AddTransition));
            }
            Action::Favorite(key) => st.library.toggle_favorite(&key),
            Action::Delete(name) => {
                st.library.remove_preset(&name);
                st.status = tr!("Preset “{name}” deleted", name = name);
            }
        }
    }
}

/// Where the transition played at the cursor is kept, on the event that carries it.
#[derive(Clone, Copy)]
enum Slot {
    /// Its overlap with the previous event.
    Overlap,
    /// Its fade from or to black (`true`: in).
    Fade(bool),
}

/// The transition picked, or that of the selected video clip, that plays at the cursor: the event that carries
/// it (the incoming one of an overlap, even when the outgoing one is selected) and where.
fn transition_at(st: &State) -> Option<(rveg_engine::Id, Slot)> {
    if let [o] = st.picked_transitions()[..] {
        return (o.start <= st.cursor && st.cursor < o.end).then_some((o.incoming, Slot::Overlap));
    }
    let [id] = st.selection[..] else { return None };
    let p = &st.doc.project;
    let loc = edit::locate(p, id).filter(|l| l.kind == edit::Kind::Video)?;
    let events = &p.video_tracks[loc.track].events;
    let t = st.cursor;
    let inside = |e: &VideoEvent| e.start <= t && t < e.end();
    let e = &events[loc.index];
    if !inside(e) {
        return None;
    }
    // In an overlap, the later event carries the transition (as the render graph reads it).
    if let Some(n) = events[loc.index + 1..].iter().find(|n| inside(n)) {
        return Some((n.id, Slot::Overlap));
    }
    if events[..loc.index].iter().any(inside) {
        return Some((e.id, Slot::Overlap));
    }
    if e.fade_in_transition.is_some() && t < e.start + e.fade_in.length {
        return Some((e.id, Slot::Fade(true)));
    }
    if e.fade_out_transition.is_some() && t >= e.end() - e.fade_out.length {
        return Some((e.id, Slot::Fade(false)));
    }
    None
}

fn slot_plugin(e: &VideoEvent, slot: Slot) -> Option<&PluginRef> {
    match slot {
        Slot::Overlap => e.transition.as_ref(),
        Slot::Fade(fade_in) => e.fade_transition(fade_in),
    }
}

/// Sets a setting at local time `local`: the whole setting if it is not animated, otherwise its
/// key at that instant (added if there is none).
pub(crate) fn set_at(values: &mut ParamValues, id: &str, local: Time, tolerance: Time, value: f32) {
    match values.get_mut(id) {
        Some(rveg_core::ParamValue::Float(env)) if env.is_animated() => {
            match env.keys().iter().position(|k| (k.time - local).0.abs() <= tolerance.0) {
                Some(i) => {
                    let time = env.keys()[i].time;
                    env.move_key(i, time, value);
                }
                None => {
                    let curve = env.keys().iter().rev().find(|k| k.time <= local).map_or(rveg_core::Curve::Linear, |k| k.curve);
                    env.insert(rveg_core::Keyframe::new(local, value, curve));
                }
            }
        }
        _ => {
            values.insert(id.to_owned(), value.into());
        }
    }
}

/// The center of the transition at the cursor, on the preview `img`: drawn as a target and moved
/// with the mouse (double-click: back to the middle). For the selected clip's transition, when it
/// has one (iris, clock, shapes, zoom, spin, swirl, lens, ripple…).
pub fn center_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect) {
    let Some((carrier, slot)) = transition_at(st) else { return };
    let Some(e) = edit::video_event(&st.doc.project, carrier) else { return };
    let Some(plugin) = slot_plugin(e, slot) else { return };
    let Some(info) = st.rt.registry.info(&plugin.plugin) else { return };
    if !info.params.iter().any(|s| s.id == "center_x") || !info.params.iter().any(|s| s.id == "center_y") {
        return;
    }
    let local = (st.cursor - e.start).max(Time::ZERO);
    let params = Params::new(info.params, &plugin.params);
    let (cx, cy) = (params.float("center_x", local), params.float("center_y", local));
    let at = pos2(img.left() + (0.5 + cx / 100.0) * img.width(), img.top() + (0.5 + cy / 100.0) * img.height());
    let resp = ui
        .interact(Rect::from_center_size(at, vec2(26.0, 26.0)), ui.scope_id().with(("transition center", carrier)), Sense::click_and_drag())
        .on_hover_text(tr!("Center of “{name}”: drag it. Double-click: back to the middle", name = tr(info.name)));
    let hot = resp.hovered() || resp.dragged_by(egui::PointerButton::Primary);
    if hot {
        ui.ctx().set_cursor_icon(if resp.dragged_by(egui::PointerButton::Primary) { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
    }
    let moved = if resp.double_clicked() {
        Some((0.0, 0.0))
    } else if resp.dragged_by(egui::PointerButton::Primary) {
        resp.interact_pointer_pos().map(|p| ((((p.x - img.left()) / img.width() - 0.5) * 100.0).clamp(-50.0, 50.0), (((p.y - img.top()) / img.height() - 0.5) * 100.0).clamp(-50.0, 50.0)))
    } else {
        None
    };
    if let Some((x, y)) = moved {
        let half = Time(st.doc.project.settings.frame_rate.frame_duration().0 / 2);
        if let Some(e) = edit::video_event_mut(&mut st.doc.project, carrier) {
            let plugin = match slot {
                Slot::Overlap => e.transition.as_mut(),
                Slot::Fade(fade_in) => e.fade_transition_mut(fade_in).as_mut(),
            };
            if let Some(plugin) = plugin {
                set_at(&mut plugin.params, "center_x", local, half, x);
                set_at(&mut plugin.params, "center_y", local, half, y);
                st.live(n_("Transition center"));
            }
        }
    }
    draw_target(ui, img, at, hot);
}

/// A target at `at` on the preview `img`, with a shadow to stay visible on any picture.
pub(crate) fn draw_target(ui: &egui::Ui, img: Rect, at: egui::Pos2, hot: bool) {
    let painter = ui.painter_at(img.expand(14.0));
    let color = if hot { theme::MARK } else { Color32::WHITE };
    for (stroke, alpha) in [(3.5, 120u8), (1.5, 255)] {
        let c = if alpha == 255 { color } else { Color32::from_black_alpha(alpha) };
        painter.circle_stroke(at, 9.0, Stroke::new(stroke, c));
        for d in [vec2(1.0, 0.0), vec2(-1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, -1.0)] {
            painter.line_segment([at + d * 4.0, at + d * 14.0], Stroke::new(stroke, c));
        }
    }
}

/// Whether a tile answers the search `query` ([`folded`]): by its name, its category, the
/// transition it comes from, in the current language or in English.
fn matches(e: &Entry, query: &str) -> bool {
    let info = e.fx.info();
    let words = [Some(e.name.as_str()), Some(tr(info.name)), Some(info.name), e.category.map(tr), e.category, e.base.map(tr), e.base];
    words.into_iter().flatten().any(|w| folded(w).contains(query))
}

/// `s` in lowercase and without its accents, to compare a search with a name: typed quickly,
/// « ecran » finds « Écran », « lodz » finds « Łódź ».
pub(crate) fn folded(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ę' | 'ě' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ı' => 'i',
            'ł' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
            'ś' | 'š' | 'ş' => 's',
            'ù' | 'ú' | 'û' | 'ü' | 'ů' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'ğ' => 'g',
            other => other,
        })
        .collect()
}

/// One tile: thumbnail, name, star of the favorites.
/// Returns whether the mouse is over it, and what it asks for.
fn tile(ui: &mut egui::Ui, lib: &Library, e: &Entry, now: f64, width: f32) -> (bool, Option<Action>) {
    let thumb_h = width * THUMB.1 as f32 / THUMB.0 as f32;
    let size = vec2(width, thumb_h + 20.0);
    let pick = Pick { plugin: e.plugin.clone(), name: e.name.clone() };
    let id = egui::Id::unique(("transition tile", &e.key));
    let dragged = ui.ctx().is_being_dragged(id);
    let inner = crate::panels::drag_source(ui, id, Payload::Transition(pick.clone()), |ui| {
        if dragged {
            // Under the mouse, only a label: the cut or overlap aimed at stays visible.
            theme::dragged(ui, icons::TRANSITION, &e.name);
            return false;
        }
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let painter = ui.painter_at(rect.expand(1.0));
        let thumb = Rect::from_min_size(rect.min, vec2(width, thumb_h));
        // The drag area lies over the tile: hovering is read from the pointer itself.
        let hot = ui.rect_contains_pointer(rect);
        match lib.textures.get(&e.key) {
            Some((texture, _)) => {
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
                painter.rect_filled(thumb, CornerRadius::same(2), theme::BAR);
            }
        }
        theme::tile_outline(&painter, thumb, hot, false);
        if lib.is_favorite(&e.key) {
            theme::badge(&painter, thumb.right_top() + vec2(-4.0, 4.0), egui::Align2::RIGHT_TOP, icons::STAR, theme::MARK);
        }
        if e.category.is_none() {
            theme::badge(&painter, thumb.left_top() + vec2(4.0, 4.0), egui::Align2::LEFT_TOP, icons::PENCIL, theme::BRIGHT);
        }
        if lib.is_default(&e.key) {
            // The one T adds: a key cap in the corner.
            theme::badge(&painter, thumb.left_bottom() + vec2(4.0, -4.0), egui::Align2::LEFT_BOTTOM, "T", theme::MARK);
        }
        let color = if hot { theme::BRIGHT } else { theme::TEXT };
        painter.galley(pos2(thumb.left() + 1.0, thumb.bottom() + 2.0), theme::cut(&painter, &e.name, theme::font(12.0), color, width - 2.0), color);
        hot
    });
    let (hot, resp) = (inner.inner, inner.response);
    let mut action = None;
    if resp.double_clicked() {
        action = Some(Action::Apply(pick.clone()));
    }
    let hint = tr!("Drag it onto a cut, an overlap or the free end of a video clip · double-click: apply it at the cursor");
    let resp = resp.on_hover_text(format!("{}\n{hint}", e.name));
    resp.context_menu(|ui| {
        let here = if lib.picked > 0 { trn!("Apply to {n} selected transition", "Apply to {n} selected transitions", lib.picked) } else { tr!("Apply at the cursor").to_owned() };
        if ui.button(here).clicked() {
            action = Some(Action::Apply(pick.clone()));
            ui.close();
        }
        let selection = ui.button(tr!("Apply to the selected clips")).on_hover_text(tr!("On both ends of each selected video clip: its cuts and overlaps, and from or to black where nothing touches it"));
        if selection.clicked() {
            action = Some(Action::ApplyToSelection(pick.clone()));
            ui.close();
        }
        if ui.button(tr!("Apply to every cut")).on_hover_text(tr!("Every cut and overlap of the selected video track, or of all the video tracks")).clicked() {
            action = Some(Action::ApplyToEveryCut(pick.clone()));
            ui.close();
        }
        ui.separator();
        if lib.is_default(&e.key) {
            ui.label(theme::note(keys::with_key(tr!("Default transition"), Cmd::AddTransition)));
        } else if ui.button(keys::with_key(tr!("Make it the default"), Cmd::AddTransition)).clicked() {
            action = Some(Action::MakeDefault(e.key.clone(), e.name.clone()));
            ui.close();
        }
        let favorite = if lib.is_favorite(&e.key) { tr!("Remove from favorites") } else { tr!("Add to favorites") };
        if ui.button(favorite).clicked() {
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

/// Every cut and overlap of the selected video track, or of all of them.
fn every_cut(st: &State) -> Vec<EditPoint> {
    let p = &st.doc.project;
    let tracks: Vec<usize> = match st.selected_track {
        Some((edit::Kind::Video, i)) => vec![i],
        _ => (0..p.video_tracks.len()).collect(),
    };
    tracks.into_iter().flat_map(|i| edit::track_cuts(p, i)).collect()
}

/// Puts `pick` on `points` (cuts become overlaps, free ends get a fade), as one undo step; the
/// transitions made are picked.
pub fn apply(st: &mut State, points: &[EditPoint], pick: &Pick) {
    apply_keeping(st, points, pick, false);
}

/// [`apply`]; `keep`: the clips selected stay so.
fn apply_keeping(st: &mut State, points: &[EditPoint], pick: &Pick, keep: bool) {
    let chosen = (pick.plugin.plugin != CROSSFADE_ID).then(|| pick.plugin.clone());
    let length = st.library.length();
    let only_overlaps = points.iter().all(|p| matches!(p, EditPoint::Overlap { .. }));
    let label = if only_overlaps { n_("Choose transition") } else { n_("Add transition") };
    put(st, label, points, keep, &pick.name, |p, rt, _, point, frame| edit::put_transition(p, rt, point, chosen.clone(), length, frame).is_some());
}

/// Does `each` on every one of `points` (with its rank; `false`: no room for a transition there), as
/// one undo step named `label`; says what was done, for the transition `name`. The transitions made
/// are picked on the timeline, unless the clips selected stay so (`keep`).
pub fn put(st: &mut State, label: &'static str, points: &[EditPoint], keep: bool, name: &str, mut each: impl FnMut(&mut Project, &Runtime, usize, EditPoint, Time) -> bool) -> usize {
    let (rt, frame) = (st.rt.clone(), st.doc.project.settings.frame_rate.frame_duration());
    let mut done = Vec::new();
    st.doc.edit(label, |p| {
        for &point in points {
            if each(p, &rt, done.len(), point, frame) {
                done.push(point);
            }
        }
    });
    let skipped = points.len() - done.len();
    st.status = match done.len() {
        0 if points.iter().any(|p| matches!(p, EditPoint::Cut(_))) => tr!("Neither clip has pictures left beyond the cut: trim one of them to make room for a transition").into(),
        0 => tr!("No room for a transition there").into(),
        1 => tr!("Transition “{name}” applied  ·  right-click inside it for its curve", name = name),
        n => trn!("Transition “{name}” applied to {n} edit point", "Transition “{name}” applied to {n} edit points", n, name = name),
    };
    if skipped > 0 && !done.is_empty() {
        st.status += &trn!("  ·  {n} skipped: no pictures left beyond the cut", "  ·  {n} skipped: no pictures left beyond the cuts", skipped);
    }
    if !keep {
        let carriers: Vec<rveg_engine::Id> = done.iter().filter_map(|p| if let EditPoint::Overlap { incoming, .. } | EditPoint::Cut(Cut { incoming, .. }) = p { Some(*incoming) } else { None }).collect();
        match done[..] {
            [EditPoint::Head(id) | EditPoint::Tail(id)] => st.selection = vec![id],
            _ if !carriers.is_empty() => st.pick_transitions(carriers),
            _ => {}
        }
    }
    done.len()
}

/// Where a transition goes without being dropped: on the transitions picked, on both ends of the
/// selected video clips (`true`: these stay selected), or at the cursor. Says so when there is none.
pub fn points_at_hand(st: &mut State) -> (Vec<EditPoint>, bool) {
    let picked = st.picked_transitions();
    if !picked.is_empty() {
        return (picked.iter().map(|o| o.point()).collect(), false);
    }
    let points = edit::edit_points(&st.doc.project, &st.selection);
    if !points.is_empty() {
        return (points, true);
    }
    (point_at_cursor(st).into_iter().collect(), false)
}

/// In a menu: the default transition, then the favorites, to replace one with. Returns the choice.
pub fn replace_menu(ui: &mut egui::Ui, st: &mut State) -> Option<Pick> {
    st.library.load();
    let all = entries(st);
    let mut chosen = None;
    let mut item = |ui: &mut egui::Ui, e: &Entry, key: &str| {
        if ui.add(egui::Button::new(e.name.as_str()).shortcut_text(key)).clicked() {
            chosen = Some(Pick { plugin: e.plugin.clone(), name: e.name.clone() });
        }
    };
    let default = all.iter().find(|e| st.library.is_default(&e.key));
    if let Some(e) = default {
        item(ui, e, "T");
    }
    if let Some(e) = all.iter().find(|e| e.key == CROSSFADE_ID && !st.library.is_default(&e.key)) {
        item(ui, e, "");
    }
    ui.separator();
    let favorites: Vec<&Entry> = st.library.favorites.iter().filter_map(|k| all.iter().find(|e| e.key == *k)).collect();
    if favorites.is_empty() {
        ui.label(theme::note(tr!("Your favorites come here: right-click a transition of the library to add it to them")));
    } else {
        ui.label(theme::note(icons::with(icons::STAR, tr!("Favorites"))));
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| favorites.into_iter().for_each(|e| item(ui, e, "")));
    }
    chosen
}

/// The cuts a series of transitions goes on, and in words: those of the transitions picked, else of
/// the selected clips, else of the selected video track, else all.
fn cuts_to_fill(st: &State) -> (Vec<EditPoint>, String) {
    let picked = st.picked_transitions();
    if picked.len() > 1 {
        let n = picked.len();
        return (picked.iter().map(|o| o.point()).collect(), trn!("On {n} selected transition", "On {n} selected transitions", n));
    }
    let p = &st.doc.project;
    let mut points = edit::edit_points(p, &st.selection);
    points.retain(|p| matches!(p, EditPoint::Cut(_) | EditPoint::Overlap { .. }));
    if !points.is_empty() {
        let n = points.len();
        return (points, trn!("On {n} cut of the selected clips", "On {n} cuts of the selected clips", n));
    }
    let points = every_cut(st);
    let n = points.len();
    let text = match st.selected_track {
        Some((edit::Kind::Video, i)) => trn!("On {n} cut of the track “{name}”", "On {n} cuts of the track “{name}”", n, name = p.video_tracks.get(i).map_or("", |t| t.name.as_str())),
        _ => trn!("On {n} cut of the project", "On {n} cuts of the project", n),
    };
    (points, text)
}

/// In a menu: a different transition on each cut, drawn from the favorites, from a family or from
/// the whole library. `true`: done.
pub fn different_menu(ui: &mut egui::Ui, st: &mut State) -> bool {
    st.library.load();
    let (points, on) = cuts_to_fill(st);
    if points.is_empty() {
        ui.label(theme::note(tr!("No cut between video clips there")));
        return false;
    }
    ui.label(theme::strong(on));
    ui.label(theme::note(tr!("A different transition on each cut. Again: another draw")));
    ui.separator();
    let mut families: Vec<&'static str> = Vec::new();
    for t in &st.rt.registry.transitions {
        let c = t.info().category;
        if !families.contains(&c) {
            families.push(c);
        }
    }
    let mut pool = None;
    let favorites = st.library.favorites.len();
    let starred = ui.add_enabled(favorites > 1, egui::Button::new(icons::with(icons::STAR, tr!("Favorites"))).shortcut_text(favorites.to_string()));
    if starred.on_disabled_hover_text(tr!("Your favorites come here: right-click a transition of the library to add it to them")).clicked() {
        pool = Some(Pool::Favorites);
    }
    for c in families {
        if ui.button(tr(c)).clicked() {
            pool = Some(Pool::Family(c));
        }
    }
    ui.separator();
    if ui.button(tr!("The whole library")).clicked() {
        pool = Some(Pool::All);
    }
    let Some(pool) = pool else { return false };
    draw(st, &points, &pool);
    true
}

/// Puts a different transition of `pool` on each of `points`.
fn draw(st: &mut State, points: &[EditPoint], pool: &Pool) {
    let all = entries(st);
    // Each favorite is a choice of its own; elsewhere, a transition and its presets are one, so that
    // two variants of the same do not follow each other.
    let family = |family: Option<&str>| {
        let mut choices: Vec<Vec<&Entry>> = Vec::new();
        for e in all.iter().filter(|e| family.is_none() || e.category == family) {
            match choices.iter_mut().find(|c| c[0].plugin.plugin == e.plugin.plugin) {
                Some(c) => c.push(e),
                None => choices.push(vec![e]),
            }
        }
        choices
    };
    let from: Vec<Vec<&Entry>> = match pool {
        Pool::Favorites => st.library.favorites.iter().filter_map(|k| all.iter().find(|e| e.key == *k)).map(|e| vec![e]).collect(),
        Pool::Family(c) => family(Some(c)),
        Pool::All => family(None),
    };
    if from.is_empty() {
        return;
    }
    st.library.draws += 1;
    // Automated checks always draw the same.
    let now = if st.library.persist { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64) } else { 0 };
    let seed = now.wrapping_add(st.library.draws);
    let picks: Vec<&Entry> = rveg_engine::transitions::draw(points.len(), from.len(), seed)
        .into_iter()
        .enumerate()
        .map(|(k, i)| from[i][rveg_engine::transitions::draw(1, from[i].len(), seed.wrapping_add(k as u64))[0]])
        .collect();
    let length = st.library.length();
    let keep = st.selection.iter().any(|id| edit::video_event(&st.doc.project, *id).is_some());
    let n = put(st, n_("A different transition on each cut"), points, keep, "", |p, rt, k, point, frame| {
        let plugin = &picks[k].plugin;
        edit::put_transition(p, rt, point, (plugin.plugin != CROSSFADE_ID).then(|| plugin.clone()), length, frame).is_some()
    });
    if n > 1 {
        st.status = trn!("A transition on {n} cut", "A different transition on each of {n} cuts: once more for another draw", n);
    } else if let (1, Some(e)) = (n, picks.first()) {
        st.status = tr!("Transition “{name}” applied  ·  right-click inside it for its curve", name = e.name);
    }
}

/// Automated checks: a different transition on each cut, from the family `family` ("fav": from the
/// favorites, "all": from the whole library).
pub fn draw_key(st: &mut State, family: &str) {
    st.library.load();
    let (points, _) = cuts_to_fill(st);
    let known = st.rt.registry.transitions.iter().map(|t| t.info().category).find(|c| *c == family);
    let pool = match (family, known) {
        ("fav", _) => Pool::Favorites,
        (_, Some(c)) => Pool::Family(c),
        _ => Pool::All,
    };
    draw(st, &points, &pool);
}

/// Automated checks: applies the tile `key` at the cursor.
pub fn apply_key(st: &mut State, key: &str) {
    st.library.load();
    if let Some(e) = entries(st).into_iter().find(|e| e.key == key) {
        apply_at_cursor(st, &Pick { plugin: e.plugin, name: e.name });
    }
}

/// T: the default transition, on both ends of the selected video clips, or else at the cursor.
pub fn add_default(st: &mut State) {
    st.library.load();
    let all = entries(st);
    let Some(e) = all.iter().find(|e| st.library.is_default(&e.key)).or_else(|| all.iter().find(|e| e.key == CROSSFADE_ID)) else { return };
    let pick = Pick { plugin: e.plugin.clone(), name: e.name.clone() };
    if st.selection.iter().any(|id| edit::video_event(&st.doc.project, *id).is_some()) {
        apply_to_selection(st, &pick);
    } else {
        apply_at_cursor(st, &pick);
    }
}

/// On both ends of each selected video clip: its cuts and overlaps, and from or to black where
/// nothing touches it.
fn apply_to_selection(st: &mut State, pick: &Pick) {
    let p = &st.doc.project;
    let clips: Vec<rveg_engine::Id> = st.selection.iter().copied().filter(|id| edit::video_event(p, *id).is_some()).collect();
    if clips.is_empty() {
        st.status = tr!("Select video clips first, or place the cursor on a cut").into();
        return;
    }
    let points = edit::edit_points(p, &clips);
    apply_keeping(st, &points, pick, true);
}

/// Double-click in the library: the transitions picked on the timeline, or at the cursor.
fn apply_at_cursor(st: &mut State, pick: &Pick) {
    let picked = st.picked_transitions();
    if !picked.is_empty() {
        let points: Vec<EditPoint> = picked.iter().map(|o| o.point()).collect();
        return apply(st, &points, pick);
    }
    if let Some(point) = point_at_cursor(st) {
        apply(st, &[point], pick);
    }
}

/// The overlap under the cursor, or the nearest cut (half a second at most), on the selected video
/// track first, then from the top. Says so when there is none.
fn point_at_cursor(st: &mut State) -> Option<EditPoint> {
    let t = st.cursor;
    let p = &st.doc.project;
    let mut tracks: Vec<usize> = (0..p.video_tracks.len()).collect();
    if let Some((edit::Kind::Video, sel)) = st.selected_track {
        tracks.retain(|&i| i != sel);
        tracks.insert(0, sel);
    }
    let overlap = tracks.iter().find_map(|&i| {
        let events = &p.video_tracks[i].events;
        events
            .iter()
            .zip(events.iter().skip(1))
            .find(|(e, n)| n.start < e.end() && t >= n.start && t < e.end().min(n.end()))
            .map(|(e, n)| EditPoint::Overlap { outgoing: e.id, incoming: n.id })
    });
    let target = overlap.or_else(|| tracks.iter().find_map(|&i| edit::video_cut_near(p, i, t, Time::from_seconds(0.5))).map(EditPoint::Cut));
    if target.is_none() {
        st.status = tr!("Place the cursor on a cut or in an overlap of two video clips, then double-click the transition").into();
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{Curve, Envelope, ParamValue};

    #[test]
    fn searches_ignore_case_and_accents() {
        assert_eq!(folded("Écran rétro"), "ecran retro");
        assert_eq!(folded("Łódź, İstanbul, Señal"), "lodz, istanbul, senal");
        assert_eq!(folded("Ретро-экран"), "ретро-экран");
        assert!(folded("Peinture à l'huile").contains(&folded("A L'HUILE")));
    }

    fn float(values: &ParamValues, id: &str) -> Envelope<f32> {
        match values.get(id) {
            Some(ParamValue::Float(env)) => env.clone(),
            other => panic!("{id}: {other:?}"),
        }
    }

    #[test]
    fn the_center_handle_sets_a_constant_or_the_key_at_the_cursor() {
        let s = Time::from_seconds;
        let tolerance = s(0.02);
        // Not animated (or not set yet): the whole setting.
        let mut values = ParamValues::new();
        set_at(&mut values, "center_x", s(0.4), tolerance, 12.0);
        assert!(float(&values, "center_x").is_constant());
        set_at(&mut values, "center_x", s(0.7), tolerance, -8.0);
        assert_eq!(float(&values, "center_x").value_at(s(0.0)), -8.0);
        // Animated: the key under the cursor moves…
        values.insert("center_y".into(), Envelope::ramp(s(0.0), 0.0, s(1.0), 30.0, Curve::Smooth).into());
        set_at(&mut values, "center_y", s(1.01), tolerance, 20.0);
        let env = float(&values, "center_y");
        assert_eq!(env.keys().len(), 2);
        assert_eq!(env.value_at(s(1.0)), 20.0);
        // …elsewhere, a key is added there, with the curve of the key before it.
        set_at(&mut values, "center_y", s(0.5), tolerance, -10.0);
        let env = float(&values, "center_y");
        assert_eq!(env.keys().len(), 3);
        assert_eq!(env.value_at(s(0.5)), -10.0);
        assert_eq!(env.keys()[1].curve, Curve::Smooth);
    }
}
