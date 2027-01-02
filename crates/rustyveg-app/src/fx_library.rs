//! Video FX library: a grid of thumbnails, with search, favorites and presets.
//!
//! Each tile is an effect, a built-in preset (one or more effects with ready-made settings, see
//! `rveg_video::fx::FX_PRESETS`) or one of the user's presets (saved from the Effects panel).
//! Hovering a tile shows its effects in the preview itself, on the picture at the cursor, and in
//! the tile a before / after split that follows the mouse. Dragging a tile onto a clip, a track
//! header or outside the tracks applies it there; double-clicking applies it to [`target`]: the
//! selected clips, the selected track, or else the clip at the cursor. Favorites and the user's
//! presets are kept in `%APPDATA%\Rustyveg\effects.json` ([`Shelf`]).
//!
//! The thumbnails are computed in the background by the processor, from the test landscape or,
//! with "Preview on: the clip", from the clip an effect would go on, at the cursor: every effect
//! is seen on the user's own footage. The clip is followed once the cursor has rested a moment.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::{FrameRate, ParamValue, ParamValues, Params, PluginRef, Time, tr, trn};
use rveg_core::window::Motion as Carried;
use rveg_engine::attached::{Scene, Space};
use rveg_engine::attaching::Thing;
use rveg_engine::edit::{self, Kind};
use rveg_engine::{Id, MediaSource, Project, Quality, Runtime, VideoEvent};
use rveg_video::animate::{Motion, is_animation};
use rveg_video::flare;
use rveg_video::fx::{FX_PRESETS, FxContext, STYLES, VideoFx};
use rveg_video::{Frame, Rgba};

use crate::{icons, theme};
use crate::app::{FxTarget, Payload, State};
use crate::dock::Tab;
use crate::shelf::Shelf;

/// Size of a thumbnail.
const THUMB: (u32, u32) = (160, 90);
/// How long a tile is hovered before the preview shows its effects (seconds): passing over the
/// library does not make the preview flicker.
const AUDITION_DELAY: f64 = 0.15;
/// How long the cursor rests on another picture before the thumbnails follow it (seconds).
const SETTLE: f64 = 0.35;

/// Effects picked in the library (one, or a preset's): what is dragged onto the timeline.
#[derive(Clone, Debug)]
pub struct Pick {
    pub chain: Vec<PluginRef>,
    pub name: String,
}

/// One tile of the grid.
struct Entry {
    /// Effect id, built-in preset id, or `user:` followed by the name of a user preset.
    key: String,
    name: String,
    /// Untranslated category (`None`: a user preset).
    category: Option<&'static str>,
    /// Names of the effects it is made of (presets), to be found by them.
    bases: Vec<&'static str>,
    chain: Vec<PluginRef>,
    /// Shown only by the search: a flare of the Open Flare panel.
    aside: bool,
}

struct Job {
    key: String,
    chain: Vec<(Arc<dyn VideoFx>, ParamValues, Vec<rveg_core::window::Window>)>,
    /// The picture it is made from (see [`Picture`]).
    generation: u64,
    ctx: egui::Context,
}

/// The picture the thumbnails show the effects on.
enum Picture {
    /// The built-in landscape, as if the project's frame (`scale`: thumbnail pixels per project
    /// pixel).
    Sample { scale: f32, rate: FrameRate },
    /// A clip alone at an instant of the project.
    Clip { project: Box<Project>, rt: Arc<Runtime>, event: Box<VideoEvent>, at: Time },
}

/// What the thumbnail thread is asked: a new picture (numbered), or a thumbnail.
enum Msg {
    Picture(u64, Picture),
    Job(Job),
}

/// A computed thumbnail: its key (`SOURCE`: the picture itself), the picture it was made from,
/// its pixels.
type Made = (String, u64, egui::ColorImage);

/// Key of the picture itself among the thumbnails (the "before" of the tiles).
const SOURCE: &str = "";

/// Where the effects of a tile go.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Clips(Vec<Id>),
    /// A video track, by its id.
    Track(Id),
    Output,
}

pub struct FxLibrary {
    /// The favorites and the user's presets.
    pub shelf: Shelf,
    search: String,
    /// Each thumbnail, with the picture it was made from: shown until its replacement arrives.
    textures: HashMap<String, (egui::TextureHandle, u64)>,
    /// Thumbnails requested and not arrived yet, with what they were made from.
    pending: HashMap<String, (Vec<PluginRef>, u64)>,
    /// Thumbnails made from settings that have changed since (user presets saved again).
    stale: HashSet<String>,
    worker: Option<(Sender<Msg>, Receiver<Made>)>,
    /// "Preview on: the clip" (otherwise the sample picture).
    on_clip: bool,
    /// Number of the picture the thumbnails are made from now, and which one (a fingerprint).
    generation: u64,
    shown: u64,
    /// The picture wanted, since when (it is taken once the cursor has rested).
    wanted: (u64, f64),
    /// Name of the clip shown.
    clip_name: Option<String>,
    /// Tile under the mouse, and since when.
    hover: Option<(String, f64)>,
    /// The effects the preview shows, and the frame of the interface that asked for them (an
    /// audition that is not asked again stops).
    audition: Option<(Pick, u64)>,
}

impl Default for FxLibrary {
    fn default() -> Self {
        FxLibrary {
            shelf: Shelf::new("effects.json"),
            search: String::new(),
            textures: HashMap::new(),
            pending: HashMap::new(),
            stale: HashSet::new(),
            worker: None,
            on_clip: true,
            generation: 0,
            shown: u64::MAX,
            wanted: (0, 0.0),
            clip_name: None,
            hover: None,
            audition: None,
        }
    }
}

impl FxLibrary {
    fn load(&mut self) {
        if self.shelf.load() {
            self.on_clip = self.shelf.setting("preview") != Some("sample");
        }
    }

    /// Automated checks: searches for `text`.
    pub fn search_for(&mut self, text: &str) {
        self.search = text.to_owned();
    }

    /// Automated checks: the thumbnails show the sample picture.
    pub fn preview_on_sample(&mut self) {
        self.load();
        self.on_clip = false;
    }

    /// Saves `chain` as a user preset named `name` (replacing one of the same name).
    pub fn add_preset(&mut self, name: &str, chain: &[PluginRef]) {
        let key = self.shelf.add_preset(name, chain);
        self.textures.remove(&key);
        if self.pending.contains_key(&key) {
            self.stale.insert(key);
        }
    }

    fn remove_preset(&mut self, name: &str) {
        let key = self.shelf.remove_preset(name);
        self.textures.remove(&key);
    }

