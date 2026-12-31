//! The "Best moments" panel: what stands out in long recordings ([`rveg_engine::highlights`]), found by
//! listening to them and looking for the kills.
//!
//! Each moment is a line: its picture, when it is, what happens in it. A click plays it in the source
//! viewer, where its in and out points are moved as for any media; those that are checked go to the
//! timeline together. The best ones are checked from the start, as many as the slider says.
//!
//! The order, the kinds looked for and the longest clip are kept in `%APPDATA%\Rustyveg\highlights.json`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, CursorIcon, Key, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Time, tr, trn};
use rveg_engine::highlights::{self, Known, Moment, Sign, Wish};
use rveg_engine::pieces::{self, Piece};
use rveg_engine::slots::Choice;
use rveg_engine::{Id, MediaSource};
use serde_json::{Value, json};

use crate::app::{Payload, State};
use crate::dock::Tab;
use crate::media_ui::{self, Item, Where};
use crate::sound_library::length_text;
use crate::text_ui::clock;
use crate::{icons, source_viewer, theme, user_file};

const FILE: &str = "highlights.json";
/// Height of a line, and of the view of the whole recording.
const ROW: f32 = 54.0;
const VIEW: f32 = 30.0;
/// Height of what is under the list, and of a panel where the list scrolls alone. In a lower one,
/// what is above scrolls with it, and what is looked for is in the menu.
const FOOT: f32 = 44.0;
const TALL: f32 = 370.0;
/// Those that score more are checked at first.
const GOOD_ONE: f32 = 0.4;
/// Shorter than this (seconds), there is nothing to look for.
const SHORTEST: f64 = 10.0;
/// The longest clips that can be asked for (seconds).
const LONGEST: [f64; 4] = [15.0, 30.0, 60.0, 120.0];
/// Pictures skimmed through under the mouse.
const SKIM: f32 = 32.0;

/// What is looked for: its name, what it is, its color.
const KINDS: [(&str, &str, Color32); 4] = [
    (n_("Kills"), n_("The kills of the player, seen in the list of Counter-Strike: a moment for each series"), theme::BAD),
    (n_("Action"), n_("Gunshots and explosions heard close by"), theme::CURSOR),
    (n_("Shouts"), n_("Someone shouts or gets excited; cheers and applause"), theme::MARK),
    (n_("Laughs"), n_("Someone laughs"), theme::GOOD),
];

fn color(sign: Sign) -> Color32 {
    match sign {
        Sign::Kill => KINDS[0].2,
        Sign::Shots | Sign::Blast => KINDS[1].2,
        Sign::Shout | Sign::Cheer => KINDS[2].2,
        Sign::Laugh => KINDS[3].2,
    }
}

/// What happens in a moment.
fn words(m: &Moment) -> String {
    let word = |s: &Sign| match s {
        Sign::Kill => trn!("{n} kill", "{n} kills", m.kills),
        Sign::Shots => tr!("Gunshots").to_owned(),
        Sign::Blast => tr!("Explosions").to_owned(),
        Sign::Shout => tr!("Shouts").to_owned(),
        Sign::Laugh => tr!("Laughs").to_owned(),
        Sign::Cheer => tr!("Cheers").to_owned(),
    };
    m.signs.iter().map(word).collect::<Vec<_>>().join(" · ")
}

