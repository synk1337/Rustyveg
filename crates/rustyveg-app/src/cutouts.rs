//! Objects cut out with one click ([`rveg_engine::cutout`]). "Cut out an object" waits for a click in the
//! preview, and shows meanwhile what would be taken under the mouse: a person, a car, a weapon… It then
//! becomes a window of a mask, or of a layer of a color grade, around the object all along the clip.
//! An object to follow is clicked the same way ([`crate::crosses`]): a cross goes with it. So is a flat surface,
//! whose corners are those of its outline ([`crate::surfaces`]).
//! The tool then stays, to adjust it: a click on a part that is missing adds it, a click on one that is too
//! much takes it away, in whichever picture it shows; the others are followed anew from there.
//! What is seen of a surface is an object too ([`cutout::Seen`]): it is looked for when something laid there has
//! to stay behind what passes in front of it, without a click.
//!
//! The pictures are looked at by the AI engine ([`crate::cutout_work`]); what it finds enters the project
//! as it goes, and belongs to the step of the gesture that asked for it. A clip made longer has its object
//! followed on by itself. The engine does one thing at a time: following waits while the mouse is asking.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, pos2, vec2};
use rveg_ai::cutout::MASK_SIDE;
use rveg_core::i18n::{decimal, n_};
use rveg_core::outline::{Figure, Outline};
use rveg_core::window::{Object, Window};
use rveg_core::{Attach, PluginRef, Time, tr, trn};
use rveg_engine::attaching::{self, Thing};
use rveg_engine::cutout::{self, Change, Cutout, Shown};
use rveg_engine::surface::Corners;
use rveg_engine::cross::Cross;
use rveg_engine::{Id, MediaItem, Project, VideoEvent, edit};
use rveg_video::color::Grade;

use crate::app::{FxTarget, State};
use crate::crosses;
use crate::cutout_work::{self as work, Guess, Heard, Looker, News, Place, Question, Task, shown_at};
use crate::masks::Goal;
use crate::timeline::snap_to_frame;
use crate::surfaces;
use crate::window_overlay::{self, Map};
use crate::{icons, theme};

/// Asked from a panel or a menu, done at the end of the frame.
#[derive(Clone, Debug)]
pub enum Request {
    /// An object is about to be clicked in the preview, for these windows.
    Ask(Goal),
    /// The windows get one that is cut out already.
    Use(Goal, Object),
    /// Parts of the object are about to be clicked in the preview, or no longer.
    Adjust(Object),
    /// Followed on, after it was stopped.
    GoOn(Object),
    /// What passes in front of this surface of a media is looked for again, after it was stopped.
    LookAgain(Id, Id),
    Stop,
    /// Taken away, with the windows around it.
    Remove(Object),
}

/// An object of the project, to choose from.
#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub object: Object,
    pub name: String,
    stopped: bool,
}

/// What is clicked in the preview.
#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    /// An object to cut out, for these windows.
    New(Goal),
    /// An object to follow, for what the crosses wait for.
    Followed,
    /// What is missing from an object, or too much.
    Part(Object),
}

/// What is about to be clicked: the engine looks at the picture under the mouse.
struct Asking {
    what: What,
    /// It has the engine to itself: it leaves when the mouse rests and there is an object to follow.
    looker: Option<Looker>,
    ready: bool,
    /// What it was asked last, when, and whether it answered.
    asked: Option<(Place, Question)>,
    since: Instant,
    answered: bool,
    /// What there is where it was asked.
    found: Option<Found>,
    /// A flat surface is waited for.
    flat: bool,
    /// How many times a smaller part was asked for (right click), and where the mouse was then.
    turn: usize,
    turned_at: Pos2,
    /// Where a part was just added or taken away: until the mouse goes elsewhere, the opposite is not
    /// proposed.
    done_at: Option<Pos2>,
    /// Where the frame being drawn starts, and whether it is on the picture of a clip by itself.
    from: Option<Pos2>,
    alone: bool,
    /// The clip it is pointed at in: its media may be in several.
    clip: Option<Id>,
    /// The click was made: taken as soon as the engine says what is there.
    taking: Option<(Place, Question)>,
    /// For the automated checks: a place of the preview, the other corner of a frame drawn from it, and
    /// whether the button is released.
    by_itself: Option<([f32; 2], Option<[f32; 2]>, bool)>,
    /// What is drawn: the outline of the object, that of what is found, and the lines around it.
    drawn: Option<Drawn>,
    texture: Option<egui::TextureHandle>,
    /// The picture that was shown last: which way the playhead goes.
    picture: i64,
}

struct Found {
    place: Place,
    question: Question,
    guesses: Vec<Guess>,
    /// The flat surfaces among them.
    flats: Vec<Corners>,
}

struct Drawn {
    known: Option<Outline>,
    found: Option<(Question, usize)>,
    lines: Vec<Vec<[f32; 2]>>,
}

/// An object to follow: what was changed in it first, then over the pictures `wanted` of its media.
struct Errand {
    object: Object,
    /// What is seen of this surface, which was not looked for yet: the object is to come.
    fresh: Option<Id>,
    wanted: Option<(i64, i64)>,
    done: Done,
    /// How much of it was done before the engine was wanted elsewhere.
    share: f32,
}

impl Errand {
    fn new(object: Object, wanted: Option<(i64, i64)>) -> Errand {
        Errand { object, fresh: None, wanted, done: Done::default(), share: 0.0 }
    }
}

/// What was done of an errand.
#[derive(Clone, Debug, Default, PartialEq)]
struct Done {
    /// Pictures where it was not known yet, and those where it is no longer the same.
    followed: usize,
    changed: HashSet<i64>,
    /// How many times it went out of sight.
    lost: usize,
    secs: f64,
}

struct Job {
    object: Object,
    fresh: Option<Id>,
    wanted: Option<(i64, i64)>,
    stop: Arc<AtomicBool>,
    rx: Receiver<News>,
    /// The object as it is found, which enters the project now and then.
    now: Cutout,
    news: bool,
    /// The first and last pictures wanted, and how many outlines there were to go over.
    reach: Option<[i64; 2]>,
    total: usize,
    done: Done,
    was_seen: [bool; 2],
    started: Instant,
    noted: Instant,
    /// Stopped for the mouse only: it goes on afterwards.
    paused: bool,
}

/// The cut-outs' part of the shared state.
#[derive(Default)]
pub struct Cutouts {
    asking: Option<Asking>,
    pub requests: Vec<Request>,
    job: Option<Job>,
    queue: VecDeque<Errand>,
    pub known: Vec<Known>,
    /// What is seen of the surfaces: of which cross, and whether it was stopped.
    surfaces: Vec<(Object, Id, bool)>,
    /// What was followed further by itself already: object, first and last pictures needed.
    tried: HashSet<(Id, i64, i64)>,
    /// Changed since they were stopped: what was changed is carried all the same.
    anyway: HashSet<Id>,
    /// The state of the project then.
    looked: u64,
    /// A surface was being followed then: what passes in front of it comes after.
    waits: bool,
    /// The engine and its models are there.
    pub ready: bool,
}

impl Cutouts {
    /// A click on an object is waited for: the preview has the mouse for it.
    pub fn is_waiting(&self) -> bool {
        self.asking.is_some()
    }

    /// The engine is looking at what is under the mouse.
    pub(crate) fn points(&self) -> bool {
        self.asking.as_ref().is_some_and(|a| a.looker.is_some())
    }

    /// For the windows of `goal`.
    pub fn waits_for(&self, goal: Goal) -> bool {
        self.asking.as_ref().is_some_and(|a| a.what == What::New(goal))
    }

    /// The object whose parts are being clicked: its whole picture is shown meanwhile.
    pub fn adjusted(&self) -> Option<Object> {
        self.asking.as_ref().and_then(|a| if let What::Part(o) = a.what { Some(o) } else { None })
    }

    pub fn busy(&self) -> bool {
        let thinking = self.asking.as_ref().is_some_and(|a| a.taking.is_some() || (a.by_itself.is_some() && a.found.is_none()));
        self.job.is_some() || !self.queue.is_empty() || thinking
    }

    pub fn ask(&mut self, r: Request) {
        self.requests.push(r);
    }

    /// `object` is to be followed over these pictures of its media.
    pub fn follow(&mut self, object: Object, wanted: (i64, i64)) {
        self.queue.push_back(Errand::new(object, Some(wanted)));
    }

    /// How much of `object` is followed, while it is.
    pub fn progress(&self, object: Object) -> Option<f32> {
        let now = self.job.as_ref().filter(|j| j.object == object).map(Job::share);
        now.or_else(|| self.queue.iter().find(|e| e.object == object).map(|e| e.share))
    }

    /// The same for what is seen of the surface of `cross`, before anything is known of it.
    fn progress_of(&self, cross: Id) -> Option<f32> {
        let now = self.job.as_ref().filter(|j| j.fresh == Some(cross)).map(Job::share);
        now.or_else(|| self.queue.iter().find(|e| e.fresh == Some(cross)).map(|e| e.share))
    }

    /// The engine is wanted for the mouse: what it follows waits.
    fn pause(&mut self) {
        if let Some(j) = self.job.as_mut().filter(|j| !j.stop.swap(true, Ordering::Relaxed)) {
            j.paused = true;
        }
    }
}

/// The name of a cut-out of `m`: its own, or its number.
pub(crate) fn name(m: &MediaItem, c: &Cutout) -> String {
    let number = m.cutouts.iter().filter(|o| o.surface.is_none()).position(|o| o.id == c.id).unwrap_or_default() + 1;
    if c.name.trim().is_empty() { tr!("Object {number}", number = number) } else { c.name.clone() }
}

pub(crate) fn cutout_of(p: &Project, o: Object) -> Option<&Cutout> {
    p.media_item(o.media)?.cutouts.iter().find(|c| c.id == o.cutout)
}

fn change(p: &mut Project, o: Object, f: impl FnOnce(&mut Cutout)) {
    if let Some(c) = p.media.iter_mut().find(|m| m.id == o.media).and_then(|m| m.cutouts.iter_mut().find(|c| c.id == o.cutout)) {
        f(c);
    }
}

/// What is seen of a surface is not one to choose.
fn known(p: &Project) -> Vec<Known> {
    let of = |m: &MediaItem| m.cutouts.iter().filter(|c| c.surface.is_none()).map(|c| Known { object: Object { media: m.id, cutout: c.id }, name: name(m, c), stopped: c.stopped }).collect::<Vec<_>>();
    p.media.iter().flat_map(of).collect()
}

fn seen_of_surfaces(p: &Project) -> Vec<(Object, Id, bool)> {
    p.media.iter().flat_map(|m| m.cutouts.iter().filter_map(|c| Some((Object { media: m.id, cutout: c.id }, c.surface?.cross, c.stopped)))).collect()
}

/// What is laid on the surface whose parts are being clicked: it is not seen meanwhile, it would hide them.
pub(crate) fn laid_there(p: &Project, object: Object) -> Vec<Id> {
    let Some(cross) = cutout_of(p, object).and_then(|c| c.surface).map(|s| s.cross) else { return Vec::new() };
    let laid = |e: &&VideoEvent| e.attach.as_ref().is_some_and(|a| a.lay.is_some() && a.holds(object.media, cross));
    p.video_tracks.iter().flat_map(|t| &t.events).filter(laid).map(|e| e.id).collect()
}

// ---------------------------------------------------------------------------------------------
// Requests and work

/// The keys while an object is waited for, taken before the shortcuts.
pub fn keys(st: &mut State, ctx: &egui::Context) {
    // An object to follow is given up with what waits for it.
    if st.cutouts.asking.as_ref().is_none_or(|a| a.what == What::Followed) {
        return;
    }
    let pressed = |key: egui::Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
    if st.cutouts.adjusted().is_some() {
        if pressed(egui::Key::Escape) || pressed(egui::Key::Enter) {
            st.cutouts.asking = None;
        }
    } else if pressed(egui::Key::Escape) {
        st.cutouts.asking = None;
        st.status = tr!("Nothing is cut out").to_owned();
    }
}

