//! Source viewer: a media opened in place of the project's preview, to look at it and choose what
//! is taken from it before it goes on the timeline.
//!
//! The media is rendered at its own size and frame rate, by the project's renderer: a project of
//! its own, with a single clip. Under the picture, a strip shows all of it (pictures and sound);
//! its in and out points are dragged there, or set while it plays (I and O). What is between them
//! is placed at the cursor, inserted, added at the end, dragged onto the timeline, or kept aside
//! as a part, as many times as wanted.
//!
//! While the viewer is shown, the playback keys (Space, J K L, arrows, I, O…) are its own. A click
//! on the timeline, or Esc, brings the project's preview back; the media stays one click away.

use std::sync::Arc;

use eframe::egui::{self, Align2, Color32, Key, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{FrameRate, Time, tr};
use rveg_engine::edit::DEFAULT_STILL_LENGTH;
use rveg_engine::pieces::{self, Piece};
use rveg_engine::{AudioEvent, Id, Project, ProjectSettings, Quality, Runtime, VideoEvent};

use crate::app::{MAX_SHUTTLE, Payload, SLOW_SHUTTLE, State, preview_step, speed_label};
use crate::keys::{self, Cmd};
use crate::{icons, theme};
use crate::full_screen::Seen;
use crate::gpu;
use crate::media_ui::{self, Item, MARK, Where};
use crate::photo::Shot;
use crate::playback::Playback;
use crate::preview::Preview;
use crate::timeline::CURSOR;
use crate::waves;

const RULER_H: f32 = 17.0;
const FILM_H: f32 = 42.0;
const WAVE_H: f32 = 30.0;
/// Without a picture, the sound takes its place in the strip.
const SOUND_H: f32 = 64.0;
/// Height of the two rows of buttons.
const BUTTONS_H: f32 = 68.0;
pub const TABS_H: f32 = 24.0;
/// Shortest span the strip zooms to (s).
const CLOSEST: f64 = 0.25;

/// The media opened: kept in the state, so that every panel can open one.
pub struct Source {
    pub item: Option<Item>,
    /// Shown in place of the project's preview.
    pub shown: bool,
    /// Where it is, in the media's time.
    pub at: Time,
    /// Moved by the user: the playback goes on from there.
    moved: bool,
    /// What is placed: its picture, its sound.
    pub video: bool,
    pub audio: bool,
    pub looped: bool,
    /// Span shown by the strip (s): from, length (0: everything).
    from: f64,
    span: f64,
    /// To play: from, and up to where.
    play: Option<(Time, Time)>,
}

impl Default for Source {
    fn default() -> Self {
        Source { item: None, shown: false, at: Time::ZERO, moved: false, video: true, audio: true, looped: false, from: 0.0, span: 0.0, play: None }
    }
}

/// Opens a media, or a part of one, in the viewer.
pub fn open(st: &mut State, item: Item) {
    let Some((media, _)) = media_ui::describe(&st.doc.project, item) else { return };
    let before = st.source.item.and_then(|i| media_ui::describe(&st.doc.project, i)).map(|d| d.0);
    let changed = st.source.item != Some(item);
    st.source.item = Some(item);
    st.source.shown = true;
    if !changed {
        return;
    }
    let start = range(st).map_or(Time::ZERO, |r| r.0);
    move_to(st, start);
    // A part of a long recording: the strip shows its surroundings, not the whole hour.
    let whole = st.rt.duration(media).map_or(0.0, Time::seconds);
    match (item, range(st)) {
        (Item::Part(_), Some((a, b))) if (b - a).seconds() * 8.0 < whole => {
            let length = (b - a).seconds();
            st.source.span = length * 4.0;
            st.source.from = (a.seconds() - length * 1.5).max(0.0);
        }
        _ if before != Some(media) => (st.source.from, st.source.span) = (0.0, 0.0),
        _ => {}
    }
}

/// Plays a passage of a media, which becomes its in and out points.
pub fn play(st: &mut State, media: Id, (a, b): (Time, Time)) {
    st.marks.insert(media, (a, b));
    let item = Item::Media(media);
    if st.source.item == Some(item) {
        st.source.shown = true;
        move_to(st, a);
    } else {
        open(st, item);
    }
    let length = (b - a).seconds();
    if length * 8.0 < st.rt.duration(media).map_or(0.0, Time::seconds) {
        (st.source.span, st.source.from) = (length * 2.0, (a.seconds() - length * 0.5).max(0.0));
    }
    st.source.play = Some((a, b));
}

/// Opens the media of a clip where the clip shows it, its in and out points on what it plays.
pub fn open_clip(st: &mut State, clip: Id) {
    let p = &st.doc.project;
    let media = rveg_engine::edit::video_event(p, clip).map(|e| e.media).or_else(|| rveg_engine::edit::audio_event(p, clip).map(|e| e.media));
    let Some(media) = media else { return };
    let used = pieces::used_parts(p, media).into_iter().find(|u| u.0 == clip || rveg_engine::edit::with_group(p, clip).contains(&u.0));
    if let Some(r) = used.and_then(|(_, a, b)| pieces::within((a, b), st.rt.duration(media))) {
        st.marks.insert(media, r);
    }
    st.source.item = None;
    open(st, Item::Media(media));
}

/// Length of what is shown: the media's, or for a still image or an endless generator, what it
/// lasts once placed.
fn length_of(rt: &Runtime, media: Id) -> Time {
    rt.duration(media).unwrap_or(DEFAULT_STILL_LENGTH)
}

fn rate_of(st: &State, media: Id) -> FrameRate {
    st.rt.video_format(media).map_or(st.doc.project.settings.frame_rate, |f| f.2)
}

fn media_of(st: &State) -> Option<Id> {
    media_ui::describe(&st.doc.project, st.source.item?).map(|d| d.0)
}

/// The in and out points: those of the part opened, otherwise those of the media.
pub fn range(st: &State) -> Option<(Time, Time)> {
    match st.source.item? {
        Item::Media(id) => st.marks.get(&id).copied(),
        Item::Part(id) => pieces::part(&st.doc.project, id).map(|(_, p)| (p.start, p.end)),
    }
}

/// Moves the in and out points (`None`: the whole media; a part always keeps some).
fn set_range(st: &mut State, to: Option<(Time, Time)>) {
    let to = to.filter(|(a, b)| b > a);
    match (st.source.item, to) {
        (Some(Item::Media(id)), Some(r)) => drop(st.marks.insert(id, r)),
        (Some(Item::Media(id)), None) => drop(st.marks.remove(&id)),
        (Some(Item::Part(id)), Some((a, b))) => {
            if let Some(p) = pieces::part_mut(&mut st.doc.project, id) {
                if (p.start, p.end) != (a, b) {
                    (p.start, p.end) = (a, b);
                    st.live(n_("Trim a part"));
                }
            }
        }
        _ => {}
    }
}

pub fn move_to(st: &mut State, t: Time) {
    let Some(media) = media_of(st) else { return };
    let (rate, length) = (rate_of(st, media), length_of(&st.rt, media));
    let last = (rate.frame_at(length - Time(1))).max(0);
    st.source.at = rate.time_of_frame(rate.frame_at(t.max(Time::ZERO)).clamp(0, last));
    st.source.moved = true;
}

/// The frame shown is the first one taken (I).
pub fn mark_in(st: &mut State) {
    let Some(media) = media_of(st).filter(|m| st.rt.duration(*m).is_some()) else { return };
    let rate = rate_of(st, media);
    // While it plays, the time falls between two frames.
    let (at, end) = (rate.time_of_frame(rate.frame_at(st.source.at)), length_of(&st.rt, media));
    let out = range(st).map(|r| r.1).filter(|b| *b > at).unwrap_or(end);
    set_range(st, Some((at, out)));
}

/// The frame shown is the last one taken (O).
pub fn mark_out(st: &mut State) {
    let Some(media) = media_of(st).filter(|m| st.rt.duration(*m).is_some()) else { return };
    let rate = rate_of(st, media);
    let after = rate.time_of_frame(rate.frame_at(st.source.at) + 1).min(length_of(&st.rt, media));
    let start = range(st).map(|r| r.0).filter(|a| *a < after).unwrap_or(Time::ZERO);
    set_range(st, Some((start, after)));
}

/// What the buttons and the drags place.
pub fn piece(st: &State) -> Option<Piece> {
    let piece = media_ui::piece_of(st, st.source.item?)?;
    Some(Piece { video: st.source.video, audio: st.source.audio, ..piece })
}

pub fn place(st: &mut State, to: Where) {
    if let Some(piece) = piece(st) {
        media_ui::place(st, &[piece], to);
    }
}

/// Keeps what is between the in and out points aside; the media stays open for the next one.
pub fn keep(st: &mut State) {
    let Some(media) = media_of(st) else { return };
    match range(st) {
        Some(r) => drop(media_ui::keep_part(st, media, r)),
        None => st.status = tr!("Choose an in point (I) and an out point (O) first").into(),
    }
}

/// The viewer's tabs, above the preview: the project, and the media opened.
pub fn tabs(ui: &mut egui::Ui, st: &mut State) {
    let Some((_, name)) = st.source.item.and_then(|i| media_ui::describe(&st.doc.project, i)) else { return };
    let part = matches!(st.source.item, Some(Item::Part(_)));
    ui.horizontal(|ui| {
        ui.set_height(TABS_H);
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.add_space(4.0);
        if theme::switch(ui, icons::PROJECT, tr!("Project"), !st.source.shown).on_hover_text(tr!("The project's preview (Esc, or a click on the timeline)")).clicked() {
            st.source.shown = false;
        }
        let short: String = if name.chars().count() > 40 { name.chars().take(39).chain(['…']).collect() } else { name };
        if theme::switch(ui, if part { icons::SCISSORS } else { icons::FILM }, &short, st.source.shown).on_hover_text(tr!("The media opened, to look at it and trim it")).clicked() {
            st.source.shown = true;
        }
        if theme::tool(ui, icons::CLOSE, tr!("Close this media")).clicked() {
            (st.source.item, st.source.shown) = (None, false);
        }
    });
}

/// What is being dragged on the strip.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Drag {
    #[default]
    None,
    Scrub,
    /// The in or the out point, this far (s) from the mouse.
    In(f64),
    Out(f64),
    /// Both points together, grabbed this far (s) after the in point.
    Both(f64),
}

