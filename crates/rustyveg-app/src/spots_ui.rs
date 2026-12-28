//! The page "This montage" of the Templates panel: its music, its texts and the places of its clips, one
//! line for each, in the order of the timeline.
//!
//! A place takes another clip and keeps what was made there: the cuts, the speed, the effects, the
//! transitions ([`rveg_engine::slots`]). Another music, and the montage is laid on its beats
//! ([`rveg_engine::remusic`]). Files go in the places left empty, in their order; the long recordings
//! are listened to first, and give their best moments ([`crate::highlights_ui`]).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, CursorIcon, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::{decimal, n_};
use rveg_core::{Time, tr, trn};
use rveg_engine::beats::Beats;
use rveg_engine::pieces::{self, Piece};
use rveg_engine::slots::{self, Choice, Slot};
use rveg_engine::{Id, MediaSource, Project, Runtime, edit, remusic, template};

use crate::app::{Payload, State};
use crate::sound_library::length_text;
use crate::text_ui::clock;
use crate::{highlights_ui, icons, media_ui, outside, source_viewer, theme};

/// Height of a line, and of the music.
const ROW: f32 = 54.0;
const WAVE: f32 = 34.0;
/// A file this long (seconds) is looked through when there are several places to fill.
const RECORDING: f64 = 60.0;
/// Pictures skimmed through under the mouse.
const SKIM: f32 = 32.0;

/// What files being opened are for.
#[derive(Clone, Debug, PartialEq)]
pub enum To {
    /// The place made of these clips; the other files, the places left empty.
    Place(Vec<Id>),
    Empty,
    Music,
    /// They become takes of this clip.
    Take(Id),
}

/// A line of the list.
struct Line {
    slot: Slot,
    name: String,
    /// The length of its media, in seconds; none for a photo or an empty place.
    length: Option<f64>,
    /// Slowed down to this fraction of its speed: its media is too short.
    slowed: Option<f64>,
    loops: bool,
    silent: bool,
}

/// What filling places did, in all.
#[derive(Debug, Default, PartialEq)]
struct Report {
    filled: usize,
    slowed: usize,
    looped: usize,
    silent: usize,
    analyze: Vec<Id>,
}

/// A music being listened to, for its beat.
struct Tune {
    new: Id,
    from: Option<Time>,
    beats: Receiver<Vec<(Id, Option<Beats>)>>,
}

/// The passage of a place being moved: its clips, what the bar shows (from, length), and how far
/// the mouse went.
struct Held {
    clips: Vec<Id>,
    view: (f64, f64),
    moved: f32,
}

#[derive(Default)]
pub struct Spots {
    /// The state of the project the lines are those of.
    seen: Option<u64>,
    lines: Vec<Line>,
    texts: Vec<(Id, String)>,
    music: Option<Id>,
    /// A music chosen, then listened to.
    next: Option<(Id, Option<Time>)>,
    tune: Option<Tune>,
    /// Recordings being looked through for the places left empty.
    looked: Vec<Id>,
    /// Stabilized clips whose new picture is to be analyzed, one after another.
    analyze: Vec<Id>,
    held: Option<Held>,
    /// Where the music is to start (seconds), while its part is dragged.
    music_from: Option<f64>,
    /// Where the lines were drawn, for the files dropped on them, and in which frame.
    drawn: Vec<(Rect, Vec<Id>)>,
    frame: u64,
}

/// What the page asks of the panel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ask {
    Save,
    Library,
}

/// A line dragged onto another one.
struct Moved(Vec<Id>);

enum Action {
    Go(usize),
    Pick(usize),
    Drop(usize, Vec<Choice>),
    Empty(usize),
    Stays(usize, bool),
    Swap(Vec<Id>, usize),
    Slide(f64),
    Watch(usize),
}

// ---- What is done --------------------------------------------------------------------------------

/// The places with nothing in them yet, in the order of the timeline.
fn empties(p: &Project, rt: &Runtime) -> Vec<Slot> {
    slots::all(p, rt).into_iter().filter(|s| s.empty && !s.stays).collect()
}

/// Is there a place to fill?
pub fn any_empty(p: &Project) -> bool {
    p.media.iter().any(|m| m.is_empty_slot())
}

/// The clip is the card of an empty place.
pub fn is_card(p: &Project, clip: Id) -> bool {
    let media = edit::video_event(p, clip).map(|e| e.media).or_else(|| edit::audio_event(p, clip).map(|e| e.media));
    media.and_then(|m| p.media_item(m)).is_some_and(|m| m.is_empty_slot())
}

fn put(p: &mut Project, rt: &Runtime, pairs: &[(Vec<Id>, Choice)]) -> Report {
    let mut r = Report::default();
    for (clips, choice) in pairs {
        let Some(done) = slots::fill(p, rt, clips, choice) else { continue };
        r.filled += 1;
        r.slowed += usize::from(done.slowed.is_some());
        r.looped += usize::from(done.loops);
        r.silent += usize::from(done.silent);
        r.analyze.extend(done.analyze);
    }
    r
}

/// What was done, and what is left to do.
fn told(r: &Report, left: usize) -> String {
    let mut said = vec![trn!("{n} clip placed in the montage", "{n} clips placed in the montage", r.filled)];
    if r.looped > 0 {
        said.push(trn!("{n} too short: it starts again", "{n} too short: they start again", r.looped));
    } else if r.slowed > 0 {
        said.push(trn!("{n} too short: it is slowed down", "{n} too short: they are slowed down", r.slowed));
    }
    if r.silent > 0 {
        said.push(trn!("{n} without sound", "{n} without sound", r.silent));
    }
    if left > 0 {
        said.push(trn!("{n} still to choose", "{n} still to choose", left));
    }
    said.join("  ·  ")
}