    /// Takes the thumbnails computed since the last frame (those made from another picture than
    /// the current one are dropped).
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
            let texture = ctx.load_texture(format!("effect {key}"), image, egui::TextureOptions::LINEAR);
            self.textures.insert(key, (texture, generation));
        }
    }

    /// The thumbnail thread, started the first time.
    fn worker(&mut self, st_rt: &Runtime) -> Option<&Sender<Msg>> {
        if self.worker.is_none() {
            let sample = st_rt.registry.video_generator("rveg.gen.landscape").cloned();
            let (jobs, rx_jobs) = channel::<Msg>();
            let (tx, done) = channel::<Made>();
            std::thread::Builder::new()
                .name("effect thumbnails".into())
                .spawn(move || {
                    // The picture, the size of its frame in the thumbnail, and the render context.
                    let (mut generation, mut source, mut fx_ctx) = (0, Frame::filled(THUMB.0, THUMB.1, Rgba::BLACK), FxContext::at(Time::ZERO));
                    while let Ok(msg) = rx_jobs.recv() {
                        let job = match msg {
                            Msg::Picture(number, shown) => {
                                generation = number;
                                (source, fx_ctx) = match shown {
                                    Picture::Sample { scale, rate } => {
                                        let frame = match &sample {
                                            Some(g) => {
                                                let values = rveg_core::params::defaults(g.info().params);
                                                g.create(&Params::new(g.info().params, &values), THUMB.0 * 2, THUMB.1 * 2, rate).frame(0).downscale(THUMB.0, THUMB.1)
                                            }
                                            None => Frame::filled(THUMB.0, THUMB.1, Rgba::rgb(0.3, 0.45, 0.7)),
                                        };
                                        (frame, FxContext { time: Time::from_seconds(1.0), scale, frame_rate: rate, length: None })
                                    }
                                    Picture::Clip { project, rt, event, at } => clip_picture(&project, &rt, &event, at),
                                };
                                let image = picture(&source);
                                if tx.send((SOURCE.to_owned(), generation, image)).is_err() {
                                    return;
                                }
                                continue;
                            }
                            // Asked for an older picture: the panel asks again.
                            Msg::Job(job) if job.generation != generation => continue,
                            Msg::Job(job) => job,
                        };
                        // A repair: the picture damaged as what it repairs would be, the damage on
                        // the left, the repair on the right.
                        if job.chain.iter().any(|(f, v, _)| repairs(f.as_ref(), v, fx_ctx)) {
                            if tx.send((job.key, generation, picture(&repair_picture(&source, &job.chain, fx_ctx)))).is_err() {
                                return;
                            }
                            job.ctx.request_repaint();
                            continue;
                        }
                        // An animation: the picture as a card at a few moments of its motion.
                        if let Some(m) = job.chain.iter().find_map(|(f, v, _)| f.motion(&Params::new(f.info().params, v))) {
                            if tx.send((job.key, generation, picture(&motion_picture(&source, &job.chain, m, fx_ctx)))).is_err() {
                                return;
                            }
                            job.ctx.request_repaint();
                            continue;
                        }
                        // A title: written on a clip of its own, over the picture.
                        let titled = is_title(&job.chain);
                        // An animated title: at a moment of a short clip where it shows how it
                        // moves (half typed, its letters on their way).
                        let shows = job.chain.first().filter(|_| titled).and_then(|(f, v, _)| rveg_video::title::showcase(&Params::new(f.info().params, v)));
                        let fx_ctx = match shows {
                            Some(t) => FxContext { time: Time::from_seconds(t), length: Some(Time::from_seconds(4.0)), ..fx_ctx },
                            None => fx_ctx,
                        };
                        let mut frame = if titled { Frame::filled(source.width(), source.height(), Rgba::TRANSPARENT) } else { source.clone() };
                        // An effect that cleans (noise reduction): grain first, for it to take away.
                        if job.chain.iter().any(|(f, ..)| f.cleans()) {
                            frame = grainy(&frame);
                        }
                        let whole = !titled && source.pixels().iter().all(|p| p.a > 0.999);
                        // An effect that reads the picture beneath (light wrap): a bright scene
                        // under the picture, shown with it.
                        // An effect of time: the picture as a card crossing a night scene, its
                        // trail or its steps behind it.
                        let timed = |f: &Arc<dyn VideoFx>, v: &ParamValues| f.temporal(&Params::new(f.info().params, v), &fx_ctx).is_some();
                        let below = match (job.chain.iter().any(|(f, ..)| f.backdrop()), job.chain.iter().any(|(f, v, _)| timed(f, v))) {
                            (true, _) => Some(backdrop(source.size())),
                            (false, true) => Some(night(source.size())),
                            _ => None,
                        };
                        for (k, (fx, values, mask)) in job.chain.iter().enumerate() {
                            // A drop shadow or a stroke around a whole frame would not show: the
                            // thumbnail lays the picture smaller first, as a picture in picture.
                            let first = job.chain[..k].iter().all(|(f, v, _)| !f.framed() && !timed(f, v));
                            if whole && ((fx.framed() && !fx.overlay()) || timed(fx, values)) && first {
                                frame = card(&frame);
                            }
                            let p = Params::new(fx.info().params, values);
                            if fx.temporal(&p, &fx_ctx).is_some() {
                                frame = time_picture(&frame, |t| fx.temporal(&p, &FxContext { time: t, ..fx_ctx }), fx_ctx.time);
                                continue;
                            }
                            let mix = rveg_video::fx::mix_at(values, fx_ctx.time);
                            let mask = rveg_core::window::MaskOp::new(mask, fx_ctx.time);
                            // Strokes, big pixels, grain and its cleaning seen larger: at the scale of the
                            // thumbnail, a brush or the radius of a noise reduction would be less than a
                            // pixel.
                            let ctx = match fx.thumbnail_scale() {
                                Some(scale) => FxContext { scale, ..fx_ctx },
                                None => fx_ctx,
                            };
                            rveg_video::fx::apply_masked_over(fx.as_ref(), &mut frame, below.as_ref(), &Params::new(fx.info().params, values), &ctx, mix, mask.as_ref());
                        }
                        if let Some(b) = below.as_ref().or(titled.then_some(&source)) {
                            let (w, h) = frame.size();
                            frame = Frame::from_fn(w, h, |x, y| frame.get(x, y).over(b.get(x, y)));
                        }
                        if tx.send((job.key, generation, picture(&frame))).is_err() {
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
    /// current picture.
    fn request(&mut self, st_rt: &Runtime, entry: &Entry, ctx: &egui::Context) {
        let current = self.generation;
        if self.textures.get(&entry.key).is_some_and(|t| t.1 == current) || self.pending.get(&entry.key).is_some_and(|p| p.0 == entry.chain && p.1 == current) {
            return;
        }
        let chain = entry.chain.iter().filter_map(|r| Some((st_rt.registry.video_fx(&r.plugin)?.clone(), r.params.clone(), r.mask.clone()))).collect();
        let job = Job { key: entry.key.clone(), chain, generation: current, ctx: ctx.clone() };
        if self.worker(st_rt).is_some_and(|w| w.send(Msg::Job(job)).is_ok()) {
            self.pending.insert(entry.key.clone(), (entry.chain.clone(), current));
        }
    }

    /// Follows the clip at the cursor (or goes back to the sample): once the picture wanted has
    /// stayed the same for [`SETTLE`], every thumbnail is made again from it.
    fn follow(&mut self, st_rt: &Arc<Runtime>, project: &Project, clip: Option<(VideoEvent, Time)>, now: f64) {
        let s = &project.settings;
        let wanted = match (&clip, self.on_clip) {
            (Some((e, at)), true) => fingerprint(project, st_rt, e, *at),
            _ => {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (s.width, s.height, s.frame_rate.num, s.frame_rate.den).hash(&mut h);
                h.finish() & !1
            }
        };
        if wanted != self.wanted.0 {
            self.wanted = (wanted, now);
        }
        if wanted == self.shown {
            return;
        }
        // A new picture once the cursor rests (the first one at once).
        if self.shown != u64::MAX && now - self.wanted.1 < SETTLE {
            return;
        }
        let picture = match clip.filter(|_| self.on_clip) {
            Some((e, at)) => {
                self.clip_name = project.media.iter().find(|m| m.id == e.media).map(|m| m.name.clone());
                Picture::Clip { project: Box::new(project.clone()), rt: st_rt.clone(), event: Box::new(e), at }
            }
            None => {
                self.clip_name = None;
                Picture::Sample { scale: THUMB.0 as f32 / s.width.max(1) as f32, rate: s.frame_rate }
            }
        };
        let number = self.generation + 1;
        if self.worker(st_rt).is_some_and(|w| w.send(Msg::Picture(number, picture)).is_ok()) {
            self.generation = number;
            self.shown = wanted;
            self.pending.clear();
            self.stale.clear();
        }
    }
}

/// Changes when the picture would: another clip or instant, or an edit of the clip (always odd,
/// the sample's fingerprints are even).
fn fingerprint(project: &Project, rt: &Runtime, e: &VideoEvent, at: Time) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(e).unwrap_or_default().hash(&mut h);
    project.media.iter().find(|m| m.id == e.media).map(|m| format!("{:?}", m.source)).hash(&mut h);
    // Two projects may name two files the same way, each from its folder.
    (at.0, project.settings.width, project.settings.height, &rt.base_dir).hash(&mut h);
    h.finish() | 1
}

/// A clip alone at an instant, the size of its frame in the thumbnail, and the context of the
/// effects added after its own.
fn clip_picture(project: &Project, rt: &Runtime, e: &VideoEvent, at: Time) -> (Frame, FxContext) {
    let s = &project.settings;
    let fit = (THUMB.0 as f32 / s.width.max(1) as f32).min(THUMB.1 as f32 / s.height.max(1) as f32);
    let frame = rveg_engine::render_event(project, rt, e, at, Quality::preview((2.0 * fit).min(1.0)));
    let (fw, fh) = (((s.width as f32 * fit).round() as u32).clamp(1, THUMB.0), ((s.height as f32 * fit).round() as u32).clamp(1, THUMB.1));
    let ctx = FxContext { time: (at - e.start).max(Time::ZERO), scale: fw as f32 / s.width.max(1) as f32, frame_rate: s.frame_rate, length: Some(e.length) };
    (frame.downscale(fw, fh), ctx)
}

/// A bright scene for the thumbnails of the effects that read the picture beneath (light wrap):
/// a sunset sky, a sun at the top left.
fn backdrop((w, h): (u32, u32)) -> Frame {
    Frame::from_fn(w, h, |x, y| {
        let v = y as f32 / h.max(1) as f32;
        let (dx, dy) = (x as f32 / w.max(1) as f32 - 0.2, v - 0.15);
        let sun = (1.0 - (dx * dx + dy * dy).sqrt() * 2.2).clamp(0.0, 1.0);
        Rgba::rgb((1.0 - 0.1 * v + sun).min(1.0), (0.78 - 0.4 * v + sun * 0.5).min(1.0), (0.45 - 0.3 * v + sun * 0.3).min(1.0))
    })
}

/// A night scene for the thumbnails of the effects of time: dark blue, lighter at the horizon.
fn night((w, h): (u32, u32)) -> Frame {
    Frame::from_fn(w, h, |_, y| {
        let v = y as f32 / h.max(1) as f32;
        Rgba::rgb(0.04 + 0.08 * v, 0.05 + 0.08 * v, 0.1 + 0.12 * v)
    })
}

/// The picture `source` as a card animated by `chain` (its motion `m`, on a clip a few seconds
/// long), on a night scene. An entrance or an exit: the card halfway through it, fainter copies of
/// it a moment before, and the outline of its place. A loop: the card in its place, faint copies
/// of it along its cycle.
fn motion_picture(source: &Frame, chain: &[(Arc<dyn VideoFx>, ParamValues, Vec<rveg_core::window::Window>)], m: rveg_video::animate::Motion, ctx: FxContext) -> Frame {
    use rveg_video::animate::Motion;
    const LENGTH: f64 = 4.0;
    let (w, h) = source.size();
    // A title moves alone over the picture; anything else as a card over a night scene.
    let titled = is_title(chain);
    let pic = if titled { Frame::filled(w, h, Rgba::TRANSPARENT) } else { card(source) };
    let at = |t: f64| {
        let mut f = pic.clone();
        let ctx = FxContext { time: Time::from_seconds(t), length: Some(Time::from_seconds(LENGTH)), ..ctx };
        for (fx, values, _) in chain {
            fx.apply(&mut f, &Params::new(fx.info().params, values), &ctx);
        }
        f
    };
    let mut out = if titled { source.clone() } else { night(source.size()) };
    let mut lay = |f: &Frame, k: f32| out = Frame::from_fn(w, h, |x, y| (f.get(x, y) * k).over(out.get(x, y)));
    match m {
        Motion::In(_) | Motion::Out(_) => {
            // Where the card belongs: a thin light outline (the card is 70 % of the frame).
            let (x0, x1) = ((w as f32 * 0.15).round() as u32, (w as f32 * 0.85).round() as u32 - 1);
            let (y0, y1) = ((h as f32 * 0.15).round() as u32, (h as f32 * 0.85).round() as u32 - 1);
            let outline = Frame::from_fn(w, h, |x, y| {
                let on = ((x == x0 || x == x1) && (y0..=y1).contains(&y)) || ((y == y0 || y == y1) && (x0..=x1).contains(&x));
                if on && (x + y) % 6 < 4 { Rgba::rgb(0.85, 0.9, 1.0) * 0.6 } else { Rgba::TRANSPARENT }
            });
            lay(&outline, 1.0);
            // The card halfway in place, whatever its curve, and where it was a moment before.
            let (d, id) = match m {
                Motion::In(d) => (d, "rveg.anim_in"),
                Motion::Out(d) => (d, "rveg.anim_out"),
                Motion::Loop(_) => (0.0, ""),
            };
            let easing = chain.iter().find(|(fx, ..)| fx.info().id == id).map_or(0, |(fx, values, _)| Params::new(fx.info().params, values).choice("easing"));
            let half = (1..=100).map(|i| i as f64 / 100.0).find(|&k| rveg_video::animate::ease(easing, k) >= 0.5).unwrap_or(0.5);
            let when = |k: f64| if matches!(m, Motion::In(_)) { k * d } else { LENGTH - k * d };
            for (k, weight) in [(0.35, 0.22), (0.65, 0.38)] {
                lay(&at(when(half * k)), weight);
            }
            lay(&at(when(half)), 1.0);
        }
        Motion::Loop(c) => {
            lay(&at(0.0), 1.0);
            for i in 1..8 {
                lay(&at(c * i as f64 / 8.0), 0.18);
            }
        }
    }
    out
}

/// Whether the effect `fx` repairs footage ([`rveg_video::repair`]): a patch, or an effect of time
/// that reads the frames around.
fn repairs(fx: &dyn VideoFx, values: &ParamValues, ctx: FxContext) -> bool {
    fx.info().id == "rveg.patch" || matches!(fx.temporal(&Params::new(fx.info().params, values), &ctx), Some(rveg_video::time::Temporal::Repair { .. }))
}

/// A repair on the picture `source`: frames around now made from it, damaged as what the chain
/// repairs would damage them (a flash in a time-lapse, dust in one frame, grain that changes, a
/// logo where a patch's mask is); now damaged on the left, repaired on the right.
fn repair_picture(source: &Frame, chain: &[(Arc<dyn VideoFx>, ParamValues, Vec<rveg_core::window::Window>)], ctx: FxContext) -> Frame {
    use rveg_video::stylize::{hash3, unit};
    use rveg_video::time::Temporal;
    let (w, h) = source.size();
    let has = |id: &str| chain.iter().any(|(f, ..)| f.info().id == id);
    let covered = |m: &rveg_core::window::MaskOp, x: u32, y: u32| {
        let (hf, pixel) = (h as f32, 1.0 / h as f32);
        m.weight((x as f32 + 0.5 - w as f32 * 0.5) * pixel, (y as f32 + 0.5 - hf * 0.5) * pixel, pixel) > 0.97
    };
    let logo = chain.iter().find(|(f, ..)| f.info().id == "rveg.patch").and_then(|(_, _, m)| rveg_core::window::MaskOp::new(m, ctx.time));
    // Frames −3 to 3; now is the fourth, much darker than the others.
    let flicker = [0.97, 1.03, 0.98, 0.55, 1.02, 0.97, 1.0];
    let frames: Vec<Frame> = (0..7u32)
        .map(|k| {
            Frame::from_fn(w, h, |x, y| {
                let mut p = source.get(x, y);
                if has("rveg.temporal_nr") {
                    let n = |c: u32| (unit(hash3(x, y, k * 8 + c)) - 0.5) * 0.16 * p.a;
                    p = Rgba { r: p.r + n(1), g: p.g + n(2), b: p.b + n(3), a: p.a };
                }
                if has("rveg.deflicker") {
                    p = Rgba { r: p.r * flicker[k as usize], g: p.g * flicker[k as usize], b: p.b * flicker[k as usize], a: p.a };
                }
                // Specks of dust in now only, and a hot pixel in every frame.
                if has("rveg.dust") && ((k == 3 && unit(hash3(x / 2, y / 2, 0xd057)) > 0.985) || (x, y) == (w * 2 / 3, h / 3)) {
                    p = if (x + y) % 3 == 0 || (x, y) == (w * 2 / 3, h / 3) { Rgba::WHITE } else { Rgba::rgb(0.03, 0.03, 0.03) };
                }
                // A striped logo inside the patch's mask (within its soft edge).
                if let Some(m) = &logo {
                    if covered(m, x, y) {
                        p = if (x + y) / 3 % 2 == 0 { Rgba::WHITE } else { Rgba::rgb(1.0, 0.45, 0.1) };
                    }
                }
                p
            })
        })
        .collect();
    let damaged = frames[3].clone();
    let mut now = damaged.clone();
    // Split in the middle, or through the logo.
    let logo_x: Vec<u32> = logo.as_ref().map(|m| (0..w * h).filter(|i| covered(m, i % w, i / w)).map(|i| i % w).collect()).unwrap_or_default();
    let middle = if logo_x.is_empty() { w / 2 } else { (logo_x.iter().map(|x| *x as u64).sum::<u64>() / logo_x.len() as u64) as u32 };
    for (fx, values, mask) in chain {
        let p = Params::new(fx.info().params, values);
        match fx.temporal(&p, &ctx) {
            Some(Temporal::Repair { frames: around, repair }) => {
                let others: Vec<Frame> = around.iter().map(|o| frames[(o + 3).clamp(0, 6) as usize].clone()).collect();
                now = rveg_video::repair::repair(&now, &others, &repair);
            }
            Some(_) => {}
            None => {
                let ctx = match fx.thumbnail_scale() {
                    Some(scale) => FxContext { scale, ..ctx },
                    None => ctx,
                };
                rveg_video::fx::apply_masked(fx.as_ref(), &mut now, &p, &ctx, rveg_video::fx::mix_at(values, ctx.time), rveg_core::window::MaskOp::new(mask, ctx.time).as_ref());
            }
        }
    }
    Frame::from_fn(w, h, |x, y| match x.cmp(&middle) {
        std::cmp::Ordering::Less => damaged.get(x, y),
        std::cmp::Ordering::Equal => Rgba::rgb(0.9, 0.9, 0.9),
        std::cmp::Ordering::Greater => now.get(x, y),
    })
}

/// The picture `f` as a small card moving right (most of the frame's width per second), seen
/// through an effect of time at local time `now`: its echoes, or the steps of a choppy frame
/// rate.
fn time_picture(f: &Frame, temporal: impl Fn(Time) -> Option<rveg_video::time::Temporal>, now: Time) -> Frame {
    use rveg_video::time::{EchoMode, Temporal, echo};
    let (w, h) = f.size();
    let (wf, hf) = (w as f32, h as f32);
    let speed = 0.8 * wf;
    // 60 % of the picture received, a little right of the center: its trail goes left.
    let at = |dt: f64| {
        let cx = wf * 0.62 + dt as f32 * speed;
        Frame::from_fn(w, h, |x, y| f.sample(wf / 2.0 + (x as f32 + 0.5 - cx) / 0.6, hf / 2.0 + (y as f32 + 0.5 - hf / 2.0) / 0.6))
    };
    match temporal(now) {
        Some(Temporal::Echo { taps, mode }) => echo(std::iter::once((at(0.0), 1.0)).chain(taps.into_iter().map(|(o, k)| (at(o), k))).collect(), mode),
        // Each screen a moment after the one before: the card further along.
        Some(Temporal::Screens { offsets, wall }) => {
            let mut acc = wall.paint(None, &at(0.0), Some(0));
            for (k, o) in offsets.iter().enumerate() {
                acc = wall.paint(Some(&acc), &at(*o), Some(k + 1));
            }
            acc
        }
        // The instants held before now: the last one, and two steps before it as fading ghosts.
        Some(Temporal::Hold { .. }) => {
            let mut held: Vec<f64> = Vec::new();
            for k in 0..200 {
                if let Some(Temporal::Hold { at }) = temporal(now - Time::from_seconds(k as f64 * 0.01)) {
                    if held.last().is_none_or(|l| (l - at).abs() > 1e-6) {
                        held.push(at);
                    }
                }
                if held.len() == 3 {
                    break;
                }
            }
            let weights = [1.0, 0.45, 0.2];
            echo(held.iter().zip(weights).map(|(a, k)| (at(a - now.seconds()), k)).collect(), EchoMode::Behind)
        }
        // The card further and further along while the shutter is open, averaged as light.
        Some(Temporal::Expose { open }) => {
            use rveg_video::optics::{to_display, to_linear};
            const POSITIONS: u32 = 48;
            let mut sum = Frame::filled(w, h, Rgba::TRANSPARENT);
            for k in 0..POSITIONS {
                let mut f = at(0.12 * f64::from(open) * ((f64::from(k) + 0.5) / f64::from(POSITIONS) - 0.5));
                to_linear(&mut f);
                sum.pixels_mut().iter_mut().zip(f.pixels()).for_each(|(s, p)| *s = *s + p.scale(1.0 / POSITIONS as f32));
            }
            to_display(&mut sum);
            sum
        }
        Some(Temporal::Repair { .. }) | None => f.clone(),
    }
}

/// The picture with a grain of light and color, the same at every call (thumbnails of the effects
/// that clean).
fn grainy(f: &Frame) -> Frame {
    use rveg_video::stylize::{hash3, unit};
    let (w, h) = f.size();
    Frame::from_fn(w, h, |x, y| {
        let p = f.get(x, y);
        if p.a <= 1e-6 {
            return p;
        }
        let light = (unit(hash3(x, y, 0x6a17)) - 0.5) * 0.1;
        let c = p.straight();
        let n = |k: u32| light + (unit(hash3(x, y, k)) - 0.5) * 0.06;
        Rgba::from_straight([c[0] + n(1), c[1] + n(2), c[2] + n(3)], p.a)
    })
}

/// Whether a chain starts with a title: what it shows is a title clip of its own.
fn is_title(chain: &[(Arc<dyn VideoFx>, ParamValues, Vec<rveg_core::window::Window>)]) -> bool {
    chain.first().is_some_and(|(f, ..)| f.info().id == "rveg.title")
}

/// The picture at 70 % of its size in the middle of its frame, transparent around it.
fn card(f: &Frame) -> Frame {
    let (w, h) = f.size();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    Frame::from_fn(w, h, |x, y| f.sample(cx + (x as f32 + 0.5 - cx) / 0.7, cy + (y as f32 + 0.5 - cy) / 0.7))
}

/// Pixels of a thumbnail, centered in [`THUMB`] (bars if the project is not 16:9); what is
/// transparent shows a checkerboard (chroma key).
fn picture(f: &Frame) -> egui::ColorImage {
    let (w, h) = f.size();
    let (x0, y0) = ((THUMB.0.saturating_sub(w)) / 2, (THUMB.1.saturating_sub(h)) / 2);
    let out = Frame::from_fn(THUMB.0, THUMB.1, |x, y| {
        if x < x0 || y < y0 || x >= x0 + w || y >= y0 + h {
            return Rgba::BLACK;
        }
        let g = if ((x - x0) / 8 + (y - y0) / 8) % 2 == 0 { 0.34 } else { 0.22 };
        f.get(x - x0, y - y0).over(Rgba::rgb(g, g, g))
    });
    egui::ColorImage::from_rgb([THUMB.0 as usize, THUMB.1 as usize], &out.to_rgb8(Rgba::BLACK))
}

/// The video clip at the cursor: on the selected video track first, then from the top, a title
/// only if there is nothing under it (an effect is rarely meant for the text over a shot).
fn clip_at_cursor(st: &State) -> Option<&VideoEvent> {
    let p = &st.doc.project;
    let mut tracks: Vec<usize> = (0..p.video_tracks.len()).collect();
    if let Some((Kind::Video, sel)) = st.selected_track {
        tracks.retain(|&i| i != sel);
        tracks.insert(0, sel);
    }
    let at: Vec<&VideoEvent> = tracks.into_iter().filter_map(|i| p.video_tracks[i].events.iter().find(|e| st.cursor >= e.start && st.cursor < e.end())).collect();
    let title = |e: &&VideoEvent| {
        e.fx.iter().any(|f| f.plugin == "rveg.title")
            || p.media_item(e.media).is_some_and(|m| matches!(&m.source, MediaSource::VideoGenerator { generator, .. } if generator.plugin == "rveg.gen.text"))
    };
    at.iter().find(|e| !title(e)).or(at.first()).copied()
}

/// Where a double-click puts the effects: the selected video clips, or else the selected video
/// track, or else the clip at the cursor, or else the video output.
pub fn target(st: &State) -> Target {
    let p = &st.doc.project;
    let clips: Vec<Id> = st.selection.iter().copied().filter(|id| edit::video_event(p, *id).is_some()).collect();
    if !clips.is_empty() {
        return Target::Clips(clips);
    }
    if let Some((Kind::Video, i)) = st.selected_track {
        if let Some(t) = p.video_tracks.get(i) {
            return Target::Track(t.id);
        }
    }
    match clip_at_cursor(st) {
        Some(e) => Target::Clips(vec![e.id]),
        None => Target::Output,
    }
}

/// The clip the thumbnails show, and the instant: the first clip of the target at the cursor
/// (kept inside it), or else the clip at the cursor.
fn shown_clip(st: &State, target: &Target) -> Option<(VideoEvent, Time)> {
    let p = &st.doc.project;
    let frame = p.settings.frame_rate.frame_duration();
    let e = match target {
        Target::Clips(ids) => ids.first().and_then(|id| edit::video_event(p, *id)),
        _ => clip_at_cursor(st),
    }?;
    let at = st.cursor.max(e.start).min((e.end() - frame).max(e.start));
    Some((e.clone(), at))
}

/// Adds `chain` at the end of the effects of `target`. Animations go on clips: on a track, on each
/// of its clips; and an animation replaces the one of its kind a clip already has (an entrance
/// another entrance), as in CapCut.
pub fn add_to(p: &mut Project, target: &Target, chain: &[PluginRef]) {
    let put = |fx: &mut Vec<PluginRef>| {
        for r in chain {
            match fx.iter_mut().find(|f| is_animation(&r.plugin) && f.plugin == r.plugin) {
                Some(f) => *f = r.clone(),
                None => fx.push(r.clone()),
            }
        }
    };
    match target {
        Target::Clips(ids) => {
            for id in ids {
                if let Some(e) = edit::video_event_mut(p, *id) {
                    put(&mut e.fx);
                }
            }
        }
        Target::Track(id) if animates(chain) => {
            if let Some(t) = p.video_tracks.iter_mut().find(|t| t.id == *id) {
                t.events.iter_mut().for_each(|e| put(&mut e.fx));
            }
        }
        Target::Track(id) => {
            if let Some(t) = p.video_tracks.iter_mut().find(|t| t.id == *id) {
                t.fx.extend(chain.iter().cloned());
            }
        }
        Target::Output => put(&mut p.video_output_fx),
    }
}

/// Whether `chain` holds an animation (which goes on clips).
fn animates(chain: &[PluginRef]) -> bool {
    chain.iter().any(|r| is_animation(&r.plugin))
}

/// The chain a library target names in the Effects panel (a single clip, a track, the output).
pub(crate) fn panel_target(target: &Target) -> Option<FxTarget> {
    match target {
        Target::Clips(ids) if ids.len() == 1 => Some(FxTarget::Event(ids[0])),
        Target::Clips(_) => None,
        Target::Track(id) => Some(FxTarget::VideoTrack(*id)),
        Target::Output => Some(FxTarget::VideoOutput),
    }
}

/// The eyedropper an effect wants as soon as it is added (at `from` or after), and what to tell:
/// the key color of a chroma key; the color to keep or to change, while it is still the default
/// one (a preset chose its own). `name`: what was added.
pub fn key_pick(target: FxTarget, chain: &[PluginRef], from: usize, name: &str) -> Option<(crate::color_ui::Pick, String)> {
    use rveg_video::creative::{ChangeColor, KeepColor};
    chain.iter().enumerate().skip(from).find_map(|(index, r)| {
        let (param, text) = match r.plugin.as_str() {
            "rveg.chroma_key" => ("key", tr!("“{name}” added: click the background in the preview to remove it", name = name)),
            "rveg.keep_color" | "rveg.change_color" => {
                let (info, param) = if r.plugin == "rveg.keep_color" { (&KeepColor::INFO, "color") } else { (&ChangeColor::INFO, "from") };
                let default = info.params.iter().find(|s| s.id == param)?.default_value();
                if r.params.get(param).is_some_and(|v| *v != default) {
                    return None;
                }
                let text = if param == "color" {
                    tr!("“{name}” added: click the color to keep in the preview", name = name)
                } else {
                    tr!("“{name}” added: click the color to change in the preview", name = name)
                };
                (param, text)
            }
            _ => return None,
        };
        Some((crate::color_ui::Pick::FxColor { target, index, param }, text))
    })
}

/// Applies `pick` to `target` as one undo step, and shows the chain it went into.
pub fn apply(st: &mut State, target: &Target, pick: &Pick) {
    if pick.chain.is_empty() {
        return;
    }
    let before = panel_target(target).and_then(|t| chain_of(st, t)).map_or(0, |(c, _)| c.len());
    let label = match target {
        Target::Clips(_) => n_("Add effect"),
        Target::Track(_) => n_("Add track effect"),
        Target::Output => n_("Add output effect"),
    };
    // The window of an effect on an area goes where the preview shows the clip.
    let mut chain = pick.chain.clone();
    if let Some(at) = panel_target(target) {
        let seen = crate::window_overlay::Seen::of(st, at);
        for w in chain.iter_mut().flat_map(|r| &mut r.mask) {
            *w = seen.place(w.clone());
        }
    }
    st.doc.edit(label, |p| add_to(p, target, &chain));
    let name = &pick.name;
    st.status = match target {
        Target::Clips(ids) if ids.len() == 1 => {
            st.selection = ids.clone();
            st.fx_target = Some(FxTarget::Event(ids[0]));
            tr!("“{name}” added to the event", name = name)
        }
        Target::Clips(ids) => trn!("“{name}” added to {n} clip", "“{name}” added to {n} clips", ids.len(), name = name),
        // An animation on each clip of the track.
        Target::Track(id) if animates(&pick.chain) => {
            let clips: Vec<Id> = st.doc.project.video_tracks.iter().find(|t| t.id == *id).map(|t| t.events.iter().map(|e| e.id).collect()).unwrap_or_default();
            if let Some(first) = clips.first() {
                st.fx_target = Some(FxTarget::Event(*first));
            }
            trn!("“{name}” added to the {n} clip of the track", "“{name}” added to the {n} clips of the track", clips.len(), name = name)
        }
        Target::Track(id) => {
            st.fx_target = Some(FxTarget::VideoTrack(*id));
            tr!("“{name}” added to the track", name = name)
        }
        Target::Output => {
            st.fx_target = Some(FxTarget::VideoOutput);
            tr!("“{name}” added to the video output", name = name)
        }
    };
    // A chroma key starts with its eyedropper: one click on the background, and it is gone. So
    // do the color to keep or to change.
    if let Some((at, text)) = panel_target(target).and_then(|t| chain_of(st, t).and_then(|(c, _)| key_pick(t, c, before, name))) {
        st.pick = Some(at);
        st.status = text;
    }
    // An effect on an area (a face to blur…) shows its window in the preview, ready to be placed.
    if let Some(t) = panel_target(target)
        && let Some(index) = chain_of(st, t).and_then(|(c, _)| c.iter().skip(before).position(|r| !r.mask.is_empty()))
    {
        st.fx_mask = Some((t, before + index, 0));
        st.status = tr!("“{name}” added: place its window in the preview (drag it, its handles resize it)", name = name);
    }
    // A flare has its own panel.
    if let ([r], Some(t)) = (&chain[..], panel_target(target))
        && r.plugin == flare::ID
        && let Some(index) = chain_of(st, t).map(|(c, _)| c.len() - 1)
    {
        crate::flare_ui::open(st, t, index);
        return;
    }
    st.show_tab(Tab::Fx);
}

/// Eyedropper of an effect's color: `rgb` was clicked in the preview, which showed the picture
/// entering that effect. One undo step.
pub fn picked_color(st: &mut State, target: FxTarget, index: usize, param: &'static str, rgb: [f32; 3]) {
    let mut p = st.doc.project.clone();
    let Some(fx) = chain_of_mut(&mut p, target).and_then(|c| c.get_mut(index)) else { return };
    let alpha = match fx.params.get(param) {
        Some(ParamValue::Color(c)) => c[3],
        _ => 1.0,
    };
    fx.params.insert(param.to_owned(), ParamValue::Color([rgb[0], rgb[1], rgb[2], alpha]));
    st.doc.edit(n_("Color (eyedropper)"), |q| *q = p);
    st.status = tr!("Color taken from the preview").to_owned();
}

/// The project as the eyedropper of effect `index` of `target` shows it: that effect and the
/// ones after it bypassed.
pub fn bypassed_from(p: &mut Project, target: FxTarget, index: usize) {
    if let Some(chain) = chain_of_mut(p, target) {
        chain.iter_mut().skip(index).for_each(|r| r.enabled = false);
    }
}

/// Every tile, in the order of the library: each effect followed by its presets, then the
/// styles (presets of several effects), then the user's presets.
fn entries(st: &State) -> Vec<Entry> {
    let registry = &st.rt.registry;
    let name_of = |id: &str| registry.video_fx(id).map(|f| f.info().name);
    let mut out = Vec::new();
    for fx in &registry.video_fx {
        let info = fx.info();
        if rveg_video::fx::retired(info.id) {
            continue;
        }
        // Its own English name among its bases: it is found by it too, as the presets are.
        out.push(Entry { key: info.id.to_owned(), name: tr(info.name).to_owned(), category: Some(info.category), bases: vec![info.name], chain: vec![rveg_video::fx::ready_plugin(info)], aside: false });
        if info.id == flare::ID {
            out.extend(flare::LOOKS.iter().map(|l| Entry { key: l.id.to_owned(), name: tr(l.name).to_owned(), category: Some(info.category), bases: vec![info.name, l.name], chain: vec![l.plugin()], aside: true }));
        }
        for preset in FX_PRESETS.iter().filter(|p| p.chain.len() == 1 && p.chain[0].0 == info.id) {
            out.push(Entry { key: preset.id.to_owned(), name: tr(preset.name).to_owned(), category: Some(info.category), bases: vec![info.name], chain: preset.plugins(), aside: false });
        }
    }
    for preset in FX_PRESETS.iter().filter(|p| p.chain.len() > 1) {
        let bases = preset.chain.iter().filter_map(|(id, _)| name_of(id)).collect();
        out.push(Entry { key: preset.id.to_owned(), name: tr(preset.name).to_owned(), category: Some(STYLES), bases, chain: preset.plugins(), aside: false });
    }
    for preset in st.fx_library.shelf.presets() {
        let bases = preset.chain.iter().filter_map(|r| name_of(&r.plugin)).collect();
        out.push(Entry { key: preset.key(), name: preset.name.clone(), category: None, bases, chain: preset.chain.clone(), aside: false });
    }
    out
}

/// What a tile asks for.
enum Action {
    Apply(Target, Pick),
    Favorite(String),
    Delete(String),
}

/// What a double-click does now, in words.
fn target_hint(st: &State, target: &Target) -> String {
    let p = &st.doc.project;
    match target {
        Target::Clips(ids) if ids.len() == 1 => {
            let name = edit::video_event(p, ids[0]).and_then(|e| p.media_item(e.media)).map_or_else(String::new, |m| m.name.clone());
            tr!("Double-click: adds it to “{name}”", name = name)
        }
        Target::Clips(ids) => trn!("Double-click: adds it to the {n} selected clip", "Double-click: adds it to the {n} selected clips", ids.len()),
        Target::Track(id) => {
            let number = p.video_tracks.iter().position(|t| t.id == *id).map_or(0, |i| i + 1);
            tr!("Double-click: adds it to video track {number}", number = number)
        }
        Target::Output => tr!("Double-click: adds it to the video output").to_owned(),
    }
}

/// Content of the "Video FX" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    st.fx_library.load();
    st.fx_library.receive(ui.ctx());
    let target = target(st);
    ui.horizontal(|ui| {
        let width = theme::beside(ui, 1);
        theme::search(ui, &mut st.fx_library.search, tr!("Search effects"), width);
        theme::help(ui, tr!("Hover an effect to see it in the preview. Drag it onto a clip, a track header or outside the tracks (video output). Right-click: more."));
    });
    // What the thumbnails show: the sample, or the user's own clip; and where a double-click goes.
    ui.horizontal(|ui| {
        let lib = &mut st.fx_library;
        if theme::choice(ui, &mut lib.on_clip, &[(true, tr!("The clip"), tr!("Every effect is shown on the clip it would go on, at the timeline cursor")), (false, tr!("Sample"), tr!("Preview on"))]) {
            lib.shelf.set("preview", if lib.on_clip { "clip" } else { "sample" });
        }
        let hint = target_hint(st, &target);
        theme::line(ui, theme::note(&hint)).on_hover_text(hint);
    });
    let clip = if st.fx_library.on_clip { shown_clip(st, &target).filter(|c| !st.rt.awaits_picture(c.0.media)) } else { None };
    let found_clip = clip.is_some();
    let rt = st.rt.clone();
    let now = ui.input(|i| i.time);
    st.fx_library.follow(&rt, &st.doc.project, clip, now);
    if st.fx_library.wanted.0 != st.fx_library.shown {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(SETTLE));
    }
    if st.fx_library.on_clip && !found_clip {
        theme::line(ui, theme::note(tr!("No clip at the cursor: sample picture")));
    }
    ui.add_space(3.0);
    theme::scroll(ui, "effects", |ui| tiles(ui, st, target, now));
}

/// The tiles, by category, or those the search finds.
fn tiles(ui: &mut egui::Ui, st: &mut State, target: Target, now: f64) {
    let rt = st.rt.clone();
    let all = entries(st);
    let query = crate::library::folded(st.fx_library.search.trim());
    let mut actions = Vec::new();
    // The tile under the mouse: its key, then what it applies.
    let mut hovered: Option<(String, Pick)> = None;
    let (columns, width) = theme::columns(ui, 112.0, 220.0);
    let has_clips = matches!(target, Target::Clips(_)) && st.selection.iter().any(|id| edit::video_event(&st.doc.project, *id).is_some());
    let menu = Menu { target: target.clone(), has_clips, track: track_for(st), dragging: egui::DragAndDrop::has_any_payload(ui.ctx()) };
    let lib = &mut st.fx_library;
    let mut grid = |ui: &mut egui::Ui, items: &[&Entry], lib: &mut FxLibrary| {
        for row in items.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                for &e in row {
                    lib.request(&rt, e, ui.ctx());
                    let (hot, action) = tile(ui, lib, e, &menu, width);
                    if hot {
                        hovered = Some((e.key.clone(), Pick { chain: e.chain.clone(), name: e.name.clone() }));
                    }
                    actions.extend(action);
                }
            });
            ui.add_space(2.0);
        }
    };
    if !query.is_empty() {
        let found: Vec<&Entry> = all.iter().filter(|e| matches(e, &query)).collect();
        if found.is_empty() {
            theme::empty(ui, icons::SEARCH, &tr!("No effect matches “{query}”", query = lib.search.trim()));
        } else {
            grid(ui, &found, lib);
        }
    } else {
        let favorites: Vec<&Entry> = lib.shelf.favorites().iter().filter_map(|k| all.iter().find(|e| e.key == *k)).collect();
        if !favorites.is_empty()
            && theme::fold(ui, ("effects", "favorites"), &icons::with(icons::STAR, tr!("Favorites")), Some(&favorites.len().to_string()), true) {
                grid(ui, &favorites, lib);
            }
        let mine: Vec<&Entry> = all.iter().filter(|e| e.category.is_none()).collect();
        if !mine.is_empty()
            && theme::fold(ui, ("effects", "mine"), tr!("My presets"), Some(&mine.len().to_string()), true) {
                grid(ui, &mine, lib);
            }
        let mut categories: Vec<&'static str> = Vec::new();
        for c in all.iter().filter_map(|e| e.category) {
            if !categories.contains(&c) {
                categories.push(c);
            }
        }
        for c in categories {
            let items: Vec<&Entry> = all.iter().filter(|e| e.category == Some(c) && !e.aside).collect();
            if theme::fold(ui, ("effects", c), tr(c), Some(&items.len().to_string()), true) {
                grid(ui, &items, lib);
            }
        }
    }

    // The hovered tile: shown in the preview once hovered a moment.
    let frame = crate::windows::frame(ui.ctx());
    match (hovered, &lib.hover) {
        (Some((key, pick)), Some((k, since))) if *k == key => {
            if now - since >= AUDITION_DELAY {
                lib.audition = Some((pick, frame));
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(AUDITION_DELAY));
            }
        }
        (Some((key, _)), _) => {
            lib.hover = Some((key, now));
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(AUDITION_DELAY));
        }
        (None, _) => {
            lib.hover = None;
            if lib.audition.as_ref().is_some_and(|a| a.1 != u64::MAX) {
                lib.audition = None;
            }
        }
    }
    for action in actions {
        match action {
            Action::Apply(target, pick) => apply(st, &target, &pick),
            Action::Favorite(key) => st.fx_library.shelf.toggle_favorite(&key),
            Action::Delete(name) => {
                st.fx_library.remove_preset(&name);
                st.status = tr!("Preset “{name}” deleted", name = name);
            }
        }
    }
}