/// What renders and plays the media opened (in the application, beside the project's own).
#[derive(Default)]
pub struct Viewer {
    preview: Option<Preview>,
    player: Option<Playback>,
    /// The project of the media opened, and what it was made from.
    alone: Option<(u64, Arc<Project>, Arc<Runtime>)>,
    /// Playback stops there.
    until: Time,
    /// K held with J or L.
    slow: bool,
    drag: Drag,
}

impl Viewer {
    pub fn is_playing(&self) -> bool {
        self.player.as_ref().is_some_and(Playback::is_playing)
    }

    fn speed(&self) -> f64 {
        self.player.as_ref().map_or(1.0, Playback::speed)
    }

    pub fn stop(&mut self) {
        if let Some(p) = &mut self.player {
            p.stop();
        }
    }

    /// A project with only this media, at its size and frame rate; made again when it changes.
    fn alone(&mut self, st: &State, media: Id) -> Option<(u64, Arc<Project>, Arc<Runtime>)> {
        use std::hash::{Hash, Hasher};
        let item = st.doc.project.media_item(media)?;
        let base = &st.doc.project.settings;
        let (width, height, frame_rate) = st.rt.video_format(media).unwrap_or((base.width, base.height, base.frame_rate));
        let (video, audio, length) = (st.rt.has_video(media), st.rt.audio(media), length_of(&st.rt, media));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (media, format!("{:?}{:?}", item.source, base.hdr), width, height, frame_rate, base.sample_rate, base.channels, length.0).hash(&mut h);
        // Opened again (a file replaced on the disk): another source.
        (Arc::as_ptr(&st.rt.video(media)) as *const () as usize, audio.as_ref().map(|a| Arc::as_ptr(a) as *const () as usize)).hash(&mut h);
        let key = h.finish();
        if self.alone.as_ref().is_none_or(|a| a.0 != key) {
            let mut p = Project::new(ProjectSettings { width, height, frame_rate, ..base.clone() });
            p.media = vec![item.clone()];
            if video {
                let id = p.new_id();
                p.add_video_track("V").add(VideoEvent::new(id, media, Time::ZERO, length));
            }
            for stream in st.rt.placed_sounds(media) {
                let id = p.new_id();
                p.add_audio_track("A").add(AudioEvent { stream, ..AudioEvent::new(id, media, Time::ZERO, length) });
            }
            self.alone = Some((key, Arc::new(p), st.rt.clone()));
        }
        self.alone.clone()
    }