/// A recording being listened to, then watched.
struct Job {
    media: Id,
    /// What is known so far, and whether more will come. Nothing: it could not be read.
    said: Receiver<(Known, bool)>,
    share: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A moment proposed.
#[derive(Clone)]
struct Clip {
    moment: Moment,
    /// Its in and out points, moved in the viewer or not.
    range: (Time, Time),
    checked: bool,
    /// Checked or not by a click, rather than by the slider.
    by_hand: bool,
    /// Not wanted: no longer shown.
    gone: bool,
}

/// What was found in a recording.
struct Found {
    media: Id,
    known: Known,
    clips: Vec<Clip>,
}

/// Where a moment is: the recording, and its number.
type Place = (usize, usize);

/// The moment played by the source viewer.
struct Opened {
    media: Id,
    best: Time,
    /// Its in and out points, and those its media had.
    range: (Time, Time),
    before: Option<(Time, Time)>,
}

#[derive(Default)]
pub struct Highlights {
    loaded: bool,
    wish: Wish,
    best_first: bool,
    /// The recording it is about (`None`: all of them), if it was chosen.
    target: Option<Option<Id>>,
    found: Vec<Found>,
    todo: Vec<Id>,
    job: Option<Job>,
    /// Those that could not be listened to.
    failed: Vec<Id>,
    opened: Option<Opened>,
    /// What automated checks ask for.
    asked: Vec<String>,
    /// The line to bring into view.
    reveal: Option<Place>,
    /// Last frame the panel was shown in.
    frame: u64,
}

/// What a line or a button asks for.
enum Action {
    Play(Place),
    Check(Place),
    Place(Vec<Place>, Where),
    Keep(Vec<Place>),
    /// In the empty places of a template.
    Fill(Vec<Place>),
    Forget(Place),
}

/// The recordings that can be listened to.
fn recordings(st: &State) -> Vec<Id> {
    st.doc.project.media.iter().filter(|m| can(st, m.id)).map(|m| m.id).collect()
}

/// A file with a sound, long enough.
pub fn can(st: &State, media: Id) -> bool {
    let file = st.doc.project.media_item(media).is_some_and(|m| matches!(m.source, MediaSource::File { .. }));
    file && !st.rt.is_offline(media) && st.rt.has_audio(media) && st.rt.duration(media).is_some_and(|d| d.seconds() >= SHORTEST)
}

/// Looks for the highlights of these media, and shows the panel.
pub fn find(st: &mut State, media: &[Id]) {
    let media: Vec<Id> = media.iter().copied().filter(|m| can(st, *m)).collect();
    st.show_tab(Tab::Highlights);
    st.highlights.target = match media[..] {
        [] => return,
        [one] => Some(Some(one)),
        _ => Some(None),
    };
    listen_to(st, &media);
}

/// Looks for the highlights of those among these media that were not listened to yet.
pub fn listen_to(st: &mut State, media: &[Id]) {
    st.highlights.load();
    let h = &mut st.highlights;
    for m in media.iter().copied() {
        if !h.todo.contains(&m) && h.job.as_ref().is_none_or(|j| j.media != m) && h.found.iter().all(|f| f.media != m) {
            h.failed.retain(|f| *f != m);
            h.todo.push(m);
        }
    }
}

/// What was found in these media, but for what was set aside: each moment, and how good it is.
pub fn moments(st: &State, media: &[Id]) -> Vec<(Choice, f32)> {
    let found = st.highlights.found.iter().filter(|f| media.contains(&f.media));
    let of = |f: &Found, c: &Clip| (Choice { media: f.media, range: Some(c.range), best: Some(c.moment.best) }, c.moment.score);
    found.flat_map(|f| f.clips.iter().filter(|c| !c.gone).map(move |c| of(f, c))).collect()
}

/// Automated checks: words separated by commas. `find` (or `find=N`, the N-th media), `count=N`,
/// `play=N` and `check=N` (the N-th line), `kills`, `action`, `shouts`, `laughs` (on or off),
/// `longest=SECONDS`, `best`, `place`, `cursor`, `parts`. Those after `find` wait for what is found.
pub fn automate(st: &mut State, text: &str) {
    st.highlights.asked.extend(text.split(',').map(|w| w.trim().to_owned()));
    run(st);
}

fn run(st: &mut State) {
    while !st.highlights.busy() && !st.highlights.asked.is_empty() {
        let word = st.highlights.asked.remove(0);
        let word = word.as_str();
        let (name, value) = word.split_once('=').unwrap_or((word, ""));
        let n = value.parse::<usize>().unwrap_or(0);
        let mut h = std::mem::take(&mut st.highlights);
        let shown = h.shown(st);
        let line = shown.get(n).copied();
        let checked: Vec<Place> = shown.iter().copied().filter(|p| h.clip(*p).checked).collect();
        match name {
            "find" => {
                let wanted = if value.is_empty() { recordings(st) } else { st.doc.project.media.get(n).map(|m| m.id).into_iter().collect() };
                st.highlights = h;
                find(st, &wanted);
                continue;
            }
            "count" => h.check_best(&shown, n),
            "play" => h.act(st, line.map(Action::Play)),
            "check" => h.act(st, line.map(Action::Check)),
            "place" => h.act(st, Some(Action::Place(checked, Where::End))),
            "cursor" => h.act(st, Some(Action::Place(checked, Where::Cursor))),
            "parts" => h.act(st, Some(Action::Keep(checked))),
            "fill" => h.act(st, Some(Action::Fill(checked))),
            "best" => h.best_first ^= true,
            "longest" => h.change(|w| w.longest = n as f64),
            _ => {
                if let Some(k) = ["kills", "action", "shouts", "laughs"].iter().position(|k| *k == name) {
                    h.change(|w| *on(w, k) ^= true);
                }
            }
        }
        st.highlights = h;
    }
}

/// Whether the kind number `k` of [`KINDS`] is looked for.
fn on(w: &mut Wish, k: usize) -> &mut bool {
    match k {
        0 => &mut w.kills,
        1 => &mut w.action,
        2 => &mut w.shouts,
        _ => &mut w.laughs,
    }
}

/// Follows what goes on in the background and in the viewer. Called at every frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    let mut h = std::mem::take(&mut st.highlights);
    h.receive(st, ctx);
    h.follow(st);
    st.highlights = h;
    run(st);
}

/// In the bar at the bottom of the editor, while the panel is out of sight.
pub fn progress(ui: &mut egui::Ui, st: &mut State) {
    let h = &st.highlights;
    if h.job.is_none() || h.frame + 1 >= crate::windows::frame(ui.ctx()) {
        return;
    }
    let share = h.share();
    if theme::progress_chip(ui, &tr!("Best moments: {percent}%", percent = format!("{:.0}", share * 100.0)), share).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        st.show_tab(Tab::Highlights);
    }
}

/// The keys while a moment is in the viewer: the next one, the previous one, checked or not.
pub fn keys(ctx: &egui::Context, st: &mut State) {
    if !st.source.shown || st.highlights.opened.is_none() || ctx.egui_wants_keyboard_input() {
        return;
    }
    let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
    let (down, up, check) = (pressed(Key::ArrowDown), pressed(Key::ArrowUp), pressed(Key::X));
    let mut h = std::mem::take(&mut st.highlights);
    let shown = h.shown(st);
    if let Some(at) = h.playing().and_then(|p| shown.iter().position(|s| *s == p)) {
        let next = if down { shown.get(at + 1) } else if up { at.checked_sub(1).and_then(|i| shown.get(i)) } else { None };
        h.act(st, next.map(|p| Action::Play(*p)));
        h.reveal = next.copied().or(h.reveal);
        h.act(st, check.then(|| Action::Check(shown[at])));
    }
    st.highlights = h;
}

pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let mut h = std::mem::take(&mut st.highlights);
    h.load();
    h.show(ui, st);
    h.frame = crate::windows::frame(ui.ctx());
    st.highlights = h;
}