/// Puts these in these places: one step of the history.
fn fill(st: &mut State, pairs: &[(Vec<Id>, Choice)]) {
    let rt = st.rt.clone();
    let mut report = Report::default();
    st.doc.edit(n_("Fill the montage"), |p| report = put(p, &rt, pairs));
    st.status = if report.filled > 0 { told(&report, empties(&st.doc.project, &rt).len()) } else { tr!("No clip could be placed").to_owned() };
    st.templates.spots.analyze.extend(report.analyze);
}

/// The picture of these stabilized clips is another one: it is to be analyzed.
pub fn analyze(st: &mut State, clips: Vec<Id>) {
    st.templates.spots.analyze.extend(clips);
}

/// These take the empty places, in their order.
pub fn fill_empty(st: &mut State, choices: Vec<Choice>) {
    let places = empties(&st.doc.project, &st.rt).into_iter().map(|s| s.clips);
    let pairs: Vec<(Vec<Id>, Choice)> = places.zip(choices).collect();
    fill(st, &pairs);
}

/// A media, or the passage chosen in it.
fn choice(st: &State, media: Id) -> Choice {
    Choice { media, range: st.marks.get(&media).copied(), best: None }
}

/// Files that have just joined the project go where they were meant to: part of the same step.
/// Returns what to say of it.
pub fn receive(st: &mut State, media: &[Id], to: &To) -> String {
    if let To::Take(clip) = to {
        return crate::takes_ui::receive(st, *clip, media);
    }
    let rt = st.rt.clone();
    let seen: Vec<Id> = media.iter().copied().filter(|m| rt.has_video(*m) && !rt.is_offline(*m) && !rt.awaits_picture(*m)).collect();
    let empty = empties(&st.doc.project, &rt);
    let mut places: Vec<Vec<Id>> = if let To::Place(clips) = to { vec![clips.clone()] } else { Vec::new() };
    let longest = empty.iter().map(Slot::needs).fold(0.0, f64::max);
    places.extend(empty.into_iter().map(|s| s.clips).filter(|c| to != &To::Place(c.clone())));
    let looked: Vec<Id> = if seen.len() < places.len() && *to == To::Empty { seen.iter().copied().filter(|m| is_recording(st, *m, longest)).collect() } else { Vec::new() };
    let pairs: Vec<(Vec<Id>, Choice)> = places.into_iter().zip(seen.iter().filter(|m| !looked.contains(m)).map(|m| choice(st, *m))).collect();
    let report = put(&mut st.doc.project, &rt, &pairs);
    let left = empties(&st.doc.project, &rt).len();
    st.templates.spots.analyze.extend(report.analyze.iter().copied());
    if !looked.is_empty() && left > 0 {
        look_through(st, looked);
        return tr!("Looking for the best moments: they will take the empty places").to_owned();
    }
    if report.filled > 0 { told(&report, left) } else { tr!("No clip could be placed").to_owned() }
}

/// Long enough to be looked through, rather than placed whole.
fn is_recording(st: &State, media: Id, longest: f64) -> bool {
    highlights_ui::can(st, media) && st.rt.duration(media).is_some_and(|d| d.seconds() > RECORDING.max(longest * 8.0))
}

/// The recordings with a picture, long enough to have moments.
fn recordings(st: &State) -> Vec<Id> {
    let all = st.doc.project.media.iter().map(|m| m.id);
    all.filter(|m| st.rt.has_video(*m) && highlights_ui::can(st, *m)).collect()
}

/// The best moments of these recordings take the empty places, once they are found.
fn look_through(st: &mut State, media: Vec<Id>) {
    highlights_ui::listen_to(st, &media);
    st.templates.spots.looked = media;
}

/// The best moments that were found take the empty places: as many as there are, in the order of
/// the recordings.
fn fill_with_moments(st: &mut State, media: &[Id]) {
    let places = empties(&st.doc.project, &st.rt);
    let mut best: Vec<(usize, Choice, f32)> = highlights_ui::moments(st, media).into_iter().enumerate().map(|(n, (choice, score))| (n, choice, score)).collect();
    best.retain(|(_, c, _)| !is_shown(&st.doc.project, c));
    best.sort_by(|a, b| b.2.total_cmp(&a.2));
    best.truncate(places.len());
    best.sort_by_key(|b| b.0);
    if best.is_empty() {
        st.status = tr!("Nothing stands out in these recordings: choose the clips yourself").to_owned();
        return;
    }
    let pairs: Vec<(Vec<Id>, Choice)> = places.into_iter().map(|s| s.clips).zip(best.into_iter().map(|b| b.1)).collect();
    fill(st, &pairs);
}

/// The timeline shows this passage already.
fn is_shown(p: &Project, c: &Choice) -> bool {
    let Some(best) = c.best.or(c.range.map(|r| r.0)) else { return false };
    let plays = |e: &rveg_engine::VideoEvent| e.media == c.media && e.take_offset <= best && best.seconds() <= e.source_seconds(e.length);
    p.video_tracks.iter().flat_map(|t| &t.events).any(plays)
}

/// What the project has and the timeline does not show yet: files, or the parts kept in them.
fn unused(st: &State) -> Vec<Choice> {
    let p = &st.doc.project;
    let uses = pieces::uses(p);
    let there = |m: Id| st.rt.has_video(m) && !st.rt.is_offline(m) && !uses.contains_key(&m);
    let files = p.media.iter().filter(|m| matches!(m.source, MediaSource::File { .. }) && there(m.id));
    let parts = |m: &rveg_engine::MediaItem| -> Vec<Choice> { m.parts.iter().map(|x| Choice { media: m.id, range: Some((x.start, x.end)), best: None }).collect() };
    files.flat_map(|m| if m.parts.is_empty() { vec![choice(st, m.id)] } else { parts(m) }).collect()
}