    /// The media looked at and its picture, for the windows of the picture alone. `None`: there is none.
    pub fn seen(&mut self, ctx: &egui::Context, st: &State) -> Option<Seen> {
        let media = media_of(st)?;
        let (width, height, rate) = st.rt.video_format(media).unwrap_or((16, 9, rate_of(st, media)));
        let picture = self.preview.as_mut().filter(|_| st.rt.has_video(media)).and_then(|p| p.picture(ctx, rate.frame_at(st.source.at)));
        Some(Seen { pictures: vec![picture], size: vec2(width as f32, height as f32), at: st.source.at, length: length_of(&st.rt, media), rate, playing: self.is_playing() })
    }

    /// A photo of it.
    pub fn shot(&mut self, st: &State) -> Option<Shot> {
        let media = media_of(st).filter(|m| st.rt.has_video(*m))?;
        let (_, project, rt) = self.alone(st, media)?;
        let rate = project.settings.frame_rate;
        let name = project.media_item(media).map_or(String::new(), |m| std::path::Path::new(&m.name).file_stem().unwrap_or_default().to_string_lossy().into_owned());
        Some(Shot { frame: rate.frame_at(st.source.at), name: crate::photo::name(&name, rate, st.source.at), project, rt })
    }

    fn start(&mut self, st: &State, from: Time, speed: f64) {
        let Some((_, project, rt)) = media_of(st).and_then(|m| self.alone(st, m)) else { return };
        let player = self.player.get_or_insert_with(|| Playback::new(project.clone(), rt.clone()));
        player.update(project, rt);
        player.shuttle(from, speed);
    }

    /// Play or pause, where it is (from the start again once at the end).
    pub fn toggle(&mut self, st: &mut State) {
        if self.is_playing() {
            self.stop();
            return;
        }
        let Some(media) = media_of(st) else { return };
        let end = length_of(&st.rt, media);
        let last = end - rate_of(st, media).frame_duration().scale(1.5);
        let (a, b) = range(st).filter(|_| st.source.looped).unwrap_or((Time::ZERO, end));
        let from = if st.source.at >= last || (st.source.looped && !(a..b).contains(&st.source.at)) { a } else { st.source.at };
        st.source.play = Some((from, b));
    }

    /// Plays what is between the in and out points.
    fn play_range(st: &mut State) {
        let Some(media) = media_of(st) else { return };
        st.source.play = Some(range(st).unwrap_or((Time::ZERO, length_of(&st.rt, media))));
    }

    fn shuttle(&mut self, st: &mut State, direction: f64) {
        let current = if self.is_playing() { self.speed() } else { 0.0 };
        let speed = if current * direction > 0.0 && current.abs() >= 1.0 { (current.abs() * 2.0).min(MAX_SHUTTLE) * direction } else { direction };
        self.shuttle_at(st, speed);
    }

    fn shuttle_at(&mut self, st: &mut State, speed: f64) {
        let Some(media) = media_of(st) else { return };
        self.until = length_of(&st.rt, media);
        self.start(st, st.source.at, speed);
    }