impl Highlights {
    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        let Some(v) = user_file::read(FILE).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
        for (k, name) in ["kills", "action", "shouts", "laughs"].iter().enumerate() {
            *on(&mut self.wish, k) = v[*name].as_bool().unwrap_or(true);
        }
        self.wish.longest = v["longest"].as_f64().filter(|l| LONGEST.contains(l)).unwrap_or(self.wish.longest);
        self.best_first = v["best_first"].as_bool().unwrap_or(false);
    }

    fn save(&self) {
        let w = &self.wish;
        user_file::save(FILE, &json!({ "kills": w.kills, "action": w.action, "shouts": w.shouts, "laughs": w.laughs, "longest": w.longest, "best_first": self.best_first }).to_string());
    }

    /// The panel as it goes on in another project: only what is looked for is kept.
    pub fn elsewhere(self) -> Highlights {
        Highlights { loaded: self.loaded, wish: self.wish, best_first: self.best_first, ..Highlights::default() }
    }

    /// Something is being listened to, or will be.
    pub fn busy(&self) -> bool {
        self.job.is_some() || !self.todo.is_empty()
    }

    fn clip(&self, (f, c): Place) -> &Clip {
        &self.found[f].clips[c]
    }

    /// Stops listening.
    pub fn stop(&mut self) {
        self.job = None;
        self.todo.clear();
    }

    pub fn share(&self) -> f32 {
        self.job.as_ref().map_or(0.0, |j| f32::from_bits(j.share.load(Ordering::Relaxed)))
    }

    /// The recording it is about; `None`: all of them.
    fn about(&self, st: &State) -> Option<Id> {
        match self.target {
            Some(None) => None,
            Some(Some(id)) if can(st, id) => Some(id),
            // What is chosen, what is looked at, what was found; otherwise the longest.
            _ => {
                let viewed = st.source.item.and_then(|i| media_ui::describe(&st.doc.project, i)).map(|d| d.0);
                let mut known = st.selected_media.into_iter().chain(viewed).chain(self.found.first().map(|f| f.media));
                known.find(|m| can(st, *m)).or_else(|| recordings(st).into_iter().max_by_key(|m| st.rt.duration(*m)))
            }
        }
    }

    /// The moments shown, in their order.
    fn shown(&self, st: &State) -> Vec<Place> {
        let about = self.about(st);
        let all = self.found.iter().enumerate().filter(|(_, f)| about.is_none_or(|m| m == f.media));
        let mut shown: Vec<Place> = all.flat_map(|(i, f)| (0..f.clips.len()).map(move |c| (i, c))).filter(|p| !self.clip(*p).gone).collect();
        if self.best_first {
            shown.sort_by(|a, b| self.clip(*b).moment.score.total_cmp(&self.clip(*a).moment.score));
        }
        shown
    }

    /// The moment in the viewer.
    fn playing(&self) -> Option<Place> {
        let o = self.opened.as_ref()?;
        let f = self.found.iter().position(|f| f.media == o.media)?;
        Some((f, self.found[f].at(o.best)?))
    }

    /// Checks the best ones, and them only.
    fn check_best(&mut self, shown: &[Place], count: usize) {
        let mut best = shown.to_vec();
        best.sort_by(|a, b| self.clip(*b).moment.score.total_cmp(&self.clip(*a).moment.score));
        for (i, (f, c)) in best.into_iter().enumerate() {
            let clip = &mut self.found[f].clips[c];
            (clip.checked, clip.by_hand) = (i < count, false);
        }
    }

    /// Something else is looked for: the moments are chosen again from what is known.
    fn change(&mut self, change: impl FnOnce(&mut Wish)) {
        change(&mut self.wish);
        for f in &mut self.found {
            f.choose(&self.wish);
        }
        self.save();
    }

    // ---- In the background ---------------------------------------------------------------------

    fn receive(&mut self, st: &mut State, ctx: &egui::Context) {
        let gone = |m: Id| st.doc.project.media_item(m).is_none();
        self.found.retain(|f| !gone(f.media));
        self.todo.retain(|m| !gone(*m));
        if self.job.as_ref().is_some_and(|j| gone(j.media)) {
            self.job = None;
        }
        if let Some(j) = &self.job {
            match j.said.try_recv() {
                Ok((known, more)) => {
                    let media = j.media;
                    let at = self.found.iter().position(|f| f.media == media).unwrap_or_else(|| {
                        self.found.push(Found { media, known: Known::default(), clips: Vec::new() });
                        // In the order of the project.
                        let order = |m: Id| st.doc.project.media.iter().position(|x| x.id == m);
                        self.found.sort_by_key(|f| order(f.media));
                        self.found.iter().position(|f| f.media == media).unwrap_or(0)
                    });
                    self.found[at].known = known;
                    self.found[at].choose(&self.wish);
                    if !more {
                        self.job = None;
                        let name = st.doc.project.media_item(media).map_or("", |m| &m.name);
                        st.status = trn!("{n} moment found in “{name}”", "{n} moments found in “{name}”", self.found[at].clips.len(), name = name);
                    }
                    ctx.request_repaint();
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(TryRecvError::Disconnected) => {
                    self.failed.push(j.media);
                    self.job = None;
                }
            }
        }
        // A file still being opened has no sound yet.
        if self.job.is_none() && self.todo.first().is_some_and(|m| !st.rt.is_opening(*m)) {
            let media = self.todo.remove(0);
            self.job = Some(start(st, ctx, media));
        }
    }

    /// The viewer moves the in and out points of the moment it plays.
    fn follow(&mut self, st: &mut State) {
        let place = self.playing();
        let Some(o) = &mut self.opened else { return };
        let (media, before) = (o.media, o.before);
        if let (Some((f, c)), true) = (place, st.source.item == Some(Item::Media(media))) {
            if let Some(range) = st.marks.get(&media).filter(|r| **r != o.range) {
                o.range = *range;
                self.found[f].clips[c].range = *range;
            }
            return;
        }
        // Something else is opened: the media has its own points again.
        if st.marks.get(&media) == Some(&o.range) {
            match before {
                Some(b) => drop(st.marks.insert(media, b)),
                None => drop(st.marks.remove(&media)),
            }
        }
        self.opened = None;
    }

    // ---- What is done with the moments ---------------------------------------------------------

    fn piece(&self, p: Place) -> Piece {
        Piece::of(self.found[p.0].media, Some(self.clip(p).range))
    }

    fn act(&mut self, st: &mut State, action: Option<Action>) {
        match action {
            None => {}
            Some(Action::Play((f, c))) => {
                let (media, clip) = (self.found[f].media, &self.found[f].clips[c]);
                let before = match self.opened.take() {
                    Some(o) if o.media == media => o.before,
                    _ => st.marks.get(&media).copied(),
                };
                self.opened = Some(Opened { media, best: clip.moment.best, range: clip.range, before });
                source_viewer::play(st, media, clip.range);
            }
            Some(Action::Check((f, c))) => {
                let clip = &mut self.found[f].clips[c];
                (clip.checked, clip.by_hand) = (!clip.checked, true);
            }
            Some(Action::Place(places, to)) => {
                let list: Vec<Piece> = places.iter().map(|p| self.piece(*p)).collect();
                let empty = st.doc.project.duration() <= Time::ZERO;
                st.show_time = None;
                media_ui::place(st, &list, to);
                let Some(start) = st.show_time else { return };
                // To be watched at once, from the first of them.
                if !st.playing {
                    st.set_cursor(start);
                }
                st.show_all |= empty;
                let time = st.doc.project.settings.frame_rate.timecode(start);
                let status = trn!("{n} clip placed at {time}", "{n} clips placed at {time}", list.len(), time = time);
                st.status = crate::clip_sounds::with_note(st, status, &st.selection);
                st.source.shown = false;
            }
            Some(Action::Keep(places)) => {
                if places.is_empty() {
                    return;
                }
                let parts: Vec<_> = places.iter().map(|p| (self.found[p.0].media, self.clip(*p))).map(|(m, c)| (m, c.range, format!("{} {}", clock(c.range.0), words(&c.moment)))).collect();
                st.doc.edit(n_("Keep the best moments"), |p| {
                    for (media, range, name) in &parts {
                        pieces::keep(p, *media, *range, name);
                    }
                });
                st.status = trn!("{n} part kept under its media, in Project media", "{n} parts kept under their media, in Project media", parts.len());
            }
            Some(Action::Fill(places)) => {
                let of = |p: &Place| (self.found[p.0].media, self.clip(*p));
                let choices = places.iter().map(of).map(|(media, c)| Choice { media, range: Some(c.range), best: Some(c.moment.best) });
                crate::spots_ui::fill_empty(st, choices.collect());
            }
            Some(Action::Forget((f, c))) => self.found[f].clips[c].gone = true,
        }
    }

    // ---- The panel -----------------------------------------------------------------------------

    fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let all = recordings(st);
        if all.is_empty() && self.found.is_empty() {
            theme::empty(ui, icons::STAR, tr!("The best moments of a long recording are found here: kills, gunshots, shouts, laughs. Add a video with its sound to the project."));
            return;
        }
        let about = self.about(st);
        let low = ui.available_height() < TALL;
        ui.horizontal(|ui| {
            let name = |id: Id| st.doc.project.media_item(id).map_or(String::new(), |m| m.name.clone());
            let every = trn!("{n} recording", "All the recordings ({n})", all.len());
            let chosen = about.map_or(every.clone(), name);
            let mut to = None;
            theme::combo("highlights of").width(theme::beside(ui, 2)).height(320.0).selected_text(chosen).truncate().show_ui(ui, |ui| {
                if all.len() > 1 && ui.selectable_label(about.is_none(), &every).clicked() {
                    to = Some(None);
                }
                for id in &all {
                    if ui.selectable_label(about == Some(*id), name(*id)).clicked() {
                        to = Some(Some(*id));
                    }
                }
            });
            if to.is_some() {
                self.target = to;
            }
            let kinds = low && self.found.iter().any(|f| about.is_none_or(|m| m == f.media));
            theme::menu(ui, icons::OPTIONS, tr!("Order, length of the clips"), |ui| {
                if kinds {
                    for k in self.kinds(about) {
                        let (name, tip, _) = KINDS[k];
                        let mut wanted = *on(&mut self.wish, k);
                        if ui.checkbox(&mut wanted, rveg_core::i18n::tr(name)).on_hover_text(rveg_core::i18n::tr(tip)).changed() {
                            self.change(|w| *on(w, k) = wanted);
                        }
                    }
                    ui.separator();
                }
                self.options(ui)
            });
            theme::help(ui, tr!("Click: watch it, and trim it under the picture · check: take it · drag: onto the timeline\nIn the viewer, down and up arrows: next and previous · X: check or not"));
        });
        let about = self.about(st);
        let wanted: Vec<Id> = about.map_or(all, |m| vec![m]);
        if let Some(j) = &self.job {
            ui.add_space(4.0);
            let (share, first) = (self.share(), self.found.iter().all(|f| f.media != j.media));
            let percent = format!("{:.0}", share * 100.0);
            let text = if first { tr!("Listening… {percent}%", percent = percent) } else { tr!("Looking for the kills… {percent}%", percent = percent) };
            let stop = ui.horizontal(|ui| {
                let width = ui.available_width() - 30.0;
                ui.allocate_ui(vec2(width, 26.0), |ui| theme::progress_bar(ui, &text, share));
                theme::tool(ui, icons::CLOSE, tr!("Cancel")).clicked()
            });
            if stop.inner {
                self.stop();
            }
        }
        let missing: Vec<Id> = wanted.iter().copied().filter(|m| self.found.iter().all(|f| f.media != *m)).collect();
        let known = missing.len() < wanted.len();
        if !missing.is_empty() && self.job.is_none() && self.todo.is_empty() {
            self.invite(ui, st, &missing, known);
        }
        if known {
            self.list(ui, st, about, low);
        }
    }

    /// Not listened to yet: what to do for it.
    fn invite(&mut self, ui: &mut egui::Ui, st: &mut State, missing: &[Id], known: bool) {
        if known {
            ui.add_space(4.0);
            if ui.button(trn!("Listen to the other one", "Listen to the {n} others", missing.len())).clicked() {
                self.todo = missing.to_vec();
            }
            return;
        }
        theme::empty(ui, icons::STAR, tr!("Rustyveg listens to the recording, looks for the kills, and proposes the clips worth keeping. Everything stays on this computer."));
        ui.add_space(10.0);
        ui.vertical_centered(|ui| {
            if theme::main_button(ui, true, tr!("Find the best moments")).clicked() {
                self.todo = missing.to_vec();
                self.failed.clear();
            }
            if missing.iter().any(|m| self.failed.contains(m)) {
                ui.add_space(6.0);
                ui.label(theme::warning(tr!("Its sound could not be read")));
            } else {
                ui.add_space(4.0);
                let length = missing.iter().filter_map(|m| st.rt.duration(*m)).fold(Time::ZERO, |a, b| a + b);
                ui.label(theme::note(length_text(length)));
            }
        });
    }

    fn options(&mut self, ui: &mut egui::Ui) {
        let before = self.best_first;
        ui.radio_value(&mut self.best_first, false, tr!("In the order of the recording"));
        ui.radio_value(&mut self.best_first, true, tr!("The best first"));
        if self.best_first != before {
            self.save();
        }
        ui.separator();
        ui.label(theme::note(tr!("Longest clip")));
        for l in LONGEST {
            let text = if l < 60.0 { tr!("{n} s", n = l) } else { tr!("{n} min", n = l / 60.0) };
            if ui.radio(self.wish.longest == l, text).clicked() && self.wish.longest != l {
                self.change(|w| w.longest = l);
            }
        }
    }

    /// What was found: what to look for, the whole recording, how many to take, and the moments.
    fn list(&mut self, ui: &mut egui::Ui, st: &mut State, about: Option<Id>, low: bool) {
        if low {
            let height = (ui.available_height() - FOOT).max(ROW);
            let mut end = (Vec::new(), Vec::new());
            ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
                theme::scroll(ui, "highlights", |ui| end = self.contents(ui, st, about, true));
            });
            self.foot(ui, st, end);
        } else {
            let end = self.contents(ui, st, about, false);
            self.foot(ui, st, end);
        }
    }

    /// What can be looked for there. The kills only where some were seen: the other games do not show
    /// them alike.
    fn kinds(&self, about: Option<Id>) -> std::ops::Range<usize> {
        let there = self.found.iter().filter(|f| about.is_none_or(|m| m == f.media));
        let kills = there.filter_map(|f| f.known.kills.as_ref()).any(|k| !k.is_empty());
        usize::from(!kills)..KINDS.len()
    }

    /// The list and what is above it. Those that are checked, and what is asked for.
    fn contents(&mut self, ui: &mut egui::Ui, st: &mut State, about: Option<Id>, scrolled: bool) -> (Vec<Place>, Vec<Action>) {
        if !scrolled {
            ui.add_space(4.0);
            theme::flow(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for k in self.kinds(about) {
                    let (name, tip, color) = KINDS[k];
                    if kind(ui, color, rveg_core::i18n::tr(name), *on(&mut self.wish, k)).on_hover_text(rveg_core::i18n::tr(tip)).clicked() {
                        self.change(|w| *on(w, k) ^= true);
                    }
                }
            });
        }
        let shown = self.shown(st);
        if shown.is_empty() {
            theme::empty(ui, icons::SEARCH, tr!("Nothing stands out: it is calm all along"));
            return (Vec::new(), Vec::new());
        }
        let mut actions: Vec<Action> = Vec::new();
        if let Some(f) = self.found.iter().position(|f| Some(f.media) == about) {
            self.view(ui, st, f, &shown, &mut actions);
        }
        let checked: Vec<Place> = shown.iter().copied().filter(|p| self.clip(*p).checked).collect();
        let total = checked.iter().map(|p| self.clip(*p).range).fold(Time::ZERO, |t, (a, b)| t + (b - a));
        ui.horizontal(|ui| {
            let text = trn!("{n} clip · {length}", "{n} clips · {length}", checked.len(), length = length_text(total));
            let width = ui.painter().layout_no_wrap(text.clone(), theme::font(theme::BODY), theme::TEXT).size().x;
            let mut count = checked.len();
            ui.spacing_mut().slider_width = (ui.available_width() - width - 14.0).max(40.0);
            if crate::grip::slider(ui, &mut count, 0..=shown.len(), |s| s.show_value(false)).on_hover_text(tr!("How many of the best ones are taken")).changed() {
                self.check_best(&shown, count);
            }
            ui.label(text);
        });
        ui.add_space(2.0);
        let several = about.is_none() && self.found.len() > 1;
        let mut lines = |ui: &mut egui::Ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            for place in &shown {
                self.line(ui, st, *place, several, &checked, &mut actions);
            }
        };
        if scrolled {
            lines(ui);
        } else {
            let height = (ui.available_height() - FOOT).max(ROW);
            ui.allocate_ui(vec2(ui.available_width(), height), |ui| theme::scroll(ui, "highlights", lines));
        }
        (checked, actions)
    }

    /// What is done with those that are checked.
    fn foot(&mut self, ui: &mut egui::Ui, st: &mut State, (checked, mut actions): (Vec<Place>, Vec<Action>)) {
        theme::buttons(ui, |ui| {
            let n = checked.len();
            let more = ui.add_enabled(n > 0, egui::Button::new(icons::CHEVRON_DOWN).min_size(vec2(24.0, 26.0))).on_hover_text(tr!("Elsewhere"));
            egui::Popup::menu(&more).show(|ui| {
                for (text, to) in [(tr!("Place at the cursor"), Where::Cursor), (tr!("Insert at the cursor, pushing what follows"), Where::Insert), (tr!("Place after the last clip"), Where::End)] {
                    if ui.button(text).clicked() {
                        actions.push(Action::Place(checked.clone(), to));
                    }
                }
                if crate::spots_ui::any_empty(&st.doc.project) && ui.button(tr!("Fill the montage")).on_hover_text(tr!("They take the empty places of the template, in this order")).clicked() {
                    actions.push(Action::Fill(checked.clone()));
                }
                ui.separator();
                if ui.button(tr!("Keep as parts in Project media")).clicked() {
                    actions.push(Action::Keep(checked.clone()));
                }
            });
            if theme::main_button(ui, n > 0, tr!("Place on the timeline")).on_hover_text(tr!("Those that are checked, one after another, after the last clip")).clicked() {
                actions.push(Action::Place(checked.clone(), Where::End));
            }
        });
        for a in actions {
            self.act(st, Some(a));
        }
    }

    /// The whole recording, its moments as bars: the higher, the better.
    fn view(&mut self, ui: &mut egui::Ui, st: &State, f: usize, shown: &[Place], actions: &mut Vec<Action>) {
        ui.add_space(2.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), VIEW), Sense::click());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::ROUND, theme::FIELD);
        let length = self.found[f].known.length.max(1e-6);
        let x = |t: Time| rect.left() + (t.seconds() / length) as f32 * rect.width();
        let bar = |c: &Clip| {
            let (a, b) = (x(c.range.0).round(), x(c.range.1).round());
            Rect::from_min_max(pos2(a, rect.bottom() - 3.0 - (VIEW - 6.0) * c.moment.score.clamp(0.15, 1.0)), pos2(b.max(a + 3.0), rect.bottom() - 3.0))
        };
        let clips = &self.found[f].clips;
        let near = |p: egui::Pos2| {
            let far = |c: usize| (bar(&clips[c]).center().x - p.x).abs() - bar(&clips[c]).width() / 2.0;
            shown.iter().map(|s| s.1).min_by(|a, b| far(*a).total_cmp(&far(*b))).filter(|c| far(*c) < 4.0)
        };
        let hot = resp.hover_pos().and_then(near);
        let playing = self.playing().map(|p| p.1);
        for c in shown.iter().map(|s| s.1) {
            let color = clips[c].moment.signs.first().map_or(theme::DIM, |s| color(*s));
            let r = bar(&clips[c]);
            painter.rect_filled(r, 0.0, if clips[c].checked || hot == Some(c) { color } else { theme::faded(color, 0.35) });
            if playing == Some(c) {
                painter.rect_stroke(r.expand(1.0), 0.0, Stroke::new(1.0, theme::BRIGHT), StrokeKind::Outside);
            }
        }
        if playing.is_some() && st.source.shown {
            theme::vline(&painter, x(st.source.at), rect.y_range(), 1.0, theme::CURSOR);
        }
        if let Some(c) = hot {
            if resp.clicked() {
                actions.push(Action::Play((f, c)));
                self.reveal = Some((f, c));
            }
            let c = &self.found[f].clips[c];
            resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(format!("{}\n{}", clock(c.range.0), words(&c.moment)));
        }
        ui.add_space(2.0);
    }

    fn line(&mut self, ui: &mut egui::Ui, st: &mut State, place: Place, several: bool, checked: &[Place], actions: &mut Vec<Action>) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        if self.reveal == Some(place) {
            self.reveal = None;
            ui.scroll_to_rect(rect, None);
        }
        if !ui.is_rect_visible(rect) {
            return;
        }
        let ctx = ui.ctx().clone();
        let (media, clip) = (self.found[place.0].media, self.clip(place).clone());
        let resp = ui.interact(rect, egui::Id::unique(("highlight", media, clip.moment.best)), Sense::click_and_drag());
        let playing = self.playing() == Some(place);
        let hot = resp.hovered() || resp.dragged();
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::ROUND, if playing { theme::faded(theme::CHOSEN, 0.55) } else if hot { theme::RAISED } else { theme::faded(theme::BAR, 0.6) });
        let mut taken = clip.checked;
        let mark = Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), vec2(18.0, 18.0));
        // In a corner of the line, which keeps its height.
        if ui.new_child(egui::UiBuilder::new().max_rect(mark)).add(egui::Checkbox::without_text(&mut taken)).on_hover_text(tr!("Take it or not (X)")).changed() {
            actions.push(Action::Check(place));
        }

        // Its picture: the strongest instant, or what is under the mouse.
        let (a, b) = clip.range;
        let picture = Rect::from_min_size(pos2(rect.left() + 26.0, rect.top() + 3.0), vec2(((ROW - 6.0) * 16.0 / 9.0).round(), ROW - 6.0));
        painter.rect_filled(picture, theme::ROUND, theme::FIELD);
        let over = resp.hover_pos().filter(|p| picture.contains(*p)).map(|p| ((p.x - picture.left()) / picture.width()).clamp(0.0, 1.0));
        let skimmed = over.map(|x| a + (b - a).scale(f64::from((x * SKIM).floor() / SKIM)));
        let inside = painter.with_clip_rect(picture.intersect(ui.clip_rect()));
        if st.rt.has_video(media) {
            let src = st.rt.video(media);
            media_ui::paint_frame(&ctx, st.media.thumbs(), &inside, picture, &src, skimmed.unwrap_or(clip.moment.best.clamp(a, b)));
        } else if let Some(wave) = st.rt.audio(media).and_then(|s| crate::waves::get(&ctx, &s)) {
            crate::waves::paint(&inside, picture.shrink2(vec2(2.0, 6.0)), &wave, (a.seconds(), b.seconds()), theme::AUDIO);
        }
        if let Some(x) = over {
            theme::vline(&inside, picture.left() + x * picture.width(), picture.y_range(), 1.0, Color32::WHITE);
        }
        theme::badge(&inside, picture.right_bottom() - vec2(2.0, 2.0), Align2::RIGHT_BOTTOM, &length_text(b - a), theme::BRIGHT);

        // When it is, what happens, how good it is.
        let (left, right) = (picture.right() + 8.0, rect.right() - 6.0);
        let bright = if clip.checked || hot || playing { theme::BRIGHT } else { theme::DIM };
        let time = clock(skimmed.unwrap_or(a));
        let time = painter.text(pos2(left, rect.top() + 5.0), Align2::LEFT_TOP, time, theme::digits(theme::BODY), if skimmed.is_some() { theme::MARK } else { bright });
        let name = st.doc.project.media_item(media).map_or("", |m| &m.name);
        if several {
            let name = theme::cut(&painter, name, theme::font(theme::TINY), theme::DIM, right - time.right() - 8.0);
            painter.galley(pos2(right - name.size().x, rect.top() + 7.0), name, theme::DIM);
        }
        let what = theme::cut(&painter, &words(&clip.moment), theme::font(theme::SMALL), bright, right - left);
        painter.galley(pos2(left, rect.top() + 23.0), what, bright);
        let color = clip.moment.signs.first().map_or(theme::DIM, |s| color(*s));
        let bar = Rect::from_min_max(pos2(left, rect.bottom() - 9.0), pos2(right, rect.bottom() - 6.0));
        painter.rect_filled(bar, 0.0, theme::FIELD);
        painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * clip.moment.score, bar.height())), 0.0, if clip.checked { color } else { theme::faded(color, 0.45) });

        let these: Vec<Place> = if clip.checked { checked.to_vec() } else { vec![place] };
        if resp.dragged() {
            let list: Vec<(String, Piece)> = these.iter().map(|p| (words(&self.clip(*p).moment), self.piece(*p))).collect();
            let text = if these.len() > 1 { trn!("{n} clip", "{n} clips", these.len()) } else { icons::with(icons::FILM, words(&clip.moment)) };
            resp.dnd_set_drag_payload(Payload::Media(list));
            media_ui::drag_label(&ctx, &text);
            return;
        }
        if resp.clicked() {
            actions.push(if ui.input(|i| i.modifiers.command) { Action::Check(place) } else { Action::Play(place) });
        }
        resp.context_menu(|ui| {
            for (text, action) in [
                (tr!("Watch it"), Action::Play(place)),
                (tr!("Place at the cursor"), Action::Place(vec![place], Where::Cursor)),
                (tr!("Insert at the cursor, pushing what follows"), Action::Place(vec![place], Where::Insert)),
                (tr!("Place after the last clip"), Action::Place(vec![place], Where::End)),
                (tr!("Keep as a part in Project media"), Action::Keep(vec![place])),
                (tr!("Remove from this list"), Action::Forget(place)),
            ] {
                if ui.button(text).clicked() {
                    actions.push(action);
                    ui.close();
                }
            }
        });
    }
}