/// The video track of "Apply to the track": the selected one, or that of the first selected
/// clip, or that of the clip at the cursor.
fn track_for(st: &State) -> Option<Id> {
    let p = &st.doc.project;
    if let Some((Kind::Video, i)) = st.selected_track {
        return p.video_tracks.get(i).map(|t| t.id);
    }
    let clip = st.selection.iter().copied().find(|id| edit::video_event(p, *id).is_some()).or_else(|| clip_at_cursor(st).map(|e| e.id))?;
    p.video_tracks.iter().find(|t| t.events.iter().any(|e| e.id == clip)).map(|t| t.id)
}

/// What the tiles' menus offer.
struct Menu {
    target: Target,
    has_clips: bool,
    track: Option<Id>,
    /// Something is being dragged: tiles do not light up.
    dragging: bool,
}

/// Whether a tile answers the search `query` (`library::folded`): by its name, its category, the
/// effects it is made of, in the current language or in English.
fn matches(e: &Entry, query: &str) -> bool {
    let words = [Some(e.name.as_str()), e.category.map(tr), e.category].into_iter().flatten().chain(e.bases.iter().flat_map(|b| [tr(b), *b]));
    words.into_iter().any(|w| crate::library::folded(w).contains(query))
}

/// One tile: thumbnail (before / after under the mouse), name, star of the favorites.
/// Returns whether the mouse is over it, and what it asks for.
fn tile(ui: &mut egui::Ui, lib: &FxLibrary, e: &Entry, menu: &Menu, width: f32) -> (bool, Option<Action>) {
    let thumb_h = width * THUMB.1 as f32 / THUMB.0 as f32;
    let size = vec2(width, thumb_h + 20.0);
    let pick = Pick { chain: e.chain.clone(), name: e.name.clone() };
    let id = egui::Id::unique(("effect tile", &e.key));
    let dragged = ui.ctx().is_being_dragged(id);
    let inner = crate::panels::drag_source(ui, id, Payload::VideoFx(pick.clone()), |ui| {
        if dragged {
            // Under the mouse, only a label: the clip or track aimed at stays visible.
            theme::dragged(ui, icons::WAND, &e.name);
            return false;
        }
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let painter = ui.painter_at(rect.expand(1.0));
        let thumb = Rect::from_min_size(rect.min, vec2(width, thumb_h));
        // The drag area lies over the tile: hovering is read from the pointer itself.
        let hot = ui.rect_contains_pointer(rect) && !menu.dragging;
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        match lib.textures.get(&e.key) {
            Some((texture, _)) => {
                painter.image(texture.id(), thumb, full, Color32::WHITE);
                // Before / after: left of the mouse, the picture without the effect.
                let mouse = ui.ctx().pointer_hover_pos().filter(|p| hot && thumb.contains(*p));
                if let (Some(p), Some((before, _))) = (mouse, lib.textures.get(SOURCE)) {
                    let k = ((p.x - thumb.left()) / thumb.width()).clamp(0.0, 1.0);
                    let left = Rect::from_min_max(thumb.min, pos2(p.x, thumb.bottom()));
                    painter.image(before.id(), left, Rect::from_min_max(pos2(0.0, 0.0), pos2(k, 1.0)), Color32::WHITE);
                    painter.line_segment([pos2(p.x, thumb.top()), pos2(p.x, thumb.bottom())], Stroke::new(1.0, Color32::from_white_alpha(200)));
                }
            }
            None => {
                painter.rect_filled(thumb, CornerRadius::same(2), theme::BAR);
            }
        }
        theme::tile_outline(&painter, thumb, hot, false);
        if lib.shelf.is_favorite(&e.key) {
            theme::badge(&painter, thumb.right_top() + vec2(-4.0, 4.0), egui::Align2::RIGHT_TOP, icons::STAR, theme::MARK);
        }
        if e.category.is_none() {
            theme::badge(&painter, thumb.left_top() + vec2(4.0, 4.0), egui::Align2::LEFT_TOP, icons::PENCIL, theme::BRIGHT);
        }
        if e.chain.len() > 1 {
            // A preset of several effects: how many, in the corner.
            theme::badge(&painter, thumb.left_bottom() + vec2(4.0, -4.0), egui::Align2::LEFT_BOTTOM, &format!("×{}", e.chain.len()), theme::MARK);
        }
        let color = if hot { theme::BRIGHT } else { theme::TEXT };
        painter.galley(pos2(thumb.left() + 1.0, thumb.bottom() + 2.0), theme::cut(&painter, &e.name, theme::font(12.0), color, width - 2.0), color);
        hot
    });
    let (hot, resp) = (inner.inner, inner.response);
    let mut action = None;
    if resp.double_clicked() {
        action = Some(Action::Apply(menu.target.clone(), pick.clone()));
    }
    let made_of = if e.chain.len() > 1 { format!("\n{}", e.bases.iter().map(|b| tr(b)).collect::<Vec<_>>().join(" → ")) } else { String::new() };
    let resp = resp.on_hover_text(format!("{}{made_of}\n{}", e.name, tr!("Left of the mouse: without it · double-click: apply it")));
    resp.context_menu(|ui| {
        if ui.add_enabled(menu.has_clips, egui::Button::new(tr!("Apply to the selected clips"))).clicked() {
            if let Target::Clips(ids) = &menu.target {
                action = Some(Action::Apply(Target::Clips(ids.clone()), pick.clone()));
            }
            ui.close();
        }
        if let Some(track) = menu.track {
            if ui.button(tr!("Apply to the video track")).on_hover_text(tr!("The selected track, or that of the selected clip or of the clip at the cursor")).clicked() {
                action = Some(Action::Apply(Target::Track(track), pick.clone()));
                ui.close();
            }
        }
        if ui.button(tr!("Apply to the video output")).on_hover_text(tr!("The whole picture, after the tracks")).clicked() {
            action = Some(Action::Apply(Target::Output, pick.clone()));
            ui.close();
        }
        ui.separator();
        let favorite = if lib.shelf.is_favorite(&e.key) { tr!("Remove from favorites") } else { tr!("Add to favorites") };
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

/// The effects the preview shows on top of the project (a tile hovered a moment): where they
/// go, which ones, under what name, and a key that changes with them. `frame`: the frame of the
/// interface being drawn (an audition not asked again by the panel since the last one stops).
pub fn audition(st: &State, frame: u64) -> Option<(u64, Target, Pick)> {
    let (pick, asked) = st.fx_library.audition.as_ref()?;
    if *asked != u64::MAX && *asked + 1 < frame {
        return None;
    }
    let target = target(st);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(&pick.chain).unwrap_or_default().hash(&mut h);
    target.hash(&mut h);
    // Distinct from every revision of the project (they never reach the top bit).
    Some((h.finish() | 1 << 63, target, pick.clone()))
}

/// While a tile with an animation is auditioned on `target`: the instant the preview shows, so
/// that it plays the animation again and again on its clip (`now`: seconds of a clock). Its
/// entrance and a moment after, the moment before its exit and the exit, or a cycle of its loop
/// from the cursor; then a short pause.
pub fn audition_time(st: &State, target: &Target, pick: &Pick, now: f64) -> Option<Time> {
    let motion = pick.chain.iter().find_map(|r| {
        let f = st.rt.registry.video_fx(&r.plugin)?;
        f.motion(&Params::new(f.info().params, &r.params))
    })?;
    let p = &st.doc.project;
    let e = match target {
        Target::Clips(ids) => ids.first().and_then(|id| edit::video_event(p, *id)),
        Target::Track(id) => p.video_tracks.iter().find(|t| t.id == *id).and_then(|t| t.events.iter().find(|e| st.cursor >= e.start && st.cursor < e.end()).or(t.events.first())),
        Target::Output => None,
    }?;
    let (length, frame) = (e.length.seconds(), p.settings.frame_rate.frame_duration().seconds());
    let (a, b) = match motion {
        Motion::In(d) => (0.0, (d + 0.6).min(length - frame)),
        Motion::Out(d) => ((length - d - 0.6).max(0.0), length - frame),
        Motion::Loop(c) => {
            let from = (st.cursor - e.start).seconds().clamp(0.0, length);
            (from, (from + c).min(length - frame))
        }
    };
    if b <= a {
        return None;
    }
    let k = now.rem_euclid(b - a + 0.4);
    Some(e.start + Time::from_seconds(a + k.min(b - a)))
}

/// Automated checks: the preview shows the tile `key` as if it were hovered.
pub fn audition_key(st: &mut State, key: &str) {
    st.fx_library.load();
    if let Some(e) = entries(st).into_iter().find(|e| e.key == key) {
        // Kept until a tile is hovered (`u64::MAX`: not tied to a frame of the interface).
        st.fx_library.audition = Some((Pick { chain: e.chain, name: e.name }, u64::MAX));
    }
}

/// Automated checks: applies the tile `key` where a double-click would.
pub fn apply_key(st: &mut State, key: &str) {
    st.fx_library.load();
    if let Some(e) = entries(st).into_iter().find(|e| e.key == key) {
        let target = target(st);
        apply(st, &target, &Pick { chain: e.chain, name: e.name });
    }
}

/// A library tile dropped on the selected video track at the cursor, as a clip of its own if it
/// generates a picture (scripted captures).
pub fn generate_key(st: &mut State, key: &str) {
    st.fx_library.load();
    let Some((Kind::Video, track)) = st.selected_track else { return };
    if let Some(e) = entries(st).into_iter().find(|e| e.key == key) {
        let pick = Pick { chain: e.chain, name: e.name };
        if generates(st, &pick) {
            let at = st.cursor;
            generated_clip(st, &pick, track, at);
        }
    }
}

/// Whether `pick` starts with an effect that draws a picture of its own (a gradient, a grid…) or
/// with a flare, whose light goes over all there is beneath.
pub fn generates(st: &State, pick: &Pick) -> bool {
    if pick.chain.first().is_some_and(|f| f.plugin == flare::ID) {
        return true;
    }
    pick.chain.first().and_then(|f| st.rt.registry.video_fx(&f.plugin)).is_some_and(|fx| fx.generates())
}

/// `pick`, an effect that draws a picture of its own, dropped on an empty spot of video track
/// `track` at `at`: a clip of its own there, a transparent generated media drawn on by its effects
/// (as long as the gap allows, at most the length of a still). What the first of them would draw
/// inside the picture, which has none, is drawn in its place (after it, inside is inside what it
/// drew: the letters of a title). A flare goes on an adjustment clip: it lights the tracks beneath.
pub fn generated_clip(st: &mut State, pick: &Pick, track: usize, at: Time) {
    let Some(solid) = st.rt.registry.video_generator("rveg.gen.solid").map(|g| g.info()) else { return };
    let mut generator = PluginRef::with_defaults(solid);
    generator.params.insert("color".to_owned(), ParamValue::Color([0.0; 4]));
    if pick.chain.first().is_some_and(|f| f.plugin == flare::ID) {
        generator = PluginRef::new(rveg_video::generator::ADJUSTMENT_ID, Default::default());
    }
    let mut chain = pick.chain.clone();
    if let Some(f) = chain.iter_mut().find(|f| st.rt.registry.video_fx(&f.plugin).is_some_and(|fx| fx.generates()))
        && matches!(f.params.get("draw"), Some(ParamValue::Choice(3)))
    {
        f.params.insert("draw".to_owned(), ParamValue::Choice(0));
    }
    let p = &st.doc.project;
    let (w, h) = (p.settings.width, p.settings.height);
    let Some(t) = p.video_tracks.get(track) else { return };
    let next = t.events.iter().map(|e| e.start).filter(|s| *s > at).min();
    let length = next.map_or(edit::DEFAULT_STILL_LENGTH, |n| (n - at).min(edit::DEFAULT_STILL_LENGTH));
    let mut created = None;
    st.doc.edit(n_("Add generated clip"), |p| {
        let media = p.add_media(&pick.name, MediaSource::VideoGenerator { generator, width: w, height: h });
        let id = p.new_id();
        let mut e = VideoEvent::new(id, media, at, length);
        e.fx = chain;
        p.video_tracks[track].add(e);
        created = Some(id);
    });
    if let Some(id) = created {
        st.selection = vec![id];
        st.selected_track = None;
        st.fx_target = Some(FxTarget::Event(id));
        st.status = tr!("“{name}” added as a clip of its own: drag its edges to change its length", name = pick.name);
    }
}

/// Over the preview `img`, while a tile is auditioned: its name, and where it would go.
pub fn audition_overlay(ui: &mut egui::Ui, st: &State, img: Rect) {
    let frame = crate::windows::frame(ui.ctx());
    if let Some((_, tried)) = crate::flare_ui::tried(st, frame) {
        theme::caption(ui, img, &tr!("Preview of “{name}” · click it to put it there", name = tried.name), theme::MARK);
        return;
    }
    let Some((_, _, pick)) = audition(st, frame) else { return };
    theme::caption(ui, img, &tr!("Preview of “{name}” · double-click the tile to apply it", name = pick.name), theme::MARK);
}

/// Over the preview `img`, during an effect's eyedropper: what to do, and Escape to give up.
pub fn eyedropper_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect) {
    let Some(crate::color_ui::Pick::FxColor { target, index, .. }) = st.pick else { return };
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        st.pick = None;
        return;
    }
    let name = chain_of(st, target).and_then(|(c, _)| c.get(index)).and_then(|r| st.rt.registry.info(&r.plugin)).map_or("", |i| i.name);
    theme::caption(ui, img, &tr!("Eyedropper of “{name}”: click the color to take · Esc to cancel", name = rveg_core::i18n::tr(name)), theme::ACCENT);
}

/// The effect chain of a video `target` of the Effects panel, and the aspect ratio of the frame
/// its effects see (the clip's source, or the project's frame).
pub(crate) fn chain_of(st: &State, target: FxTarget) -> Option<(&Vec<PluginRef>, f32)> {
    let p = &st.doc.project;
    let project = p.settings.width as f32 / p.settings.height.max(1) as f32;
    match target {
        FxTarget::Event(id) => {
            let e = edit::video_event(p, id)?;
            let (sw, sh) = st.rt.shown(e).size();
            Some((&e.fx, sw as f32 / sh.max(1) as f32))
        }
        FxTarget::VideoTrack(id) => Some((&p.video_tracks.iter().find(|t| t.id == id)?.fx, project)),
        FxTarget::VideoOutput => Some((&p.video_output_fx, project)),
        FxTarget::AudioEvent(_) | FxTarget::AudioTrack(_) | FxTarget::Bus(_) | FxTarget::Master => None,
    }
}

/// A video effect chain of the project.
pub(crate) fn chain_of_mut(p: &mut Project, target: FxTarget) -> Option<&mut Vec<PluginRef>> {
    match target {
        FxTarget::Event(id) => Some(&mut edit::video_event_mut(p, id)?.fx),
        FxTarget::VideoTrack(id) => Some(&mut p.video_tracks.iter_mut().find(|t| t.id == id)?.fx),
        FxTarget::VideoOutput => Some(&mut p.video_output_fx),
        FxTarget::AudioEvent(_) | FxTarget::AudioTrack(_) | FxTarget::Bus(_) | FxTarget::Master => None,
    }
}

/// The points of an effect that the preview shows: its settings (x, y, in % of the frame from its
/// middle) and what they are. The four corners, in this order, go around a corner pin; a
/// gradient goes from its start to its end.
const POINTS: [(&str, &str, &str); 9] = [
    ("center_x", "center_y", n_("Center")),
    ("lens_x", "lens_y", n_("Lens center")),
    ("position_x", "position_y", n_("Position")),
    ("start_x", "start_y", n_("Start point")),
    ("end_x", "end_y", n_("End point")),
    ("top_left_x", "top_left_y", n_("Top left corner")),
    ("top_right_x", "top_right_y", n_("Top right corner")),
    ("bottom_right_x", "bottom_right_y", n_("Bottom right corner")),
    ("bottom_left_x", "bottom_left_y", n_("Bottom left corner")),
];

/// A point of an effect on the preview.
struct Point {
    /// Its effect in the chain, the effect's name.
    fx: usize,
    name: &'static str,
    /// Its settings (x, y) and what it is (one of [`POINTS`]).
    ids: (&'static str, &'static str),
    what: &'static str,
    /// Where it is now on the preview, by which map of its frame of reference, that wide for its height.
    shown: egui::Pos2,
    map: crate::window_overlay::Map,
    aspect: f32,
    /// Itself when it is attached to an object, and what this brings.
    thing: Option<Thing>,
    carried: Carried,
    /// Its bounds and its default (% of the frame).
    min: [f32; 2],
    max: [f32; 2],
    home: [f32; 2],
}

/// The points of the effects in the Effects panel ([`POINTS`]: the centers of blurs, light rays,
/// a lens flare, distortions, a loupe, a little planet, a grid or a sunburst; the position of a
/// 3D transform; the corners of a corner pin, joined; a gradient's start and end, joined), on the
/// preview `img`: drawn as targets and moved with the mouse, Pan/Crop of the clip included
/// (double-click: back to their place).
pub fn center_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect) {
    let Some(target) = crate::inspector::fx_target(st) else { return };
    if chain_of(st, target).is_none() {
        return;
    }
    let local = crate::color_ui::local_time(st, target);
    let bounds = |s: &rveg_core::ParamSpec| match s.kind {
        rveg_core::ParamKind::Float { min, max, default, .. } => Some((min, max, default)),
        _ => None,
    };
    title_boxes(ui, st, target, img, local);
    let Some((chain, _)) = chain_of(st, target) else { return };
    let points: Vec<Point> = chain
        .iter()
        .enumerate()
        .filter(|(_, f)| f.enabled && f.plugin != "rveg.title")
        .flat_map(|(i, f)| {
            let Some(info) = st.rt.registry.info(&f.plugin) else { return Vec::new() };
            let Some((map, aspect)) = frame_of(st, target, i, img) else { return Vec::new() };
            let params = Params::new(info.params, &f.params);
            POINTS
                .iter()
                .filter_map(|&(x, y, what)| {
                    let spec = |id: &str| info.params.iter().find(|s| s.id == id).and_then(bounds);
                    let ((x0, x1, xd), (y0, y1, yd)) = (spec(x)?, spec(y)?);
                    let at = [params.float(x, local), params.float(y, local)];
                    let thing = thing_of(target, i, x).filter(|t| t.attach(&st.doc.project).is_some());
                    // Attached to an object, it is where the object brings it.
                    let carried = thing.as_ref().map_or(Carried::IDENTITY, |t| t.motion(&st.doc.project, &st.rt, st.cursor));
                    let shown = map.screen(carried.apply([at[0] / 100.0 * aspect, at[1] / 100.0]));
                    Some(Point { fx: i, name: info.name, ids: (x, y), what, shown, map, aspect, thing, carried, min: [x0, y0], max: [x1, y1], home: [xd, yd] })
                })
                .collect()
        })
        .collect();
    // A corner pin's outline, a gradient's line, under their points.
    let painter = ui.painter_at(img);
    for fx in points.iter().map(|p| p.fx).collect::<std::collections::BTreeSet<_>>() {
        let of = |ids: &[&str]| -> Vec<egui::Pos2> { points.iter().filter(|p| p.fx == fx && ids.contains(&p.ids.0)).map(|p| p.shown).collect() };
        let corners = of(&["top_left_x", "top_right_x", "bottom_right_x", "bottom_left_x"]);
        let ends = of(&["start_x", "end_x"]);
        let lens = of(&["lens_x"]);
        let axis: Vec<egui::Pos2> = if lens.is_empty() { Vec::new() } else { of(&["center_x"]).into_iter().chain(lens).collect() };
        for (stroke, color) in [(3.0, Color32::from_black_alpha(110)), (1.2, Color32::from_white_alpha(200))] {
            if corners.len() == 4 {
                painter.add(egui::Shape::closed_line(corners.clone(), Stroke::new(stroke, color)));
            }
            if ends.len() == 2 {
                painter.extend(egui::Shape::dashed_line(&ends, Stroke::new(stroke, color), 6.0, 4.0));
            }
            // The axis of a flare, along which its ghosts are.
            if axis.len() == 2 {
                painter.extend(egui::Shape::dashed_line(&axis, Stroke::new(stroke * 0.7, color.gamma_multiply(0.45)), 4.0, 6.0));
            }
        }
    }
    for p in points {
        let at = p.shown;
        let tip = if p.thing.is_some() {
            tr!("{point} of “{name}”, attached to an object: drag its ring to put it beside. Double-click: back on the object", point = tr(p.what), name = tr(p.name))
        } else if p.ids.0 == "center_x" && p.name == flare::OpenFlare::INFO.name {
            tr!("The light of the flare: drag it. Double-click: back to its place").to_owned()
        } else if p.ids.0 == "center_x" {
            tr!("Center of “{name}”: drag it. Double-click: back to the middle", name = tr(p.name))
        } else {
            tr!("{point} of “{name}”: drag it. Double-click: back to its place", point = tr(p.what), name = tr(p.name))
        };
        // Around the cross, which is dragged by its middle.
        let reach = if p.thing.is_some() { 36.0 } else { 26.0 };
        let resp = ui.interact(Rect::from_center_size(at, vec2(reach, reach)), ui.scope_id().with(("effect point", target, p.fx, p.ids.0)), Sense::click_and_drag()).on_hover_text(tip);
        let hot = resp.hovered() || resp.dragged_by(egui::PointerButton::Primary);
        if hot {
            ui.ctx().set_cursor_icon(if resp.dragged_by(egui::PointerButton::Primary) { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }
        let held = crate::grip::handle(&resp, at);
        let moved = if let Some(thing) = p.thing.as_ref().filter(|_| resp.double_clicked()) {
            st.crosses.ask(crate::crosses::Request::Center(thing.clone()));
            None
        } else if resp.double_clicked() {
            Some(p.home)
        } else {
            held.map(|pos| {
                let [u, v] = p.carried.inverse().apply(p.map.window(pos));
                [(u / p.aspect * 100.0).clamp(p.min[0], p.max[0]), (v * 100.0).clamp(p.min[1], p.max[1])]
            })
        };
        if let Some([x, y]) = moved {
            let half = Time(st.doc.project.settings.frame_rate.frame_duration().0 / 2);
            if let Some(f) = chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(p.fx)) {
                crate::library::set_at(&mut f.params, p.ids.0, local, half, x);
                crate::library::set_at(&mut f.params, p.ids.1, local, half, y);
                st.live(if p.ids.0 == "center_x" { n_("Effect center") } else { n_("Effect point") });
            }
        }
        if p.thing.is_some() {
            crate::crosses::ring(&painter, at, hot);
        } else if p.ids.0 == "lens_x" {
            crate::flare_ui::draw_lens(&painter, at, hot);
        } else {
            crate::library::draw_target(ui, img, at, hot);
        }
    }
    patch_sources(ui, st, target, img, local);
}

/// The titles of the chain, their block outlined in the preview: dragged, the title moves;
/// double-clicked, its text is typed in place (Esc or a click elsewhere: done).
/// For the captures: the first title of the preview opened for typing, with these words.
pub const TITLE_EDIT: &str = "rustyveg title edit";

fn title_boxes(ui: &mut egui::Ui, st: &mut State, target: FxTarget, img: Rect, local: Time) {
    let Some((chain, _)) = chain_of(st, target) else { return };
    // Placed in a frame 1000 pixels high: the map's unit is the frame's height.
    const H: f32 = 1000.0;
    // The length its chain plays over (a rolling title crosses the frame over it).
    let length = match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).map(|e| e.length),
        FxTarget::VideoOutput => Some(st.doc.project.duration()),
        _ => None,
    };
    #[allow(clippy::type_complexity)]
    let titles: Vec<(usize, &'static str, rveg_video::title::Placement, String, [f32; 2], (crate::window_overlay::Map, f32), Carried)> = chain
        .iter()
        .enumerate()
        .filter(|(_, f)| f.enabled && f.plugin == "rveg.title")
        .filter_map(|(i, f)| {
            let info = st.rt.registry.info(&f.plugin)?;
            let (map, aspect) = frame_of(st, target, i, img)?;
            // With the object it is attached to.
            let (scene, thing) = (Scene::new(&st.doc.project, &st.rt), thing_of(target, i, "center_x")?);
            let carried = scene.params(info, f, thing.space(&st.doc.project, &st.rt)?, st.cursor, local);
            let shown = Params::new(info.params, carried.as_ref().map_or(&f.params, |c| &c.0));
            let at = rveg_video::title::placement(&shown, local, length, (aspect * H).round().max(1.0) as u32, H as u32);
            let p = Params::new(info.params, &f.params);
            Some((i, info.name, at, p.text("text").to_owned(), [p.float("center_x", local), p.float("center_y", local)], (map, aspect), thing.motion(&st.doc.project, &st.rt, st.cursor)))
        })
        .collect();
    let painter = ui.painter_at(img);
    for (i, name, at, text, center, (map, aspect), carried) in titles {
        let w = (aspect * H).round().max(1.0);
        let (s, c) = at.angle.sin_cos();
        let (hx, hy) = (at.half[0].max(20.0) + 10.0, at.half[1].max(20.0) + 10.0);
        let corners: Vec<egui::Pos2> = [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)]
            .iter()
            .map(|&(lx, ly)| map.screen([(at.center[0] + lx * c - ly * s - w / 2.0) / H, (at.center[1] + lx * s + ly * c) / H - 0.5]))
            .collect();
        let id = ui.scope_id().with(("title box", target, i));
        let editing_id = id.with("editing");
        let editing: u8 = ui.data(|d| d.get_temp(editing_id)).unwrap_or(0);
        let rect = Rect::from_points(&corners);
        let tip = tr!("“{name}”: drag it to move it. Double-click: type its text", name = tr(name));
        let resp = ui.interact(rect.intersect(img), id, Sense::click_and_drag()).on_hover_text(tip);
        let hot = resp.hovered() || resp.dragged_by(egui::PointerButton::Primary) || editing > 0;
        let mut ring = corners.clone();
        ring.push(corners[0]);
        let (alpha, dash) = if hot { (230, 7.0) } else { (130, 4.0) };
        for (stroke, color) in [(3.0, Color32::from_black_alpha(alpha / 2)), (1.2, Color32::from_white_alpha(alpha))] {
            painter.extend(egui::Shape::dashed_line(&ring, Stroke::new(stroke, color), dash, 4.0));
        }
        if resp.hovered() || resp.dragged_by(egui::PointerButton::Primary) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
        }
        crate::grip::body(&resp);
        if resp.dragged_by(egui::PointerButton::Primary) {
            if let Some(pos) = resp.interact_pointer_pos() {
                let own = |q| carried.inverse().apply(map.window(q));
                let ([u1, v1], [u0, v0]) = (own(pos), own(pos - crate::grip::by(&resp)));
                let x = (center[0] + (u1 - u0) / aspect * 100.0).clamp(-50.0, 50.0);
                let y = (center[1] + (v1 - v0) * 100.0).clamp(-50.0, 50.0);
                let half = Time(st.doc.project.settings.frame_rate.frame_duration().0 / 2);
                if let Some(f) = chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(i)) {
                    crate::library::set_at(&mut f.params, "center_x", local, half, x);
                    crate::library::set_at(&mut f.params, "center_y", local, half, y);
                    st.live(n_("Move title"));
                }
            }
        }
        if resp.double_clicked() {
            ui.data_mut(|d| d.insert_temp(editing_id, 1u8));
        }
        if let Some(words) = ui.data_mut(|d| d.remove_temp::<String>(egui::Id::unique(TITLE_EDIT))) {
            ui.data_mut(|d| d.insert_temp(editing_id, 1u8));
            if let Some(f) = chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(i)) {
                f.params.insert("text".to_owned(), ParamValue::Text(words));
                st.live(n_("Type title text"));
            }
            continue;
        }
        if editing == 0 {
            continue;
        }
        // The text, typed in a box under the title.
        let bottom = corners.iter().map(|p| p.y).fold(f32::MIN, f32::max);
        let seen = img.intersect(ui.clip_rect());
        let at = egui::pos2((rect.center().x - 150.0).clamp(seen.left(), (seen.right() - 300.0).max(seen.left())), (bottom + 6.0).min(seen.bottom() - 90.0));
        let mut typed = text.clone();
        let field = egui::Area::new(id.with("text"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .show(ui, |ui| {
                        ui.label(RichText::new(tr!("Text of “{name}” · Esc: done", name = tr(name))).small().weak());
                        ui.add(egui::TextEdit::multiline(&mut typed).id(id.with("field")).desired_width(280.0).desired_rows(2))
                    })
                    .inner
            })
            .inner;
        if editing == 1 {
            field.request_focus();
            ui.data_mut(|d| d.insert_temp(editing_id, 2u8));
        }
        if field.changed() {
            if let Some(f) = chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(i)) {
                f.params.insert("text".to_owned(), ParamValue::Text(typed));
                st.live(n_("Type title text"));
            }
        }
        // Not when another program comes in front.
        if editing == 2 && !ui.memory(|m| m.has_focus(field.id)) {
            ui.data_mut(|d| d.remove::<u8>(editing_id));
        }
    }
}