/// Does what was asked and takes in what was found. Called at the end of each frame of the interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    for r in std::mem::take(&mut st.cutouts.requests) {
        act(st, r, ctx);
    }
    // One tool at a time has the preview.
    let followed = crosses::wants_object(st);
    if st.pick.is_some() || st.masks.drawing.is_some() || (st.crosses.is_waiting() && !followed) {
        st.cutouts.asking = None;
    }
    match (followed, st.cutouts.asking.as_ref().is_some_and(|a| a.what == What::Followed)) {
        (true, false) => {
            point_at(st, What::Followed);
            look(st, None, ctx);
        }
        (false, true) => st.cutouts.asking = None,
        _ => {}
    }
    if st.cutouts.job.is_some() && !st.cutouts.is_waiting() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        stop(st);
    }
    receive(st, ctx);
    let now = st.doc.revision();
    if (st.cutouts.looked != now || (st.cutouts.waits && !st.crosses.follows())) && !st.doc.is_live() {
        st.cutouts.looked = now;
        st.cutouts.ready = work::is_ready(&st.ai.engine);
        let known = known(&st.doc.project);
        if known != st.cutouts.known {
            st.cutouts.known = known;
        }
        st.cutouts.surfaces = seen_of_surfaces(&st.doc.project);
        if st.cutouts.ready {
            follow_missing(st);
        }
    }
    rest(st, ctx);
    while st.cutouts.job.is_none()
        && !st.cutouts.points()
        && !st.crosses.watches()
        && let Some(e) = st.cutouts.queue.pop_front()
    {
        start(st, e, ctx);
    }
}

/// The mouse rests: the engine goes back to the object to follow, if there is one.
fn rest(st: &mut State, ctx: &egui::Context) {
    const REST: Duration = Duration::from_millis(600);
    let waited_for = !st.cutouts.queue.is_empty() || st.crosses.watches();
    let Some(a) = st.cutouts.asking.as_mut().filter(|a| waited_for && a.taking.is_none() && (a.answered || a.asked.is_none())) else { return };
    match REST.checked_sub(a.since.elapsed()) {
        Some(left) => ctx.request_repaint_after(left),
        None => {
            if let Some(looker) = a.looker.take() {
                looker.leave();
            }
        }
    }
}

/// A surface is about to be followed, which the engine watches: what it follows waits.
pub(crate) fn make_way(st: &mut State) {
    st.cutouts.pause();
}

/// The step in progress is about to be undone: what is being followed is given up with it. What is still
/// missing afterwards is followed anew.
pub fn cancel(st: &mut State) {
    st.cutouts.queue.clear();
    st.cutouts.tried.clear();
    if let Some(j) = st.cutouts.job.take() {
        j.stop.store(true, Ordering::Relaxed);
    }
}

fn act(st: &mut State, r: Request, ctx: &egui::Context) {
    match r {
        Request::Ask(goal) if st.cutouts.waits_for(goal) => st.cutouts.asking = None,
        Request::Ask(goal) => ask(st, goal, ctx),
        Request::Use(goal, object) => {
            crate::masks::give(st, goal, n_("Cut out an object"), |_| Some(Window::around(object)));
        }
        Request::Adjust(object) if st.cutouts.adjusted() == Some(object) => st.cutouts.asking = None,
        Request::Adjust(object) => adjust(st, object),
        Request::GoOn(object) => {
            st.doc.note(|p| change(p, object, |c| c.stopped = false));
            st.cutouts.tried.retain(|t| t.0 != object.cutout);
            alone(st, object);
        }
        Request::LookAgain(media, cross) => {
            let seen = st.doc.project.media_item(media).and_then(|m| cutout::seen_of(&m.cutouts, cross)).map(|c| Object { media, cutout: c.id });
            st.cutouts.tried.retain(|t| t.0 != cross && seen.is_none_or(|o| t.0 != o.cutout));
            st.doc.note(|p| seen.iter().for_each(|o| change(p, *o, |c| c.stopped = false)));
        }
        Request::Stop => stop(st),
        Request::Remove(object) => {
            if st.cutouts.job.as_ref().is_some_and(|j| j.object == object) {
                cancel(st);
            }
            st.doc.edit(n_("Delete object"), |p| cutout::remove(p, object));
        }
    }
}

/// What only goes with a cross that holds nothing is followed on around the cursor.
fn alone(st: &mut State, object: Object) {
    let holds_nothing = used(&st.doc.project).iter().all(|u| u.0 != object);
    let clip = crosses::showing(st, object.media).filter(|_| holds_nothing);
    if let Some(wanted) = clip.and_then(|e| crosses::needed(st, e, &[])) {
        st.cutouts.follow(object, wanted);
    }
}

fn ask(st: &mut State, goal: Goal, ctx: &egui::Context) {
    if !work::is_ready(&st.ai.engine) {
        st.status = missing().to_owned();
        return;
    }
    if let Some(id) = own(goal) {
        go_to(st, id);
    }
    point_at(st, What::New(goal));
    st.status = asked().to_owned();
    // It gets ready before the mouse is there.
    look(st, None, ctx);
}

fn adjust(st: &mut State, object: Object) {
    if !work::is_ready(&st.ai.engine) {
        st.status = missing().to_owned();
        return;
    }
    let shows = |id: &Id| edit::video_event(&st.doc.project, *id).is_some_and(|e| e.media == object.media);
    if let Some(id) = st.selection.iter().copied().find(shows).filter(|_| holder(st, object).is_none()) {
        go_to(st, id);
    }
    point_at(st, What::Part(object));
    st.status = asked_parts().to_owned();
}

/// It is clicked while the clip is there.
fn go_to(st: &mut State, id: Id) {
    let Some((from, to)) = edit::video_event(&st.doc.project, id).map(|e| (e.start, e.end())) else { return };
    if !st.selection.contains(&id) {
        st.selection = vec![id];
    }
    if st.cursor < from || st.cursor >= to {
        // The first frame that shows it.
        let rate = st.doc.project.settings.frame_rate;
        st.set_cursor(rate.time_of_frame(rate.frame_at(from + rate.frame_duration() - Time(1))).clamp(from, to - Time(1)));
    }
}

/// The mouse is for this in the preview, and for nothing else.
fn point_at(st: &mut State, what: What) {
    (st.pick, st.masks.drawing) = (None, None);
    if what != What::Followed {
        st.crosses.give_up();
    }
    st.source.shown = false;
    let picture = i64::MIN;
    st.cutouts.asking = Some(Asking { what, looker: None, ready: false, asked: None, since: Instant::now(), answered: false, found: None, flat: false, turn: 0, turned_at: Pos2::ZERO, done_at: None, from: None, alone: false, clip: None, taking: None, by_itself: None, drawn: None, texture: None, picture });
}

/// Asks the engine, which leaves what it was doing. Without a question, it only gets ready for one.
fn look(st: &mut State, question: Option<(Place, Question)>, ctx: &egui::Context) {
    st.cutouts.pause();
    let Some(a) = &mut st.cutouts.asking else { return };
    let looker = a.looker.get_or_insert_with(|| Looker::new(st.ai.engine.clone(), ctx.clone()));
    if let Some((place, question)) = question {
        looker.ask(place, st.rt.video(place.media), question.clone());
        (a.asked, a.since, a.answered) = (Some((place, question)), Instant::now(), false);
    }
}

pub(crate) fn missing() -> &'static str {
    tr!("This copy of Rustyveg came without the AI engine")
}

/// The clip whose picture the object is in, when the windows are its own.
fn own(goal: Goal) -> Option<Id> {
    match goal {
        Goal::Clip(id) | Goal::Effect(FxTarget::Event(id), _) | Goal::Layer(FxTarget::Event(id), _) => Some(id),
        _ => None,
    }
}

/// Whether objects of `media` can be cut out: it shows some, always from the same camera.
pub(crate) fn has_objects(st: &State, media: Id) -> bool {
    crosses::has_objects(&st.doc.project, media) && st.rt.cameras(media).is_empty() && !st.rt.awaits_picture(media)
}

fn stop(st: &mut State) {
    // What is not in the project yet is known to be tried already.
    let mut objects: Vec<Object> = st.cutouts.queue.drain(..).map(|e| e.object).collect();
    if let Some(j) = &mut st.cutouts.job {
        j.stop.store(true, Ordering::Relaxed);
        j.paused = false;
        objects.push(j.object);
    }
    if objects.is_empty() {
        return;
    }
    st.cutouts.anyway.clear();
    st.doc.note(|p| objects.iter().for_each(|o| change(p, *o, |c| c.stopped = true)));
}

/// The clips of `p` that show what `thing` is attached to (`a`), while it does.
fn shown_for<'p>(p: &'p Project, thing: &Thing, a: &Attach) -> Vec<(&'p VideoEvent, Time, Time)> {
    let (own, media, (from, to)) = (if let Thing::Clip(id) = thing { Some(*id) } else { None }, a.media, thing.extent(p));
    let all = p.video_tracks.iter().flat_map(|t| &t.events);
    all.filter(|e| e.media == media && own != Some(e.id) && e.start < to && e.end() > from).map(|e| (e, from.max(e.start), to.min(e.end()))).collect()
}

/// The surfaces on which something stays behind what passes in front of them: of which media, and the clips that
/// show them for it.
fn behind(p: &Project) -> Vec<(Id, &Cross, &VideoEvent, Time, Time)> {
    let mut out = Vec::new();
    for thing in attaching::all(p) {
        let Some(a) = thing.attach(p).filter(|a| a.lay.is_some_and(|l| l.front)) else { continue };
        let cross = crosses::cross_of(p, a.media, a.cross).filter(|c| c.surface.is_some());
        out.extend(cross.into_iter().flat_map(|c| shown_for(p, &thing, a).into_iter().map(move |(e, from, to)| (a.media, c, e, from, to))));
    }
    out
}

/// The objects that something shows, or goes with, with the clips that show them for it.
fn used(p: &Project) -> Vec<(Object, &VideoEvent, Time, Time)> {
    let objects = |fx: &[PluginRef], grade: &Option<Grade>| -> Vec<Object> {
        let windows = fx.iter().flat_map(|f| &f.mask).chain(grade.iter().flat_map(|g| &g.layers).flat_map(|l| &l.windows));
        windows.filter_map(|w| w.object).collect()
    };
    let all = || p.video_tracks.iter().flat_map(|t| &t.events);
    let mut out = Vec::new();
    let mut add = |o: Object, from: Time, to: Time| out.extend(all().filter(|e| e.media == o.media && e.start < to && e.end() > from).map(|e| (o, e, from.max(e.start), to.min(e.end()))));
    for t in &p.video_tracks {
        for o in objects(&t.fx, &t.grade) {
            add(o, Time::ZERO, Time(i64::MAX));
        }
    }
    for o in objects(&p.video_output_fx, &p.video_output_grade) {
        add(o, Time::ZERO, Time(i64::MAX));
    }
    let mut clips = Vec::new();
    for e in all() {
        for o in objects(&e.fx, &e.grade) {
            if o.media == e.media {
                clips.push((o, e, e.start, e.end()));
            } else {
                add(o, e.start, e.end());
            }
        }
    }
    out.extend(clips);
    for thing in attaching::all(p) {
        let Some(a) = thing.attach(p) else { continue };
        let crosses = p.media_item(a.media).into_iter().flat_map(|m| &m.crosses).filter(|c| a.holds(a.media, c.id));
        for cutout in crosses.filter_map(|c| c.cutout) {
            out.extend(shown_for(p, &thing, a).into_iter().map(|(e, from, to)| (Object { media: a.media, cutout }, e, from, to)));
        }
    }
    out.extend(behind(p).into_iter().filter_map(|(media, cross, e, from, to)| {
        let seen = cutout::seen_of(&p.media_item(media)?.cutouts, cross.id)?;
        Some((Object { media, cutout: seen.id }, e, from, to))
    }));
    out
}

/// An object was just cut out, or changed, or a clip made longer: it is followed over what is not known
/// yet.
fn follow_missing(st: &mut State) {
    let mut errands = Vec::new();
    st.cutouts.waits = false;
    moved(st);
    for m in &st.doc.project.media {
        for c in m.cutouts.iter().filter(|c| c.pending().is_some() && (!c.stopped || st.cutouts.anyway.contains(&c.id))) {
            let object = Object { media: m.id, cutout: c.id };
            let known = st.cutouts.queue.iter().map(|e| e.object).chain(st.cutouts.job.as_ref().map(|j| j.object)).any(|o| o == object);
            if !known && has_objects(st, m.id) && !st.rt.video(m.id).is_still() {
                errands.push(Errand::new(object, None));
            }
        }
    }
    for (object, e, from, to) in used(&st.doc.project) {
        let Some(c) = cutout_of(&st.doc.project, object).filter(|c| !c.stopped) else { continue };
        if !has_objects(st, e.media) || st.rt.video(e.media).is_still() {
            continue;
        }
        let Some((a, b)) = crosses::pictures(st, e, from, to) else { continue };
        let (mut first, mut last) = crosses::within(st, e.media, a, b);
        let surface = c.surface.and_then(|s| crosses::cross_of(&st.doc.project, object.media, s.cross));
        if let Some(x) = surface {
            // Where it is, once that is known.
            if st.crosses.is_following(x.id) {
                st.cutouts.waits = true;
                continue;
            }
            (first, last) = (first.max(x.first), last.min(x.last()));
            if first > last {
                continue;
            }
        }
        // The first ones that can be known, from the picture where it was shown.
        let first = first.max(c.first.rem_euclid(c.step.max(1))).min(last);
        let far = (crosses::GAP * st.rt.video(e.media).frame_rate().fps()) as i64;
        let apart = surface.is_none() && (first > c.last() + far || last < c.first - far);
        let known = c.covers(first, last) || apart;
        if known || !st.cutouts.tried.insert((object.cutout, first, last)) {
            continue;
        }
        errands.push(Errand::new(object, Some((first, last))));
    }
    errands.extend(unseen(st));
    st.cutouts.queue.extend(errands);
}