impl Found {
    /// The moment this instant was the strongest of: it may have grown since, or be cut in two.
    fn at(&self, best: Time) -> Option<usize> {
        nearest(&self.clips, |c| c.moment.start <= best && best <= c.moment.end, best)
    }

    /// Chooses its moments; what was decided for those that stay is kept.
    fn choose(&mut self, wish: &Wish) {
        let before = std::mem::take(&mut self.clips);
        let first = |m: Moment| Clip { range: (m.start, m.end), checked: m.score >= GOOD_ONE, by_hand: false, gone: false, moment: m };
        let again = |c: Clip| match nearest(&before, |b| c.moment.start <= b.moment.best && b.moment.best <= c.moment.end, c.moment.best).map(|i| &before[i]) {
            Some(b) => Clip {
                range: if b.range == (b.moment.start, b.moment.end) { c.range } else { b.range },
                checked: if b.by_hand { b.checked } else { c.checked },
                by_hand: b.by_hand,
                gone: b.gone,
                ..c
            },
            None => c,
        };
        self.clips = highlights::find(&self.known, wish).into_iter().map(first).map(again).collect();
    }
}

/// Among those kept by `which`, the one whose strongest instant is the nearest to this one.
fn nearest(clips: &[Clip], which: impl Fn(&Clip) -> bool, best: Time) -> Option<usize> {
    let far = |i: usize| (clips[i].moment.best - best).0.abs();
    (0..clips.len()).filter(|i| which(&clips[*i])).min_by_key(|i| far(*i))
}