    /// The keys of the viewer, taken before the project's shortcuts; `true` if it is shown.
    pub fn keys(&mut self, ctx: &egui::Context, st: &mut State) -> bool {
        if !st.source.shown || ctx.egui_wants_keyboard_input() || keys::held(ctx) {
            return false;
        }
        let Some(media) = media_of(st) else { return false };
        let (rate, length) = (rate_of(st, media), length_of(&st.rt, media));
        let step = |st: &mut State, n: i64| {
            let f = rate.frame_at(st.source.at) + n;
            move_to(st, rate.time_of_frame(f.max(0)));
        };
        let press = |key: Key, shift: bool, repeat: bool| -> usize {
            ctx.input_mut(|i| {
                let mut n = 0;
                i.events.retain(|e| match e {
                    egui::Event::Key { key: k, pressed: true, modifiers: m, repeat: r, .. } if *k == key && m.shift == shift && !m.ctrl && !m.command && !m.alt => {
                        n += usize::from(repeat || !*r);
                        false
                    }
                    _ => true,
                });
                n
            })
        };
        // Its own keys, then those that do here what they do on the timeline, then those that never
        // change: Space, the arrows, Home, End, Esc.
        for (cmd, to) in [(Cmd::SourcePlace, Where::Cursor), (Cmd::SourceInsert, Where::Insert), (Cmd::SourceEnd, Where::End)] {
            if keys::hit(ctx, cmd) {
                place(st, to);
            }
        }
        if keys::hit(ctx, Cmd::SourceKeep) {
            keep(st);
        }
        if keys::hit(ctx, Cmd::RegionIn) {
            mark_in(st);
        }
        if keys::hit(ctx, Cmd::RegionOut) {
            mark_out(st);
        }
        if keys::hit(ctx, Cmd::Loop) {
            st.source.looped ^= true;
        }
        if keys::hit(ctx, Cmd::ProjectStart) {
            move_to(st, Time::ZERO);
        }
        if keys::hit(ctx, Cmd::ProjectEnd) {
            move_to(st, length);
        }
        if press(Key::Space, false, false) + press(Key::Enter, false, false) > 0 || keys::hit(ctx, Cmd::PlayPause) || keys::hit(ctx, Cmd::PlayStop) {
            self.toggle(st);
        }
        if press(Key::Space, true, false) > 0 {
            Viewer::play_range(st);
        }
        if press(Key::Escape, false, false) > 0 {
            if self.is_playing() {
                self.stop();
            } else {
                st.source.shown = false;
            }
        }
        if let Some((a, b)) = range(st) {
            if press(Key::I, true, false) > 0 {
                move_to(st, a);
            }
            if press(Key::O, true, false) > 0 {
                move_to(st, b - Time(1));
            }
        }
        step_all(st, &step, press(Key::ArrowLeft, false, true), -1);
        step_all(st, &step, press(Key::ArrowRight, false, true), 1);
        let far = match keys::shift_arrow() {
            Cmd::FiveFramesRight => 5,
            Cmd::SecondRight => rate.fps().round() as i64,
            _ => 10,
        };
        step_all(st, &step, press(Key::ArrowLeft, true, true), -far);
        step_all(st, &step, press(Key::ArrowRight, true, true), far);
        if press(Key::Home, false, false) > 0 {
            move_to(st, Time::ZERO);
        }
        if press(Key::End, false, false) > 0 {
            move_to(st, length);
        }
        // J K L, as on the timeline: faster with each press; K held with J or L: slow motion.
        let (k, j, l) = ctx.input(|i| (i.key_down(Key::K), i.key_down(Key::J), i.key_down(Key::L)));
        let (pk, pj, pl) = (press(Key::K, false, false), press(Key::J, false, false), press(Key::L, false, false));
        if k && (j || l) {
            let speed = if l { SLOW_SHUTTLE } else { -SLOW_SHUTTLE };
            if !self.is_playing() || self.speed() != speed {
                self.shuttle_at(st, speed);
            }
            self.slow = true;
        } else if std::mem::take(&mut self.slow) || pk > 0 {
            self.stop();
        } else if pl > 0 {
            self.shuttle(st, 1.0);
        } else if pj > 0 {
            self.shuttle(st, -1.0);
        }
        true
    }

    /// Follows the playback; `busy`: the project (or a sound of a library) plays. Once per frame.
    pub fn tick(&mut self, ctx: &egui::Context, st: &mut State, busy: bool) {
        let Some(media) = media_of(st) else {
            (st.source.item, st.source.shown) = (None, false);
            self.stop();
            return;
        };
        if !st.source.shown || busy {
            self.stop();
            st.source.play = None;
        }
        if let Some((from, until)) = st.source.play.take() {
            self.until = until;
            st.source.at = from;
            self.start(st, from, 1.0);
        } else if self.is_playing() {
            let speed = self.speed();
            if st.source.moved {
                self.until = length_of(&st.rt, media).max(self.until);
                self.start(st, st.source.at, speed);
            } else {
                let t = self.player.as_ref().map_or(Time::ZERO, Playback::position);
                let end = self.until.min(length_of(&st.rt, media));
                let last = rate_of(st, media).frame_duration();
                if speed > 0.0 && t >= end {
                    if st.source.looped {
                        let from = range(st).filter(|r| r.1 == self.until).map_or(Time::ZERO, |r| r.0);
                        self.start(st, from, speed);
                    } else {
                        self.stop();
                        st.source.at = (end - last).max(Time::ZERO);
                    }
                } else if speed < 0.0 && t <= Time::ZERO {
                    self.stop();
                    st.source.at = Time::ZERO;
                } else {
                    st.source.at = t.max(Time::ZERO);
                }
            }
            ctx.request_repaint();
        }
        st.source.moved = false;
    }