/// What was seen of a surface whose corners were put elsewhere since is looked for again, unless it was put right by
/// hand.
fn moved(st: &mut State) {
    let all = |m: &MediaItem| m.cutouts.iter().filter(|c| is_off(m, c)).map(|c| Object { media: m.id, cutout: c.id }).collect::<Vec<_>>();
    let off: Vec<Object> = st.doc.project.media.iter().flat_map(all).collect();
    if off.is_empty() {
        return;
    }
    if st.cutouts.job.as_ref().is_some_and(|j| off.contains(&j.object)) {
        cancel(st);
    }
    let crosses: Vec<Id> = off.iter().filter_map(|o| cutout_of(&st.doc.project, *o)?.surface).map(|s| s.cross).collect();
    st.cutouts.tried.retain(|t| !crosses.contains(&t.0));
    st.cutouts.queue.retain(|e| !off.contains(&e.object));
    st.doc.note(|p| p.media.iter_mut().for_each(|m| m.cutouts.retain(|c| !off.contains(&Object { media: m.id, cutout: c.id }))));
}

/// Whether `c` is what was seen of a surface that is elsewhere now.
fn is_off(m: &MediaItem, c: &Cutout) -> bool {
    c.surface.is_some_and(|s| c.was_seen_by_itself(s.cross) && m.crosses.iter().any(|x| x.id == s.cross && !x.is_still_on(&s.on)))
}

/// What is seen of the surface of `cross` may be looked for again from the start.
pub(crate) fn forget_seen(st: &mut State, cross: Id) {
    st.cutouts.tried.retain(|t| t.0 != cross);
    st.cutouts.queue.retain(|e| e.fresh != Some(cross));
    if st.cutouts.job.as_ref().is_some_and(|j| j.now.was_seen_by_itself(cross)) {
        cancel(st);
    }
}

/// The surfaces of which nothing is known of what is seen, to look for it.
fn unseen(st: &mut State) -> Vec<Errand> {
    let (mut out, mut waits, mut tried): (Vec<Errand>, bool, Vec<(Id, i64, i64)>) = (Vec::new(), false, Vec::new());
    let p = &st.doc.project;
    for (media, c, e, from, to) in behind(p) {
        let found = p.media_item(media).is_some_and(|m| cutout::seen_of(&m.cutouts, c.id).is_some());
        let asked = st.cutouts.progress_of(c.id).is_some() || out.iter().any(|e| e.fresh == Some(c.id));
        if found || asked || !has_objects(st, media) {
            continue;
        }
        if st.crosses.is_following(c.id) {
            waits = true;
            continue;
        }
        let Some((a, b)) = crosses::pictures(st, e, from, to) else { continue };
        let (first, last) = crosses::within(st, media, a.max(c.first), b.min(c.last()));
        let key = (c.id, first, last);
        if first <= last && (first..=last).any(|i| c.is_seen(i)) && !st.cutouts.tried.contains(&key) {
            tried.push(key);
            out.push(Errand { fresh: Some(c.id), ..Errand::new(Object { media, cutout: Id(0) }, Some((first, last))) });
        }
    }
    st.cutouts.waits |= waits;
    st.cutouts.tried.extend(tried);
    out
}

/// What is seen of the surface of `cross`, to look for from the picture where it was put on, or the nearest to it
/// among those `wanted`. It enters the project once something is found.
fn new_seen(st: &mut State, media: Id, cross: Id, wanted: (i64, i64)) -> Option<Cutout> {
    let c = crosses::cross_of(&st.doc.project, media, cross)?;
    let home = c.home();
    let at = (wanted.0.max(c.first)..=wanted.1.min(c.last())).filter(|i| c.is_seen(*i)).min_by_key(|i| (i - home).abs())?;
    let on = c.surface_at(home as f64, 0.0)?.map(|p| p.map(|v| v as f32));
    let step = (st.rt.video(media).frame_rate().fps() / cutout::PACE_OF_SURFACES).round().max(1.0) as i64;
    let id = Cell::new(Id(0));
    st.doc.note(|p| id.set(p.new_id()));
    Some(Cutout { surface: Some(cutout::Seen { cross, on }), ..Cutout::new(id.get(), Shown { picture: at, ..Shown::default() }, step, Outline::nothing()) })
}

fn start(st: &mut State, errand: Errand, ctx: &egui::Context) {
    let Errand { mut object, fresh, wanted, done, .. } = errand;
    let known = match (fresh, wanted) {
        (Some(cross), Some(wanted)) => new_seen(st, object.media, cross, wanted),
        _ => cutout_of(&st.doc.project, object).cloned(),
    };
    let Some(c) = known else { return };
    object.cutout = c.id;
    let src = st.rt.video(object.media);
    let aspect = work::aspect(src.as_ref());
    let flat = c.surface.and_then(|s| crosses::cross_of(&st.doc.project, object.media, s.cross)).map(|x| work::Flat::of(x, aspect));
    let (_, end) = crosses::within(st, object.media, 0, i64::MAX);
    let reach = wanted.map(|w| work::reach(&c, w, end));
    let total = work::left(&c, reach);
    if total == 0 && fresh.is_none() {
        // Known in one picture only: what was changed there is everywhere.
        if c.pending().is_some() {
            st.doc.note(|p| change(p, object, |c| c.shown.iter_mut().for_each(|s| s.carried = None)));
        }
        return;
    }
    let was_seen = [c.is_seen(c.last()), c.is_seen(c.first)];
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    work::follow(st.ai.engine.clone(), Task { source: src, known: c.clone(), flat, wanted: reach }, stop.clone(), tx, ctx.clone());
    st.status = if c.surface.is_some() { tr!("Looking for what passes in front of the surface… (Esc stops)") } else { tr!("Following the object… (Esc stops)") }.to_owned();
    let started = Instant::now();
    st.cutouts.job = Some(Job { object, fresh, wanted, stop, rx, now: c, news: false, reach, total, done, was_seen, started, noted: started, paused: false });
}

fn receive(st: &mut State, ctx: &egui::Context) {
    /// How often what is found enters the project, meanwhile: each time, the pictures are drawn again.
    const PACE: Duration = Duration::from_secs(2);
    let Some(mut job) = st.cutouts.job.take() else { return };
    if !job.is_wanted(&st.doc.project) {
        job.stop.store(true, Ordering::Relaxed);
        return;
    }
    let over = loop {
        match job.rx.try_recv() {
            Ok(News::Over(result)) => break Some(result),
            Ok(news) => {
                job.count(&news);
                news.enter(&mut job.now);
                job.news = true;
            }
            Err(TryRecvError::Empty) => break None,
            Err(TryRecvError::Disconnected) => break Some(Ok(())),
        }
    };
    if job.news && (over.is_some() || (job.noted.elapsed() > PACE && !st.doc.is_live())) {
        job.enter(st);
    }
    let Some(result) = over else {
        st.cutouts.job = Some(job);
        ctx.request_repaint_after(Duration::from_millis(100));
        return;
    };
    let share = job.share();
    let mut done = job.done;
    done.secs += job.started.elapsed().as_secs_f64();
    match result {
        Err(rveg_ai::Trouble::Stopped) if job.paused => st.cutouts.queue.push_front(Errand { object: job.object, fresh: job.fresh, wanted: job.wanted, done, share }),
        Ok(()) => {
            st.cutouts.anyway.remove(&job.object.cutout);
            st.status = if job.now.surface.is_some() { done.said_of_surface() } else { done.said() };
        }
        Err(rveg_ai::Trouble::Stopped) => st.status = tr!("The object is followed no further").to_owned(),
        Err(e) => {
            // Not tried again and again.
            let object = job.object;
            st.cutouts.anyway.remove(&object.cutout);
            st.doc.note(|p| change(p, object, |c| c.stopped = true));
            st.status = tr!("The AI engine could not follow the object: {error}", error = e);
        }
    }
}

impl Job {
    /// What it looks for is still in the project; or its surface is, and nobody found what is seen of it meanwhile.
    fn is_wanted(&self, p: &Project) -> bool {
        let to_come = |cross: Id| crosses::cross_of(p, self.object.media, cross).is_some_and(|c| c.surface.is_some()) && p.media_item(self.object.media).is_some_and(|m| cutout::seen_of(&m.cutouts, cross).is_none());
        cutout_of(p, self.object).is_some() || self.fresh.is_some_and(to_come)
    }

    /// How much of it is done.
    fn share(&self) -> f32 {
        1.0 - work::left(&self.now, self.reach) as f32 / self.total.max(1) as f32
    }

    /// What it found enters the project, in the step of the gesture that asked for it.
    fn enter(&mut self, st: &mut State) {
        (self.noted, self.news) = (Instant::now(), false);
        let now = &self.now;
        if self.fresh.take().is_some() {
            st.doc.note(|p| p.media.iter_mut().filter(|m| m.id == self.object.media).for_each(|m| m.cutouts.push(now.clone())));
        } else {
            st.doc.note(|p| change(p, self.object, |c| (c.first, c.outlines, c.shown) = (now.first, now.outlines.clone(), now.shown.clone())));
        }
        st.crosses.objects.changed(self.object);
    }

    fn count(&mut self, news: &News) {
        match news {
            News::Reached { of: None, picture, outline: Some(outline) } => {
                let (k, seen) = (usize::from(*picture < self.now.first), !outline.is_nothing());
                self.done.lost += usize::from(self.was_seen[k] && !seen);
                self.was_seen[k] = seen;
                self.done.followed += 1;
            }
            // Where it was changed by hand, too.
            News::Reached { of: Some(of), picture, outline } => self.done.changed.extend(outline.as_ref().map(|_| *picture).into_iter().chain([*of])),
            _ => {}
        }
    }
}

impl Done {
    fn said_of_surface(&self) -> String {
        let n = self.followed.max(self.changed.len()).max(1);
        trn!("What passes in front of the surface is found in {n} frame ({secs} s).", "What passes in front of the surface is found in {n} frames ({secs} s).", n, secs = decimal(self.secs, 1))
    }

    fn said(&self) -> String {
        let secs = decimal(self.secs, 1);
        if self.followed == 0 {
            trn!("Object changed in {n} frame ({secs} s).", "Object changed in {n} frames ({secs} s).", self.changed.len().max(1), secs = secs)
        } else if self.lost == 0 {
            trn!("Object followed over {n} frame ({secs} s).", "Object followed over {n} frames ({secs} s).", self.followed, secs = secs)
        } else {
            trn!("Object followed over {frames} frames ({secs} s), out of sight {n} time.", "Object followed over {frames} frames ({secs} s), out of sight {n} times.", self.lost, frames = self.followed, secs = secs)
        }
    }
}

/// What was found of `object` so far is in the project, and nothing more comes: it is about to be changed.
fn settle(st: &mut State, object: Object, ctx: &egui::Context) {
    if st.cutouts.job.as_ref().is_none_or(|j| j.object != object) {
        return;
    }
    st.cutouts.pause();
    receive(st, ctx);
    // The engine let it go, and did not say so yet.
    if let Some(mut j) = st.cutouts.job.take() {
        if j.news {
            j.enter(st);
        }
        j.done.secs += j.started.elapsed().as_secs_f64();
        st.cutouts.queue.push_front(Errand { object, fresh: j.fresh, wanted: j.wanted, share: j.share(), done: j.done });
    }
}

// ---------------------------------------------------------------------------------------------
// Over the preview

fn asked() -> &'static str {
    tr!("Click a person or an object to cut it out · Drag a frame around it · Right-click: a part of it only · Esc: cancel")
}

fn asked_parts() -> &'static str {
    tr!("Click what is missing (green) or what is too much (red) · Drag a frame around it · Right-click: another part · Enter: done")
}

/// The clip that shows `object` under the playhead: the selected one first, then the one on top.
fn holder(st: &State, object: Object) -> Option<&VideoEvent> {
    let shows = |e: &&VideoEvent| e.media == object.media && e.start <= st.cursor && st.cursor < e.end();
    let selected = st.selection.iter().find_map(|id| edit::video_event(&st.doc.project, *id).filter(shows));
    selected.or_else(|| st.doc.project.video_tracks.iter().flat_map(|t| &t.events).find(shows))
}