/// Listens to a recording in the background, then looks for the kills in its pictures.
fn start(st: &State, ctx: &egui::Context, media: Id) -> Job {
    /// Of the time it takes, the share for the sound.
    const SOUND: f32 = 0.1;
    let (say, said) = channel();
    let (share, stop): (Arc<AtomicU32>, Arc<AtomicBool>) = Default::default();
    let job = Job { media, said, share: share.clone(), stop: stop.clone() };
    let (rt, ctx) = (st.rt.clone(), ctx.clone());
    let path = st.doc.project.media_item(media).and_then(|m| if let MediaSource::File { path } = &m.source { Some((rt.resolve(path), m.reading)) } else { None });
    let filmed = rt.has_video(media) && rt.duration(media).is_some();
    std::thread::spawn(move || {
        let each = |from: f32, to: f32, x: f32| {
            share.store((from + (to - from) * x).to_bits(), Ordering::Relaxed);
            !stop.load(Ordering::Relaxed)
        };
        let Some(mut known) = highlights::listen(&rt, media, &|x| each(0.0, SOUND, x)) else { return };
        let info = path.filter(|_| filmed && highlights::has_shots(&known)).and_then(|(p, reading)| Some((rveg_media::probe_as(&p, reading).ok()?.video?, p)));
        let _ = say.send((known.clone(), info.is_some()));
        ctx.request_repaint();
        if let Some((info, path)) = info {
            match rveg_media::kills(&path, &info, known.length, &|x| each(SOUND, 1.0, x)) {
                Ok(Some(kills)) => known.kills = Some(kills),
                Ok(None) => return,
                Err(_) => {}
            }
            let _ = say.send((known, false));
            ctx.request_repaint();
        }
    });
    job
}