/// The points of an effect that can go with an object ([`POINTS`]): the start of the names of their
/// settings, and what they are.
pub(crate) fn points_of(info: &rveg_core::PluginInfo) -> impl Iterator<Item = (&'static str, &'static str)> {
    POINTS.into_iter().filter(|(x, y, _)| [x, y].iter().all(|id| info.params.iter().any(|s| s.id == **id))).filter_map(|(x, _, what)| Some((x.strip_suffix("_x")?, what)))
}

/// The point `x` (its setting) of effect `fx` of `target`, for what it may be attached to.
pub(crate) fn thing_of(target: FxTarget, fx: usize, x: &str) -> Option<Thing> {
    Some(Thing::Point { host: crate::crosses::host(target)?, fx, point: x.strip_suffix("_x")?.to_owned() })
}

/// Where effect `fx` of `target` puts its points: from their settings (% of its frame of
/// reference, from the middle) to the preview `img`, and how wide that frame is for its height.
fn frame_of(st: &State, target: FxTarget, fx: usize, img: Rect) -> Option<(crate::window_overlay::Map, f32)> {
    let space = thing_of(target, fx, "center_x")?.space(&st.doc.project, &st.rt)?;
    let map = crate::window_overlay::frame_map_in(st, target, img, matches!(space, Space::Picture(_)))?;
    Some((map, Scene::new(&st.doc.project, &st.rt).aspect(space)))
}