/// Where an object to cut out or to follow is pointed at: the preview, or the picture of a clip by itself.
#[derive(Clone, Copy)]
struct Stage<'a> {
    what: What,
    img: Rect,
    alone: Option<&'a VideoEvent>,
}

impl Stage<'_> {
    /// From the picture of clip `e` to the screen.
    fn map(&self, st: &State, e: &VideoEvent) -> Map {
        if self.alone.is_some() { Map::upright(self.img.center(), self.img.height()) } else { crosses::picture_map(st, e, self.img) }
    }

    /// The clip whose own picture it has to be in.
    fn own(&self, st: &State) -> Option<Id> {
        match self.what {
            What::New(goal) => own(goal),
            _ => crosses::own_clip(st),
        }
    }

    /// The clip whose picture is under `q`, and where in it.
    fn under(&self, st: &State, q: Pos2) -> Option<(VideoEvent, [f32; 2])> {
        match (self.what, self.alone) {
            (_, Some(e)) => Some((e.clone(), crosses::inside(st, e, self.map(st, e).window(q))?)),
            (What::New(goal), _) => under(st, goal, q, self.img),
            _ => crosses::under(st, q, self.img),
        }
    }
}

/// The clip whose picture is under `q` for the windows of `goal`, and where in it.
fn under(st: &State, goal: Goal, q: Pos2, img: Rect) -> Option<(VideoEvent, [f32; 2])> {
    let Some(id) = own(goal) else {
        return crosses::clip_under(st, q, img, &[]).filter(|(e, _)| has_objects(st, e.media));
    };
    let e = edit::video_event(&st.doc.project, id).filter(|e| e.start <= st.cursor && st.cursor < e.end() && has_objects(st, e.media))?;
    Some((e.clone(), crosses::inside(st, e, crosses::picture_map(st, e, img).window(q))?))
}

/// What the mouse does over the preview.
struct Mouse {
    at: Option<Pos2>,
    clicked: bool,
    /// The button is held; it was released after a frame was drawn.
    down: bool,
    dropped: bool,
    /// Said with a key: what is there is added, or taken away.
    out: Option<bool>,
}

/// While an object is waited for: what is under the mouse, the click, the frame. Returns whether it has
/// the mouse.
pub fn overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) -> bool {
    over(ui, st, (img, area), None)
}

/// The same over the picture of clip `e` by itself, in its Pan/Crop panel, for an object to follow.
pub fn on_picture(ui: &mut egui::Ui, st: &mut State, e: &VideoEvent, img: Rect, area: Rect) {
    if st.cutouts.asking.as_ref().is_some_and(|a| a.what == What::Followed) {
        over(ui, st, (img, area), Some(e));
    }
}

fn over(ui: &mut egui::Ui, st: &mut State, (img, area): (Rect, Rect), alone: Option<&VideoEvent>) -> bool {
    let Some(a) = &mut st.cutouts.asking else { return false };
    if let Some(e) = a.listen() {
        st.status = tr!("The AI engine does not work here: {error}", error = e);
        // Without it, a detail is followed.
        if a.what == What::Followed {
            st.crosses.without_engine();
        }
        st.cutouts.asking = None;
        return false;
    }
    let what = a.what;
    // It goes with its clip.
    let left = match what {
        What::New(goal) => own(goal).is_some_and(|id| !st.selection.contains(&id)),
        What::Followed => false,
        What::Part(object) => {
            let other = |id: &Id| edit::video_event(&st.doc.project, *id).is_none_or(|e| e.media != object.media);
            cutout_of(&st.doc.project, object).is_none() || (!st.selection.is_empty() && st.selection.iter().all(other))
        }
    };
    if left {
        st.cutouts.asking = None;
        return false;
    }
    // Meanwhile, the object is seen as it is cut out.
    if st.playing && matches!(what, What::Part(_)) {
        return false;
    }
    // The frame that is shown is the one that is looked at.
    let on_frame = snap_to_frame(st.cursor, st.doc.project.settings.frame_rate);
    if on_frame != st.cursor && !st.playing && !st.doc.is_live() {
        st.set_cursor(on_frame);
    }
    let Some(a) = &mut st.cutouts.asking else { return false };
    let resp = ui.interact(area, ui.scope_id().with("object to cut out"), Sense::click_and_drag());
    let painter = ui.painter_at(area);
    let (down, origin, keys) = ui.input(|i| (i.pointer.primary_down(), i.pointer.press_origin(), i.modifiers));
    let out = if keys.alt { Some(true) } else if keys.shift { Some(false) } else { None };
    let mut mouse = Mouse { at: resp.hover_pos().or(resp.interact_pointer_pos()), clicked: resp.clicked(), down, dropped: resp.drag_stopped(), out };
    if resp.drag_started_by(egui::PointerButton::Primary) {
        (a.from, a.alone) = (origin.filter(|q| img.contains(*q)), alone.is_some());
    }
    if let Some((at, corner, click)) = a.by_itself.filter(|_| alone.is_none()) {
        let on = |at: [f32; 2]| Some(img.min + vec2(at[0], at[1]) * img.size());
        (mouse.at, a.from) = corner.map_or((on(at), None), |c| (on(c), on(at)));
        (mouse.clicked, mouse.down) = (click && a.taking.is_none(), true);
    }
    if let Some(q) = mouse.at.filter(|q| resp.secondary_clicked() && img.contains(*q)) {
        (a.turn, a.turned_at) = (a.turn + 1, q);
    }
    if a.turn > 0 && mouse.at.is_some_and(|q| q.distance(a.turned_at) > 24.0) {
        a.turn = 0;
    }
    let text = match what {
        What::Part(object) => point_part(ui.ctx(), &painter, st, object, img, &mouse),
        _ => point_object(ui.ctx(), &painter, st, Stage { what, img, alone }, &mouse),
    };
    // The picture of a clip by itself is small: what is said stays around it, while the mouse is there.
    let seen = if alone.is_some() { area } else { img.intersect(area) };
    if alone.is_none() || mouse.at.is_some() {
        crate::masks::hint(&painter, seen, text, area.width() - 24.0);
    }
    if what == What::Followed {
        crosses::modes(ui, st, seen);
    }
    if let Some(a) = st.cutouts.asking.as_mut().filter(|_| !mouse.down) {
        a.from = None;
    }
    true
}

/// The frame drawn up to `q`, over the picture `map` leads to: its other corner.
fn corner(painter: &egui::Painter, from: Pos2, q: Pos2, map: &Map, aspect: f32) -> [f32; 2] {
    painter.rect(Rect::from_two_pos(from, q), 0.0, Color32::TRANSPARENT, Stroke::new(1.0, theme::MARK), egui::StrokeKind::Middle);
    let [x, y] = map.window(q);
    [x.clamp(-0.5 * aspect, 0.5 * aspect), y.clamp(-0.5, 0.5)]
}

/// An object to cut out, or to follow, is pointed at: what to say about it.
fn point_object(ctx: &egui::Context, painter: &egui::Painter, st: &mut State, on: Stage, mouse: &Mouse) -> &'static str {
    let (img, said) = (on.img, if on.what == What::Followed { crosses::said(st) } else { asked() });
    let flat = on.what == What::Followed && st.crosses.is_flat();
    let Some(a) = &mut st.cutouts.asking else { return said };
    if a.flat != flat {
        (a.flat, a.drawn, a.turn) = (flat, None, 0);
    }
    let Some(a) = &st.cutouts.asking else { return said };
    // The frame is drawn on one of the pictures on screen.
    let from = a.from.filter(|q| a.alone == on.alone.is_some() && on.under(st, *q).is_some());
    let taking = a.taking.is_some();
    // Where it is in the picture of its clip, and what is meant there.
    let at = from.or(mouse.at.filter(|q| img.contains(*q))).and_then(|q| on.under(st, q));
    // With several cameras, there is only a detail to follow.
    if let Some((e, p)) = at.as_ref().filter(|(e, _)| mouse.clicked && !flat && on.what == What::Followed && !has_objects(st, e.media)) {
        crosses::pick_in(st, e, *p);
        return said;
    }
    let at = at.filter(|(e, _)| has_objects(st, e.media));
    let own = on.own(st);
    let mut wish = None;
    if let Some((e, p)) = &at {
        ctx.set_cursor_icon(CursorIcon::Crosshair);
        let place = Place { media: e.media, picture: crosses::picture(st, e) };
        let (map, aspect) = (on.map(st, e), work::aspect(st.rt.video(e.media).as_ref()));
        let mut shown = shown_at(place.picture, *p);
        if let (Some(from), Some(q)) = (from, mouse.at) {
            shown = Shown { frame: Some([*p, corner(painter, from, q, &map, aspect)]), clicks: Vec::new(), ..shown };
        }
        wish = Some((place, Question::Object(shown)));
        if let Some(a) = &mut st.cutouts.asking {
            if !taking {
                a.clip = Some(e.id);
            }
            a.draw(ctx, painter, place, None, &map, aspect);
        }
    } else if a.asked.is_none()
        && let Some(e) = own.and_then(|id| edit::video_event(&st.doc.project, id)).filter(|e| has_objects(st, e.media))
    {
        // The picture is looked at before the mouse gets there.
        wish = Some((Place { media: e.media, picture: crosses::picture(st, e) }, Question::Look));
    } else if mouse.clicked && mouse.at.is_some_and(|q| img.contains(q)) {
        st.status = tr!("No video there: click an object of a clip that was filmed or recorded").to_owned();
    }
    if !taking && let Some(wish) = wish {
        want(st, wish, mouse.clicked || (from.is_some() && mouse.dropped), ctx);
    }
    // The engine said what is there: it is taken.
    if let Some((place, Question::Object(shown), found, turn)) = answer(st) {
        let object = match on.what {
            What::New(goal) => take(st, goal, place, shown, &found.guesses, turn),
            // It is followed: the click is waited for no more.
            _ => return take_followed(st, shown, &found, turn, said),
        };
        match (&mut st.cutouts.asking, object) {
            (asking, _) if asking.as_ref().is_some_and(|a| a.by_itself.is_some()) => *asking = None,
            // Its parts are at hand, for what was forgotten.
            (Some(a), Some(object)) => (a.what, a.turn, a.drawn, a.done_at) = (What::Part(object), 0, None, mouse.at),
            _ => {}
        }
    }
    if st.cutouts.asking.as_ref().is_some_and(|a| !a.ready) { tr!("The AI engine is getting ready…") } else { said }
}

/// A part of an object is pointed at: what to say about it.
fn point_part(ctx: &egui::Context, painter: &egui::Painter, st: &mut State, object: Object, img: Rect, mouse: &Mouse) -> &'static str {
    step_aside(st, object);
    let Some(e) = holder(st, object).filter(|e| has_objects(st, e.media)).cloned() else {
        return tr!("Put the playhead on a clip that shows the object");
    };
    let (map, aspect) = (crosses::picture_map(st, &e, img), work::aspect(st.rt.video(e.media).as_ref()));
    let i = crosses::picture(st, &e);
    let known = cutout_of(&st.doc.project, object).and_then(|c| {
        let picture = c.nearest(i);
        if (picture - i).abs() < c.step.max(1) { Some((picture, c.outline(picture)?.clone())) } else { None }
    });
    let Some((picture, known)) = known else {
        return tr!("The object is not followed up to here yet");
    };
    let place = Place { media: e.media, picture };
    let Some(a) = &mut st.cutouts.asking else { return asked_parts() };
    a.draw(ctx, painter, place, Some(&known), &map, aspect);
    let (from, taking) = (a.from, a.taking.clone());
    if from.is_some() || a.done_at.zip(mouse.at).is_none_or(|(p, q)| p.distance(q) > 12.0) {
        a.done_at = None;
    }
    let at = from.or(mouse.at.filter(|q| img.contains(*q) && a.done_at.is_none())).and_then(|q| crosses::inside(st, &e, map.window(q)));
    if let Some((_, Question::Change { known: before, change, out })) = &taking {
        // The object was found anew meanwhile: asked again.
        if *before != known {
            want(st, (place, Question::Change { known, change: *change, out: *out }), true, ctx);
        }
    } else if let Some(at) = at {
        ctx.set_cursor_icon(CursorIcon::Crosshair);
        let to = from.zip(mouse.at).map(|(from, q)| corner(painter, from, q, &map, aspect));
        // A click takes away what is in the object, and adds what is not.
        let inside = || cutout_of(&st.doc.project, object).and_then(|c| c.at(picture as f64, aspect)).is_some_and(|f| f.distance(at[0], at[1]) < 0.0);
        let out = mouse.out.or_else(|| to.is_none().then(inside));
        let change = Change { at, to, out: false, choice: 0 };
        want(st, (place, Question::Change { known, change, out }), mouse.clicked || (to.is_some() && mouse.dropped), ctx);
    } else if st.cutouts.asking.as_ref().is_some_and(|a| a.asked.is_none()) {
        want(st, (place, Question::Look), false, ctx);
    }
    if let Some((place, Question::Change { known, change, .. }, found, turn)) = answer(st) {
        change_part(st, object, place, &known, change, &found.guesses, turn, ctx);
        if let Some(a) = st.cutouts.asking.as_mut() {
            (a.turn, a.done_at) = (0, mouse.at);
            if a.by_itself.is_some() {
                st.cutouts.asking = None;
            }
        }
    }
    asked_parts()
}

