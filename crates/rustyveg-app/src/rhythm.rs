//! The beat of the music and what is edited on it: finding it (on a separate thread), correcting
//! it, the speed ramps of a clip (over the clip or on the beat), cutting clips and laying them on
//! the beat.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use eframe::egui::{self, Color32, CursorIcon, Pos2, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::{decimal, n_, tr};
use rveg_core::{Envelope, Time, tr, trn};
use rveg_engine::beats::{self, Beats, Every, Lengths, MAX_BPM, MIN_BPM};
use rveg_engine::speed::{self, SPEED_PRESETS, SpeedOptions, SpeedPreset};
use rveg_engine::{Id, Project, Resample, Runtime, edit};

use crate::app::State;
use crate::theme;

/// Search for the beat of a media, in progress.
struct Job {
    media: Id,
    rx: Receiver<Option<Beats>>,
}

/// What the ramps panel remembers from one frame (and one clip) to the next.
#[derive(Default)]
pub struct Rhythm {
    /// Media to listen to, started at the end of the frame.
    request: Option<(Id, Option<usize>)>,
    job: Option<Job>,
    pub options: SpeedOptions,
    /// Clips that got a ramp here.
    applied: HashMap<Id, Applied>,
}

/// A ready-made ramp given to a clip.
struct Applied {
    preset: &'static str,
    /// The envelope it gave (changed by hand since, it no longer counts).
    curve: Envelope<f64>,
    /// The length of the clip then, and that of a frame.
    length: Time,
    frame: Time,
    /// The seconds of media the clip went through before it, and with it.
    through: f64,
    with: f64,
}

impl Rhythm {
    /// Asks for the beat of a media: in one of its sounds, or in all it plays.
    pub fn listen(&mut self, media: Id, stream: Option<usize>) {
        self.request = Some((media, stream));
    }

    fn listening(&self, media: Id) -> bool {
        self.request.is_some_and(|r| r.0 == media) || self.job.as_ref().is_some_and(|j| j.media == media)
    }

    /// The ramp a clip has, if it still is as it was made, or moved with the edges of its clip since.
    fn ramp_of(&self, id: Id, velocity: Option<&Envelope<f64>>, length: Time) -> Option<&Applied> {
        let (a, now) = (self.applied.get(&id)?, velocity?);
        let same = |then: &Envelope<f64>| {
            let near = |x: Time, y: Time| (x - y).seconds().abs() < 1e-5;
            then.keys().len() == now.keys().len() && then.keys().iter().zip(now.keys()).all(|(x, y)| x.value == y.value && x.curve == y.curve && near(x.time, y.time))
        };
        // Trimmed (its points moved, or stayed where they were), or stretched in time.
        let trimmed = edit::moved_with_edges(&a.curve, a.length, length, a.frame);
        let factor = length.seconds() / a.length.seconds();
        (factor > 0.0 && (same(&a.curve) || same(&trimmed) || same(&a.curve.stretched(factor)))).then_some(a)
    }

    /// [`Rhythm::ramp_of`] a clip of the project: which one, and the seconds of media the clip would
    /// go through without it.
    fn ramp_in(&self, p: &Project, id: Id) -> Option<(&'static str, f64)> {
        let (start, end, _) = edit::span(p, id)?;
        let a = self.ramp_of(id, edit::velocity(p, id), end - start)?;
        let kept = if a.with.abs() > 1e-9 { a.through / a.with } else { 1.0 };
        Some((a.preset, speed::advance(p, id)? * kept))
    }

    /// Gives the clips the ramp `preset`; returns how many took it.
    fn ramp(&mut self, p: &mut Project, ids: &[Id], preset: &'static SpeedPreset) -> usize {
        let mut done = 0;
        for id in ids {
            // Another ramp tried on the same clip: its ends are those from before the first one.
            let known = self.ramp_in(p, *id).map(|(_, through)| through);
            let through = known.or_else(|| speed::advance(p, *id)).unwrap_or(0.0);
            if speed::apply(p, *id, preset, &self.options, through) {
                if let (Some(curve), Some((start, end, _)), Some(with)) = (edit::velocity(p, *id).cloned(), edit::span(p, *id), speed::advance(p, *id)) {
                    self.applied.insert(*id, Applied { preset: preset.id, curve, length: end - start, frame: p.settings.frame_rate.frame_duration(), through, with });
                }
                done += 1;
            }
        }
        done
    }
}