    /// The picture, the strip and the buttons, in place of the project's preview.
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State, gpu: &gpu::Shared, quality: Quality) {
        let Some(media) = media_of(st) else { return };
        let ctx = ui.ctx().clone();
        let (rate, length) = (rate_of(st, media), length_of(&st.rt, media));
        let has_length = st.rt.duration(media).is_some();
        let (has_video, has_audio) = (st.rt.has_video(media), st.rt.has_audio(media));
        let strip_h = if has_length { RULER_H + if has_video { FILM_H + if has_audio { WAVE_H } else { 0.0 } } else { SOUND_H } } else { 0.0 };
        let avail = ui.available_rect_before_wrap();
        let (area, resp) = ui.allocate_exact_size(vec2(avail.width(), (avail.height() - strip_h - BUTTONS_H).max(40.0)), Sense::click_and_drag());
        ui.painter().rect_filled(area, 0.0, theme::STAGE);

        let alone = self.alone(st, media);
        if let (true, Some((key, project, rt))) = (has_video, alone) {
            let preview = self.preview.get_or_insert_with(|| Preview::new(&ctx, gpu.clone()));
            preview.set_content(key, quality, true, || (project, rt));
            let now = rate.frame_at(st.source.at);
            let playing = self.player.as_ref().is_some_and(Playback::is_playing);
            let speed = self.player.as_ref().map_or(1.0, Playback::speed);
            let frames: Vec<i64> = if playing {
                let step = preview_step(rate, speed);
                let (base, dir) = (now.div_euclid(step) * step, if speed < 0.0 { -1 } else { 1 });
                let last = rate.frame_at(length - Time(1));
                (0..24).map(|k| base + dir * k * step).filter(|f| (0..=last).contains(f)).collect()
            } else {
                vec![now]
            };
            let used = if playing { crate::app::preview_use(rate, speed) } else { crate::preview::Use::Still };
            preview.request(&ctx, &frames, used);
            let (w, h, _) = st.rt.video_format(media).unwrap_or((16, 9, rate));
            let k = (area.width() / w as f32).min(area.height() / h as f32);
            let img = Rect::from_center_size(area.center(), vec2(w as f32 * k, h as f32 * k));
            match preview.texture(&ctx, now).map(crate::direct::Shown::id) {
                Some(tex) => drop(ui.painter().image(tex, img, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE)),
                None => drop(media_ui::paint_frame(&ctx, st.media.thumbs(), ui.painter(), img, &st.rt.video(media), st.source.at)),
            }
        } else if let Some(wave) = st.rt.audio(media).and_then(|a| waves::get(&ctx, &a)) {
            // A sound: its waveform around the cursor.
            let span = 4.0f64.min(length.seconds());
            let from = (st.source.at.seconds() - span / 2.0).clamp(0.0, (length.seconds() - span).max(0.0));
            let rect = area.shrink2(vec2(10.0, area.height() * 0.2));
            waves::paint(ui.painter(), rect, &wave, (from, from + span), theme::AUDIO);
            let x = rect.left() + ((st.source.at.seconds() - from) / span.max(1e-6)) as f32 * rect.width();
            ui.painter().vline(x, rect.y_range(), Stroke::new(2.0, CURSOR));
        } else {
            let text = st.rt.error(media).map_or_else(|| tr!("Reading…").to_owned(), str::to_owned);
            ui.painter().text(area.center(), Align2::CENTER_CENTER, text, theme::font(14.0), theme::BAD);
        }
        // From the picture to the timeline.
        if resp.dragged() {
            if let (Some(piece), Some((_, name))) = (piece(st), st.source.item.and_then(|i| media_ui::describe(&st.doc.project, i))) {
                media_ui::drag_label(&ctx, &name);
                resp.dnd_set_drag_payload(Payload::Media(vec![(name, piece)]));
            }
        } else if resp.clicked() {
            self.toggle(st);
        }
        resp.on_hover_cursor(egui::CursorIcon::Grab);

        if has_length {
            self.strip(ui, st, media, rate, length, strip_h);
        }
        ui.add_space(4.0);
        self.buttons(ui, st, media, rate, length, has_length);
    }

    /// The whole media (or a zoomed span of it): time, pictures, sound, in and out points.
    fn strip(&mut self, ui: &mut egui::Ui, st: &mut State, media: Id, rate: FrameRate, length: Time, height: f32) {
        let ctx = ui.ctx().clone();
        let total = length.seconds().max(1e-6);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::FIELD);
        let lane = Rect::from_min_max(rect.min + vec2(8.0, 0.0), rect.max - vec2(8.0, 0.0));

        // Wheel: zoom around the mouse; Shift + wheel: along. While playing, the page turns.
        let closest = CLOSEST.min(total);
        let mut span = if st.source.span <= 0.0 { total } else { st.source.span.clamp(closest, total) };
        let mut from = st.source.from;
        if let Some(p) = resp.hover_pos() {
            let (delta, shift) = ui.input(|i| (i.smooth_scroll_delta, i.modifiers.shift));
            let along = if shift { delta.x + delta.y } else { delta.x };
            if !shift && delta.y != 0.0 {
                let x = f64::from((p.x - lane.left()) / lane.width());
                let around = from + x * span;
                span = (span * f64::from((-delta.y * 0.006).exp())).clamp(closest, total);
                from = around - x * span;
            } else if along != 0.0 {
                from -= f64::from(along / lane.width()) * span;
            }
        }
        if self.is_playing() && self.drag == Drag::None {
            let t = st.source.at.seconds();
            if t < from || t > from + span {
                from = t - span * 0.05;
            }
        }
        from = from.clamp(0.0, (total - span).max(0.0));
        (st.source.from, st.source.span) = (from, if span >= total * 0.999 { 0.0 } else { span });
        let x_of = |t: f64| lane.left() + ((t - from) / span) as f32 * lane.width();
        let t_of = |x: f32| from + f64::from((x - lane.left()) / lane.width()) * span;

        // Pictures, then sound.
        let ruler = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + RULER_H));
        let has_video = st.rt.has_video(media);
        let film = Rect::from_min_max(pos2(lane.left(), ruler.bottom()), pos2(lane.right(), ruler.bottom() + if has_video { FILM_H } else { 0.0 }));
        if has_video {
            let src = st.rt.video(media);
            let (w, h) = src.size();
            let one = (film.height() * w.max(1) as f32 / h.max(1) as f32).clamp(24.0, 160.0);
            // On a grid of the media: zooming or moving along does not change every picture.
            let step = 2f64.powf((f64::from(one / lane.width()) * span).log2().ceil());
            let drawn_w = (step / span) as f32 * lane.width();
            let clip = painter.with_clip_rect(film);
            for k in (from / step).floor() as i64..=((from + span) / step).ceil() as i64 {
                let t = k as f64 * step;
                if t >= total {
                    break;
                }
                let cell = Rect::from_min_size(pos2(x_of(t), film.top()), vec2(drawn_w.min(one), film.height()));
                media_ui::paint_frame(&ctx, st.media.thumbs(), &clip, cell, &src, Time::from_seconds(t));
                if drawn_w > one * 1.05 {
                    // The room left before the next one: the same picture again, dimmed.
                    let rest = Rect::from_min_size(cell.min + vec2(one, 0.0), vec2(one, film.height()));
                    let clip = clip.with_clip_rect(Rect::from_min_max(rest.min, pos2(cell.left() + drawn_w, film.bottom())).intersect(film));
                    media_ui::paint_frame(&ctx, st.media.thumbs(), &clip, rest, &src, Time::from_seconds(t + step / 2.0));
                }
            }
        }
        if let Some(wave) = st.rt.audio(media).and_then(|a| waves::get(&ctx, &a)) {
            let area = Rect::from_min_max(pos2(lane.left(), film.bottom() + 1.0), lane.max);
            waves::paint(&painter, area, &wave, (from, from + span), theme::AUDIO);
        }

        // What the timeline already uses, in green under the time.
        for (_, a, b) in pieces::used_parts(&st.doc.project, media) {
            let r = Rect::from_min_max(pos2(x_of(a.seconds()), ruler.bottom() - 3.0), pos2(x_of(b.seconds()).max(x_of(a.seconds()) + 2.0), ruler.bottom() - 1.0));
            painter.rect_filled(r.intersect(lane), 0.0, Color32::from_rgb(110, 200, 130));
        }
        self.ruler(ui, &painter, st, media, rate, ruler, (from, span), &x_of);

        // The in and out points.
        let marks = range(st);
        let hover = resp.hover_pos().filter(|_| self.drag == Drag::None);
        let near = |t: Time, p: egui::Pos2| (p.x - x_of(t.seconds())).abs() <= 7.0;
        let bar = |p: egui::Pos2| p.y < ruler.bottom();
        let aim = |p: egui::Pos2| match marks {
            // Close together, the nearest one.
            Some((a, b)) if near(a, p) && (!near(b, p) || p.x < x_of((a.seconds() + b.seconds()) / 2.0)) => Drag::In(a.seconds() - t_of(p.x)),
            Some((_, b)) if near(b, p) => Drag::Out(b.seconds() - t_of(p.x)),
            Some((a, b)) if bar(p) && p.x > x_of(a.seconds()) && p.x < x_of(b.seconds()) => Drag::Both(t_of(p.x) - a.seconds()),
            _ => Drag::Scrub,
        };
        let part_under = |p: egui::Pos2| {
            let t = Time::from_seconds(t_of(p.x));
            st.doc.project.media_item(media).and_then(|m| m.parts.iter().filter(|q| bar(p) && st.source.item != Some(Item::Part(q.id)) && q.start <= t && t < q.end).min_by_key(|q| q.end - q.start)).map(|q| q.id)
        };
        let clicked_part = resp.clicked().then(|| resp.interact_pointer_pos().and_then(part_under)).flatten();
        if ui.input(|i| i.pointer.primary_pressed()) && resp.is_pointer_button_down_on() {
            self.drag = resp.interact_pointer_pos().map_or(Drag::None, aim);
            // A click there opens the part under the mouse.
            if matches!(self.drag, Drag::Both(_)) {
                crate::grip::body(&resp);
            }
        }
        let shape = match (self.drag, hover.map(aim)) {
            (Drag::In(_) | Drag::Out(_), _) | (_, Some(Drag::In(_) | Drag::Out(_))) => Some(egui::CursorIcon::ResizeHorizontal),
            (Drag::Both(_), _) => Some(egui::CursorIcon::Grabbing),
            (_, Some(Drag::Both(_))) => Some(egui::CursorIcon::Grab),
            _ => None,
        };
        if let Some(icon) = shape {
            ctx.set_cursor_icon(icon);
        }
        let down = resp.is_pointer_button_down_on();
        if let (true, Some(p)) = (down, resp.interact_pointer_pos()) {
            let t = Time::from_seconds(t_of(p.x).clamp(0.0, total));
            let grid = |t: Time| rate.time_of_frame((t.seconds() * rate.fps()).round() as i64).clamp(Time::ZERO, length);
            let one = rate.frame_duration();
            // Exactly where it was as long as the mouse has not moved.
            let moved = ui.input(|i| i.pointer.press_origin()) != Some(p);
            let edge = |beside: f64| {
                let t = Time::from_seconds((t_of(p.x) + beside).clamp(0.0, total));
                if moved { grid(t) } else { t }
            };
            match (self.drag, marks) {
                (Drag::Scrub, _) => move_to(st, t),
                (Drag::In(beside), Some((_, b))) => {
                    let a = edge(beside).min(b - one).max(Time::ZERO);
                    set_range(st, Some((a, b)));
                    move_to(st, a);
                }
                (Drag::Out(beside), Some((a, _))) => {
                    let b = edge(beside).max(a + one).min(length);
                    set_range(st, Some((a, b)));
                    move_to(st, b - Time(1));
                }
                (Drag::Both(grab), Some((a, b))) if resp.dragged() => {
                    let start = grid(Time::from_seconds((t_of(p.x) - grab).max(0.0))).min(length - (b - a));
                    set_range(st, Some((start, start + (b - a))));
                    move_to(st, start);
                }
                _ => {}
            }
        } else {
            self.drag = Drag::None;
        }
        if let Some(id) = clicked_part {
            open(st, Item::Part(id));
        }
        if let Some((a, b)) = range(st) {
            let (xa, xb) = (x_of(a.seconds()), x_of(b.seconds()));
            let shade = Color32::from_black_alpha(150);
            let body = Rect::from_min_max(pos2(rect.left(), ruler.bottom()), rect.max);
            painter.rect_filled(Rect::from_min_max(body.min, pos2(xa.max(body.left()), body.bottom())), 0.0, shade);
            painter.rect_filled(Rect::from_min_max(pos2(xb.min(body.right()), body.top()), body.max), 0.0, shade);
            painter.rect_stroke(Rect::from_min_max(pos2(xa, body.top()), pos2(xb, body.bottom())), 0.0, Stroke::new(1.5, MARK), StrokeKind::Inside);
            painter.rect_filled(Rect::from_min_max(pos2(xa, ruler.top() + 1.0), pos2(xb, ruler.top() + 4.0)), 0.0, MARK);
            for (x, dir) in [(xa, 1.0), (xb, -1.0)] {
                let grip = Rect::from_two_pos(pos2(x, body.top()), pos2(x + dir * 5.0, body.bottom()));
                painter.rect_filled(grip, 1.0, MARK);
                painter.vline(grip.center().x, body.center().y - 6.0..=body.center().y + 6.0, Stroke::new(1.0, Color32::from_rgb(90, 60, 10)));
            }
        }
        let x = x_of(st.source.at.seconds());
        theme::playhead(&painter, x, rect.y_range(), self.drag == Drag::Scrub, None);
        // On the times only: elsewhere it would hide the pictures.
        if resp.is_pointer_button_down_on() || !resp.hover_pos().is_some_and(bar) {
            return;
        }
        resp.on_hover_text_at_pointer(tr!("Click or drag: move through the media · drag the yellow edges: what is taken · wheel: zoom · Shift + wheel: along"));
    }

    /// Times, and the parts kept from this media.
    #[allow(clippy::too_many_arguments)]
    fn ruler(&self, ui: &egui::Ui, painter: &egui::Painter, st: &State, media: Id, rate: FrameRate, ruler: Rect, (from, span): (f64, f64), x_of: &dyn Fn(f64) -> f32) {
        painter.rect_filled(ruler, 0.0, theme::BAR);
        const STEPS: [f64; 15] = [0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0];
        let least = span * 78.0 / f64::from(ruler.width().max(1.0));
        let step = STEPS.into_iter().find(|s| *s >= least).unwrap_or(7200.0);
        for k in (from / step).ceil() as i64..=((from + span) / step).floor() as i64 {
            let t = k as f64 * step;
            let x = x_of(t);
            theme::vline(painter, x, (ruler.bottom() - 6.0..=ruler.bottom()).into(), 1.0, theme::FAINT);
            let label = if step < 1.0 { rate.timecode(Time::from_seconds(t))[3..].to_owned() } else if t >= 3600.0 { format!("{}:{:02}:{:02}", t as u64 / 3600, t as u64 / 60 % 60, t as u64 % 60) } else { format!("{}:{:02}", t as u64 / 60, t as u64 % 60) };
            painter.text(pos2(x + 3.0, ruler.bottom() - 2.0), Align2::LEFT_BOTTOM, label, theme::digits(9.5), theme::DIM);
        }
        let Some(m) = st.doc.project.media_item(media) else { return };
        for part in &m.parts {
            let (x0, x1) = (x_of(part.start.seconds()), x_of(part.end.seconds()));
            let r = Rect::from_min_max(pos2(x0 + 0.5, ruler.top()), pos2((x1 - 0.5).max(x0 + 2.0), ruler.top() + 5.0));
            let open = st.source.item == Some(Item::Part(part.id));
            let hot = ui.rect_contains_pointer(Rect::from_min_max(r.min, pos2(r.right(), ruler.bottom())));
            painter.rect_filled(r, 1.0, if open || hot { MARK } else { theme::faded(MARK, 0.55) });
        }
    }

    fn buttons(&mut self, ui: &mut egui::Ui, st: &mut State, media: Id, rate: FrameRate, length: Time, has_length: bool) {
        let marks = range(st);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add_space(theme::MARGIN);
            let playing = self.is_playing();
            if theme::transport(ui, icons::TO_START, false, tr!("To the in point (Shift+I)")).clicked() {
                move_to(st, marks.map_or(Time::ZERO, |r| r.0));
            }
            if theme::transport(ui, if playing { icons::PAUSE } else { icons::PLAY }, false, tr!("Play / pause (Space, or a click on the picture)")).clicked() {
                self.toggle(st);
            }
            if theme::transport(ui, icons::TO_END, false, tr!("To the out point (Shift+O)")).clicked() {
                move_to(st, marks.map_or(length, |r| r.1) - Time(1));
            }
            if theme::transport(ui, icons::LOOP, st.source.looped, &keys::with_key(tr!("Loop what is between the in and out points"), Cmd::Loop)).clicked() {
                st.source.looped ^= true;
            }
            ui.label(RichText::new(rate.timecode(st.source.at)).font(theme::digits(17.0)).color(CURSOR));
            if playing && self.speed() != 1.0 {
                ui.label(RichText::new(icons::with(if self.speed() < 0.0 { icons::BACKWARD } else { icons::FORWARD }, speed_label(self.speed()))).color(theme::ACCENT));
            }
            ui.add_space(6.0);
            if has_length {
                if theme::transport(ui, icons::MARK_IN, false, "").on_hover_text(keys::with_key(tr!("In point: the frame shown is the first one taken"), Cmd::RegionIn)).clicked() {
                    mark_in(st);
                }
                if theme::transport(ui, icons::MARK_OUT, false, "").on_hover_text(keys::with_key(tr!("Out point: the frame shown is the last one taken"), Cmd::RegionOut)).clicked() {
                    mark_out(st);
                }
                if marks.is_some() && matches!(st.source.item, Some(Item::Media(_))) && theme::transport(ui, icons::CLOSE, false, "").on_hover_text(tr!("Take the whole media again")).clicked() {
                    set_range(st, None);
                }
                let (a, b) = marks.unwrap_or((Time::ZERO, length));
                ui.label(RichText::new(rate.timecode(b - a)).monospace().color(if marks.is_some() { MARK } else { theme::DIM }))
                    .on_hover_text(tr!("Length of what is taken: from {from} to {to}", from = rate.timecode(a), to = rate.timecode(b)));
                // Without room for its name, its icon alone.
                let full = icons::with(icons::SCISSORS, tr!("Keep this part"));
                let wide = ui.painter().layout_no_wrap(full.clone(), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x + ui.spacing().button_padding.x * 2.0;
                let text = if wide <= ui.available_width() { full } else { icons::SCISSORS.to_owned() };
                if ui.add_enabled(marks.is_some(), egui::Button::new(text)).on_hover_text(keys::with_key(tr!("Kept under the media, ready to be placed; then choose the next one"), Cmd::SourceKeep)).clicked() {
                    keep(st);
                }
            } else {
                ui.label(theme::note(tr!("No length of its own: it lasts {n} s once placed", n = DEFAULT_STILL_LENGTH.seconds())));
            }
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add_space(theme::MARGIN);
            if st.rt.has_video(media) && st.rt.has_audio(media) {
                // At least one of the two.
                let (mut v, mut a) = (st.source.video, st.source.audio);
                if theme::toggle(ui, icons::FILM, v, tr!("Place its picture")).clicked() {
                    v ^= true;
                    a |= !v;
                }
                if theme::toggle(ui, icons::SPEAKER, a, tr!("Place its sound")).clicked() {
                    a ^= true;
                    v |= !a;
                }
                (st.source.video, st.source.audio) = (v, a);
                if crate::clip_sounds::has_several(&st.rt, media) {
                    let count = format!("{}/{} {}", st.rt.placed_sounds(media).len(), st.rt.sounds(media).len(), icons::CHEVRON_DOWN);
                    let r = ui.menu_button(count, |ui| {
                        ui.set_min_width(160.0);
                        let rt = st.rt.clone();
                        if let Some(sounds) = crate::clip_sounds::choice(ui, &rt, media) {
                            crate::clip_sounds::choose(st, media, sounds);
                        }
                    });
                    r.response.on_hover_text(tr!("The sounds of the recording that come with it"));
                }
                ui.add_space(4.0);
            }
            for (to, text, help) in [
                (Where::Cursor, tr!("Place at the cursor"), keys::with_key(tr!("On the timeline, at the project's cursor, which then goes to its end"), Cmd::SourcePlace)),
                (Where::Insert, tr!("Insert"), keys::with_key(tr!("At the project's cursor, pushing what follows"), Cmd::SourceInsert)),
                (Where::End, tr!("Add at the end"), keys::with_key(tr!("After the last clip of the track"), Cmd::SourceEnd)),
            ] {
                if ui.button(text).on_hover_text(help).clicked() {
                    place(st, to);
                }
            }
            if st.media.can_find_shots(st, media)
                && ui.button(tr!("Find the shots")).on_hover_text(tr!("Looks for the cuts of this video, and keeps each shot as a part under it")).clicked() {
                    let ctx = ui.ctx().clone();
                    media_ui::find_shots(st, &ctx, media);
                }
            ui.add(egui::Label::new(theme::note(tr!("or drag the picture onto the timeline"))).truncate());
        });
    }
}