/// Outlines may be known in one picture out of two: the playhead goes to one that has its own, the next
/// one the way it went.
fn step_aside(st: &mut State, object: Object) {
    let (Some(e), Some(c)) = (holder(st, object), cutout_of(&st.doc.project, object)) else { return };
    let (i, rate) = (crosses::picture(st, e), st.doc.project.settings.frame_rate);
    let was = st.cutouts.asking.as_ref().map_or(i, |a| a.picture);
    if i == was {
        return;
    }
    let is_known = |i: i64| (i - c.first) % c.step.max(1) == 0;
    let mut to = None;
    if !is_known(i) && !st.doc.is_live() {
        let (way, frame) = (if i < was { -1 } else { 1 }, rate.frame_at(st.cursor));
        let near = (1..=c.step).flat_map(|k| [frame + way * k, frame - way * k]).map(|f| rate.time_of_frame(f)).filter(|t| (e.start..e.end()).contains(t));
        to = near.map(|t| (t, crosses::picture_at(st, e, t))).find(|(_, i)| is_known(*i));
    }
    if let Some(a) = &mut st.cutouts.asking {
        a.picture = to.map_or(i, |to| to.1);
    }
    if let Some((t, _)) = to {
        st.set_cursor(t);
    }
}

/// `wish` is asked, unless it was; `now`: what is there is to be taken.
fn want(st: &mut State, wish: (Place, Question), now: bool, ctx: &egui::Context) {
    let Some(a) = &mut st.cutouts.asking else { return };
    if now {
        a.taking = Some(wish.clone());
    }
    // What it answered may have been taken already.
    let gone = now && a.answered && a.found.as_ref().is_none_or(|f| f.place != wish.0 || f.question != wish.1);
    if gone || a.asked.as_ref() != Some(&wish) {
        look(st, Some(wish), ctx);
    }
}

/// What was clicked, once the engine said what is there, and how many times another part was asked for.
fn answer(st: &mut State) -> Option<(Place, Question, Found, usize)> {
    let a = st.cutouts.asking.as_mut()?;
    let (place, question) = a.taking.as_ref()?;
    a.found.as_ref().filter(|f| f.place == *place && f.question == *question)?;
    let ((place, question), found) = a.taking.take().zip(a.found.take())?;
    Some((place, question, found, a.turn))
}

impl Asking {
    /// Takes in what the engine says; why it cannot, if it cannot.
    fn listen(&mut self) -> Option<rveg_ai::Trouble> {
        for h in self.looker.as_ref()?.heard().collect::<Vec<_>>() {
            self.ready = true;
            match h {
                Heard::Ready => self.answered |= self.asked.as_ref().is_some_and(|a| a.1 == Question::Look),
                Heard::Guessed(place, question, guesses, flats) => {
                    self.answered |= self.asked.as_ref().is_some_and(|a| a.0 == place && a.1 == question);
                    self.found = Some(Found { place, question, guesses, flats });
                }
                Heard::Failed(e) => return Some(e),
            }
        }
        None
    }

    /// What would be taken, over the picture `map` leads to. Of an object whose outline is `known`: it,
    /// in the dark, with what would be added or taken away.
    fn draw(&mut self, ctx: &egui::Context, painter: &egui::Painter, place: Place, known: Option<&Outline>, map: &Map, aspect: f32) {
        let of = |q: &Question| if let Question::Change { known, .. } = q { Some(known.clone()) } else { None };
        // What was found of the object as it was before is of no use any more.
        let found = self.found.as_ref().filter(|f| f.place == place && !f.guesses.is_empty() && of(&f.question).as_ref() == known);
        if self.flat {
            // The corners of a flat surface, rather than its outline.
            if let Some(corners) = found.and_then(|f| f.flats.get(self.turn % f.flats.len().max(1))) {
                surfaces::draw(painter, corners, map, theme::MARK, true);
            }
            return;
        }
        let shown = found.map(|f| (f, self.turn % f.guesses.len()));
        if shown.is_none() && known.is_none() {
            return;
        }
        let is_drawn = |d: &Drawn| d.known.as_ref() == known && d.found.as_ref().map(|(q, k)| (q, *k)) == shown.map(|(f, k)| (&f.question, k));
        if !self.drawn.as_ref().is_some_and(is_drawn) {
            let mask = shown.map(|(f, k)| &f.guesses[k].mask);
            let before = known.map(Outline::values);
            let inside = |v: f32| (0.5 * v + 0.5).clamp(0.0, 1.0);
            let color = |c: Color32, share: f32| Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (255.0 * share) as u8);
            let pixel = |i: usize| match (&before, mask) {
                (None, Some(m)) => color(theme::MARK, 0.43 * inside(m[i])),
                (Some(b), Some(m)) if (m[i] > 0.0) != (b[i] > 0.0) => color(if m[i] > 0.0 { theme::GOOD } else { theme::BAD }, 0.5),
                (Some(b), _) => color(Color32::BLACK, 0.62 * (1.0 - inside(b[i]))),
                (None, None) => Color32::TRANSPARENT,
            };
            let image = egui::ColorImage::new([MASK_SIDE, MASK_SIDE], (0..MASK_SIDE * MASK_SIDE).map(pixel).collect());
            match &mut self.texture {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("object to cut out", image, egui::TextureOptions::LINEAR)),
            }
            let outline = mask.map(|m| Outline::of(m)).or_else(|| known.cloned());
            let lines = outline.map_or_else(Vec::new, |o| Figure::of(&o, aspect).lines());
            self.drawn = Some(Drawn { known: known.cloned(), found: shown.map(|(f, k)| (f.question.clone(), k)), lines });
        }
        let (Some(texture), Some(drawn)) = (&self.texture, &self.drawn) else { return };
        let mut mesh = egui::Mesh::with_texture(texture.id());
        for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            mesh.vertices.push(egui::epaint::Vertex { pos: map.screen([(u - 0.5) * aspect, v - 0.5]), uv: pos2(u, v), color: Color32::WHITE });
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(mesh);
        for line in &drawn.lines {
            window_overlay::draw_line(painter, line.iter().map(|p| map.screen(*p)).collect(), theme::BRIGHT);
        }
    }
}

/// The guess that is meant, as what was shown and its outline.
fn meant(st: &mut State, shown: Shown, guesses: &[Guess], turn: usize) -> Option<(Shown, Outline)> {
    let guess = guesses.get(turn % guesses.len().max(1)).filter(|g| g.mask.iter().any(|v| *v > 0.0));
    if guess.is_none() {
        st.status = nothing_there().to_owned();
    }
    guess.map(|g| (Shown { choice: g.choice, ..shown }, Outline::of(&g.mask)))
}

/// One of the guesses is followed, for what the crosses wait for. Returns what to say meanwhile.
fn take_followed(st: &mut State, shown: Shown, found: &Found, turn: usize, said: &'static str) -> &'static str {
    let place = found.place;
    let at = if let [click] = shown.clicks[..] { Some(click.at) } else { None };
    let clicked = st.cutouts.asking.as_ref().and_then(|a| a.clip).or_else(|| crosses::own_clip(st));
    let clip = clicked.and_then(|id| edit::video_event(&st.doc.project, id)).filter(|e| e.media == place.media).cloned();
    if st.crosses.is_flat() {
        let corners = found.flats.get(turn % found.flats.len().max(1)).copied();
        if corners.zip(clip).is_some_and(|(corners, e)| crosses::follow_surface(st, &e, &corners)) {
            st.cutouts.asking = None;
        } else {
            st.status = surfaces::nothing_flat().to_owned();
            if let Some(a) = st.cutouts.asking.as_mut().filter(|a| a.by_itself.is_some()) {
                a.by_itself = None;
            }
        }
        return said;
    }
    if let (Some((shown, outline)), Some(e)) = (meant(st, shown, &found.guesses, turn), clip)
        && crosses::follow_object(st, &e, at, shown, outline).is_some()
    {
        st.cutouts.asking = None;
    } else if let Some(a) = st.cutouts.asking.as_mut().filter(|a| a.by_itself.is_some()) {
        a.by_itself = None;
    }
    said
}

/// One of the guesses becomes an object of its media, and a window of `goal` around it.
fn take(st: &mut State, goal: Goal, place: Place, shown: Shown, guesses: &[Guess], turn: usize) -> Option<Object> {
    let (shown, outline) = meant(st, shown, guesses, turn)?;
    let step = cutout::step(st.rt.video(place.media).frame_rate().fps());
    let mut object = None;
    crate::masks::give(st, goal, n_("Cut out an object"), |p| {
        let id = p.new_id();
        p.media.iter_mut().find(|m| m.id == place.media)?.cutouts.push(Cutout::new(id, shown, step, outline));
        object = Some(Object { media: place.media, cutout: id });
        object.map(Window::around)
    });
    st.status = tr!("Cut out: click what is missing or too much, then Enter. The tracks beneath show around it.").to_owned();
    object
}

fn nothing_there() -> &'static str {
    tr!("Nothing stands out there: click the middle of the object, or drag a frame around it")
}

/// One of the guesses is what `object` is in a picture, where its outline was `known`: the others are
/// followed anew from there.
#[expect(clippy::too_many_arguments)]
fn change_part(st: &mut State, object: Object, place: Place, known: &Outline, at: Change, guesses: &[Guess], turn: usize, ctx: &egui::Context) {
    settle(st, object, ctx);
    let Some(c) = cutout_of(&st.doc.project, object).filter(|c| c.outline(place.picture) == Some(known)) else { return };
    let stopped = c.stopped;
    let Some(guess) = guesses.get(turn % guesses.len().max(1)) else {
        st.status = nothing_there().to_owned();
        return;
    };
    if guess.mask.iter().all(|v| *v <= 0.0) {
        st.status = tr!("Nothing would be left of the object: add the right part first").to_owned();
        return;
    }
    let (made, outline) = (Change { out: guess.out, choice: guess.choice, ..at }, Outline::of(&guess.mask));
    st.doc.edit(n_("Adjust the object"), |p| change(p, object, |c| c.change(place.picture, made, outline)));
    st.crosses.objects.changed(object);
    if stopped {
        st.cutouts.anyway.insert(object.cutout);
    }
    st.status = if guess.out { tr!("Taken away here: the other frames are next") } else { tr!("Added here: the other frames are next") }.to_owned();
}

/// For the automated checks: the object at `at` in the preview, for the selected clip, or in the frame
/// from there to `corner`, pointed at or clicked; or a part of the last object of that clip (`part`).
/// Without a place, the mouse is waited for.
pub fn automate(st: &mut State, at: Option<[f32; 2]>, corner: Option<[f32; 2]>, click: bool, part: bool, ctx: &egui::Context) {
    let Some(id) = st.selection.first().copied() else { return };
    if part {
        let Some(object) = edit::video_event(&st.doc.project, id).and_then(objects_around) else { return };
        adjust(st, object);
    } else {
        ask(st, Goal::Clip(id), ctx);
    }
    if let Some(a) = &mut st.cutouts.asking {
        a.by_itself = at.map(|at| (at, corner, click));
    }
}

/// For the automated checks: the object at `at` in the preview, or in the frame from there to `corner`, is
/// pointed at, or clicked, to follow it for `what` ([`crosses::automate`]).
pub fn automate_followed(st: &mut State, what: &str, at: Option<[f32; 2]>, corner: Option<[f32; 2]>, click: bool) {
    st.cutouts.ready = work::is_ready(&st.ai.engine);
    if st.cutouts.ready && crosses::ask_for(st, what) {
        point_at(st, What::Followed);
        if let Some(a) = &mut st.cutouts.asking {
            a.by_itself = at.map(|at| (at, corner, click));
        }
    }
}

/// The last object of its own that a clip shows through a mask.
fn objects_around(e: &VideoEvent) -> Option<Object> {
    e.fx.iter().flat_map(|f| &f.mask).filter_map(|w| w.object).rfind(|o| o.media == e.media)
}

// ---------------------------------------------------------------------------------------------
// In the panels and the menus