/// A kind of moment, looked for or not.
fn kind(ui: &mut egui::Ui, color: Color32, text: &str, on: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::font(theme::BODY), theme::TEXT);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 28.0, theme::ROW), Sense::click());
    let (fill, words) = match (on, resp.hovered()) {
        (_, true) => (theme::HOVER, theme::BRIGHT),
        (true, _) => (theme::RAISED, theme::BRIGHT),
        _ => (theme::FIELD, theme::FAINT),
    };
    ui.painter().rect_filled(rect, theme::ROUND, fill);
    let mark = Rect::from_center_size(pos2(rect.left() + 11.0, rect.center().y), vec2(8.0, 8.0));
    if on {
        ui.painter().rect_filled(mark, 0.0, color);
    } else {
        ui.painter().rect_stroke(mark, 0.0, Stroke::new(1.0, theme::faded(color, 0.6)), StrokeKind::Inside);
    }
    ui.painter().galley_with_override_text_color(pos2(rect.left() + 21.0, rect.center().y - galley.size().y / 2.0), galley, words);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::PluginRef;
    use rveg_engine::{Document, Project, ProjectSettings};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn moment(start: f64, end: f64, score: f32) -> Clip {
        let moment = Moment { start: s(start), end: s(end), best: s((start + end) / 2.0), score, kills: 1, signs: vec![Sign::Kill, Sign::Shots] };
        Clip { range: (moment.start, moment.end), moment, checked: score >= GOOD_ONE, by_hand: false, gone: false }
    }

    /// Three moments of a sound, with nothing to listen to.
    fn state() -> (State, Id) {
        let mut p = Project::new(ProjectSettings::default());
        let sound = rveg_audio::sounds::library().into_iter().find(|x| x.id == "sfx.whip").expect("whip");
        let id = p.add_media("Match", MediaSource::AudioGenerator { generator: PluginRef { ..sound.generator } });
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        st.highlights.target = Some(None);
        st.highlights.found = vec![Found { media: id, known: Known::default(), clips: vec![moment(0.0, 0.1, 0.5), moment(0.1, 0.25, 0.9), moment(0.25, 0.3, 0.2)] }];
        (st, id)
    }

    #[test]
    fn those_that_are_checked_go_to_the_timeline_in_their_order() {
        let (mut st, id) = state();
        automate(&mut st, "place");
        let starts: Vec<(Time, Time)> = st.doc.project.audio_tracks[0].events.iter().map(|e| (e.start, e.length)).collect();
        assert_eq!(starts, [(s(0.0), s(0.1)), (s(0.1), s(0.15))]);
        assert!(st.cursor == Time::ZERO && st.show_all, "seen from the start");
        assert_eq!(st.doc.undo().as_deref(), Some("Add media"), "one step");
        // The best one only; then the best first, all of them; as parts.
        automate(&mut st, "count=1");
        assert_eq!(st.highlights.found[0].clips.iter().map(|c| c.checked).collect::<Vec<_>>(), [false, true, false]);
        automate(&mut st, "best,count=3");
        assert_eq!(st.highlights.shown(&st), [(0, 1), (0, 0), (0, 2)]);
        automate(&mut st, "parts");
        let parts = &st.doc.project.media_item(id).expect("the sound").parts;
        assert_eq!((parts.len(), parts.iter().map(|p| (p.end - p.start).seconds()).fold(0.0, f64::max)), (3, 0.15));
        assert!(parts[0].name.starts_with("0:00 "), "{}", parts[0].name);
    }

    #[test]
    fn the_viewer_trims_a_moment_and_gives_the_media_its_points_back() {
        let (mut st, id) = state();
        let ctx = egui::Context::default();
        st.marks.insert(id, (s(0.02), s(0.04)));
        automate(&mut st, "play=1");
        assert_eq!((st.marks[&id], st.source.item), ((s(0.1), s(0.25)), Some(Item::Media(id))));
        st.marks.insert(id, (s(0.12), s(0.2)));
        poll(&mut st, &ctx);
        assert_eq!(st.highlights.found[0].clips[1].range, (s(0.12), s(0.2)));
        // From one to the next, then something else.
        automate(&mut st, "play=0");
        poll(&mut st, &ctx);
        assert_eq!((st.marks[&id], st.highlights.found[0].clips[1].range), ((s(0.0), s(0.1)), (s(0.12), s(0.2))));
        st.source.item = None;
        poll(&mut st, &ctx);
        assert_eq!(st.marks[&id], (s(0.02), s(0.04)));
        assert!(st.highlights.opened.is_none());
        // The media is taken out of the project.
        st.doc.edit("Remove", |p| p.media.clear());
        poll(&mut st, &ctx);
        assert!(st.highlights.found.is_empty());
    }

    #[test]
    fn what_was_decided_stays_when_something_else_is_looked_for() {
        use rveg_audio::ears::{EVERY, Heard};
        let mut heard = vec![Heard { level: -40.0, ..Heard::default() }; 300];
        for j in (40..44).chain(150..156) {
            heard[j] = Heard { shots: 0.9, level: -5.0, ..Heard::default() };
        }
        heard[240..246].fill(Heard { laugh: 0.3, level: -28.0, ..Heard::default() });
        let known = Known { length: 300.0 * EVERY, heard: vec![heard], kills: None };
        let mut f = Found { media: Id::default(), known, clips: Vec::new() };
        f.choose(&Wish::default());
        assert_eq!(f.clips.len(), 3);
        let range = (f.clips[1].range.0 - s(1.0), f.clips[1].range.1);
        (f.clips[0].checked, f.clips[0].by_hand, f.clips[1].range, f.clips[2].gone) = (false, true, range, true);
        f.choose(&Wish { laughs: false, ..Wish::default() });
        assert_eq!((f.clips.len(), f.clips[0].checked, f.clips[1].range), (2, false, range));
        // The kills are known afterwards: the first moment is longer, its strongest instant is another.
        let (end, best) = (f.clips[0].moment.end, f.clips[0].moment.best);
        f.known.kills = Some(vec![23.0, 25.0]);
        f.choose(&Wish::default());
        assert!(f.clips[0].moment.end > end && f.clips[0].moment.best != best, "{:?}", f.clips[0].moment);
        assert_eq!((f.clips[0].moment.kills, f.clips[0].checked, f.at(best)), (2, false, Some(0)));
    }
}