/// Whether the project has music whose beat is known.
pub fn has_beat(p: &Project) -> bool {
    p.audio_tracks.iter().flat_map(|t| &t.events).any(|e| p.media_item(e.media).is_some_and(|m| m.beats.is_some()))
}

/// The music to listen to when a beat is needed: the media of the longest audio clip, one
/// without a picture if possible.
fn music(p: &Project, rt: &Runtime) -> Option<Id> {
    p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| rt.has_audio(e.media)).max_by_key(|e| (!rt.has_video(e.media), e.length)).map(|e| e.media)
}

fn media_name(p: &Project, media: Id) -> String {
    p.media_item(media).map_or_else(|| "?".to_owned(), |m| m.name.clone())
}

/// The part of a media to listen to: all of it, or what the timeline plays of an endless one.
fn part(p: &Project, rt: &Runtime, media: Id) -> (Time, Time) {
    let audio = rt.audio(media).and_then(|a| a.duration());
    if let Some(d) = audio {
        return (Time::ZERO, d);
    }
    let events = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media);
    let longest = events.max_by_key(|e| e.length);
    longest.map_or((Time::ZERO, Time::from_seconds(60.0)), |e| e.played())
}

/// Starts the search asked for and stores its result. Called at the end of each frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    if st.rhythm.job.is_none() {
        if let Some((media, stream)) = st.rhythm.request.take() {
            let Some(src) = stream.map_or_else(|| st.rt.audio(media), |s| st.rt.sound(media, s)) else { return };
            let (from, to) = part(&st.doc.project, &st.rt, media);
            let (tx, rx) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Beats::detect(src.as_ref(), from, to));
                ctx.request_repaint();
            });
            st.status = tr!("Listening to “{name}”…", name = media_name(&st.doc.project, media));
            st.rhythm.job = Some(Job { media, rx });
        }
    }
    let Some(job) = st.rhythm.job.take() else { return };
    match job.rx.try_recv() {
        Err(TryRecvError::Empty) => {
            st.rhythm.job = Some(job);
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        Err(TryRecvError::Disconnected) => found(st, job.media, None),
        Ok(beats) => found(st, job.media, beats),
    }
}

fn found(st: &mut State, media: Id, beats: Option<Beats>) {
    let name = media_name(&st.doc.project, media);
    let Some(b) = beats else {
        st.status = tr!("No clear beat in “{name}”: a voice or an ambience has none, and less than a few seconds are not enough", name = name);
        return;
    };
    let bpm = tempo_text(b.bpm);
    st.doc.edit(n_("Find the beat"), |p| {
        if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
            m.beats = Some(b);
        }
    });
    st.status = tr!("Beat of “{name}”: {bpm} BPM. Cuts, clips and velocity points now snap to it", name = name, bpm = bpm);
}

/// Finds the beat of the first music right away (automatic captures).
pub fn find_now(st: &mut State) {
    if let Some((media, src)) = music(&st.doc.project, &st.rt).and_then(|m| Some((m, st.rt.audio(m)?))) {
        let (from, to) = part(&st.doc.project, &st.rt, media);
        found(st, media, Beats::detect(src.as_ref(), from, to));
    }
}

fn tempo_text(bpm: f64) -> String {
    let digits = if (bpm - bpm.round()).abs() < 0.005 { 0 } else { 2 };
    decimal(bpm, digits)
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(theme::note(text));
}