/// The empty places take what the project has. The long recordings left whole give their best
/// moments to those that remain.
fn fill_from_project(st: &mut State) {
    let places = empties(&st.doc.project, &st.rt);
    let longest = places.iter().map(Slot::needs).fold(0.0, f64::max);
    let all = unused(st);
    let (long, short): (Vec<Choice>, Vec<Choice>) = all.into_iter().partition(|c| c.range.is_none() && is_recording(st, c.media, longest));
    let more = places.len() > short.len();
    let pairs: Vec<(Vec<Id>, Choice)> = places.into_iter().map(|s| s.clips).zip(short).collect();
    if !pairs.is_empty() {
        fill(st, &pairs);
    }
    if more && !long.is_empty() {
        look_through(st, long.iter().map(|c| c.media).collect());
    }
}

/// A clip of the timeline, and those of the same place, take this; the others go in the empty
/// places. Returns whether something was done.
pub fn replace(st: &mut State, clip: Id, with: &[Piece]) -> bool {
    let Some(slot) = slots::of_clip(&st.doc.project, &st.rt, clip) else { return false };
    let choices: Vec<Choice> = with.iter().filter(|p| st.rt.has_video(p.media)).map(|p| Choice { media: p.media, range: p.range, best: None }).collect();
    if choices.is_empty() {
        st.status = tr!("A video or a photo is needed here").to_owned();
        return true;
    }
    drop_on(st, slot.clips, &choices);
    true
}

fn drop_on(st: &mut State, clips: Vec<Id>, choices: &[Choice]) {
    if st.not_ready(choices.iter().map(|c| c.media)) {
        return;
    }
    let mut places = vec![clips];
    if choices.len() > 1 {
        let others = empties(&st.doc.project, &st.rt).into_iter().map(|s| s.clips).filter(|c| *c != places[0]);
        places.extend(others.collect::<Vec<_>>());
    }
    let pairs: Vec<(Vec<Id>, Choice)> = places.into_iter().zip(choices.iter().copied()).collect();
    fill(st, &pairs);
}

/// Asks for a file to put in place of what a clip shows.
pub fn pick_for(st: &mut State, clip: Id) {
    let Some(slot) = slots::of_clip(&st.doc.project, &st.rt, clip) else { return };
    if let Some(paths) = crate::app::pick_media() {
        st.placing = Some((paths, To::Place(slot.clips)));
    }
}

fn swap(p: &mut Project, rt: &Runtime, a: &Slot, b: &Slot) {
    let of = |s: &Slot| (!s.empty).then(|| Choice { media: s.media, range: Some((Time::from_seconds(s.plays.0), Time::from_seconds(s.plays.1))), best: None });
    let (in_a, in_b) = (of(a), of(b));
    for (to, what) in [(a, in_b), (b, in_a)] {
        match what {
            Some(what) => drop(slots::fill(p, rt, &to.clips, &what)),
            None => drop(slots::empty(p, rt, &to.clips)),
        }
    }
    slots::number_cards(p, rt);
}

/// The music of the montage becomes this one. Its beat is looked for first, if it is not known.
pub fn set_music(st: &mut State, media: Id) {
    st.templates.spots.next = Some((media, None));
}

fn play_to(st: &mut State, new: Id, from: Option<Time>, beats: Vec<(Id, Option<Beats>)>) {
    let rt = st.rt.clone();
    let old = remusic::music(&st.doc.project, &rt);
    let mut changed = None;
    let mut added = false;
    st.doc.edit(n_("Change the music"), |p| {
        for (id, b) in beats {
            if let Some(m) = p.media.iter_mut().find(|m| m.id == id) {
                m.beats = m.beats.take().or(b);
            }
        }
        match old {
            Some(old) => changed = remusic::change(p, &rt, old, new, from.unwrap_or(Time::ZERO)),
            None => {
                let end = template::montage_end(p, &rt);
                let length = rt.duration(new).map_or(end, |d| d.min(end));
                let tracks = (0, p.audio_tracks.len());
                pieces::insert(p, &rt, &Piece::of(new, (length > Time::ZERO).then_some((Time::ZERO, length))), Time::ZERO, tracks, edit::Ripple::Off);
                added = true;
            }
        }
    });
    let name = st.doc.project.media_item(new).map_or("", |m| &m.name).to_owned();
    st.status = match changed {
        _ if added => tr!("“{name}” is the music of the montage", name = name),
        Some(c) => {
            let mut said = if c.on_beat { tr!("“{name}” is the music of the montage: the cuts are on its beats", name = name) } else { tr!("“{name}” is the music of the montage. No clear beat was found: the cuts stayed where they were", name = name) };
            if c.short {
                said += "  ·  ";
                said += tr!("it stops before the last clip");
            }
            said
        }
        None => tr!("“{name}” has no sound", name = name),
    };
}

/// Listens to a music, and to the one it replaces if its beat is not known either.
fn listen(st: &State, ctx: &egui::Context, new: Id, from: Option<Time>) -> Tune {
    let p = &st.doc.project;
    let unknown = |m: &Id| p.media_item(*m).is_some_and(|m| m.beats.is_none());
    let mut todo: Vec<Id> = remusic::music(p, &st.rt).into_iter().chain([new]).filter(unknown).collect();
    todo.dedup();
    let (tx, beats) = channel();
    let (rt, ctx) = (st.rt.clone(), ctx.clone());
    std::thread::spawn(move || {
        let of = |m: Id| Beats::detect(rt.audio(m)?.as_ref(), Time::ZERO, rt.duration(m)?);
        let _ = tx.send(todo.into_iter().map(|m| (m, of(m))).collect());
        ctx.request_repaint();
    });
    Tune { new, from, beats }
}

/// Follows what goes on in the background. Called at every frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    if let Some((new, from)) = st.templates.spots.next.take() {
        st.templates.spots.tune = Some(listen(st, ctx, new, from));
    }
    if let Some(t) = st.templates.spots.tune.take() {
        match t.beats.try_recv() {
            Ok(beats) => play_to(st, t.new, t.from, beats),
            Err(TryRecvError::Empty) => {
                st.templates.spots.tune = Some(t);
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(TryRecvError::Disconnected) => play_to(st, t.new, t.from, Vec::new()),
        }
    }
    if !st.templates.spots.looked.is_empty() && !st.highlights.busy() && !st.doc.is_live() {
        let media = std::mem::take(&mut st.templates.spots.looked);
        fill_with_moments(st, &media);
    }
    if !st.templates.spots.analyze.is_empty() && !st.stabilizing.busy() {
        st.stabilizing.request = Some(st.templates.spots.analyze.remove(0));
    }
    number(st);
}