fn step_all(st: &mut State, step: &dyn Fn(&mut State, i64), times: usize, n: i64) {
    for _ in 0..times {
        step(st, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::{Document, MediaSource, edit};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// The "countdown" video of the demo's generators is endless: a sound of a second or so.
    fn state() -> (State, Id) {
        let mut p = Project::new(ProjectSettings { frame_rate: FrameRate::FPS_25, ..Default::default() });
        let sound = rveg_audio::sounds::library().into_iter().find(|s| s.id == "sfx.noise_riser").expect("riser");
        let id = p.add_media("Riser", MediaSource::AudioGenerator { generator: sound.generator });
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        assert!(st.rt.duration(id).unwrap() > s(0.6));
        (st, id)
    }

    #[test]
    fn in_and_out_points_take_whole_frames() {
        let (mut st, id) = state();
        open(&mut st, Item::Media(id));
        assert!(st.source.shown && range(&st).is_none());
        move_to(&mut st, s(0.21));
        assert_eq!(st.source.at, s(0.2));
        mark_in(&mut st);
        assert_eq!(range(&st), Some((s(0.2), st.rt.duration(id).unwrap())));
        // The frame shown is the last one taken.
        move_to(&mut st, s(0.4));
        mark_out(&mut st);
        assert_eq!(range(&st), Some((s(0.2), s(0.44))));
        // While playing: the frame on screen, whole.
        st.source.at = s(0.217);
        mark_in(&mut st);
        assert_eq!(range(&st), Some((s(0.2), s(0.44))));
        // An in point after the out point: up to the end again.
        move_to(&mut st, s(0.48));
        mark_in(&mut st);
        assert_eq!(range(&st), Some((s(0.48), st.rt.duration(id).unwrap())));
        // None of this is in the history, but it is to be saved.
        assert!(st.doc.history.is_empty());
        move_to(&mut st, s(99.0));
        assert!(st.source.at < st.rt.duration(id).unwrap());
    }

    #[test]
    fn a_part_is_trimmed_in_the_project_and_a_clip_finds_its_source() {
        let (mut st, id) = state();
        st.marks.insert(id, (s(0.2), s(0.4)));
        open(&mut st, Item::Media(id));
        keep(&mut st);
        let part = st.doc.project.media[0].parts[0].id;
        assert_eq!(st.source.item, Some(Item::Media(id)), "ready for the next one");
        open(&mut st, Item::Part(part));
        assert_eq!((st.source.at, range(&st)), (s(0.2), Some((s(0.2), s(0.4)))));
        move_to(&mut st, s(0.24));
        mark_in(&mut st);
        assert_eq!((range(&st), st.marks[&id]), (Some((s(0.24), s(0.4))), (s(0.2), s(0.4))));
        assert!(st.live_label.is_some(), "a step of the history once the gesture is over");
        place(&mut st, Where::Cursor);
        let clip = st.selection[0];
        let e = edit::audio_event(&st.doc.project, clip).unwrap();
        assert_eq!((e.take_offset, e.length), (s(0.24), s(0.4) - s(0.24)));
        st.marks.clear();
        open_clip(&mut st, clip);
        assert_eq!((st.source.item, range(&st), st.source.at), (Some(Item::Media(id)), Some((s(0.24), s(0.4))), s(0.24)));
    }
}