/// The Beat section of an audio clip's properties. Returns the history step of a change.
pub fn beat_section(ui: &mut egui::Ui, st: &mut State, media: Id, stream: usize) -> Option<&'static str> {
    if st.rhythm.listening(media) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(tr!("Listening…"));
        });
        return None;
    }
    let has_audio = st.rt.has_audio(media);
    let item = st.doc.project.media.iter_mut().find(|m| m.id == media)?;
    let Some(b) = &mut item.beats else {
        note(ui, tr!("Finds the tempo of the music and its beats. Cuts, clips and velocity points then snap to them, and speed ramps can follow them."));
        if ui.add_enabled(has_audio, egui::Button::new(tr!("Find the beat"))).clicked() {
            st.rhythm.listen(media, Some(stream));
        }
        return None;
    };
    let before = b.clone();
    let mut again = false;
    let mut forget = false;
    theme::grid(ui, "beat", |ui| {
        theme::name(ui, tr!("Tempo"));
        ui.horizontal(|ui| {
            let steady = b.is_steady();
            ui.add_enabled(steady, egui::DragValue::new(&mut b.bpm).range(MIN_BPM..=MAX_BPM).speed(0.05).max_decimals(3).suffix(" BPM"));
            if ui.button("×2").on_hover_text(tr!("The beat is twice as fast")).clicked() {
                b.double();
            }
            if ui.button("÷2").on_hover_text(tr!("The beat is twice as slow")).clicked() {
                b.halve();
            }
        });
        ui.end_row();
        theme::name(ui, tr!("Shift"));
        ui.horizontal(|ui| {
            let half = Time::from_seconds(b.period() / 2.0);
            for (text, dt, hint) in [
                ("−10 ms", Time::from_millis(-10), tr!("Every beat a little earlier")),
                ("+10 ms", Time::from_millis(10), tr!("Every beat a little later")),
                (tr!("Half a beat"), half, tr!("When the beats fall between those you hear")),
            ] {
                if ui.button(text).on_hover_text(hint).clicked() {
                    b.shift(dt);
                }
            }
        });
        ui.end_row();
        theme::name(ui, tr!("Beats per bar"));
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut b.bar).range(2..=12).speed(0.05));
            b.downbeat %= b.bar;
            if ui.button(tr!("Bars start 1 beat later")).on_hover_text(tr!("The tall lines on the clip mark the first beat of each bar")).clicked() {
                b.next_downbeat();
            }
        });
        ui.end_row();
    });
    if !b.is_steady() {
        note(ui, &trn!("The tempo varies: {n} beat, followed one by one.", "The tempo varies: {n} beats, followed one by one.", b.free.len()));
        if ui.button(tr!("Make it steady")).on_hover_text(tr!("The same tempo from the first beat to the last")).clicked() {
            b.free.clear();
        }
    }
    ui.horizontal(|ui| {
        again = ui.button(tr!("Listen again")).clicked();
        forget = ui.button(tr!("Forget the beat")).clicked();
    });
    let changed = *b != before;
    if again {
        st.rhythm.listen(media, Some(stream));
    }
    if forget {
        item.beats = None;
        return Some(n_("Forget the beat"));
    }
    changed.then_some(n_("Beat of the music"))
}

/// The music to listen to when a beat is needed, and its name.
pub fn music_name(st: &State) -> Option<(Id, String)> {
    music(&st.doc.project, &st.rt).map(|m| (m, media_name(&st.doc.project, m)))
}

/// Offers to find the beat, where one is needed and none is known. `true`: asked.
pub fn find_button(ui: &mut egui::Ui, rhythm: &mut Rhythm, music: &Option<(Id, String)>) -> bool {
    match music {
        Some((m, _)) if rhythm.listening(*m) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr!("Listening…"));
            });
        }
        Some((m, name)) => {
            if ui.button(tr!("Find the beat of “{name}”", name = name)).clicked() {
                rhythm.listen(*m, None);
                return true;
            }
        }
        None => note(ui, tr!("Add music to an audio track to edit on its beat.")),
    }
    false
}

/// What the ramps section of a clip asks for, done once the clip is no longer borrowed.
#[derive(Default)]
pub struct RampRequest {
    preset: Option<&'static SpeedPreset>,
}

/// Least width and height of a ramp's card: the cards share the width of the panel.
const CARD: egui::Vec2 = vec2(88.0, 60.0);

/// How many cards go in a row, and their size.
pub fn card_size(ui: &egui::Ui) -> (usize, egui::Vec2) {
    let n = ((ui.available_width() + 5.0) / (CARD.x + 5.0)).floor().max(1.0);
    (n as usize, vec2(((ui.available_width() - 5.0 * (n - 1.0)) / n).floor().min(130.0), CARD.y))
}