/// The cards of the empty places say which one they are, and what they need, after every edit.
fn number(st: &mut State) {
    let now = st.content();
    if st.templates.numbered == Some(now) {
        return;
    }
    if any_empty(&st.doc.project) {
        // Not in the middle of a gesture.
        if st.doc.is_live() {
            return;
        }
        let rt = st.rt.clone();
        if slots::number_cards(&mut st.doc.project.clone(), &rt) {
            st.doc.note(|p| {
                slots::number_cards(p, &rt);
            });
        }
    }
    st.templates.numbered = Some(st.content());
}

/// Automated checks: `fill`, `moments`, `music=N` (the N-th media), `empty=N`, `swap=A-B`, `slide=N-SECONDS`,
/// `from=SECONDS` (where the music starts), `keep=N`, `go=N`. Returns whether the word was known.
pub fn automate(st: &mut State, name: &str, value: &str) -> bool {
    let n = value.split('-').next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
    let second = value.split_once('-').and_then(|(_, x)| x.parse::<f64>().ok()).unwrap_or(0.0);
    let mut s = std::mem::take(&mut st.templates.spots);
    s.look(st);
    let here = n < s.lines.len();
    let action = match name {
        "empty" if here => Some(Action::Empty(n)),
        "keep" if here => Some(Action::Stays(n, true)),
        "go" if here => Some(Action::Go(n)),
        "swap" if here && (second as usize) < s.lines.len() => Some(Action::Swap(s.lines[n].slot.clips.clone(), second as usize)),
        "slide" if here => {
            let l = &s.lines[n];
            s.held = Some(Held { clips: l.slot.clips.clone(), view: (0.0, 1.0), moved: 0.0 });
            Some(Action::Slide(second))
        }
        _ => None,
    };
    let known = action.is_some() || ["fill", "moments", "music", "from"].contains(&name);
    if let Some(a) = action {
        s.act(st, a);
        s.held = None;
        if let Some(label) = st.live_label.take() {
            st.doc.checkpoint(label);
        }
    }
    let music = s.music;
    st.templates.spots = s;
    match name {
        "fill" => fill_from_project(st),
        "moments" => look_through(st, recordings(st)),
        "music" => {
            if let Some(m) = st.doc.project.media.get(n).map(|m| m.id) {
                set_music(st, m);
            }
        }
        "from" => {
            if let Some(m) = music {
                play_to(st, m, Some(Time::from_seconds(value.parse().unwrap_or(0.0))), Vec::new());
            }
        }
        _ => {}
    }
    known
}

impl Spots {
    /// A music is being listened to, or recordings.
    pub fn busy(&self) -> bool {
        self.tune.is_some() || self.next.is_some() || !self.looked.is_empty() || !self.analyze.is_empty()
    }

    /// The place under the mouse, where files are dropped.
    pub fn place_at(&self, frame: u64, p: egui::Pos2) -> Option<Vec<Id>> {
        let drawn = self.frame + 2 > frame;
        self.drawn.iter().find(|(r, _)| drawn && r.contains(p)).map(|(_, clips)| clips.clone())
    }

    /// Reads the montage again if it changed.
    fn look(&mut self, st: &State) {
        let now = st.content();
        if self.seen == Some(now) {
            return;
        }
        self.seen = Some(now);
        let (p, rt) = (&st.doc.project, &st.rt);
        self.music = remusic::music(p, rt);
        self.texts = template::texts(p);
        self.lines = slots::all(p, rt).into_iter().map(|slot| {
            let length = rt.duration(slot.media).filter(|_| !slot.empty && !rt.is_still(slot.media)).map(Time::seconds);
            let slowed = slot.clips.first().and_then(|id| edit::video_event(p, *id)?.slot).map(|s| s.slowed).filter(|s| *s < 0.999);
            let heard = slot.clips.iter().any(|id| !edit::linked_sounds(p, *id).is_empty());
            Line {
                name: p.media_item(slot.media).map_or_else(String::new, |m| m.name.clone()),
                loops: length.is_some_and(|d| slot.plays.1 > d + 0.05),
                silent: heard && !slot.empty && !rt.is_opening(slot.media) && !rt.is_offline(slot.media) && !rt.has_audio(slot.media),
                length,
                slowed,
                slot,
            }
        }).collect();
    }