/// The source of each patch that covers with another part of the picture: a target as far from
/// its mask as its offset, the mask's outline there and a dashed line between them; dragged, it
/// sets the offset (double-click: back to its place). The source follows the mask, tracked or
/// animated.
fn patch_sources(ui: &mut egui::Ui, st: &mut State, target: FxTarget, img: Rect, local: Time) {
    let Some((chain, _)) = chain_of(st, target) else { return };
    let Some(map) = crate::window_overlay::frame_map(st, target, img) else { return };
    let shown = |i: usize, mask: &[rveg_core::window::Window]| {
        let mut mask = mask.to_vec();
        crate::window_overlay::carry(st, crate::masks::Goal::Effect(target, i), &mut mask);
        mask
    };
    let sources: Vec<(usize, &'static str, rveg_core::window::Window, rveg_core::window::WindowShape, [f32; 2])> = chain
        .iter()
        .enumerate()
        .filter(|(_, f)| f.enabled && f.plugin == "rveg.patch")
        .filter_map(|(i, f)| {
            let info = st.rt.registry.info(&f.plugin)?;
            let params = Params::new(info.params, &f.params);
            let window = shown(i, &f.mask).into_iter().find(|w| w.enabled)?;
            let shape = window.shape_at(local);
            (params.choice("mode") == 0).then_some((i, info.name, window, shape, [params.float("source_x", local) / 100.0, params.float("source_y", local) / 100.0]))
        })
        .collect();
    let painter = ui.painter_at(img);
    for (i, name, window, s, off) in sources {
        // As far from it in the picture, in perspective or not.
        let own = window.warp.as_ref().and_then(|warp| warp.apply([s.x, s.y].map(f64::from))).map_or([s.x, s.y], |p| p.map(|v| v as f32));
        let seen = |p: [f32; 2]| {
            let p = window.warp.as_ref().and_then(|warp| warp.apply(p.map(f64::from))).map_or(p, |p| p.map(|v| v as f32));
            map.screen([p[0] + off[0], p[1] + off[1]])
        };
        let mut outline: Vec<egui::Pos2> = crate::window_overlay::outline(&window, &s, local, 0.0).into_iter().map(seen).collect();
        if let Some(first) = outline.first().copied() {
            outline.push(first);
        }
        let (from, at) = (map.screen(own), map.screen([own[0] + off[0], own[1] + off[1]]));
        for (stroke, color) in [(3.0, Color32::from_black_alpha(110)), (1.2, Color32::from_white_alpha(200))] {
            painter.extend(egui::Shape::dashed_line(&[from, at], Stroke::new(stroke, color), 6.0, 4.0));
            painter.extend(egui::Shape::dashed_line(&outline, Stroke::new(stroke, color), 6.0, 4.0));
        }
        let tip = tr!("Source of “{name}”: drag it onto a part of the picture like the one to cover. Double-click: back to its place", name = tr(name));
        let resp = ui.interact(Rect::from_center_size(at, vec2(26.0, 26.0)), ui.scope_id().with(("patch source", target, i)), Sense::click_and_drag()).on_hover_text(tip);
        let hot = resp.hovered() || resp.dragged_by(egui::PointerButton::Primary);
        if hot {
            ui.ctx().set_cursor_icon(if resp.dragged_by(egui::PointerButton::Primary) { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }
        let held = crate::grip::handle(&resp, at);
        let moved = if resp.double_clicked() {
            Some([30.0, 0.0])
        } else {
            held.map(|pos| {
                let [u, v] = map.window(pos);
                [((u - own[0]) * 100.0).clamp(-100.0, 100.0), ((v - own[1]) * 100.0).clamp(-100.0, 100.0)]
            })
        };
        if let Some([x, y]) = moved {
            let half = Time(st.doc.project.settings.frame_rate.frame_duration().0 / 2);
            if let Some(f) = chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(i)) {
                crate::library::set_at(&mut f.params, "source_x", local, half, x);
                crate::library::set_at(&mut f.params, "source_y", local, half, y);
                st.live(n_("Patch source"));
            }
        }
        crate::library::draw_target(ui, img, at, hot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    /// The demo at 4.5 s: a title on track 1 over the photo of track 2.
    fn demo() -> State {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        st.cursor = Time::from_seconds(4.5);
        st
    }

    fn at_cursor(st: &State, track: usize) -> Id {
        st.doc.project.video_tracks[track].events.iter().find(|e| st.cursor >= e.start && st.cursor < e.end()).expect("a clip at the cursor").id
    }

    #[test]
    fn a_double_click_goes_to_the_selection_the_track_or_the_shot_at_the_cursor() {
        let mut st = demo();
        let (title, photo) = (at_cursor(&st, 0), at_cursor(&st, 1));
        // Nothing selected: the shot at the cursor, not the title over it.
        assert_eq!(target(&st), Target::Clips(vec![photo]));
        // The selected track…
        st.selected_track = Some((Kind::Video, 0));
        assert_eq!(target(&st), Target::Track(st.doc.project.video_tracks[0].id));
        // …unless clips are selected.
        st.selection = vec![title];
        assert_eq!(target(&st), Target::Clips(vec![title]));
        // Nothing at the cursor: the video output.
        st.selection.clear();
        st.selected_track = None;
        st.cursor = Time::from_seconds(500.0);
        assert_eq!(target(&st), Target::Output);
    }

    fn preset(id: &str) -> Pick {
        let p = FX_PRESETS.iter().find(|p| p.id == id).unwrap();
        Pick { chain: p.plugins(), name: tr(p.name).to_owned() }
    }

    #[test]
    fn an_animation_replaces_the_one_of_its_kind_and_goes_on_every_clip_of_a_track() {
        let mut st = demo();
        let photo = at_cursor(&st, 1);
        apply(&mut st, &Target::Clips(vec![photo]), &preset("fxpreset.slide_in_left"));
        apply(&mut st, &Target::Clips(vec![photo]), &preset("fxpreset.drop_in"));
        apply(&mut st, &Target::Clips(vec![photo]), &preset("fxpreset.pulse"));
        let fx = &edit::video_event(&st.doc.project, photo).unwrap().fx;
        // The second entrance took the place of the first; the loop came beside it.
        assert_eq!(fx.iter().filter(|f| f.plugin == "rveg.anim_in").count(), 1);
        assert_eq!(fx.iter().find(|f| f.plugin == "rveg.anim_in").unwrap().params.get("side"), Some(&ParamValue::Choice(2)));
        assert_eq!(fx.iter().filter(|f| f.plugin == "rveg.anim_loop").count(), 1);
        // On a track: on each of its clips, not on the track.
        let track = st.doc.project.video_tracks[1].id;
        apply(&mut st, &Target::Track(track), &preset("fxpreset.carousel"));
        let t = &st.doc.project.video_tracks[1];
        assert!(t.fx.iter().all(|f| !is_animation(&f.plugin)));
        assert!(t.events.iter().all(|e| ANIMS.iter().take(2).all(|id| e.fx.iter().filter(|f| f.plugin == *id).count() == 1)));
        assert_eq!(st.fx_target, Some(FxTarget::Event(t.events[0].id)));
    }

    const ANIMS: [&str; 3] = rveg_video::animate::ANIMATIONS;

    #[test]
    fn an_auditioned_animation_plays_over_and_over_on_its_clip() {
        let st = demo();
        let photo = at_cursor(&st, 1);
        let e = edit::video_event(&st.doc.project, photo).unwrap().clone();
        let target = Target::Clips(vec![photo]);
        let entrance = preset("fxpreset.slide_in_left");
        let at = |pick: &Pick, now: f64| audition_time(&st, &target, pick, now).map(|t| (t - e.start).seconds());
        // Its 0.5 s and 0.6 s more, a pause, then again.
        assert!(at(&entrance, 0.0).unwrap().abs() < 1e-6);
        assert!((at(&entrance, 0.3).unwrap() - 0.3).abs() < 1e-6);
        assert!((at(&entrance, 1.3).unwrap() - 1.1).abs() < 1e-6);
        assert!((at(&entrance, 1.6).unwrap() - 0.1).abs() < 1e-6);
        // An exit: up to the end of the clip.
        let exit = at(&preset("fxpreset.slide_out_left"), 0.0).unwrap();
        assert!((exit - (e.length.seconds() - 1.1)).abs() < 1e-6, "{exit}");
        // An ordinary effect: the cursor.
        assert!(audition_time(&st, &target, &preset("fxpreset.dreamy"), 0.3).is_none());
    }

    #[test]
    fn a_patch_comes_with_its_mask_ready_to_place() {
        let mut st = demo();
        let photo = at_cursor(&st, 1);
        let entry = entries(&st).into_iter().find(|e| e.key == "rveg.patch").expect("the patch in the library");
        assert_eq!(entry.chain[0].mask.len(), 1, "an ellipse to place");
        apply(&mut st, &Target::Clips(vec![photo]), &Pick { chain: entry.chain, name: entry.name });
        let fx = &edit::video_event(&st.doc.project, photo).unwrap().fx;
        let index = fx.iter().position(|f| f.plugin == "rveg.patch").unwrap();
        assert_eq!(st.fx_mask, Some((FxTarget::Event(photo), index, 0)), "its window shown in the preview");
        // The ready-made ones too: a logo's rectangle in the corner.
        let logo = preset("fxpreset.remove_logo");
        assert_eq!(logo.chain[0].mask[0].kind, rveg_core::window::WindowKind::Rectangle);
    }

    #[test]
    fn a_generator_dropped_on_an_empty_spot_becomes_a_clip_of_its_own() {
        let mut st = demo();
        let preset = |id: &str| {
            let p = FX_PRESETS.iter().find(|p| p.id == id).unwrap();
            Pick { chain: p.plugins(), name: tr(p.name).to_owned() }
        };
        let (gold, dreamy) = (preset("fxpreset.gold_fill"), preset("fxpreset.dreamy"));
        assert!(generates(&st, &gold) && !generates(&st, &dreamy));
        // Between the two first titles: as long as the gap.
        let before = st.doc.project.video_tracks[0].events.len();
        let at = Time::from_seconds(2.8);
        generated_clip(&mut st, &gold, 0, at);
        let track = &st.doc.project.video_tracks[0];
        assert_eq!(track.events.len(), before + 1);
        let e = track.events.iter().find(|e| e.start == at).expect("the new clip");
        assert_eq!(e.length, Time::from_seconds(3.6) - at);
        assert_eq!(st.selection, vec![e.id]);
        // Its gradient, drawn inside a picture that has none, is drawn in its place.
        assert_eq!(e.fx[0].params.get("draw"), Some(&ParamValue::Choice(0)));
        let media = st.doc.project.media_item(e.media).unwrap();
        match &media.source {
            MediaSource::VideoGenerator { generator, .. } => assert_eq!(generator.params.get("color"), Some(&ParamValue::Color([0.0; 4]))),
            other => panic!("{other:?}"),
        }
        // One undo step takes it all back.
        st.doc.undo();
        assert_eq!(st.doc.project.video_tracks[0].events.len(), before);
    }

    /// A title is a clip of its own too, its text in the language of the interface; the gradient
    /// of "Gold letters" stays inside its letters.
    #[test]
    fn a_title_dropped_on_an_empty_spot_keeps_its_gradient_in_its_letters() {
        let mut st = demo();
        let gold = preset("fxpreset.title_gold");
        assert!(generates(&st, &gold));
        let at = Time::from_seconds(2.8);
        generated_clip(&mut st, &gold, 0, at);
        let e = st.doc.project.video_tracks[0].events.iter().find(|e| e.start == at).expect("the new clip");
        assert_eq!(e.fx[0].plugin, "rveg.title");
        assert!(matches!(e.fx[0].params.get("text"), Some(ParamValue::Text(t)) if !t.is_empty()));
        assert_eq!(e.fx[1].plugin, "rveg.gradient");
        assert_eq!(e.fx[1].params.get("draw"), Some(&ParamValue::Choice(3)));
    }

    #[test]
    fn a_preset_goes_on_in_one_undo_step_with_its_mix() {
        let mut st = demo();
        let photo = at_cursor(&st, 1);
        let before = edit::video_event(&st.doc.project, photo).unwrap().fx.len();
        let dreamy = FX_PRESETS.iter().find(|p| p.id == "fxpreset.dreamy").unwrap();
        apply(&mut st, &Target::Clips(vec![photo]), &Pick { chain: dreamy.plugins(), name: "Dreamy".into() });
        let e = edit::video_event(&st.doc.project, photo).unwrap();
        assert_eq!(e.fx.len(), before + 3);
        assert_eq!(e.fx[before + 1].plugin, "rveg.gaussian_blur");
        assert!((rveg_video::fx::mix_at(&e.fx[before + 1].params, Time::ZERO) - 0.35).abs() < 1e-6);
        assert_eq!(st.fx_target, Some(FxTarget::Event(photo)));
        st.doc.undo();
        assert_eq!(edit::video_event(&st.doc.project, photo).unwrap().fx.len(), before);
        // On a track and on the output.
        let track = st.doc.project.video_tracks[1].id;
        apply(&mut st, &Target::Track(track), &Pick { chain: dreamy.plugins(), name: "Dreamy".into() });
        assert_eq!(st.doc.project.video_tracks[1].fx.len(), 3);
        let output = st.doc.project.video_output_fx.len();
        apply(&mut st, &Target::Output, &Pick { chain: dreamy.plugins()[..1].to_vec(), name: "Glow".into() });
        assert_eq!(st.doc.project.video_output_fx.len(), output + 1);
    }

    /// "Keep one color" and "Change color" start with their eyedropper on the color to pick, as a
    /// chroma key does; a preset that chose its color does not.
    #[test]
    fn keeping_or_changing_a_color_starts_with_its_eyedropper() {
        use crate::color_ui::Pick as Dropper;
        let mut st = demo();
        let photo = at_cursor(&st, 1);
        let n = edit::video_event(&st.doc.project, photo).unwrap().fx.len();
        let bare = |id: &str| vec![PluginRef::with_defaults(st.rt.registry.video_fx(id).unwrap().info())];
        let (keep, change) = (bare("rveg.keep_color"), bare("rveg.change_color"));
        apply(&mut st, &Target::Clips(vec![photo]), &Pick { chain: keep, name: "Keep one color".into() });
        assert_eq!(st.pick, Some(Dropper::FxColor { target: FxTarget::Event(photo), index: n, param: "color" }));
        st.pick = None;
        apply(&mut st, &Target::Clips(vec![photo]), &Pick { chain: change, name: "Change color".into() });
        assert_eq!(st.pick, Some(Dropper::FxColor { target: FxTarget::Event(photo), index: n + 1, param: "from" }));
        st.pick = None;
        for id in ["fxpreset.keep_reds", "fxpreset.autumn_foliage", "fxpreset.red_accent"] {
            let preset = FX_PRESETS.iter().find(|p| p.id == id).unwrap();
            apply(&mut st, &Target::Clips(vec![photo]), &Pick { chain: preset.plugins(), name: id.into() });
            assert_eq!(st.pick, None, "{id}");
        }
    }

    #[test]
    fn the_preview_shows_an_audition_only_while_it_is_asked() {
        let mut st = demo();
        let pick = Pick { chain: FX_PRESETS[0].plugins(), name: "Warm".into() };
        st.fx_library.audition = Some((pick.clone(), 10));
        let (key, target, shown) = audition(&st, 11).expect("asked on the frame before");
        // Never a revision of the project, and another one for other effects.
        assert!(key >> 63 == 1 && target == Target::Clips(vec![at_cursor(&st, 1)]) && shown.name == "Warm");
        st.fx_library.audition = Some((Pick { chain: FX_PRESETS[1].plugins(), ..pick }, 11));
        assert_ne!(audition(&st, 11).unwrap().0, key);
        // Not asked again by the panel: over.
        assert!(audition(&st, 13).is_none());
    }
}