/// A ramp, for [`card`].
pub struct Card<'a> {
    pub name: &'a str,
    pub about: &'a str,
    /// Its speeds over 0..1 s.
    pub outline: Envelope<f64>,
    /// Drawn over four beats.
    pub beats: bool,
    /// The clip has it.
    pub on: bool,
    pub enabled: bool,
}

/// A ramp drawn as a small curve, its name under it.
pub fn card(ui: &mut egui::Ui, size: egui::Vec2, ramp: &Card) -> egui::Response {
    let (on, enabled) = (ramp.on, ramp.enabled);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let resp = resp.on_hover_text(ramp.about);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hot = enabled && resp.hovered();
    if hot {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter_at(rect);
    let fill = if on { Color32::from_rgb(30, 54, 42) } else if hot { theme::RAISED } else { theme::FIELD };
    p.rect_filled(rect, theme::ROUND, fill);
    let edge = if on { theme::GOOD } else if hot { theme::FAINT } else { theme::LINE };
    p.rect_stroke(rect, theme::ROUND, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    let fade = if enabled { 1.0 } else { 0.35 };
    let graph = egui::Rect::from_min_max(rect.min + vec2(5.0, 5.0), pos2(rect.right() - 5.0, rect.bottom() - 18.0));
    // −100 % at the bottom, 500 % at the top, normal speed as a thin line: at the heights of the line on
    // the clip.
    let y = |v: f64| graph.bottom() - ((rveg_core::speed_height(v.max(-1.0)) / rveg_core::speed_height(5.0)).min(1.0) as f32) * graph.height();
    p.hline(graph.x_range(), y(1.0), Stroke::new(1.0, Color32::from_white_alpha(34)));
    let env = &ramp.outline;
    if ramp.beats {
        for k in 0..=4 {
            p.vline(graph.left() + graph.width() * k as f32 / 4.0, graph.y_range(), Stroke::new(1.0, BEAT.gamma_multiply(0.45 * fade)));
        }
    }
    let line: Vec<Pos2> = (0..=60).map(|i| i as f32 / 60.0).map(|x| pos2(graph.left() + x * graph.width(), y(env.value_at(Time::from_seconds(x as f64 * 0.9999))))).collect();
    p.add(egui::Shape::line(line, Stroke::new(1.6, theme::GOOD.gamma_multiply(fade))));
    let text = if on || hot { theme::BRIGHT } else { theme::TEXT }.gamma_multiply(fade);
    let galley = theme::cut(&p, ramp.name, theme::font(theme::TINY), text, size.x - 6.0);
    p.galley(pos2(rect.center().x - galley.size().x / 2.0, rect.bottom() - 16.0), galley, text);
    resp
}

/// Color of the beats on the timeline and in the ramps.
pub const BEAT: Color32 = theme::MARK;

/// The ready-made ramps, under the velocity envelope of the clip `id`, as long as `length`. `resample`: how a video
/// clip makes its frames, and whether it has too few of its own somewhere; a sound has none, and no ramp
/// on the beat (it may be the music itself).
/// `beat`: some music's beat is known; `music`: otherwise, what to listen to ([`music_name`]). The
/// choice comes back in the request, a change of `resample` as a history step.
pub fn ramps_section(ui: &mut egui::Ui, rhythm: &mut Rhythm, id: Id, (velocity, length): (Option<&Envelope<f64>>, Time), resample: Option<(&mut Resample, bool)>, beat: bool, music: &Option<(Id, String)>) -> (RampRequest, Option<&'static str>) {
    let mut ask = RampRequest::default();
    let mut changed = None;
    let current = rhythm.ramp_of(id, velocity, length).map(|a| a.preset);
    let mut again = false;
    let gallery = |ui: &mut egui::Ui, on_beat: bool, ask: &mut RampRequest, strength: f64| {
        ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
        let (n, size) = card_size(ui);
        let presets: Vec<&'static SpeedPreset> = SPEED_PRESETS.iter().filter(|s| s.beats.is_some() == on_beat).collect();
        for row in presets.chunks(n) {
            ui.horizontal(|ui| {
                for preset in row {
                    let ramp = Card { name: tr(preset.name), about: tr(preset.about), outline: preset.outline(strength), beats: on_beat, on: current == Some(preset.id), enabled: !on_beat || beat };
                    if card(ui, size, &ramp).clicked() {
                        ask.preset = Some(preset);
                    }
                }
            });
        }
    };
    gallery(ui, false, &mut ask, rhythm.options.strength);
    ui.add_space(4.0);
    if resample.is_some() {
        ui.horizontal(|ui| {
            ui.label(theme::strong(tr!("On the beat")));
            if beat {
                theme::combo("ramp_every").selected_text(rhythm.options.every.label()).show_ui(ui, |ui| {
                    for every in Every::ALL {
                        again |= ui.selectable_value(&mut rhythm.options.every, every, every.label()).changed();
                    }
                });
            }
        });
        if !beat {
            find_button(ui, rhythm, music);
        }
        gallery(ui, true, &mut ask, rhythm.options.strength);
        ui.add_space(4.0);
    }
    theme::grid(ui, "ramps", |ui| {
        theme::name(ui, tr!("Strength"));
        let mut percent = rhythm.options.strength * 100.0;
        if crate::grip::slider(ui, &mut percent, 0.0..=150.0, |s| s.suffix(rveg_core::i18n::trc("unit suffix", "%")).max_decimals(0)).changed() {
            rhythm.options.strength = percent / 100.0;
            again = true;
        }
        ui.end_row();
    });
    let (same, hint) = if resample.is_some() {
        (tr!("Same first and last pictures"), tr!("The speeds are adjusted so that the clip goes through the same part of its media as before: it keeps its place and its cuts, and never runs out of pictures. Otherwise, the speeds are exactly those of the ramp."))
    } else {
        (tr!("Same beginning and end"), tr!("The speeds are adjusted so that the clip plays the same part of its media as before: what follows it stays in place, and it never runs out of sound. Otherwise, the speeds are exactly those of the ramp."))
    };
    again |= ui.checkbox(&mut rhythm.options.same_ends, same).on_hover_text(hint).changed();
    if again && ask.preset.is_none() {
        ask.preset = current.and_then(speed::preset);
    }
    // Slow motion made of repeated frames: the way to a smooth one.
    if let Some((resample, _)) = resample.filter(|(r, lacks)| *lacks && !r.makes_frames())
        && ui.button(tr!("Smooth the slow motion")).on_hover_text(tr!("Where it is the slowest, this clip has too few frames of its own for the project: the missing ones are made (optical flow)")).clicked()
    {
        *resample = Resample::OpticalFlow;
        changed = Some(n_("Resample"));
    }
    (ask, changed)
}

/// Does what [`ramps_section`] asked for on the clip `id`.
pub fn ramps_done(st: &mut State, id: Id, ask: RampRequest) -> Option<&'static str> {
    let preset = ask.preset?;
    (st.rhythm.ramp(&mut st.doc.project, &[id], preset) > 0).then_some(n_("Speed ramp"))
}

/// Gives the selected clips a ramp (menus, captures): the pictures if there are any, with their
/// sounds, otherwise the sounds.
pub fn ramp_selection(st: &mut State, ids: &[Id], preset: &'static SpeedPreset) {
    let ids = &ramped(&st.doc.project, ids);
    let mut n = 0;
    let rhythm = &mut st.rhythm;
    st.doc.edit(n_("Speed ramp"), |p| n = rhythm.ramp(p, ids, preset));
    if n > 0 {
        st.status = trn!("“{name}” on {n} clip", "“{name}” on {n} clips", n, name = tr(preset.name));
    }
}

/// Cuts the clips on the beat.
pub fn cut_selection(st: &mut State, ids: &[Id], every: Every) {
    let ids = pictures_first(&st.doc.project, ids);
    let mut made = Vec::new();
    st.doc.edit(n_("Cut on the beat"), |p| made = beats::cut(p, &ids, every));
    st.status = if made.is_empty() { tr!("No beat inside the selected clips").into() } else { trn!("{n} cut on the beat", "{n} cuts on the beat", made.len()) };
}

/// The clips whose speed changes when the selection `ids` is given a ramp.
pub fn ramped(p: &Project, ids: &[Id]) -> Vec<Id> {
    let mut owners: Vec<Id> = pictures_first(p, ids).iter().map(|id| edit::speed_owner(p, *id)).collect();
    let mut seen = std::collections::HashSet::new();
    owners.retain(|id| seen.insert(*id));
    owners
}

/// The video clips of a selection, or all of it if it has none: the music selected with the
/// pictures is not cut with them.
fn pictures_first(p: &Project, ids: &[Id]) -> Vec<Id> {
    let video: Vec<Id> = ids.iter().copied().filter(|id| edit::video_event(p, *id).is_some()).collect();
    if video.is_empty() { ids.to_vec() } else { video }
}

/// Lays the video clips on the beat; refused if the result would not hold together.
pub fn lay_selection(st: &mut State, ids: &[Id], every: Every, lengths: Lengths) {
    let mut project = st.doc.project.clone();
    let n = beats::lay(&mut project, &st.rt, ids, every, lengths);
    if n == 0 {
        return;
    }
    if project.crowded() > st.doc.project.crowded() {
        st.status = tr!("These clips cannot be laid on the beat: too many overlap").into();
        return;
    }
    if st.points_follow {
        edit::points_follow_edges(&st.doc.project, &mut project);
    }
    st.doc.edit(n_("Lay on the beat"), |p| *p = project);
    st.status = trn!("{n} clip laid on the beat", "{n} clips laid on the beat", n);
}

/// Entries of a clip's menu (and of the panel of several clips): ramps, cuts, montage on the beat.
/// `ids`: the clips concerned. `true`: something was done (the menu closes).
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let ramp = ramps_menu(ui, st, ids);
    beat_menu(ui, st, ids) || ramp
}