    fn act(&mut self, st: &mut State, action: Action) {
        let rt = st.rt.clone();
        match action {
            Action::Go(i) => {
                let s = &self.lines[i].slot;
                st.set_cursor(s.start);
                st.show_time = Some(s.start);
                st.source.shown = false;
                st.selection = s.clips.iter().flat_map(|id| edit::linked_sounds(&st.doc.project, *id)).chain(s.clips.iter().copied()).collect();
                st.selection.sort_unstable();
                st.selection.dedup();
            }
            Action::Pick(i) => pick_for(st, self.lines[i].slot.clips[0]),
            Action::Drop(i, choices) => {
                let clips = self.lines[i].slot.clips.clone();
                self.with(st, |st| drop_on(st, clips, &choices));
            }
            Action::Empty(i) => {
                let clips = self.lines[i].slot.clips.clone();
                st.doc.edit(n_("Empty a place of the montage"), |p| {
                    slots::empty(p, &rt, &clips);
                    slots::number_cards(p, &rt);
                });
                st.status = tr!("The clip is out, its place stays: cuts, speed, effects and transitions").to_owned();
            }
            Action::Stays(i, stays) => {
                let media = self.lines[i].slot.media;
                st.doc.edit(if stays { n_("Keep in the template") } else { n_("Can be replaced") }, |p| {
                    if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
                        m.stays = Some(stays);
                    }
                    slots::number_cards(p, &rt);
                });
            }
            Action::Swap(from, to) => {
                let Some(a) = self.lines.iter().find(|l| l.slot.clips == from).map(|l| l.slot.clone()) else { return };
                let b = self.lines[to].slot.clone();
                if a.clips != b.clips && !(a.empty && b.empty) {
                    st.doc.edit(n_("Swap two clips"), |p| swap(p, &rt, &a, &b));
                }
            }
            Action::Slide(by) => {
                let Some(h) = &self.held else { return };
                let mut p = st.doc.baseline().clone();
                slots::slide(&mut p, &rt, &h.clips, Time::from_seconds(by));
                let start = h.clips.iter().filter_map(|id| edit::span(&p, *id)).map(|s| (s.0, s.1)).min();
                if let Some((a, b)) = start.filter(|(a, b)| st.cursor < *a || st.cursor >= *b) {
                    st.set_cursor(a.min(b));
                }
                st.set_live_project(p);
                st.live_label = Some(n_("Another passage of a clip"));
            }
            Action::Watch(i) => source_viewer::open_clip(st, self.lines[i].slot.clips[0]),
        }
    }

    // ---- The page ------------------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) -> Option<Ask> {
        self.look(st);
        self.drawn.clear();
        let mut ask = None;
        if self.lines.is_empty() && self.texts.is_empty() {
            theme::empty(ui, icons::FILM, tr!("Edit something, and it can become a template: its clips are replaced, its cuts, effects and music stay."));
            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                if theme::main_button(ui, true, tr!("Choose a template")).clicked() {
                    ask = Some(Ask::Library);
                }
            });
            return ask;
        }
        let mut actions: Vec<Action> = Vec::new();
        let (low, height) = room(ui);
        ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
            theme::scroll(ui, "montage", |ui| {
                self.music_row(ui, st);
                self.listening(ui, st);
                self.words(ui, st);
                self.clips(ui, st, &mut actions);
                if low {
                    ask = self.foot(ui, st);
                }
            });
        });
        for a in actions {
            // Something else may have changed the montage in this frame.
            self.look(st);
            self.act(st, a);
        }
        if low { ask } else { self.foot(ui, st) }
    }

    /// The music: which one, what the montage plays of it, and another one.
    fn music_row(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let p = &st.doc.project;
        let current = self.music.and_then(|m| p.media_item(m)).map(|m| (m.id, m.name.clone(), m.beats.as_ref().map(|b| b.bpm), matches!(m.source, MediaSource::File { .. })));
        let mut picked = None;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let text = if current.as_ref().is_some_and(|c| c.3) { tr!("Change…") } else { tr!("Choose…") };
                let button = ui.add_enabled(self.tune.is_none(), egui::Button::new(text)).on_hover_text(tr!("Another music: the montage gets longer or shorter so that its cuts fall on the beats"));
                egui::Popup::menu(&button).show(|ui| {
                    let others = p.media.iter().filter(|m| Some(m.id) != self.music && matches!(m.source, MediaSource::File { .. }) && st.rt.has_audio(m.id) && !st.rt.has_video(m.id) && !rveg_engine::sounds::is_effect(p, &st.rt, m.id));
                    let others: Vec<(Id, &str)> = others.map(|m| (m.id, m.name.as_str())).take(12).collect();
                    for (id, name) in &others {
                        if ui.button(*name).clicked() {
                            picked = Some(Some(*id));
                        }
                    }
                    if !others.is_empty() {
                        ui.separator();
                    }
                    if ui.button(tr!("A file…")).clicked() {
                        picked = Some(None);
                    }
                });
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(icons::MUSIC).color(theme::AUDIO));
                    match &current {
                        Some((_, name, bpm, _)) => {
                            let name = bpm.map_or(name.clone(), |b| format!("{name}  ·  {} BPM", decimal(b, if (b - b.round()).abs() < 0.05 { 0 } else { 1 })));
                            theme::line(ui, theme::strong(name));
                        }
                        None => drop(theme::line(ui, egui::RichText::new(tr!("No music")).color(theme::DIM))),
                    }
                });
            });
        });
        match picked {
            Some(Some(media)) => self.next = Some((media, None)),
            Some(None) => {
                if let Some(path) = pick_music() {
                    st.placing = Some((vec![path], To::Music));
                }
            }
            None => {}
        }
        if let Some((id, _, _, true)) = current {
            self.music_part(ui, st, id);
        }
        ui.add_space(4.0);
    }

    /// The whole of the music, and the part of it the montage plays, which can be moved.
    fn music_part(&mut self, ui: &mut egui::Ui, st: &mut State, music: Id) {
        let Some(length) = st.rt.duration(music).map(Time::seconds).filter(|d| *d > 0.0) else { return };
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), WAVE), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::ROUND, theme::FIELD);
        if let Some(wave) = st.rt.audio(music).and_then(|s| crate::waves::get(ui.ctx(), &s)) {
            crate::waves::paint(&painter, rect.shrink2(vec2(0.0, 3.0)), &wave, (0.0, length), theme::faded(theme::AUDIO, 0.55));
        }
        let p = &st.doc.project;
        let start = remusic::starts(p, music).map_or(0.0, Time::seconds);
        let plays = template::montage_end(p, &st.rt).seconds().min(length);
        let from = self.music_from.unwrap_or(start);
        let x = |t: f64| rect.left() + (t / length) as f32 * rect.width();
        let part = Rect::from_x_y_ranges(x(from)..=x((from + plays).min(length)).max(x(from) + 3.0), rect.y_range());
        painter.rect_filled(part, theme::ROUND, theme::faded(theme::ACCENT, if resp.hovered() || resp.dragged() { 0.38 } else { 0.26 }));
        painter.rect_stroke(part, theme::ROUND, Stroke::new(1.0, theme::ACCENT), StrokeKind::Inside);
        crate::grip::body(&resp);
        if resp.dragged() {
            let by = f64::from(crate::grip::by(&resp).x / rect.width()) * length;
            self.music_from = Some((from + by).clamp(0.0, (length - plays).max(0.0)));
            theme::tip_at(&ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("music part"))), rect.left_bottom() + vec2(4.0, 6.0), moment(self.music_from.unwrap_or(0.0)), theme::BRIGHT);
        } else if resp.clicked() {
            // Where it was clicked becomes its start.
            let at = resp.interact_pointer_pos().map_or(0.0, |p| f64::from((p.x - rect.left()) / rect.width()) * length);
            self.music_from = Some(at.clamp(0.0, (length - plays).max(0.0)));
        }
        if !resp.dragged()
            && let Some(from) = self.music_from.take().filter(|f| (f - start).abs() > 0.01)
        {
            play_to(st, music, Some(Time::from_seconds(from)), Vec::new());
        }
        resp.on_hover_cursor(CursorIcon::Grab).on_hover_text(tr!("The part of the music that is played: drag it to start elsewhere. The cuts stay on the beats"));
    }

    /// What is being listened to.
    fn listening(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if let Some(t) = &self.tune {
            let name = st.doc.project.media_item(t.new).map_or("", |m| &m.name);
            ui.horizontal(|ui| {
                ui.spinner();
                theme::line(ui, theme::note(tr!("Looking for the beat of “{name}”…", name = name)));
            });
        }
        if !self.looked.is_empty() {
            let share = st.highlights.share();
            let stop = ui.horizontal(|ui| {
                let width = ui.available_width() - 30.0;
                ui.allocate_ui(vec2(width, 26.0), |ui| theme::progress_bar(ui, &tr!("Best moments: {percent}%", percent = format!("{:.0}", share * 100.0)), share));
                theme::tool(ui, icons::CLOSE, tr!("Cancel")).clicked()
            });
            if stop.inner {
                self.looked.clear();
                st.highlights.stop();
            }
        }
    }

    /// The titles, to be typed again.
    fn words(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if self.texts.is_empty() || !theme::fold(ui, "template texts", tr!("Texts"), Some(&self.texts.len().to_string()), true) {
            return;
        }
        ui.add_space(2.0);
        for (id, text) in &self.texts {
            let (mut typed, width) = (text.clone(), ui.available_width());
            let edit = if text.contains('\n') { egui::TextEdit::multiline(&mut typed).desired_rows(text.lines().count()) } else { egui::TextEdit::singleline(&mut typed) };
            let resp = ui.add(edit.id(egui::Id::unique(("template text", *id))).desired_width(width).margin(egui::Margin::symmetric(6, 3)));
            if resp.gained_focus()
                && let Some((a, b, _)) = edit::span(&st.doc.project, *id)
                && !(a..b).contains(&st.cursor)
            {
                st.set_cursor(a + (b - a).scale(0.5));
                st.show_time = Some(a);
            }
            if resp.changed() {
                template::set_text(&mut st.doc.project, *id, &typed);
                st.live(n_("Type title text"));
            }
        }
        ui.add_space(4.0);
    }

    fn clips(&mut self, ui: &mut egui::Ui, st: &mut State, actions: &mut Vec<Action>) {
        let (mut own, stay): (Vec<usize>, Vec<usize>) = (0..self.lines.len()).partition(|i| !self.lines[*i].slot.stays);
        own.sort_by_key(|i| self.lines[*i].slot.start);
        ui.spacing_mut().item_spacing.y = 3.0;
        if !own.is_empty() {
            let left = own.iter().filter(|i| self.lines[**i].slot.empty).count();
            let note = if left > 0 { trn!("{n} to choose", "{n} to choose", left) } else { own.len().to_string() };
            if theme::fold(ui, "template clips", tr!("Clips"), Some(&note), true) {
                for (n, i) in own.into_iter().enumerate() {
                    self.line(ui, st, i, Some(n + 1), actions);
                }
            }
        }
        if !stay.is_empty() && theme::fold(ui, "template stays", tr!("Part of the template"), Some(&stay.len().to_string()), true) {
            for i in stay {
                self.line(ui, st, i, None, actions);
            }
        }
    }

    fn line(&mut self, ui: &mut egui::Ui, st: &mut State, i: usize, number: Option<usize>, actions: &mut Vec<Action>) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let clips = self.lines[i].slot.clips.clone();
        if ui.ctx().viewport_id() == egui::ViewportId::ROOT {
            self.drawn.push((rect.intersect(ui.clip_rect()), clips.clone()));
        }
        if !ui.is_rect_visible(rect) {
            return;
        }
        let ctx = ui.ctx().clone();
        let l = &self.lines[i];
        let s = &l.slot;
        let resp = ui.interact(rect, egui::Id::unique(("place", clips[0])), Sense::click_and_drag());
        let aimed = resp.dnd_hover_payload::<Payload>().is_some_and(|p| matches!(*p, Payload::Media(_))) || resp.dnd_hover_payload::<Moved>().is_some_and(|m| m.0 != clips);
        let here = (s.start..s.end).contains(&st.cursor);
        let hot = resp.hovered() || resp.dragged() || self.held.as_ref().is_some_and(|h| h.clips == clips);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::ROUND, if here { theme::faded(theme::CHOSEN, 0.5) } else if hot { theme::RAISED } else { theme::faded(theme::BAR, 0.6) });
        let bright = if hot || here { theme::BRIGHT } else { theme::TEXT };
        let place = pos2(rect.left() + 12.0, rect.center().y);
        match number {
            Some(n) => painter.text(place, Align2::CENTER_CENTER, n, theme::digits(theme::BODY), if s.empty { theme::MARK } else { theme::DIM }),
            None => painter.text(place, Align2::CENTER_CENTER, icons::SHAPES, theme::font(theme::BODY), theme::DIM),
        };

        // Its picture, or what is under the mouse.
        let picture = Rect::from_min_size(pos2(rect.left() + 24.0, rect.top() + 3.0), vec2(((ROW - 6.0) * 16.0 / 9.0).round(), ROW - 6.0));
        painter.rect_filled(picture, theme::ROUND, theme::FIELD);
        let over = resp.hover_pos().filter(|p| picture.contains(*p) && !s.empty).map(|p| ((p.x - picture.left()) / picture.width()).clamp(0.0, 1.0));
        let at = over.map_or(0.5, |x| f64::from((x * SKIM).floor() / SKIM));
        let inside = painter.with_clip_rect(picture.intersect(ui.clip_rect()));
        let shown = s.plays.0 + (s.plays.1 - s.plays.0) * at;
        let shown = l.length.map_or(shown, |d| if shown > d { shown.rem_euclid(d) } else { shown });
        media_ui::paint_frame(&ctx, st.media.thumbs(), &inside, picture, &st.rt.video(s.media), Time::from_seconds(shown));
        if let Some(x) = over {
            theme::vline(&inside, picture.left() + x * picture.width(), picture.y_range(), 1.0, Color32::WHITE);
        }
        if !s.empty {
            theme::badge(&inside, picture.right_bottom() - vec2(2.0, 2.0), Align2::RIGHT_BOTTOM, &length_text(s.end - s.start), theme::BRIGHT);
        }

        // Its name, the passage it plays, and what is wrong with it.
        let button = Rect::from_center_size(pos2(rect.right() - 14.0, rect.top() + 14.0), vec2(22.0, 22.0));
        let (left, right) = (picture.right() + 8.0, rect.right() - 6.0);
        let (name, color) = if s.empty { (tr!("Clip to choose").to_owned(), theme::MARK) } else { (l.name.clone(), bright) };
        let name = theme::cut(&painter, &name, theme::font(theme::BODY), color, button.left() - left - 4.0);
        painter.galley(pos2(left, rect.top() + 6.0), name, color);
        let notes = {
            let mut all = Vec::new();
            if l.loops {
                all.push(tr!("too short: it starts again").to_owned());
            } else if let Some(x) = l.slowed {
                all.push(tr!("too short: slowed to {percent}%", percent = format!("{:.0}", x * 100.0)));
            }
            if l.silent {
                all.push(tr!("no sound").to_owned());
            }
            all.join(" · ")
        };
        let (under, color) = match (s.empty, notes.is_empty()) {
            (true, _) => (tr!("needs {length}", length = length_text(Time::from_seconds(s.needs()))), theme::DIM),
            (_, false) => (format!("{} {notes}", icons::WARNING), theme::WARN),
            _ if l.length.is_some() => (moment(s.plays.0), theme::DIM),
            _ => (String::new(), theme::DIM),
        };
        let under = theme::cut(&painter, &under, theme::font(theme::TINY), color, right - left);
        painter.galley(pos2(left, rect.top() + if s.empty { 26.0 } else { 38.0 }), under, color);
        if let (Some(length), false) = (l.length, s.empty) {
            let bar = Rect::from_min_max(pos2(left, rect.top() + 26.0), pos2(right, rect.top() + 36.0));
            if let Some(by) = passage(ui, bar, &clips, s, length, &mut self.held) {
                actions.push(Action::Slide(by));
            }
        }
        if aimed {
            painter.rect_stroke(rect, theme::ROUND, Stroke::new(2.0, theme::MARK), StrokeKind::Inside);
        }

        let mut at_button = ui.new_child(egui::UiBuilder::new().max_rect(button));
        if theme::tool(&mut at_button, icons::FOLDER, tr!("Choose a file for this place")).clicked() {
            actions.push(Action::Pick(i));
        }
        // Asked for as another type, what is dropped would be lost.
        if egui::DragAndDrop::has_payload_of_type::<Payload>(&ctx)
            && let Some(payload) = resp.dnd_release_payload::<Payload>()
            && let Payload::Media(list) = &*payload
        {
            let choices: Vec<Choice> = list.iter().filter(|(_, p)| st.rt.has_video(p.media)).map(|(_, p)| Choice { media: p.media, range: p.range, best: None }).collect();
            if !choices.is_empty() {
                actions.push(Action::Drop(i, choices));
            }
        }
        if let Some(from) = resp.dnd_release_payload::<Moved>() {
            actions.push(Action::Swap(from.0.clone(), i));
        }
        if resp.dragged() {
            resp.dnd_set_drag_payload(Moved(clips));
            media_ui::drag_label(&ctx, &icons::with(icons::FILM, if s.empty { tr!("Clip to choose") } else { &l.name }));
            return;
        }
        if resp.clicked() {
            actions.push(Action::Go(i));
        }
        if resp.double_clicked() {
            actions.push(if s.empty { Action::Pick(i) } else { Action::Watch(i) });
        }
        let (empty, stays) = (s.empty, s.stays);
        resp.context_menu(|ui| {
            let mut entry = |ui: &mut egui::Ui, on: bool, text: &str, tip: &str, action: Action| {
                if on && ui.button(text).on_hover_text(tip).clicked() {
                    actions.push(action);
                    ui.close();
                }
            };
            entry(ui, true, tr!("Choose a file…"), tr!("Its cuts, speed, effects and transitions stay"), Action::Pick(i));
            entry(ui, !empty, tr!("Open its media in the source viewer"), tr!("To look at all of it, or take another piece of it"), Action::Watch(i));
            entry(ui, !empty && !stays, tr!("Take the clip out"), tr!("Its place stays, to be filled with another one"), Action::Empty(i));
            entry(ui, !empty && !stays, tr!("Part of the template"), tr!("A logo, a texture, a background: it stays when the clips are replaced, and it is saved with the template"), Action::Stays(i, true));
            entry(ui, stays, tr!("A clip to be replaced"), "", Action::Stays(i, false));
        });
    }

    fn foot(&mut self, ui: &mut egui::Ui, st: &mut State) -> Option<Ask> {
        let mut ask = None;
        let left = self.lines.iter().filter(|l| l.slot.empty && !l.slot.stays).count();
        theme::buttons(ui, |ui| {
            let more = ui.add(egui::Button::new(icons::CHEVRON_DOWN).min_size(vec2(24.0, 26.0))).on_hover_text(tr!("Other ways"));
            egui::Popup::menu(&more).show(|ui| {
                let some = left > 0;
                let nothing = tr!("Every place has its clip");
                if ui.add_enabled(some && !unused(st).is_empty(), egui::Button::new(tr!("Fill with the project media"))).on_hover_text(tr!("Those the timeline does not use yet, in their order")).on_disabled_hover_text(if some { tr!("The project has no other video or photo") } else { nothing }).clicked() {
                    self.with(st, fill_from_project);
                }
                let filmed = recordings(st);
                if ui.add_enabled(some && !filmed.is_empty(), egui::Button::new(tr!("Fill with the best moments"))).on_hover_text(tr!("The recordings of the project are listened to: kills, gunshots, shouts, laughs. The best moments take the empty places")).on_disabled_hover_text(if some { tr!("The project has no recording with sound") } else { nothing }).clicked() {
                    self.with(st, |st| look_through(st, filmed));
                }
                ui.separator();
                let full = self.lines.iter().any(|l| !l.slot.empty && !l.slot.stays);
                if ui.add_enabled(full, egui::Button::new(tr!("Take all the clips out"))).on_hover_text(tr!("Their places stay, to be filled with others")).clicked() {
                    let rt = st.rt.clone();
                    let places: Vec<Vec<Id>> = self.lines.iter().filter(|l| !l.slot.empty && !l.slot.stays).map(|l| l.slot.clips.clone()).collect();
                    st.doc.edit(n_("Empty the montage"), |p| {
                        for clips in &places {
                            slots::empty(p, &rt, clips);
                        }
                        slots::number_cards(p, &rt);
                    });
                }
                if ui.button(tr!("Save as a template…")).clicked() {
                    ask = Some(Ask::Save);
                }
            });
            if left == 0 {
                if theme::main_button(ui, !self.lines.is_empty(), tr!("Save as a template…")).on_hover_text(tr!("To make other videos of it, or give it to someone")).clicked() {
                    ask = Some(Ask::Save);
                }
            } else if theme::main_button(ui, true, tr!("Choose clips…")).on_hover_text(tr!("Several files at once: they go in the empty places, in their order. A long recording gives its best moments")).clicked()
                && let Some(paths) = crate::app::pick_media()
            {
                st.placing = Some((paths, To::Empty));
            }
        });
        ask
    }

    /// Does something that has its own look at this page, which is taken out of the state while it is shown.
    fn with(&mut self, st: &mut State, f: impl FnOnce(&mut State)) {
        std::mem::swap(self, &mut st.templates.spots);
        f(st);
        std::mem::swap(self, &mut st.templates.spots);
    }

    /// Something was drawn in this frame.
    pub fn drawn_in(&mut self, frame: u64) {
        self.frame = frame;
    }
}