/// The button that cuts out an object for the windows of `goal`, then those of `media` (or of any) that
/// are cut out already.
pub fn window_tools(ui: &mut egui::Ui, cutouts: &mut Cutouts, goal: Goal, media: Option<Id>) {
    let on = cutouts.waits_for(goal);
    let tip = if cutouts.ready { tr!("A person, a car, a weapon… Click it in the preview: its outline is found, and followed all along the clip") } else { missing() };
    let button = ui.add_enabled_ui(cutouts.ready, |ui| theme::switch(ui, icons::SUBJECT, tr!("Person or object"), on).on_hover_text(tip).on_disabled_hover_text(tip)).inner;
    if button.clicked() {
        cutouts.ask(Request::Ask(goal));
    }
    let known: Vec<Known> = cutouts.known.iter().filter(|k| media.is_none_or(|m| m == k.object.media)).cloned().collect();
    for k in known {
        if ui.button(icons::with(icons::PLUS, &k.name)).on_hover_text(tr!("Cut out already: a window around the same object")).clicked() {
            cutouts.ask(Request::Use(goal, k.object));
        }
    }
}

/// The button that corrects the outline of an object in the preview.
pub fn adjust_button(ui: &mut egui::Ui, cutouts: &mut Cutouts, object: Object) {
    let on = cutouts.adjusted() == Some(object);
    let tip = if cutouts.ready { tr!("Click in the preview what is missing from it to add it, or what is too much to take it away: the other frames follow") } else { missing() };
    let button = ui.add_enabled_ui(cutouts.ready, |ui| theme::switch(ui, icons::PEN, tr!("Adjust"), on).on_hover_text(tip).on_disabled_hover_text(tip)).inner;
    if button.clicked() {
        cutouts.ask(Request::Adjust(object));
    }
}

/// How far an object is followed: while it is, or when it was stopped.
pub fn following(ui: &mut egui::Ui, cutouts: &mut Cutouts, object: Object) {
    if let Some(share) = cutouts.progress(object) {
        theme::progress_bar(ui, &tr!("Following the object: {share}% · Esc: stop", share = format!("{:.0}", 100.0 * share)), share);
    } else if cutouts.ready && cutouts.known.iter().any(|k| k.object == object && k.stopped) {
        go_on_button(ui, cutouts, object);
    }
}

/// For what is laid on the surface `cross` of `media`, behind what passes in front of it: how far that is looked for,
/// and what corrects it.
pub fn of_surface(ui: &mut egui::Ui, cutouts: &mut Cutouts, (media, cross): (Id, Id)) {
    let seen = cutouts.surfaces.iter().find(|s| (s.0.media, s.1) == (media, cross)).copied();
    let progress = cutouts.progress_of(cross).or_else(|| cutouts.progress(seen?.0));
    if let Some(share) = progress {
        theme::progress_bar(ui, &tr!("What passes in front: {share}% · Esc: stop", share = format!("{:.0}", 100.0 * share)), share);
    }
    theme::row(ui, "", "", |ui| {
        if let Some((object, ..)) = seen {
            adjust_button(ui, cutouts, object);
        }
        if progress.is_none() && cutouts.ready && seen.map_or(cutouts.tried.iter().any(|t| t.0 == cross), |s| s.2) && ui.button(icons::with(icons::REFRESH, tr!("Follow on"))).on_hover_text(tr!("It was stopped before the end: it goes on from there")).clicked() {
            cutouts.ask(Request::LookAgain(media, cross));
        }
    });
}

fn go_on_button(ui: &mut egui::Ui, cutouts: &mut Cutouts, object: Object) {
    if ui.button(icons::with(icons::REFRESH, tr!("Follow on"))).on_hover_text(tr!("It was stopped before the end: it goes on from there")).clicked() {
        cutouts.ask(Request::GoOn(object));
    }
}

/// What there is to say and to do about the object of a window.
pub fn object_ui(ui: &mut egui::Ui, cutouts: &mut Cutouts, object: Object) {
    let Some(k) = cutouts.known.iter().find(|k| k.object == object).cloned() else {
        ui.label(theme::note(tr!("This object is not in the project any more")));
        return;
    };
    let progress = cutouts.progress(object);
    if let Some(share) = progress {
        theme::progress_bar(ui, &tr!("Following the object: {share}% · Esc: stop", share = format!("{:.0}", 100.0 * share)), share);
    }
    theme::row(ui, tr!("Cut-out object"), tr!("Found in each picture of the clip; it can be used by other effects and corrections too"), |ui| {
        ui.label(&k.name);
        adjust_button(ui, cutouts, object);
        if progress.is_some() {
            if ui.button(tr!("Stop")).clicked() {
                cutouts.ask(Request::Stop);
            }
        } else if k.stopped {
            go_on_button(ui, cutouts, object);
        }
        if theme::tool(ui, icons::TRASH, tr!("Delete this object, and the windows around it")).clicked() {
            cutouts.ask(Request::Remove(object));
        }
    });
}