/// The ready-made ramps, for the clips `ids`; on the beat, only for pictures.
pub fn ramps_menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let beat = has_beat(&st.doc.project);
    let pictures = ramped(&st.doc.project, ids).iter().any(|id| edit::video_event(&st.doc.project, *id).is_some());
    let music = if beat { None } else { music_name(st) };
    let mut done = false;
    ui.menu_button(tr!("Speed ramps"), |ui| {
        done |= crate::ramps::menu(ui, st, ids);
        for on_beat in [false, true] {
            if on_beat {
                if !pictures {
                    break;
                }
                ui.separator();
                if !beat {
                    done |= find_button(ui, &mut st.rhythm, &music);
                }
            }
            for preset in SPEED_PRESETS.iter().filter(|s| s.beats.is_some() == on_beat) {
                if ui.add_enabled(!on_beat || beat, egui::Button::new(tr(preset.name))).on_hover_text(tr(preset.about)).clicked() {
                    ramp_selection(st, ids, preset);
                    done = true;
                }
            }
        }
    });
    done
}

/// Cuts and montage on the beat.
pub fn beat_menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let beat = has_beat(&st.doc.project);
    let pictures = ids.iter().filter(|id| edit::video_event(&st.doc.project, **id).is_some()).count();
    let music = if beat { None } else { music_name(st) };
    let mut done = false;
    ui.menu_button(tr!("On the beat"), |ui| {
        if !beat {
            done |= find_button(ui, &mut st.rhythm, &music);
            return;
        }
        ui.label(theme::note(tr!("Cut the clips")));
        for every in Every::ALL {
            if ui.button(every.label()).clicked() {
                cut_selection(st, ids, every);
                done = true;
            }
        }
        if pictures == 0 {
            return;
        }
        ui.separator();
        ui.label(theme::note(tr!("Lay the clips end to end")));
        for (every, lengths, text, hint) in [
            (Every::Beat, Lengths::Own, tr!("Nearest beat"), tr!("Each clip keeps about its length: every cut moves to the nearest beat")),
            (Every::Beat, Lengths::Same, tr!("1 beat each"), tr!("One clip per beat, trimmed at its end")),
            (Every::Two, Lengths::Same, tr!("2 beats each"), tr!("One clip every 2 beats, trimmed at its end")),
            (Every::Bar, Lengths::Same, tr!("1 bar each"), tr!("One clip per bar, trimmed at its end")),
        ] {
            if ui.button(text).on_hover_text(hint).clicked() {
                lay_selection(st, ids, every, lengths);
                done = true;
            }
        }
    });
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    fn demo() -> State {
        State::new(Document::new(rveg_engine::demo::build()))
    }

    fn clip(st: &State, n: usize) -> Id {
        st.doc.project.video_tracks[1].events[n].id
    }

    #[test]
    fn the_beat_of_the_demo_music() {
        let mut st = demo();
        assert!(!has_beat(&st.doc.project));
        find_now(&mut st);
        let m = music(&st.doc.project, &st.rt).unwrap();
        assert_eq!(st.doc.project.media_item(m).unwrap().name, "Music");
        let b = st.doc.project.media_item(m).unwrap().beats.clone().expect("a beat");
        assert!(b.is_steady() && (b.bpm - b.bpm.round()).abs() < 1e-9, "{b:?}");
        assert!(st.doc.undo().is_some() && !has_beat(&st.doc.project));
    }

    #[test]
    fn trying_ramps_one_after_the_other_keeps_the_same_ends() {
        let mut st = demo();
        find_now(&mut st);
        let id = clip(&st, 1);
        let end = |st: &State| edit::video_event(&st.doc.project, id).map(|e| e.source_seconds(e.length)).unwrap();
        let before = end(&st);
        for preset in SPEED_PRESETS {
            ramp_selection(&mut st, &[id], preset);
            assert!((end(&st) - before).abs() < 1e-6, "{}", preset.id);
            assert_eq!(st.rhythm.ramp_in(&st.doc.project, id).map(|r| r.0), Some(preset.id));
        }
        // Without the option, the ends move; with it again, they come back.
        st.rhythm.options.same_ends = false;
        ramp_selection(&mut st, &[id], &SPEED_PRESETS[2]);
        assert!((end(&st) - before).abs() > 0.1);
        st.rhythm.options.same_ends = true;
        ramp_selection(&mut st, &[id], &SPEED_PRESETS[2]);
        assert!((end(&st) - before).abs() < 1e-6);
        // Changed by hand: no longer that ramp.
        edit::video_event_mut(&mut st.doc.project, id).unwrap().velocity = Some(Envelope::constant(2.0));
        assert_eq!(st.rhythm.ramp_in(&st.doc.project, id), None);
    }

    #[test]
    fn a_trimmed_clip_keeps_its_ramp_unless_told_otherwise() {
        let mut st = demo();
        find_now(&mut st);
        let id = clip(&st, 1);
        let (start, end, _) = edit::span(&st.doc.project, id).unwrap();
        let (later, frame) = (start + (end - start).scale(0.15), Time::from_seconds(1.0 / 30.0));
        let points = |st: &State| edit::velocity(&st.doc.project, id).unwrap().keys().iter().map(|k| k.time).collect::<Vec<_>>();
        let trim = |st: &mut State| st.trim("Trim", |p| edit::trim_start(p, id, later, frame));
        ramp_selection(&mut st, &[id], speed::preset("speed.slow_middle").unwrap());
        let before = points(&st);
        trim(&mut st);
        let after = points(&st);
        assert_eq!((after.len(), after[0], after[after.len() - 1]), (before.len(), Time::ZERO, end - later));
        // The points before the last one keep their places: only the steady end is shorter.
        assert_eq!(after[..5], before[..5]);
        assert_eq!(st.rhythm.ramp_in(&st.doc.project, id).map(|r| r.0), Some("speed.slow_middle"));
        // Still that ramp: its strength can be changed, another tried.
        let through = speed::advance(&st.doc.project, id).unwrap();
        ramp_selection(&mut st, &[id], speed::preset("speed.up").unwrap());
        assert!((speed::advance(&st.doc.project, id).unwrap() - through).abs() < 1e-3);
        // Option off: the points stay where they are in the picture.
        st.doc.undo();
        st.doc.undo();
        st.points_follow = false;
        trim(&mut st);
        assert!(points(&st)[0] < Time::ZERO);
        // On the beat, they stay on the beat either way.
        st.doc.undo();
        st.points_follow = true;
        st.rhythm.options.every = Every::Half;
        ramp_selection(&mut st, &[id], speed::preset("speed.beat_hit").unwrap());
        let on_beat: Vec<Time> = points(&st).iter().map(|t| start + *t).collect();
        trim(&mut st);
        assert!(points(&st).iter().zip(&on_beat).all(|(t, b)| (later + *t - *b).seconds().abs() < 1e-6));
    }

    #[test]
    fn a_ramp_on_a_sound_goes_to_its_picture_or_to_itself() {
        let mut st = demo();
        let id = clip(&st, 1);
        // A sound of the same media, with the picture.
        let picture = edit::video_event(&st.doc.project, id).unwrap().clone();
        let (sound, group) = (st.doc.project.new_id(), st.doc.project.new_id());
        let mut e = rveg_engine::AudioEvent::new(sound, picture.media, picture.start, picture.length);
        (e.group, e.take_offset) = (Some(group), picture.take_offset);
        st.doc.edit("Sound", |p| {
            edit::video_event_mut(p, id).unwrap().group = Some(group);
            p.add_audio_track("Voice").add(e);
        });
        let ramp = &SPEED_PRESETS[0];
        ramp_selection(&mut st, &[sound], ramp);
        let of = |st: &State, id: Id| edit::velocity(&st.doc.project, id).cloned();
        assert!(of(&st, id).is_some());
        assert_eq!(of(&st, sound), of(&st, id), "the sound has it too");
        // Alone, or set to its normal speed: the ramp is its own.
        st.doc.undo();
        assert_eq!((of(&st, id), of(&st, sound)), (None, None), "one step for both");
        st.doc.edit("Normal speed", |p| edit::set_follows(p, sound, false));
        ramp_selection(&mut st, &[sound], ramp);
        assert!(of(&st, id).is_none() && of(&st, sound).is_some());
        // Both selected: the picture, not twice.
        ramp_selection(&mut st, &[id, sound], ramp);
        assert_eq!(st.rhythm.ramp_in(&st.doc.project, id).map(|r| r.0), Some(ramp.id));
        assert!(st.doc.project.validate().is_ok());
    }

    #[test]
    fn cutting_and_laying_the_selection() {
        let mut st = demo();
        find_now(&mut st);
        let ids: Vec<Id> = st.doc.project.video_tracks[1].events.iter().map(|e| e.id).collect();
        let n = ids.len();
        lay_selection(&mut st, &ids, Every::Two, Lengths::Same);
        assert!(st.doc.project.validate().is_ok());
        assert_eq!(st.doc.project.video_tracks[1].events.len(), n);
        st.doc.undo();
        // The music selected too: only the pictures are cut.
        let music = st.doc.project.audio_tracks[0].events[0].id;
        let audio = st.doc.project.audio_tracks[0].events.len();
        cut_selection(&mut st, &[ids[0], music], Every::Bar);
        assert!(st.doc.project.video_tracks[1].events.len() > n);
        assert_eq!(st.doc.project.audio_tracks[0].events.len(), audio);
        assert!(st.doc.project.validate().is_ok());
    }

    #[test]
    fn the_beat_is_looked_for_in_music_rather_than_in_a_video() {
        let mut st = demo();
        let id = clip(&st, 1);
        let picture = edit::video_event(&st.doc.project, id).unwrap().media;
        let song = music(&st.doc.project, &st.rt).unwrap();
        // The longest sound is now that of a video.
        let long = st.doc.project.new_id();
        st.doc.project.add_audio_track("Game").add(rveg_engine::AudioEvent::new(long, picture, Time::ZERO, Time::from_seconds(600.0)));
        assert_eq!(music(&st.doc.project, &st.rt), Some(song));
        // One sound of the media, or all of them.
        st.rhythm.listen(song, Some(0));
        assert!(st.rhythm.listening(song) && !st.rhythm.listening(picture));
    }
}