/// "0:03,4".
fn moment(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0 + 0.01).floor() / 10.0;
    let second = tenths.floor();
    format!("{}{}", clock(Time::from_seconds(second)), &decimal((tenths - second).min(0.9), 1)[1..])
}

/// Is the panel so low that its buttons scroll with the rest? And the height of what scrolls.
pub fn room(ui: &egui::Ui) -> (bool, f32) {
    const FOOT: f32 = 44.0;
    const LOW: f32 = 220.0;
    let height = ui.available_height();
    (height < LOW, if height < LOW { height } else { height - FOOT })
}

fn pick_music() -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title(tr!("The music of the montage")).add_filter(tr!("Audio files"), &crate::app::AUDIO_EXT);
    outside::pick_file(dialog)
}

/// The passage a place plays, in the whole of its media, or in what surrounds it for a long one.
/// Returns how far it was dragged, in seconds.
fn passage(ui: &mut egui::Ui, bar: Rect, clips: &[Id], s: &Slot, length: f64, held: &mut Option<Held>) -> Option<f64> {
    let resp = ui.interact(bar, egui::Id::unique(("passage", clips[0])), Sense::drag());
    let taken = held.as_ref().is_some_and(|h| h.clips == clips);
    // A few pixels for an hour would move it by minutes.
    let (from, span) = match held {
        Some(h) if h.clips == clips => {
            // It pulls the view along at its ends.
            h.view.0 = h.view.0.min(s.plays.0).max(s.plays.1 - h.view.1).clamp(0.0, (length - h.view.1).max(0.0));
            h.view
        }
        _ => {
            let span = (s.needs() * 10.0).max(20.0).min(length);
            (((s.plays.0 + s.plays.1 - span) / 2.0).clamp(0.0, length - span), span)
        }
    };
    let x = |t: f64| bar.left() + ((t - from) / span) as f32 * bar.width();
    let painter = ui.painter_at(bar);
    painter.rect_filled(bar, 2.0, theme::FIELD);
    let part = Rect::from_x_y_ranges(x(s.plays.0)..=x(s.plays.1.min(length)).max(x(s.plays.0) + 4.0), bar.y_range()).intersect(bar);
    painter.rect_filled(part, 2.0, if resp.hovered() || taken { theme::ACCENT } else { theme::faded(theme::ACCENT, 0.6) });
    if resp.drag_started() {
        *held = Some(Held { clips: clips.to_vec(), view: (from, span), moved: 0.0 });
    }
    let mut by = None;
    if resp.dragged()
        && let Some(h) = held.as_mut().filter(|h| h.clips == clips)
        && crate::grip::by(&resp).x != 0.0
    {
        h.moved += crate::grip::by(&resp).x;
        by = Some(f64::from(h.moved / bar.width()) * span);
    }
    if resp.drag_stopped() && taken {
        *held = None;
    }
    resp.on_hover_cursor(CursorIcon::Grab).on_hover_text(tr!("What is played of this file: drag it to take another passage"));
    by
}