/// The entries of the "Mask" menu of a clip. Returns whether one was chosen.
pub fn menu(ui: &mut egui::Ui, st: &mut State, clips: &[Id]) -> bool {
    let one = if let [id] = clips { edit::video_event(&st.doc.project, *id) } else { None };
    let ready = st.cutouts.ready;
    let fits = one.is_some_and(|e| has_objects(st, e.media));
    let why = if one.is_none() { tr!("One clip at a time: it is drawn over its picture") } else if !ready { missing() } else { tr!("No video there: click an object of a clip that was filmed or recorded") };
    let mut done = false;
    let button = ui.add_enabled(ready && fits, egui::Button::new(icons::with(icons::SUBJECT, tr!("Cut out an object"))));
    if button.on_hover_text(tr!("Click a person or an object in the preview: only it is kept, all along the clip, and the tracks beneath show around it")).on_disabled_hover_text(why).clicked() {
        st.cutouts.ask(Request::Ask(Goal::Clip(clips[0])));
        done = true;
    }
    if let Some(object) = one.and_then(objects_around).filter(|_| ready && fits) {
        let button = ui.button(icons::with(icons::PEN, tr!("Adjust the object cut out")));
        if button.on_hover_text(tr!("Click in the preview what is missing from it to add it, or what is too much to take it away: the other frames follow")).clicked() {
            st.cutouts.ask(Request::Adjust(object));
            done = true;
        }
    }
    if let Some((id, media)) = one.map(|e| (e.id, e.media)) {
        for k in st.cutouts.known.clone().into_iter().filter(|k| k.object.media == media) {
            if ui.button(icons::with(icons::SUBJECT, &k.name)).on_hover_text(tr!("Cut out already: a window around the same object")).clicked() {
                st.cutouts.ask(Request::Use(Goal::Clip(id), k.object));
                done = true;
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crosses::tests::shot;
    use rveg_core::window::WindowKind;

    /// Above 0 in a disc, in parts of the picture.
    fn disc(x: f32, y: f32, radius: f32) -> Vec<f32> {
        let at = |i: usize| (i as f32 + 0.5) / MASK_SIDE as f32;
        (0..MASK_SIDE * MASK_SIDE).map(|i| 50.0 * (radius - (at(i % MASK_SIDE) - x).hypot(at(i / MASK_SIDE) - y))).collect()
    }

    /// What the engine found in picture 25.
    fn seen(media: Id, guesses: Vec<Guess>) -> Found {
        Found { place: Place { media, picture: 25 }, question: Question::Look, guesses, flats: Vec::new() }
    }

    /// The object clicked at 2 s, in picture 25 of the film; what it is made of is that of a disc.
    fn clicked(st: &mut State, clip: Id) -> Object {
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        let guesses = [0.3, 0.2, 0.1].map(|r| disc(0.5, 0.5, r));
        let guesses: Vec<Guess> = guesses.into_iter().enumerate().map(|(choice, mask)| Guess { mask, choice, out: false }).collect();
        take(st, Goal::Clip(clip), Place { media, picture: 25 }, shown_at(25, [0.0, 0.0]), &guesses, 1).unwrap()
    }

    fn windows(st: &State, clip: Id) -> Vec<Object> {
        let fx = &edit::video_event(&st.doc.project, clip).unwrap().fx;
        fx.iter().flat_map(|f| &f.mask).filter(|w| w.kind == WindowKind::Cutout).filter_map(|w| w.object).collect()
    }

    /// What is to be followed, as pictures.
    fn errands(st: &mut State) -> Vec<(i64, i64)> {
        follow_missing(st);
        st.cutouts.queue.drain(..).filter_map(|e| e.wanted).collect()
    }

    /// The engine is at work on `object`, over this many outlines more ahead and back.
    fn at_work(st: &mut State, object: Object, n: [i64; 2]) -> std::sync::mpsc::Sender<News> {
        let (tx, rx) = channel();
        let now = cutout_of(&st.doc.project, object).unwrap().clone();
        let reach = Some([now.first - n[1], now.last() + n[0]]);
        let started = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        st.cutouts.job = Some(Job { object, wanted: None, stop: Arc::default(), rx, fresh: None, total: work::left(&now, reach), reach, now, news: false, done: Done::default(), was_seen: [true; 2], started, noted: started, paused: false });
        tx
    }

    /// The engine found the object over these numbers of outlines, ahead and back.
    fn found(st: &mut State, object: Object, n: [i64; 2], over: Option<Result<(), rveg_ai::Trouble>>) {
        let tx = at_work(st, object, n);
        let ends = cutout_of(&st.doc.project, object).map(|c| [c.last(), c.first]).unwrap();
        for (k, way) in [1, -1].into_iter().enumerate() {
            for i in 0..n[k] {
                let outline = Outline::of(&disc(0.5, 0.5, if i % 10 == 9 { -1.0 } else { 0.2 }));
                tx.send(News::Reached { of: None, picture: ends[k] + way * (i + 1), outline: Some(outline) }).unwrap();
            }
        }
        let going = over.is_none();
        if let Some(r) = over {
            tx.send(News::Over(r)).unwrap();
        }
        receive(st, &egui::Context::default());
        // The other end is gone at the end of this function: the job ended with it, or it goes on.
        assert_eq!(st.cutouts.job.is_some(), going);
    }

    #[test]
    fn an_object_clicked_is_cut_out_in_one_step_and_followed_over_its_clip() {
        let (mut st, clip, _) = shot();
        let (steps, before) = (st.doc.history.len(), st.doc.project.clone());
        let object = clicked(&mut st, clip);
        assert_eq!((windows(&st, clip), st.doc.history.len()), (vec![object], steps + 1));
        // The guess that was drawn: the second one.
        let c = cutout_of(&st.doc.project, object).unwrap().clone();
        assert_eq!((c.first, c.step, c.shown[0].choice), (25, 1, 1));
        assert_eq!(c.outlines[0], Outline::of(&disc(0.5, 0.5, 0.2)));
        // All that the clip shows, once.
        let wanted = errands(&mut st);
        assert!(matches!(wanted[..], [(0, 124 | 125)]), "{wanted:?}");
        assert!(errands(&mut st).is_empty());
        // It enters the project as it is found, without a step of its own.
        found(&mut st, object, [40, 0], None);
        assert_eq!(cutout_of(&st.doc.project, object).unwrap().last(), 65);
        found(&mut st, object, [60, 25], Some(Ok(())));
        let c = cutout_of(&st.doc.project, object).unwrap();
        assert_eq!((c.first, c.last()), (0, 125));
        assert!(c.is_seen(25) && !c.is_seen(75) && c.is_seen(76), "hidden now and then");
        assert!(st.status.contains("85") && st.doc.history.len() == steps + 1, "{}", st.status);
        // The clip made longer: only then is there more to do.
        assert!(errands(&mut st).is_empty());
        st.doc.edit("longer", |p| edit::video_event_mut(p, clip).unwrap().length = Time::from_seconds(6.0));
        let wanted = errands(&mut st);
        assert!(matches!(wanted[..], [(0, 149 | 150)]), "{wanted:?}");
        st.doc.undo();
        st.doc.undo();
        assert_eq!(st.doc.project, before);
    }

    #[test]
    fn what_passes_in_front_of_a_surface_is_looked_for_by_itself() {
        use rveg_engine::surface::Surface;
        let (mut st, _, title) = shot();
        let ctx = egui::Context::default();
        let (media, rt) = (st.doc.project.media[0].id, st.rt.clone());
        // A screen that goes to the right, known in pictures 10 to 60 and put there in the 25th.
        let region: Vec<Corners> = (0..51).map(|k| [[-0.3, -0.2], [0.3, -0.2], [0.3, 0.2], [-0.3, 0.2]].map(|[x, y]: [f32; 2]| [x + 0.002 * k as f32, y])).collect();
        let path = region.iter().map(|q| rveg_core::window::Motion { x: q[0][0] + 0.3, y: 0.0, scale: 1.0, angle: 0.0 }).collect();
        st.doc.edit("lay", |p| {
            let id = p.new_id();
            let surface = Surface { region: Arc::new(region), corners: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], wide: 1.5, shape: None, round: 0.0, moments: Vec::new(), tones: None };
            p.media[0].crosses.push(Cross { surface: Some(surface), path: Arc::new(path), fixes: vec![25], ..Cross::new(id, [0.0, 0.0], 10) });
            assert!(Thing::Clip(title).lay_on(p, &rt, media, id, Time::from_seconds(2.0)));
        });
        let front = |st: &mut State, on: bool| st.doc.edit("front", |p| edit::video_event_mut(p, title).unwrap().attach.as_mut().unwrap().lay.as_mut().unwrap().front = on);
        follow_missing(&mut st);
        assert!(st.cutouts.queue.is_empty(), "nobody asked for it");
        front(&mut st, true);
        let cross = st.doc.project.media[0].crosses[0].id;
        let steps = st.doc.history.len();
        let fresh = |st: &mut State| {
            follow_missing(st);
            st.cutouts.queue.drain(..).map(|e| (e.fresh, e.wanted.unwrap())).collect::<Vec<_>>()
        };
        // Only where the surface is known, once.
        assert_eq!((fresh(&mut st), fresh(&mut st)), (vec![(Some(cross), (10, 60))], Vec::new()));
        // It enters the project with what is found first, without a step nor a name among the objects.
        let look = |st: &mut State, pictures: &[i64], over: Result<(), rveg_ai::Trouble>| {
            let now = new_seen(st, media, cross, (10, 60)).unwrap();
            let (object, started, (tx, rx)) = (Object { media, cutout: now.id }, Instant::now(), channel());
            assert_eq!((now.first, now.step), (25, 1));
            st.cutouts.job = Some(Job { object, wanted: Some((10, 60)), stop: Arc::default(), rx, fresh: Some(cross), total: 51, reach: Some([10, 60]), now, news: false, done: Done::default(), was_seen: [true; 2], started, noted: started, paused: false });
            for picture in pictures {
                tx.send(News::Reached { of: None, picture: *picture, outline: Some(Outline::of(&disc(0.5, 0.5, 0.2))) }).unwrap();
            }
            tx.send(News::Over(over)).unwrap();
            receive(st, &egui::Context::default());
        };
        let ways = |from: i64| (from..=60).chain((10..25).rev()).collect::<Vec<_>>();
        look(&mut st, &ways(25), Ok(()));
        let found = cutout::seen_of(&st.doc.project.media[0].cutouts, cross).unwrap().clone();
        assert_eq!((found.first, found.last(), st.doc.history.len()), (10, 60, steps));
        assert!(known(&st.doc.project).is_empty() && seen_of_surfaces(&st.doc.project).len() == 1 && st.status.contains("51"), "{}", st.status);
        assert!(fresh(&mut st).is_empty());
        // A corner put elsewhere: what was seen there is of no use any more. Put right for a moment only, it is.
        let grown = |st: &mut State, by: f32| st.doc.edit("corner", |p| p.media[0].crosses[0].surface.as_mut().unwrap().corners[2] = [1.0 + by, 1.0]);
        grown(&mut st, 0.001);
        assert!(fresh(&mut st).is_empty() && !st.doc.project.media[0].cutouts.is_empty());
        grown(&mut st, 0.3);
        assert_eq!(fresh(&mut st), [(Some(cross), (10, 60))]);
        assert!(st.doc.project.media[0].cutouts.is_empty());
        // Stopped before anything was found: not again, unless it is asked.
        look(&mut st, &[], Err(rveg_ai::Trouble::Stopped));
        assert!(st.doc.project.media[0].cutouts.is_empty() && fresh(&mut st).is_empty());
        act(&mut st, Request::LookAgain(media, cross), &ctx);
        assert_eq!(fresh(&mut st).len(), 1);
        // In front of what passes: nothing to look for.
        st.cutouts.tried.clear();
        front(&mut st, false);
        assert!(fresh(&mut st).is_empty());
    }

    #[test]
    fn following_stops_when_asked_and_goes_on_when_asked() {
        let (mut st, clip, _) = shot();
        let ctx = egui::Context::default();
        let object = clicked(&mut st, clip);
        errands(&mut st);
        found(&mut st, object, [10, 0], None);
        act(&mut st, Request::Stop, &ctx);
        assert!(st.cutouts.job.as_ref().unwrap().stop.load(Ordering::Relaxed));
        found(&mut st, object, [2, 0], Some(Err(rveg_ai::Trouble::Stopped)));
        let c = cutout_of(&st.doc.project, object).unwrap();
        assert_eq!((c.stopped, c.last()), (true, 37), "what was found is kept");
        assert!(errands(&mut st).is_empty());
        act(&mut st, Request::GoOn(object), &ctx);
        assert_eq!(errands(&mut st).len(), 1);
        // It cannot: it is said, and not tried again and again.
        found(&mut st, object, [0, 0], Some(Err(rveg_ai::Trouble::Fallen("no card".into()))));
        assert!(cutout_of(&st.doc.project, object).unwrap().stopped && errands(&mut st).is_empty());
        // Undone while it is followed: nothing comes back to life.
        act(&mut st, Request::GoOn(object), &ctx);
        found(&mut st, object, [3, 0], None);
        cancel(&mut st);
        st.doc.undo();
        poll(&mut st, &ctx);
        assert!(st.doc.project.media[0].cutouts.is_empty() && !st.cutouts.busy() && st.cutouts.known.is_empty());
    }

    #[test]
    fn an_object_serves_again_and_goes_with_all_its_windows() {
        let (mut st, clip, title) = shot();
        let ctx = egui::Context::default();
        let object = clicked(&mut st, clip);
        poll(&mut st, &ctx);
        assert_eq!(st.cutouts.known.iter().map(|k| k.object).collect::<Vec<_>>(), [object]);
        act(&mut st, Request::Use(Goal::Clip(clip), object), &ctx);
        act(&mut st, Request::Use(Goal::Clip(title), object), &ctx);
        assert_eq!((windows(&st, clip).len(), windows(&st, title).len()), (2, 1));
        // The title only needs what it covers of the film, the clip all of it.
        let wanted = errands(&mut st);
        assert!(wanted.len() == 2 && wanted.contains(&(0, wanted.iter().map(|w| w.1).max().unwrap())), "{wanted:?}");
        let steps = st.doc.history.len();
        act(&mut st, Request::Remove(object), &ctx);
        assert_eq!((windows(&st, clip).len(), windows(&st, title).len(), st.doc.history.len()), (0, 0, steps + 1));
        assert!(st.doc.project.media[0].cutouts.is_empty());
        st.doc.undo();
        assert_eq!(windows(&st, clip).len(), 2);
        // Nothing where it was clicked: nothing changes.
        let place = Place { media: object.media, picture: 25 };
        let steps = st.doc.history.len();
        take(&mut st, Goal::Clip(clip), place, shown_at(25, [0.0, 0.0]), &[Guess { mask: disc(0.5, 0.5, -1.0), choice: 0, out: false }], 0);
        take(&mut st, Goal::Clip(clip), place, shown_at(25, [0.0, 0.0]), &[], 0);
        assert_eq!(st.doc.history.len(), steps);
    }

    /// The object is smaller or larger in picture 30, where it was a disc: what a click at its center found.
    fn adjusted(st: &mut State, object: Object, radius: f32, out: bool) {
        let place = Place { media: object.media, picture: 30 };
        let known = cutout_of(&st.doc.project, object).unwrap().outline(30).unwrap().clone();
        let guesses = [Guess { mask: disc(0.5, 0.5, radius), choice: 3, out }];
        change_part(st, object, place, &known, Change { at: [0.0, 0.0], to: None, out: false, choice: 0 }, &guesses, 0, &egui::Context::default());
    }

    #[test]
    fn what_is_adjusted_in_a_picture_goes_to_the_others() {
        let (mut st, clip, _) = shot();
        let ctx = egui::Context::default();
        let object = clicked(&mut st, clip);
        errands(&mut st);
        found(&mut st, object, [100, 25], Some(Ok(())));
        let (steps, before) = (st.doc.history.len(), st.doc.project.clone());
        // One step; what was made of it is told in the picture.
        adjusted(&mut st, object, 0.3, false);
        let c = cutout_of(&st.doc.project, object).unwrap().clone();
        assert_eq!((st.doc.history.len(), c.outline(30)), (steps + 1, Some(&Outline::of(&disc(0.5, 0.5, 0.3)))));
        let shown = c.pending().unwrap();
        assert_eq!((shown.picture, &shown.changes[..], shown.carried), (30, &[Change { at: [0.0, 0.0], to: None, out: false, choice: 3 }][..], Some([30, 30])));
        // It is to be carried, once.
        follow_missing(&mut st);
        follow_missing(&mut st);
        assert_eq!(st.cutouts.queue.iter().map(|e| (e.object, e.wanted)).collect::<Vec<_>>(), [(object, None)]);
        // On its way, the mouse asks something: it waits, and goes on from there.
        st.cutouts.queue.clear();
        let tx = at_work(&mut st, object, [0, 0]);
        tx.send(News::Reached { of: Some(30), picture: 31, outline: Some(Outline::of(&disc(0.5, 0.5, 0.31))) }).unwrap();
        tx.send(News::Reached { of: Some(30), picture: 32, outline: None }).unwrap();
        receive(&mut st, &ctx);
        assert!((st.cutouts.progress(object).unwrap() - 2.0 / 125.0).abs() < 1e-3);
        st.cutouts.pause();
        tx.send(News::Reached { of: Some(30), picture: 33, outline: Some(Outline::nothing()) }).unwrap();
        tx.send(News::Over(Err(rveg_ai::Trouble::Stopped))).unwrap();
        receive(&mut st, &ctx);
        let c = cutout_of(&st.doc.project, object).unwrap();
        assert_eq!((c.pending().unwrap().carried, c.stopped, st.cutouts.queue.len(), st.cutouts.queue[0].done.changed.len()), (Some([30, 33]), false, 1, 3));
        // Changed again while it goes on: what was found is kept, nothing more comes of the first change.
        let errand = st.cutouts.queue.pop_front().unwrap();
        let tx = at_work(&mut st, object, [0, 0]);
        st.cutouts.job.as_mut().unwrap().done = errand.done;
        tx.send(News::Reached { of: Some(30), picture: 34, outline: Some(Outline::nothing()) }).unwrap();
        adjusted(&mut st, object, 0.1, true);
        assert!(st.cutouts.job.is_none() && st.cutouts.queue.len() == 1 && st.doc.history.len() == steps + 2);
        let c = cutout_of(&st.doc.project, object).unwrap();
        assert!(c.outline(34).unwrap().is_nothing() && c.shown.len() == 2, "{:?}", c.shown);
        assert_eq!((c.shown[1].changes.len(), c.shown[1].changes[1].out, c.shown[1].carried), (2, true, Some([30, 30])));
        // Done.
        st.cutouts.queue.clear();
        let tx = at_work(&mut st, object, [0, 0]);
        tx.send(News::Reached { of: Some(30), picture: 125, outline: None }).unwrap();
        tx.send(News::Reached { of: Some(30), picture: 0, outline: Some(Outline::nothing()) }).unwrap();
        tx.send(News::Carried(30)).unwrap();
        tx.send(News::Over(Ok(()))).unwrap();
        receive(&mut st, &ctx);
        follow_missing(&mut st);
        assert!(cutout_of(&st.doc.project, object).unwrap().pending().is_none() && st.cutouts.queue.is_empty());
        assert!(st.status.contains("2 frames"), "{}", st.status);
        cancel(&mut st);
        st.doc.undo();
        st.doc.undo();
        assert_eq!(st.doc.project, before);
    }

    #[test]
    fn a_change_that_leaves_nothing_is_refused_and_one_after_a_stop_is_carried() {
        let (mut st, clip, _) = shot();
        let ctx = egui::Context::default();
        let object = clicked(&mut st, clip);
        errands(&mut st);
        found(&mut st, object, [20, 0], None);
        act(&mut st, Request::Stop, &ctx);
        found(&mut st, object, [0, 0], Some(Err(rveg_ai::Trouble::Stopped)));
        let steps = st.doc.history.len();
        adjusted(&mut st, object, -1.0, true);
        assert_eq!((st.doc.history.len(), cutout_of(&st.doc.project, object).unwrap().pending()), (steps, None));
        // What was changed is carried; it is followed no further all the same.
        adjusted(&mut st, object, 0.1, true);
        follow_missing(&mut st);
        assert_eq!(st.cutouts.queue.drain(..).map(|e| e.wanted).collect::<Vec<_>>(), [None]);
        // Stopped again meanwhile, then asked for.
        at_work(&mut st, object, [0, 0]);
        act(&mut st, Request::Stop, &ctx);
        st.cutouts.job = None;
        follow_missing(&mut st);
        assert!(st.cutouts.queue.is_empty());
        act(&mut st, Request::GoOn(object), &ctx);
        follow_missing(&mut st);
        let c = cutout_of(&st.doc.project, object).unwrap();
        assert_eq!((st.cutouts.queue.len(), c.pending().is_some(), c.stopped), (2, true, false));
        // The project was changed since the question: the answer is not for it.
        let known = Outline::nothing();
        change_part(&mut st, object, Place { media: object.media, picture: 30 }, &known, Change { at: [0.0, 0.0], to: None, out: false, choice: 0 }, &[], 0, &ctx);
        assert_eq!(st.doc.history.len(), steps + 1);
    }

    #[test]
    fn the_playhead_goes_to_a_picture_that_has_an_outline() {
        let (mut st, clip, _) = shot();
        let object = clicked(&mut st, clip);
        // One outline every other picture: 25, 27, 29…
        st.doc.note(|p| {
            change(p, object, |c| {
                c.step = 2;
                c.extend(true, vec![Outline::of(&disc(0.5, 0.5, 0.2)); 10]);
            });
        });
        point_at(&mut st, What::Part(object));
        let at = |st: &State| crosses::picture(st, edit::video_event(&st.doc.project, clip).unwrap());
        let rate = st.doc.project.settings.frame_rate;
        let mut seen = Vec::new();
        for by in [0, 1, 1, 1, -1, -1, -1] {
            let frame = rate.frame_at(st.cursor) + by;
            st.set_cursor(rate.time_of_frame(frame));
            step_aside(&mut st, object);
            step_aside(&mut st, object);
            seen.push(at(&st));
        }
        assert!(seen.iter().all(|i| i % 2 == 1) && seen[..4].is_sorted() && seen[3] > seen[6], "{seen:?}");
        assert_eq!(seen[0], seen[6]);
    }

    /// The outline of the disc of the film in picture `i`, as the engine finds it: none behind the bar.
    fn outline(i: i64) -> Outline {
        use crate::crosses::tests::{H, W, place};
        let ([x, y], aspect) = (place(i as f64), W as f32 / H as f32);
        let at = |k: usize| (k as f32 + 0.5) / MASK_SIDE as f32 - 0.5;
        let hidden = (60..67).contains(&i);
        Outline::of(&(0..MASK_SIDE * MASK_SIDE).map(|k| if hidden { -1.0 } else { 0.09 - (at(k % MASK_SIDE) * aspect - x).hypot(at(k / MASK_SIDE) - y) }).collect::<Vec<_>>())
    }

    /// The engine follows what it was asked to, in the film.
    fn follow_film(st: &mut State) -> Vec<(i64, i64)> {
        let errands: Vec<Errand> = st.cutouts.queue.drain(..).collect();
        for e in &errands {
            let Some((from, to)) = e.wanted else { continue };
            let c = cutout_of(&st.doc.project, e.object).unwrap();
            let n = [(to - c.last()).max(0), (c.first - from).max(0)];
            let (ends, tx) = ([c.last(), c.first], at_work(st, e.object, n));
            for (k, way) in [1, -1].into_iter().enumerate() {
                for i in (0..n[k]).map(|i| ends[k] + way * (i + 1)) {
                    tx.send(News::Reached { of: None, picture: i, outline: Some(outline(i)) }).unwrap();
                }
            }
            tx.send(News::Over(Ok(()))).unwrap();
            receive(st, &egui::Context::default());
        }
        crate::crosses::tests::work(st);
        errands.into_iter().filter_map(|e| e.wanted).collect()
    }

    #[test]
    fn a_title_goes_with_a_whole_object_even_after_it_was_hidden() {
        use crate::crosses::tests::{CLOSE, place, strays};
        let (mut st, clip, title) = shot();
        let (steps, before) = (st.doc.history.len(), st.doc.project.clone());
        st.selection = vec![title];
        st.cutouts.ready = true;
        assert!(crosses::ask_for(&mut st, "clip") && crosses::wants_object(&st));
        // Clicked near its middle, in picture 25.
        let e = edit::video_event(&st.doc.project, clip).unwrap().clone();
        let [x, y] = place(25.0);
        let object = crosses::follow_object(&mut st, &e, Some([x + 0.01, y]), shown_at(25, [x + 0.01, y]), outline(25)).unwrap();
        assert!(!st.crosses.is_waiting() && st.doc.history.len() == steps + 1);
        assert_eq!(follow_film(&mut st), [(0, 125)], "all that the title needs, and a second more");
        let thing = Thing::Clip(title);
        let cross = |st: &State| st.doc.project.media[0].crosses[0].clone();
        let c = cross(&st);
        assert_eq!((c.cutout, c.first, c.last(), &c.hidden[..]), (Some(object.cutout), 0, 125, &[(60, 66)][..]));
        assert!(strays(&st, &thing, 1.4, 5.0) < 2.0 * CLOSE, "{}", strays(&st, &thing, 1.4, 5.0));
        // Where it is hidden, it goes on its way.
        let there = |i: i64| { let (a, b) = (c.at(i as f64), place(i as f64)); (a.x - b[0]).hypot(a.y - b[1]) };
        assert!((60..67).all(|i| there(i) < 0.012), "{:?}", (60..67).map(there).collect::<Vec<_>>());
        assert_eq!(st.doc.history.len(), steps + 1, "one step");
        // The title made longer: it is followed on. The clip is its own: nothing to follow for it.
        st.doc.edit("longer", |p| edit::video_event_mut(p, title).unwrap().length = Time::from_seconds(4.5));
        follow_missing(&mut st);
        assert_eq!(follow_film(&mut st), [], "known already");
        // Put elsewhere on it, for all the pictures at once; it stays there when the outlines change.
        st.doc.edit("put", |p| p.media[0].crosses[0].put_on(25, [x, y - 0.06]));
        let put = cross(&st);
        let off = |c: &rveg_engine::cross::Cross, i: i64| [c.at(i as f64).x - place(i as f64)[0], c.at(i as f64).y - place(i as f64)[1] + 0.06];
        assert!([5, 25, 50, 90, 120].iter().all(|i| off(&put, *i)[0].hypot(off(&put, *i)[1]) < 0.006), "{:?}", [5, 25, 50, 90, 120].map(|i| off(&put, i)));
        st.doc.note(|p| change(p, object, |c| c.put(40, outline(41))));
        st.crosses.objects.changed(object);
        crate::crosses::tests::work(&mut st);
        assert!(cross(&st) != put && [5, 50, 120].iter().all(|i| off(&cross(&st), *i)[1].abs() < 0.006));
        // Undone, its way is that of before: nothing is looked for.
        crosses::cancel(&mut st);
        (0..3).for_each(|_| drop(st.doc.undo()));
        crate::crosses::tests::work(&mut st);
        assert_eq!(st.doc.project, before);
        st.doc.redo();
        let again = st.doc.project.clone();
        crate::crosses::tests::work(&mut st);
        assert!(st.doc.project == again && cross(&st).last() == 125);
        // Taken away, the object goes with it; the title stays where it is.
        st.crosses.ask(crosses::Request::Remove(object.media, c.id));
        crate::crosses::tests::work(&mut st);
        assert!(st.doc.project.media[0].cutouts.is_empty() && thing.attach(&st.doc.project).is_none());
    }

    #[test]
    fn an_object_that_is_cut_out_is_followed_at_once_and_the_other_way_round() {
        use crate::crosses::tests::{CLOSE, place, strays};
        let (mut st, clip, title) = shot();
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        let [x, y] = place(25.0);
        let guess = Guess { mask: outline(25).values(), choice: 0, out: false };
        let object = take(&mut st, Goal::Clip(clip), Place { media, picture: 25 }, shown_at(25, [x, y]), &[guess], 0).unwrap();
        follow_missing(&mut st);
        assert_eq!(follow_film(&mut st), [(0, 125)]);
        assert!(st.doc.project.media[0].crosses.is_empty());
        let (thing, steps) = (Thing::Clip(title), st.doc.history.len());
        st.crosses.ask(crosses::Request::Object(vec![thing.clone()], object));
        crate::crosses::tests::work(&mut st);
        assert!(st.doc.history.len() == steps + 1 && st.cutouts.queue.is_empty());
        assert!(strays(&st, &thing, 1.4, 5.0) < 2.0 * CLOSE, "{}", strays(&st, &thing, 1.4, 5.0));
        // No longer cut out: it is still followed, and can be cut out again.
        st.doc.edit("whole", |p| cutout::remove(p, object));
        assert!(windows(&st, clip).is_empty() && cutout_of(&st.doc.project, object).is_some());
        act(&mut st, Request::Use(Goal::Clip(clip), object), &egui::Context::default());
        assert_eq!(windows(&st, clip), [object]);
        // With nothing that could go with it, nothing is made.
        let (was, steps) = (st.doc.project.clone(), st.doc.history.len());
        st.cursor = Time::from_seconds(7.0);
        st.crosses.ask(crosses::Request::Object(vec![Thing::Clip(clip)], object));
        crate::crosses::tests::work(&mut st);
        assert!(st.doc.project == was && st.doc.history.len() == steps);
    }

    #[test]
    fn the_frame_of_a_clip_goes_with_a_whole_object_of_it() {
        use crate::crosses::tests::place;
        let (mut st, clip, _) = shot();
        st.selection = vec![clip];
        st.cutouts.ready = true;
        assert!(crosses::ask_for(&mut st, "frame") && crosses::wants_object(&st) && crosses::own_clip(&st) == Some(clip));
        point_at(&mut st, What::Followed);
        assert!(st.crosses.is_waiting() && st.cutouts.asking.is_some());
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        let ([x, y], steps) = (place(25.0), st.doc.history.len());
        // Nothing where it was clicked: it is still waited for.
        let empty = Guess { mask: vec![-1.0; MASK_SIDE * MASK_SIDE], choice: 0, out: false };
        take_followed(&mut st, shown_at(25, [0.6, 0.4]), &seen(media, vec![empty]), 0, "");
        assert!(st.crosses.is_waiting() && st.cutouts.asking.is_some() && st.doc.history.len() == steps);
        // Clicked far from its middle: that is where the frame goes.
        let at = [x + 0.06, y - 0.05];
        let guess = || Guess { mask: outline(25).values(), choice: 0, out: false };
        take_followed(&mut st, shown_at(25, at), &seen(media, vec![guess()]), 0, "");
        assert!(!st.crosses.is_waiting() && st.cutouts.asking.is_none() && st.doc.history.len() == steps + 1);
        let wanted = follow_film(&mut st);
        assert!(wanted.len() == 1 && wanted[0].0 == 0, "{wanted:?}");
        let c = &st.doc.project.media[0].crosses[0];
        for i in [5, 25, 90, 120] {
            let (is, [x, y]) = (c.at(i as f64), place(i as f64));
            assert!((is.x - x - 0.06).hypot(is.y - y + 0.05) < 0.012, "{i}: {is:?}, the object at {x}, {y}");
        }
        assert!(Thing::Frame(clip).attach(&st.doc.project).is_some());
        // Given up, nothing is waited for.
        crosses::ask_for(&mut st, "frame");
        st.crosses.give_up();
        poll(&mut st, &egui::Context::default());
        assert!(st.cutouts.asking.is_none());
    }

    #[test]
    fn a_copy_of_a_clip_goes_with_what_is_clicked_in_the_one_under_it() {
        use crate::crosses::tests::place;
        let (mut st, clip, _) = shot();
        let under = edit::video_event(&st.doc.project, clip).unwrap().clone();
        let mut copy = Id(0);
        st.doc.edit("copy", |p| {
            let (track, event) = (p.new_id(), p.new_id());
            copy = event;
            let like = p.video_tracks.iter().find(|t| t.events.iter().any(|e| e.id == clip)).unwrap().clone();
            p.video_tracks.insert(0, rveg_engine::VideoTrack { id: track, events: vec![VideoEvent { id: event, ..under.clone() }], ..like });
        });
        st.selection = vec![copy];
        st.cutouts.ready = true;
        assert!(crosses::ask_for(&mut st, "clip"));
        point_at(&mut st, What::Followed);
        st.cutouts.asking.as_mut().unwrap().clip = Some(clip);
        let at = place(25.0);
        let guess = Guess { mask: outline(25).values(), choice: 0, out: false };
        take_followed(&mut st, shown_at(25, at), &seen(under.media, vec![guess]), 0, "");
        assert!(!st.crosses.is_waiting() && Thing::Clip(copy).attach(&st.doc.project).is_some() && Thing::Clip(clip).attach(&st.doc.project).is_none());
    }
}
