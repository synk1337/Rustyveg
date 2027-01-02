//! Tracking crosses in the editor: a small cross put on an object of a clip, followed by itself from
//! there, both ways; what is attached to it goes with the object ([`rveg_engine::attaching`]).
//!
//! "Follow an object" waits for a click on it in the preview. The cross then shows in the preview
//! with its way: dragged back onto the object where it drifted, only that stretch is followed again.
//! The pictures are looked at on separate threads ([`rveg_engine::cross::follow`]); what they find
//! enters the project at once, and belongs to the step of the gesture that asked for it.
//!
//! What is clicked is a whole object, which the AI engine finds in each picture ([`crate::cutouts`],
//! [`crate::followed`]), or a detail of the picture, when that is asked for or when there is no engine. It may
//! also be a flat surface, on which a picture is laid in perspective ([`crate::surfaces`]).

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::{decimal, n_, trc};
use rveg_core::outline::Outline;
use rveg_core::window::Object;
use rveg_core::{Attach, Time, tr, trn};
use rveg_engine::attached::Scene;
use rveg_engine::attaching::{self, Host, Thing};
use rveg_engine::cross::{self, Cross, Look};
use rveg_engine::cutout::{self, Cutout, Shown};
use rveg_engine::surface::{self, Corners};
use rveg_engine::vertical::filmed;
use rveg_engine::{Id, MediaSource, Project, Quality, VideoEvent, edit};
use rveg_video::Frame;
use rveg_video::tracking::{Gray, Motion};

use crate::app::{FxTarget, State};
use crate::cutout_work;
use crate::cutouts::{self, Cutouts};
use crate::followed::{self, Followed};
use crate::in_scene::{self, InScene};
use crate::surfaces::{self, ByHand};
use crate::surface_watch;
use crate::window_overlay::{self, Map};
use crate::{icons, theme};

/// What a click on an object is waited for.
#[derive(Clone, Debug, PartialEq)]
pub enum Wish {
    /// To attach these to it.
    Things(Vec<Thing>),
    /// To follow it, for later.
    Cross,
    /// To give the size and the rotation of something that is attached already.
    Second(Thing),
}

/// Asked from a panel or a menu, done at the end of the frame.
#[derive(Clone, Debug)]
pub enum Request {
    /// The object is about to be clicked in the preview.
    Ask(Wish),
    /// So is a flat surface.
    AskSurface(Wish),
    /// This clip is laid on the surface it goes with, in perspective, or goes beside it.
    Lay(Thing, bool),
    /// A surface is changed.
    Surface(Id, Id, surfaces::Change),
    /// These go with a cross that is there already.
    Follow(Vec<Thing>, Id, Id),
    /// These go with an object that is cut out already.
    Object(Vec<Thing>, Object),
    /// This window goes with what it surrounds at the cursor.
    Surrounded(Thing),
    Second(Thing, Option<Id>),
    Center(Thing),
    Leave(Vec<Thing>),
    Keys(Vec<Thing>),
    Rename(Id, Id, String),
    Radius(Id, Id, f32),
    /// Followed again from the cursor.
    Again(Id, Id),
    /// To the next place where it is not seen.
    Lost(Id, Id),
    /// The window drawn on a surface takes its shape.
    Fit(Thing),
    /// To the next correction of a surface made for a moment, or to the previous one.
    Moment(Id, Id, bool),
    Remove(Id, Id),
}

/// A cross of the project, to choose from.
#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub media: Id,
    pub cross: Id,
    pub name: String,
    /// The name of its media.
    of: String,
    /// The whole object it goes with.
    object: Option<Object>,
    /// It is a flat surface, of these proportions.
    pub surface: Option<surfaces::Sides>,
}

impl Known {
    /// Its name, with that of its media.
    pub fn label(&self) -> String {
        format!("{} · {}", self.name, self.of)
    }

    fn icon(&self) -> &'static str {
        icon(self.object.is_some(), self.surface.is_some())
    }
}

/// What tells a cross on a whole object, or on a flat surface, from that on a detail.
fn icon(object: bool, surface: bool) -> &'static str {
    if surface { icons::SURFACE } else if object { icons::SUBJECT } else { icons::TARGET }
}

/// What something can go with: a cross of a media, or an object cut out of it that has none yet.
enum Choice {
    Cross(Id, Id),
    Object(Object),
}

/// Where a detail, or what is followed of a surface, is in a picture.
#[derive(Clone, Copy, Debug)]
enum At {
    Detail(Motion),
    Surface(Corners),
}

impl At {
    /// Where `c` is in picture `i`.
    fn of(c: &Cross, i: i64) -> At {
        c.region_in(i).map_or_else(|| At::Detail(c.at(i as f64)), At::Surface)
    }

    fn detail(self) -> Option<Motion> {
        if let At::Detail(m) = self { Some(m) } else { None }
    }

    fn surface(self) -> Option<Corners> {
        if let At::Surface(c) = self { Some(c) } else { None }
    }
}

/// A detail to follow: from picture `at`, where it is `there`, over the pictures `from` to `to`.
struct Errand {
    media: Id,
    cross: Id,
    at: i64,
    there: At,
    from: i64,
    to: i64,
    /// Only what is further than its path is new.
    extension: bool,
    /// The cross before it was put there, when it was moved.
    before: Option<Cross>,
}

struct Seen {
    ahead: bool,
    /// Which picture from the first one, that way. One that was given already is given anew.
    nth: usize,
    at: Option<At>,
}

struct Job {
    errand: Errand,
    /// The cross before.
    before: Cross,
    stop: Arc<AtomicBool>,
    rx: Receiver<Seen>,
    back: Vec<Option<At>>,
    ahead: Vec<Option<At>>,
    started: Instant,
    /// The AI engine says what is seen of a surface meanwhile: whether the mouse needs it more.
    elsewhere: Option<Arc<AtomicBool>>,
}

impl Job {
    fn total(&self) -> usize {
        (self.errand.to - self.errand.from) as usize
    }

    fn done(&self) -> usize {
        self.back.len().saturating_sub(1) + self.ahead.len().saturating_sub(1)
    }

    /// The cross with what was seen so far; `now`: as it is in the project.
    fn learned(&self, now: &Cross) -> Cross {
        let e = &self.errand;
        let first = [Some(e.there)];
        let or_first = |seen: &[Option<At>]| if seen.is_empty() { first.to_vec() } else { seen.to_vec() };
        let (back, ahead) = (or_first(&self.back), or_first(&self.ahead));
        if let At::Surface(_) = e.there {
            // Its corners may have been moved meanwhile.
            let mut c = now.clone();
            let [back, ahead] = [back, ahead].map(|seen| seen.into_iter().map(|s| s.and_then(At::surface)).collect::<Vec<_>>());
            c.learn_surface(e.at, &back, &ahead);
            return c;
        }
        let mut c = self.before.clone();
        let [back, ahead] = [back, ahead].map(|seen| seen.into_iter().map(|s| s.and_then(At::detail)).collect::<Vec<_>>());
        if e.extension { c.extend(e.at, &back, &ahead) } else { c.learn(e.at, &back, &ahead) }
        c
    }
}

/// The crosses' part of the shared state.
#[derive(Default)]
pub struct Crosses {
    waiting: Option<Wish>,
    pub requests: Vec<Request>,
    job: Option<Job>,
    queue: VecDeque<Errand>,
    /// The cross held by the mouse, and where it is in the picture of its media.
    held: Option<(Id, Id, [f32; 2])>,
    /// The cross whose settings are shown.
    chosen: Option<(Id, Id)>,
    known: Vec<Known>,
    /// The objects that are cut out, without a cross: what they are called, and their media.
    cut: Vec<(Object, String, String)>,
    /// The ways of the whole objects that are followed.
    pub objects: Followed,
    /// What is clicked is a detail, rather than a whole object.
    pub detail: bool,
    /// It is a flat surface that is waited for, and what was put of its corners.
    surface: Option<ByHand>,
    /// Its corners are put by hand, rather than found.
    pub by_hand: bool,
    /// The corner of a surface that is held by the mouse.
    pub(crate) corner: Option<surfaces::Held>,
    /// A corner that is dragged is put right at the cursor only, rather than in all the pictures.
    pub(crate) for_a_moment: bool,
    /// The corrections made for a moment only, of each surface that has some.
    moments: Vec<(Id, surfaces::Moments)>,
    /// What was followed further by itself already: cross, first and last pictures needed.
    tried: HashSet<(Id, i64, i64)>,
    /// The state of the project then.
    looked: u64,
    /// The Tracking section of the properties comes into view.
    reveal: bool,
    /// The cross that was put on something that does not stand out.
    plain: Option<Id>,
    /// Followed no further by themselves: the user stopped it.
    stopped: HashSet<Id>,
}

impl Crosses {
    /// A click on an object is waited for: the preview has the mouse for it.
    pub fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    pub fn busy(&self) -> bool {
        self.job.is_some() || !self.queue.is_empty() || self.objects.busy()
    }

    /// Something that is not a whole object is being followed, or about to be.
    pub(crate) fn follows(&self) -> bool {
        self.job.is_some() || !self.queue.is_empty()
    }

    /// The same for the cross `cross`.
    pub(crate) fn is_following(&self, cross: Id) -> bool {
        self.job.as_ref().is_some_and(|j| j.errand.cross == cross) || self.queue.iter().any(|q| q.cross == cross)
    }

    /// The AI engine is at work for a surface that is being followed.
    pub(crate) fn watches(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.elsewhere.is_some())
    }

    /// The Tracking section of the properties comes into view.
    pub(crate) fn show_section(&mut self) {
        self.reveal = true;
    }

    /// The click is waited for no more.
    pub fn give_up(&mut self) {
        (self.waiting, self.surface) = (None, None);
    }

    /// It is a flat surface that is waited for.
    pub(crate) fn is_flat(&self) -> bool {
        self.waiting.is_some() && self.surface.is_some()
    }

    /// The clips about to be laid on a surface: not seen meanwhile, they would be over it.
    pub fn set_aside(&self) -> Vec<Id> {
        match &self.waiting {
            Some(Wish::Things(all)) if self.is_flat() => all.iter().filter_map(|x| if let Thing::Clip(id) = x { Some(*id) } else { None }).collect(),
            _ => Vec::new(),
        }
    }

    /// What is put by hand of its corners.
    pub(crate) fn hand(&mut self) -> Option<&mut ByHand> {
        self.surface.as_mut()
    }

    /// What is waited for is a flat surface, or is none.
    fn wait_for_surface(&mut self, on: bool) {
        self.surface = on.then(ByHand::default);
    }

    /// There is no engine to find what is clicked.
    pub(crate) fn without_engine(&mut self) {
        (self.detail, self.by_hand) = (true, true);
    }

    pub(crate) fn chosen(&self) -> Option<(Id, Id)> {
        self.chosen
    }

    pub(crate) fn choose(&mut self, media: Id, cross: Id) {
        self.chosen = if self.chosen == Some((media, cross)) { None } else { Some((media, cross)) };
    }

    /// The cross `cross` with what was seen of it so far, and whether it is being followed.
    pub(crate) fn as_followed(&self, c: &Cross) -> (Cross, bool) {
        self.job.as_ref().filter(|j| j.errand.cross == c.id).map_or_else(|| (c.clone(), false), |j| (j.learned(c), true))
    }

    pub(crate) fn moments_of(&self, cross: Id) -> Option<surfaces::Moments> {
        self.moments.iter().find(|m| m.0 == cross).map(|m| m.1)
    }

    /// The flat surfaces there are.
    pub(crate) fn surfaces(&self) -> impl Iterator<Item = &Known> {
        self.known.iter().filter(|k| k.surface.is_some())
    }

    /// Whether there is something to go with already (on this media).
    fn knows(&self, of: Option<Id>) -> bool {
        self.known.iter().map(|k| k.media).chain(self.cut.iter().map(|c| c.0.media)).any(|m| of.is_none_or(|of| of == m))
    }

    pub fn ask(&mut self, r: Request) {
        self.requests.push(r);
    }
}

/// What has the effects of `target`.
pub fn host(target: FxTarget) -> Option<Host> {
    match target {
        FxTarget::Event(id) => Some(Host::Clip(id)),
        FxTarget::VideoTrack(id) => Some(Host::Track(id)),
        FxTarget::VideoOutput => Some(Host::Output),
        _ => None,
    }
}

/// The name of cross `i` of a media: its own, that of its object, or its number.
fn name(m: &rveg_engine::MediaItem, i: usize) -> String {
    let c = &m.crosses[i];
    let object = || c.cutout.and_then(|o| m.cutouts.iter().find(|c| c.id == o)).map(|o| cutouts::name(m, o));
    if c.name.trim().is_empty() { object().unwrap_or_else(|| if c.surface.is_some() { tr!("Surface {number}", number = i + 1) } else { tr!("Cross {number}", number = i + 1) }) } else { c.name.clone() }
}

fn known(p: &Project) -> Vec<Known> {
    let of = |m: &rveg_engine::MediaItem| m.crosses.iter().enumerate().filter(|(_, c)| c.place.is_none()).map(|(i, c)| Known { media: m.id, cross: c.id, name: name(m, i), of: m.name.clone(), object: c.cutout.map(|cutout| Object { media: m.id, cutout }), surface: c.surface.as_ref().map(surfaces::Sides::of) }).collect::<Vec<_>>();
    p.media.iter().flat_map(of).collect()
}

/// The objects that are cut out, without a cross.
fn cut(p: &Project) -> Vec<(Object, String, String)> {
    let free = |m: &rveg_engine::MediaItem, c: &Cutout| c.surface.is_none() && m.crosses.iter().all(|x| x.cutout != Some(c.id));
    let of = |m: &rveg_engine::MediaItem| m.cutouts.iter().filter(|c| free(m, c)).map(|c| (Object { media: m.id, cutout: c.id }, cutouts::name(m, c), m.name.clone())).collect::<Vec<_>>();
    p.media.iter().flat_map(of).collect()
}

/// What is clicked is a whole object, or a flat surface, which the AI engine finds: not the detail that says how
/// another turns.
pub(crate) fn wants_object(st: &State) -> bool {
    let c = &st.crosses;
    let alone = if c.is_flat() { c.by_hand } else { c.detail };
    st.cutouts.ready && !alone && c.waiting.as_ref().is_some_and(|w| !matches!(w, Wish::Second(_))) && st.pick.is_none() && st.masks.drawing.is_none()
}

/// There are objects to follow in this media: it is neither a title, a plain color, nor an
/// adjustment.
pub(crate) fn has_objects(p: &Project, media: Id) -> bool {
    let plain = |m: &rveg_engine::MediaItem| matches!(&m.source, MediaSource::VideoGenerator { generator, .. } if ["rveg.gen.text", "rveg.gen.solid"].contains(&generator.plugin.as_str()));
    !p.is_adjustment(media) && p.media_item(media).is_some_and(|m| !plain(m))
}

pub(crate) fn cross_of(p: &Project, media: Id, cross: Id) -> Option<&Cross> {
    p.media_item(media)?.crosses.iter().find(|c| c.id == cross)
}

// ---------------------------------------------------------------------------------------------
// Requests and work

/// The keys while an object is waited for, taken before the shortcuts.
pub fn keys(st: &mut State, ctx: &egui::Context) {
    if st.crosses.is_waiting() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        st.crosses.give_up();
        st.status = tr!("Nothing is followed").to_owned();
    }
}

/// Does what was asked and takes in what was seen. Called at the end of each frame of the
/// interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    for r in std::mem::take(&mut st.crosses.requests) {
        act(st, r);
    }
    if st.crosses.job.is_some() && !st.crosses.is_waiting() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        st.crosses.queue.clear();
        if let Some(j) = &st.crosses.job {
            st.crosses.stopped.insert(j.errand.cross);
            j.stop.store(true, Ordering::Relaxed);
        }
    }
    receive(st, ctx);
    if st.crosses.job.is_none() {
        if st.crosses.queue.is_empty() && !st.doc.is_live() {
            follow_missing(st);
        }
        while st.crosses.job.is_none()
            && let Some(e) = st.crosses.queue.pop_front()
        {
            start(st, e, ctx);
        }
    }
    followed::poll(st, ctx);
    let (known, cut) = (known(&st.doc.project), cut(&st.doc.project));
    if known != st.crosses.known {
        st.crosses.known = known;
    }
    if cut != st.crosses.cut {
        st.crosses.cut = cut;
    }
    st.crosses.moments = moments(st);
}

/// The corrections of the surfaces made for a moment only, where the cursor is.
fn moments(st: &State) -> Vec<(Id, surfaces::Moments)> {
    let of = |m: &rveg_engine::MediaItem| {
        let some: Vec<_> = m.crosses.iter().filter_map(|c| Some((c.id, c.surface.as_ref().filter(|s| !s.moments.is_empty())?))).collect();
        if some.is_empty() {
            return Vec::new();
        }
        // Not seen at the cursor: none of them is there.
        let now = showing(st, m.id).map_or(i64::MIN / 2, |e| picture(st, e));
        let fps = st.rt.video(m.id).frame_rate().fps();
        some.into_iter().filter_map(|(id, s)| Some((id, surfaces::Moments::at(s, now, fps)?))).collect()
    };
    st.doc.project.media.iter().flat_map(of).collect()
}

/// The step in progress is about to be undone: what is being followed is given up with it.
pub fn cancel(st: &mut State) {
    st.crosses.objects.cancel();
    st.crosses.queue.clear();
    (st.crosses.held, st.crosses.corner) = (None, None);
    if let Some(j) = st.crosses.job.take() {
        j.stop.store(true, Ordering::Relaxed);
    }
}

fn act(st: &mut State, r: Request) {
    let (rt, t) = (st.rt.clone(), st.cursor);
    match r {
        Request::Ask(ref wish) | Request::AskSurface(ref wish) => {
            let flat = matches!(r, Request::AskSurface(_));
            let first = match wish {
                Wish::Things(all) => all.first(),
                Wish::Second(thing) => Some(thing),
                Wish::Cross => None,
            };
            // The object is clicked while the thing is there.
            if let Some((from, to)) = first.map(|x| x.extent(&st.doc.project))
                && (t < from || t >= to)
            {
                st.set_cursor(from);
            }
            (st.pick, st.masks.drawing) = (None, None);
            st.source.shown = false;
            st.crosses.waiting = Some(wish.clone());
            st.crosses.wait_for_surface(flat);
            st.status = said(st).to_owned();
        }
        Request::Lay(thing, true) => {
            let mut done = false;
            let Some((media, cross)) = thing.attach(&st.doc.project).map(|a| (a.media, a.cross)) else { return };
            st.doc.edit(n_("Lay on a surface"), |p| done = thing.lay_on(p, &rt, media, cross, t));
            let done = usize::from(done);
            st.status = if matches!(thing, Thing::Clip(_)) { surfaces::laid_said(done) } else { surfaces::drawn_said(done) };
        }
        Request::Fit(thing) => {
            st.doc.edit(n_("Shape of the surface"), |p| {
                thing.take_surface(p);
            });
        }
        Request::Lay(thing, false) => {
            let Some((media, cross)) = thing.attach(&st.doc.project).map(|a| (a.media, a.cross)) else { return };
            st.doc.edit(n_("Follow an object"), |p| {
                thing.follow(p, &rt, media, cross, t, false);
            });
        }
        // The slider is still held: it all makes one step.
        Request::Surface(media, cross, wanted @ (surfaces::Change::Round(_) | surfaces::Change::Reach(..))) => {
            change(&mut st.doc.project, media, cross, |c| wanted.on(c));
            st.live(wanted.step());
        }
        Request::Surface(media, cross, wanted) => {
            st.doc.edit(wanted.step(), |p| change(p, media, cross, |c| wanted.on(c)));
        }
        Request::Object(things, object) => {
            let aspect = crate::cutout_work::aspect(st.rt.video(object.media).as_ref());
            let Some(c) = cutouts::cutout_of(&st.doc.project, object).cloned() else { return };
            let mut done = 0;
            st.doc.edit(n_("Follow an object"), |p| {
                let (before, id) = (p.clone(), p.new_id());
                if let Some(m) = p.media.iter_mut().find(|m| m.id == object.media) {
                    m.crosses.push(Cross::on_object(id, &c, aspect));
                }
                done = things.iter().filter(|x| goes(p, &rt, x, (object.media, id), t, comes_on(p, x))).count();
                if done == 0 {
                    *p = before;
                }
            });
            // By its outlines only for now.
            st.crosses.objects.changed(object);
            st.status = followed_said(done);
        }
        Request::Follow(things, media, cross) => {
            let mut done = 0;
            // A clip is laid on a surface, a window is drawn on it.
            if is_flat(&st.doc.project, media, cross) && things.iter().any(surfaces::can_lie) {
                st.doc.edit(n_("Lay on a surface"), |p| done = things.iter().filter(|x| x.lay_on(p, &rt, media, cross, t)).count());
                st.status = if things.iter().any(|x| matches!(x, Thing::Clip(_))) { surfaces::laid_said(done) } else { surfaces::drawn_said(done) };
                return;
            }
            st.doc.edit(n_("Follow an object"), |p| done = things.iter().filter(|x| goes(p, &rt, x, (media, cross), t, comes_on(p, x))).count());
            st.status = followed_said(done);
        }
        Request::Surrounded(thing) => surrounded(st, thing),
        Request::Second(thing, second) => drop(st.doc.edit(n_("Second cross"), |p| thing.with_second(p, &rt, second, t))),
        Request::Center(thing) => drop(st.doc.edit(n_("Center on the object"), |p| thing.center(p, &rt, t))),
        Request::Leave(things) => {
            st.doc.edit(n_("Detach from the object"), |p| things.iter().for_each(|x| x.leave(p, &rt, t)));
            st.status = tr!("Detached: it stays where it is now").to_owned();
        }
        Request::Keys(things) => {
            st.doc.edit(n_("Turn tracking into keyframes"), |p| things.iter().for_each(|x| x.to_keys(p, &rt)));
            st.status = tr!("The tracked motion is now ordinary keyframes").to_owned();
        }
        Request::Rename(media, cross, name) => drop(st.doc.edit(n_("Rename cross"), |p| change(p, media, cross, |c| c.name.clone_from(&name)))),
        Request::Radius(media, cross, radius) => {
            st.doc.edit(n_("Size of the cross"), |p| change(p, media, cross, |c| {
                // As much as was asked for, around the cross itself.
                (c.look, c.sized) = (Look { radius: radius.clamp(cross::MIN_RADIUS, cross::MAX_RADIUS), whole: c.look.whole, ..Look::default() }, true);
            }));
            again(st, media, cross);
        }
        Request::Again(media, cross) => again(st, media, cross),
        Request::Lost(media, cross) => match next_lost(st, media, cross) {
            Some(at) => st.set_cursor(at),
            None => st.status = tr!("It is seen all along").to_owned(),
        },
        Request::Moment(media, cross, next) => {
            if let Some(at) = next_moment(st, media, cross, next) {
                st.set_cursor(at);
            }
        }
        Request::Remove(media, cross) => {
            if st.crosses.job.as_ref().is_some_and(|j| j.errand.cross == cross) {
                cancel(st);
            }
            let flat = is_flat(&st.doc.project, media, cross);
            st.doc.edit(if flat { n_("Delete surface") } else { n_("Delete cross") }, |p| attaching::remove(p, &rt, media, cross, t));
            st.crosses.chosen = None;
        }
    }
}

/// What to say once `done` things were asked to go with an object.
fn followed_said(done: usize) -> String {
    if done == 0 { tr!("No clip shows this object: there is nothing to follow") } else { tr!("Attached: it goes with the object") }.to_owned()
}

pub(crate) fn change(p: &mut Project, media: Id, cross: Id, f: impl FnOnce(&mut Cross)) {
    if let Some(c) = p.media.iter_mut().find(|m| m.id == media).and_then(|m| m.crosses.iter_mut().find(|c| c.id == cross)) {
        f(c);
    }
}

/// Whether `x` comes on the object it is about to go with, rather than stay beside it: the center of
/// an effect, a frame that followed nothing.
fn comes_on(p: &Project, x: &Thing) -> bool {
    matches!(x, Thing::Point { .. }) || (matches!(x, Thing::Frame(_)) && x.window(p).is_none())
}

/// `x` goes with a cross from `t`. Whether it does.
fn goes(p: &mut Project, rt: &rveg_engine::Runtime, x: &Thing, (media, cross): (Id, Id), t: Time, on: bool) -> bool {
    let done = x.follow(p, rt, media, cross, t, on);
    // A window covers the object, whatever its size.
    if let (Thing::Mask { .. } | Thing::Window { .. }, Some(a)) = (x, x.attach_mut(p)) {
        a.size = true;
    }
    done
}

/// The clip that shows `media` at the cursor: the selected one, otherwise the one on top.
pub(crate) fn showing(st: &State, media: Id) -> Option<&VideoEvent> {
    let p = &st.doc.project;
    let there = |e: &&VideoEvent| e.media == media && e.start <= st.cursor && st.cursor < e.end();
    let all = || p.video_tracks.iter().flat_map(|t| t.events.iter().rev()).filter(there);
    all().find(|e| st.selection.contains(&e.id)).or_else(|| all().next())
}

/// Followed again from the cursor, where it is now.
fn again(st: &mut State, media: Id, cross: Id) {
    let Some(e) = showing(st, media).cloned() else {
        st.status = tr!("Put the cursor where the clip shows the object").to_owned();
        return;
    };
    let i = picture(st, &e);
    if is_flat(&st.doc.project, media, cross) {
        return surface_again(st, &e, cross, i);
    }
    let Some(at) = cross_of(&st.doc.project, media, cross).map(|c| c.at(i as f64)) else { return };
    correct(st, &e, cross, i, [at.x, at.y], n_("Follow again"));
}

/// A surface is followed again both ways from where its corners are in picture `i` of the media of clip `e`.
fn surface_again(st: &mut State, e: &VideoEvent, cross: Id, i: i64) {
    let media = e.media;
    finish(st);
    let (a, b) = needed(st, e, &attaching::held(&st.doc.project, media, cross)).unwrap_or((i, i));
    let seen = cross::read(st.rt.shown(e).as_ref(), i);
    cutouts::forget_seen(st, cross);
    st.doc.edit(n_("Follow again"), |p| {
        change(p, media, cross, |c| {
            c.anchor_surface();
            if let Some(there) = c.region_in(i.clamp(c.first, c.last())) {
                c.look_at_surface(&seen, &there, false);
            }
        });
        // What passes in front of it is looked for again once it is.
        p.media.iter_mut().filter(|m| m.id == media).for_each(|m| m.cutouts.retain(|c| !c.was_seen_by_itself(cross)));
    });
    let Some(c) = cross_of(&st.doc.project, media, cross) else { return };
    let (from, to) = (a.min(c.first).min(i), b.max(c.last()).max(i));
    let Some(there) = c.region_in(i.clamp(c.first, c.last())) else { return };
    st.crosses.stopped.remove(&cross);
    st.crosses.queue.retain(|q| q.cross != cross);
    if (from, to) != (i, i) {
        st.crosses.queue.push_front(Errand { media, cross, at: i, there: At::Surface(there), from, to, extension: false, before: None });
    }
}

/// The cross is put by hand at `at` in picture `i` of the media of clip `e`: followed again from
/// there, up to the places where it was put before.
fn correct(st: &mut State, e: &VideoEvent, cross: Id, i: i64, at: [f32; 2], step: &'static str) {
    let media = e.media;
    finish(st);
    let Some(before) = cross_of(&st.doc.project, media, cross).cloned() else { return };
    let there = Motion { x: at[0], y: at[1], ..before.at(i as f64) };
    let (a, b) = needed(st, e, &attaching::held(&st.doc.project, media, cross)).unwrap_or((i, i));
    let (from, to) = before.stretch(i, a.min(before.first), b.max(before.last()));
    let look = if before.sized { before.look } else { Look { whole: before.look.whole, ..Look::around(&cross::gray(st.rt.video(media).as_ref(), i), &there) } };
    st.doc.edit(step, |p| {
        change(p, media, cross, |c| {
            c.look = look;
            c.learn(i, &[Some(there)], &[Some(there)]);
        });
    });
    st.crosses.stopped.remove(&cross);
    st.crosses.queue.retain(|q| q.cross != cross);
    if (from, to) != (i, i) {
        st.crosses.queue.push_front(Errand { media, cross, at: i, there: At::Detail(there), from, to, extension: false, before: Some(before) });
    }
}

/// The picture of its media that clip `e` shows at the cursor.
pub(crate) fn picture(st: &State, e: &VideoEvent) -> i64 {
    picture_at(st, e, st.cursor)
}

/// The picture of its media that clip `e` shows at `t`.
pub(crate) fn picture_at(st: &State, e: &VideoEvent, t: Time) -> i64 {
    let scene = Scene::new(&st.doc.project, &st.rt);
    (scene.picture(st.rt.shown(e).as_ref(), e, t - e.start) + 1e-6).floor() as i64
}

/// The pictures of its media clip `e` shows from `from` to `to`.
pub(crate) fn pictures(st: &State, e: &VideoEvent, from: Time, to: Time) -> Option<(i64, i64)> {
    let (from, to) = (from.max(e.start), to.min(e.end()));
    let (src, rate) = (st.rt.shown(e), st.doc.project.settings.frame_rate);
    if from >= to {
        return None;
    }
    let scene = Scene::new(&st.doc.project, &st.rt);
    let at = |t: Time| scene.picture(src.as_ref(), e, t - e.start).floor() as i64;
    let ends = [at(from), at((to - Time(1)).max(from))];
    let (mut a, mut b) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
    if e.velocity.is_some() || e.loop_media {
        for f in rate.frame_at(from)..=rate.frame_at(to) {
            let i = at(rate.time_of_frame(f).clamp(from, to - Time(1)));
            (a, b) = (a.min(i), b.max(i));
        }
    }
    Some((a, b))
}

/// Seconds between two pieces of a recording that are followed in one go.
pub(crate) const GAP: f64 = 3.0;
/// The longest a cross that holds nothing yet is followed (seconds), around the cursor.
const ALONE: f64 = 60.0;

/// The pictures of the media of clip `e` where `things` need to know where an object is, a second
/// more on each side.
pub(crate) fn needed(st: &State, e: &VideoEvent, things: &[Thing]) -> Option<(i64, i64)> {
    let p = &st.doc.project;
    let src = st.rt.shown(e);
    if src.is_still() {
        return Some((0, 0));
    }
    let together = things.iter().map(|x| x.extent(p)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
    let (from, to) = together.unwrap_or_else(|| {
        let around = Time::from_seconds(ALONE / 2.0);
        if e.length > around + around { (st.cursor - around, st.cursor + around) } else { (e.start, e.end()) }
    });
    // From this clip, the pieces of the recording that are close to it.
    let here = (st.cursor, st.cursor + Time(1));
    let (mut a, mut b) = pictures(st, e, from, to).or_else(|| pictures(st, e, here.0, here.1))?;
    let mut others: Vec<(i64, i64)> = if things.is_empty() { Vec::new() } else { p.video_tracks.iter().flat_map(|t| &t.events).filter(|o| o.media == e.media).filter_map(|o| pictures(st, o, from, to)).collect() };
    let fps = src.frame_rate().fps();
    let gap = (GAP * fps) as i64;
    while let Some(k) = others.iter().position(|(c, d)| *c <= b + gap && *d + gap >= a) {
        let (c, d) = others.swap_remove(k);
        (a, b) = (a.min(c), b.max(d));
    }
    Some(within(st, e.media, a - fps.ceil() as i64, b + fps.ceil() as i64))
}

/// Pictures that are in the file.
pub(crate) fn within(st: &State, media: Id, a: i64, b: i64) -> (i64, i64) {
    let src = st.rt.video(media);
    let last = src.duration().map_or(i64::MAX / 4, |d| src.frame_rate().frame_at(d).max(1) - 1);
    (a.clamp(0, last), b.clamp(0, last))
}

/// A clip was made longer, or something was attached to a cross that was not followed that far: it
/// is followed on.
fn follow_missing(st: &mut State) {
    let now = st.doc.revision();
    if st.crosses.looked == now {
        return;
    }
    st.crosses.looked = now;
    let p = &st.doc.project;
    let mut errands = Vec::new();
    for thing in attaching::all(p) {
        let Some(a) = thing.attach(p) else { continue };
        let (from, to) = thing.extent(p);
        let fps = st.rt.video(a.media).frame_rate().fps();
        for e in p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == a.media && thing != Thing::Clip(e.id)) {
            let Some((first, last)) = pictures(st, e, from, to) else { continue };
            // A whole object is followed by its outlines, a place by the camera.
            for c in [Some(a.cross), a.second].into_iter().flatten().filter_map(|c| cross_of(p, a.media, c)).filter(|c| c.cutout.is_none() && c.place.is_none()) {
                let far = first > c.last() + (GAP * fps) as i64 || last < c.first - (GAP * fps) as i64;
                if c.covers(first, last) || far || st.rt.awaits_picture(a.media) || st.crosses.stopped.contains(&c.id) || st.crosses.tried.contains(&(c.id, first, last)) {
                    continue;
                }
                st.crosses.tried.insert((c.id, first, last));
                let (from, to) = within(st, a.media, first - fps as i64, last + fps as i64);
                for (ahead, more) in [(true, last > c.last()), (false, first < c.first)] {
                    if let Some(at) = c.end(ahead).filter(|_| more) {
                        let (from, to) = if ahead { (at, to) } else { (from, at) };
                        errands.push(Errand { media: a.media, cross: c.id, at, there: At::of(c, at), from, to, extension: true, before: None });
                    }
                }
            }
        }
    }
    st.crosses.queue.extend(errands);
}

fn start(st: &mut State, mut errand: Errand, ctx: &egui::Context) {
    let Some(now) = cross_of(&st.doc.project, errand.media, errand.cross).cloned() else { return };
    let look = now.look;
    let before = errand.before.take().unwrap_or(now);
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let src = st.rt.video(errand.media);
    let (at, there) = (errand.at, errand.there);
    // What passes in front of a surface is not the surface.
    let elsewhere = (matches!(there, At::Surface(_)) && cutout_work::is_ready(&st.ai.engine)).then(|| Arc::new(AtomicBool::new(false)));
    let mut sights = [None, None];
    if let Some(elsewhere) = &elsewhere {
        cutouts::make_way(st);
        sights = surface_watch::watch(st.ai.engine.clone(), cutout_work::aspect(src.as_ref()), stop.clone(), elsewhere.clone()).map(Some);
    }
    for ((ahead, to), sight) in [(true, errand.to), (false, errand.from)].into_iter().zip(sights) {
        if to == at {
            continue;
        }
        let (tx, src, stop, ctx) = (tx.clone(), src.clone(), stop.clone(), ctx.clone());
        std::thread::spawn(move || {
            let tell = |i: i64, place: Option<At>| {
                let sent = tx.send(Seen { ahead, nth: i.abs_diff(at) as usize, at: place }).is_ok();
                ctx.request_repaint();
                sent && !stop.load(Ordering::Relaxed)
            };
            match there {
                At::Detail(there) => drop(cross::follow(src.as_ref(), look, there, at, to, |i, at| tell(i, at.map(At::Detail)))),
                At::Surface(corners) => drop(surface::follow(src.as_ref(), &corners, (at, to), sight, |i, at| tell(i, at.map(At::Surface)))),
            }
            drop(tx);
            ctx.request_repaint();
        });
    }
    st.status = if matches!(there, At::Surface(_)) { tr!("Following the surface… (Esc stops)") } else { tr!("Following the object… (Esc stops)") }.to_owned();
    st.crosses.job = Some(Job { errand, before, stop, rx, back: Vec::new(), ahead: Vec::new(), started: Instant::now(), elsewhere });
}

fn receive(st: &mut State, ctx: &egui::Context) {
    let Some(mut job) = st.crosses.job.take() else { return };
    if cross_of(&st.doc.project, job.errand.media, job.errand.cross).is_none() {
        job.stop.store(true, Ordering::Relaxed);
        return;
    }
    if let Some(elsewhere) = &job.elsewhere {
        elsewhere.store(st.cutouts.points(), Ordering::Relaxed);
    }
    loop {
        match job.rx.try_recv() {
            Ok(s) => {
                let all = if s.ahead { &mut job.ahead } else { &mut job.back };
                all.truncate(s.nth);
                all.push(s.at);
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => return conclude(st, &job),
        }
    }
    st.crosses.job = Some(job);
    ctx.request_repaint();
}

/// What was seen so far is kept, and the rest is given up.
fn finish(st: &mut State) {
    if let Some(job) = st.crosses.job.take() {
        job.stop.store(true, Ordering::Relaxed);
        conclude(st, &job);
    }
}

fn conclude(st: &mut State, job: &Job) {
    let (media, cross) = (job.errand.media, job.errand.cross);
    let Some(learned) = cross_of(&st.doc.project, media, cross).map(|c| job.learned(c)) else { return };
    st.doc.note(|p| {
        change(p, media, cross, |c| {
            let Cross { first, path, hidden, fixes, surface, .. } = learned.clone();
            (c.first, c.path, c.hidden, c.fixes, c.surface) = (first, path, hidden, fixes, surface);
        });
    });
    let secs = decimal(job.started.elapsed().as_secs_f64(), 1);
    let (a, b) = (job.errand.at - job.back.len().saturating_sub(1) as i64, job.errand.at + job.ahead.len().saturating_sub(1) as i64);
    let lost = learned.hidden.iter().filter(|(c, d)| *d >= a && *c <= b).count();
    st.status = if learned.surface.is_some() {
        surfaces::followed_said(job.done(), lost, &secs)
    } else if st.crosses.plain.take_if(|c| *c == cross).is_some() && lost > 0 {
        tr!("This spot is too plain to be followed for sure. Drag the cross onto a detail that stands out: an edge, an eye, a logo.").to_owned()
    } else if lost == 0 {
        trn!("Object followed over {n} frame ({secs} s).", "Object followed over {n} frames ({secs} s).", job.done(), secs = secs)
    } else {
        trn!("Object followed over {frames} frames ({secs} s), out of sight {n} time. If the cross is off, drag it back onto the object.", "Object followed over {frames} frames ({secs} s), out of sight {n} times. Where the cross is off, drag it back onto the object.", lost, frames = job.done(), secs = secs)
    };
}

/// Where the surface `cross` was next put right for a moment, or last, at the timeline.
fn next_moment(st: &State, media: Id, cross: Id, next: bool) -> Option<Time> {
    let (p, rate) = (&st.doc.project, st.doc.project.settings.frame_rate);
    let pictures: Vec<i64> = cross_of(p, media, cross)?.surface.as_ref()?.moments.iter().map(|m| m.picture).collect();
    let (src, scene) = (st.rt.video(media), Scene::new(p, &st.rt));
    let mut all: Vec<Time> = Vec::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media) {
        let mut was = None;
        for f in rate.frame_at(e.start)..rate.frame_at(e.end()) {
            let t = rate.time_of_frame(f).max(e.start);
            let now = (scene.picture(src.as_ref(), e, t - e.start) + 1e-6).floor() as i64;
            // Fast, a clip may go over the picture itself.
            let there = pictures.iter().any(|i| *i == now || was.is_some_and(|w: i64| w.min(now) < *i && *i < w.max(now)));
            if there && was != Some(now) {
                all.push(t);
            }
            was = Some(now);
        }
    }
    all.sort_unstable();
    let other = if next { all.iter().find(|t| **t > st.cursor).or(all.first()) } else { all.iter().rev().find(|t| **t < st.cursor).or(all.last()) };
    other.copied()
}

/// The next time, after the cursor, when the object goes out of sight while a clip shows it (from
/// the start again after the last one).
fn next_lost(st: &State, media: Id, cross: Id) -> Option<Time> {
    let (p, rate) = (&st.doc.project, st.doc.project.settings.frame_rate);
    let c = cross_of(p, media, cross)?;
    let (src, scene) = (st.rt.video(media), Scene::new(p, &st.rt));
    let mut all: Vec<Time> = Vec::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media) {
        let mut seen = true;
        for f in rate.frame_at(e.start)..rate.frame_at(e.end()) {
            let t = rate.time_of_frame(f).max(e.start);
            let now = c.is_seen(scene.picture(src.as_ref(), e, t - e.start).floor() as i64);
            if seen && !now {
                all.push(t);
            }
            seen = now;
        }
    }
    all.sort_unstable();
    all.iter().find(|t| **t > st.cursor).or(all.first()).copied()
}

// ---------------------------------------------------------------------------------------------
// Over the preview

fn asked() -> &'static str {
    tr!("Click the object to follow: a face, a logo, a detail that stands out · Esc: cancel")
}

pub(crate) fn asked_object() -> &'static str {
    tr!("Click the person or the object to follow · Drag a frame around it · Right-click: a part of it only · Esc: cancel")
}

/// What to do in the preview, for what is waited for.
pub(crate) fn said(st: &State) -> &'static str {
    match (st.crosses.is_flat(), wants_object(st)) {
        (true, found) => surfaces::asked(found),
        (_, true) => asked_object(),
        _ => asked(),
    }
}

/// What is waited for: all of an object, a detail, or a flat surface. In the corner of `seen`.
pub(crate) fn modes(ui: &mut egui::Ui, st: &mut State, seen: Rect) {
    let Some(wish) = st.crosses.waiting.as_ref().filter(|w| !matches!(w, Wish::Second(_))) else { return };
    // A clip is laid on a surface, which can also be followed for later.
    let (engine, flat) = (st.cutouts.ready, match wish {
        Wish::Things(all) => all.iter().any(|x| matches!(x, Thing::Clip(_))),
        _ => true,
    });
    if !engine && !flat {
        return;
    }
    let plate = ui.painter().add(egui::Shape::Noop);
    let room = Rect::from_min_max(seen.min + vec2(10.0, 10.0), seen.max);
    let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(egui::Layout::top_down(egui::Align::Min)));
    bar.spacing_mut().item_spacing = vec2(2.0, 3.0);
    let (is_flat, is_detail) = (st.crosses.is_flat(), st.crosses.detail || !engine);
    let mut changed = false;
    bar.horizontal(|ui| {
        if engine && theme::switch(ui, icons::SUBJECT, tr!("Whole object"), !is_flat && !is_detail).on_hover_text(tr!("A face, a person, a car, a weapon… It is recognized in each picture: it is found again after something hid it, or after it left the picture")).clicked() {
            (st.crosses.detail, changed) = (false, true);
            st.crosses.wait_for_surface(false);
        }
        if theme::switch(ui, icons::TARGET, tr!("Precise detail"), !is_flat && is_detail).on_hover_text(tr!("An eye, a logo, a corner: quicker, and to less than a pixel, as long as it is in sight")).clicked() {
            (st.crosses.detail, changed) = (true, true);
            st.crosses.wait_for_surface(false);
        }
        if flat && theme::switch(ui, icons::SURFACE, tr!("Flat surface"), is_flat).on_hover_text(tr!("A screen, a sign, a door, the side of a car: what is laid on it goes with it in perspective")).clicked() {
            changed = true;
            st.crosses.wait_for_surface(true);
        }
    });
    if engine && is_flat {
        bar.horizontal(|ui| {
            for (by_hand, icon, text, tip) in [
                (false, icons::WAND, tr!("Found by itself"), tr!("The surface under the mouse is found, with its corners")),
                (true, icons::PEN, tr!("Four corners"), tr!("Its corners are put by hand: for a part of a wall, or a surface that is not found")),
            ] {
                if theme::switch(ui, icon, text, st.crosses.by_hand == by_hand).on_hover_text(tip).clicked() {
                    (st.crosses.by_hand, changed) = (by_hand, true);
                    st.crosses.wait_for_surface(true);
                }
            }
        });
    }
    if changed {
        st.status = said(st).to_owned();
    }
    ui.painter().set(plate, egui::Shape::rect_filled(bar.min_rect().expand(3.0), theme::ROUND, Color32::from_black_alpha(190)));
}

/// From the picture of clip `e` (its heights, from its center) to the preview `img`.
pub(crate) fn picture_map(st: &State, e: &VideoEvent, img: Rect) -> Map {
    let scene = Scene::new(&st.doc.project, &st.rt);
    Map::through(|p| {
        let q = scene.in_frame(e, st.cursor, p);
        img.center() + vec2(q[0], q[1]) * img.height()
    })
}

/// The clip whose picture is under `q`, and where in it: the one on top. Those of `not` only
/// when there is no other.
pub(crate) fn clip_under(st: &State, q: Pos2, img: Rect, not: &[Id]) -> Option<(VideoEvent, [f32; 2])> {
    let p = &st.doc.project;
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let tracks = p.video_tracks.iter().filter(|t| t.plays(solo) && !rveg_engine::is_matte(p, t.id));
    let there = |e: &&VideoEvent| e.start <= st.cursor && st.cursor < e.end() && has_objects(p, e.media) && !st.rt.awaits_picture(e.media);
    let inside = |e: &VideoEvent| inside(st, e, picture_map(st, e, img).window(q));
    let mut all: Vec<(&VideoEvent, [f32; 2])> = tracks.flat_map(|t| t.events.iter().rev().filter(there)).filter_map(|e| Some((e, inside(e)?))).collect();
    // What was filmed before what was generated.
    let first: [&dyn Fn(&VideoEvent) -> bool; 2] = [&|e| !not.contains(&e.id), &|e| filmed(p, e.media)];
    for kept in first {
        if all.iter().any(|(e, _)| kept(e)) {
            all.retain(|(e, _)| kept(e));
        }
    }
    // A picture with holes shows what is beneath.
    let shows = |e: &VideoEvent| {
        let f = rveg_engine::render_event(p, &st.rt, e, st.cursor, Quality::preview((480.0 / p.settings.width.max(1) as f32).min(1.0)));
        let ((w, h), at) = (f.size(), (q - img.min) / img.size());
        f.get(((at.x * w as f32) as u32).min(w - 1), ((at.y * h as f32) as u32).min(h - 1)).a > 0.04
    };
    let last = all.len().checked_sub(1)?;
    all.iter().enumerate().find(|(i, (e, _))| *i == last || shows(e)).map(|(_, (e, at))| ((*e).clone(), *at))
}

/// While an object is waited for: the click, and the loupe beside the mouse. `tex`: what the preview
/// shows. Returns whether it has the mouse.
pub fn pick_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect, tex: Option<egui::TextureId>) -> bool {
    if !st.crosses.is_waiting() {
        return false;
    }
    if st.crosses.is_flat() {
        surfaces::pick_overlay(ui, st, img, area, tex);
        modes(ui, st, img.intersect(area));
        return true;
    }
    let resp = ui.interact(area, ui.scope_id().with("object to follow"), Sense::click());
    let painter = ui.painter_at(area);
    crate::masks::hint(&painter, img.intersect(area), asked(), area.width() - 24.0);
    if let Some(q) = resp.hover_pos().filter(|q| img.contains(*q)) {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        loupe(&painter, tex, img, area, q);
    }
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos().filter(|q| img.contains(*q))
    {
        pick(st, q, img);
    }
    modes(ui, st, img.intersect(area));
    true
}

/// The detail under `q` is followed, for what it was waited for.
pub(crate) fn pick(st: &mut State, q: Pos2, img: Rect) {
    match under(st, q, img) {
        Some((e, at)) => pick_in(st, &e, at),
        None => st.status = tr!("No video there: click an object of a clip that was filmed or recorded").to_owned(),
    }
}

/// The detail at `at` in the picture of clip `e` is followed, for what it was waited for.
pub(crate) fn pick_in(st: &mut State, e: &VideoEvent, at: [f32; 2]) {
    if let Some(wish) = st.crosses.waiting.clone() {
        put(st, &wish, e, at);
    }
}

/// The clip under `q` whose picture shows what is waited for, and where in it.
pub(crate) fn under(st: &State, q: Pos2, img: Rect) -> Option<(VideoEvent, [f32; 2])> {
    let wish = st.crosses.waiting.as_ref()?;
    if let Some(id) = own_picture(wish) {
        // The frame of a clip goes with what the clip shows.
        let e = edit::video_event(&st.doc.project, id)?;
        return Some((e.clone(), inside(st, e, picture_map(st, e, img).window(q))?));
    }
    let things = if let Wish::Things(all) = wish { &all[..] } else { &[] };
    let own: Vec<Id> = things.iter().filter_map(|x| if let Thing::Clip(id) = x { Some(*id) } else { None }).collect();
    // What is about to be laid on a surface is not on screen.
    clip_under(st, q, img, &own).filter(|(e, _)| !st.crosses.is_flat() || !own.contains(&e.id))
}

/// The clip whose own picture shows what is waited for.
pub(crate) fn own_clip(st: &State) -> Option<Id> {
    st.crosses.waiting.as_ref().and_then(own_picture)
}

/// The clip whose frame waits for an object of its own picture.
fn own_picture(wish: &Wish) -> Option<Id> {
    match wish {
        Wish::Things(all) => all.iter().find_map(|x| if let Thing::Frame(id) = x { Some(*id) } else { None }),
        Wish::Second(Thing::Frame(id)) => Some(*id),
        _ => None,
    }
}

/// A place of the picture of clip `e`, unless it is out of it.
pub(crate) fn inside(st: &State, e: &VideoEvent, at: [f32; 2]) -> Option<[f32; 2]> {
    let (w, h) = st.rt.shown(e).size();
    (at[0].abs() <= 0.5 * w as f32 / h.max(1) as f32 && at[1].abs() <= 0.5).then_some(at)
}

/// A cross on what is at `at` in the picture of clip `e`, for `wish`.
fn put(st: &mut State, wish: &Wish, e: &VideoEvent, at: [f32; 2]) {
    // The second cross is on the same recording as the first one.
    let wanted = if let Wish::Second(x) = wish { x.attach(&st.doc.project).map(|a| a.media) } else { None };
    if wanted.is_some_and(|m| m != e.media) {
        st.status = tr!("The second cross goes on the same clip as the first one").to_owned();
        return;
    }
    // On the detail that stands out the most, right beside; in a plain object, on its middle.
    let gray = cross::gray(st.rt.shown(e).as_ref(), picture(st, e));
    let (w, h) = (gray.width, gray.height);
    let there = Motion { x: at[0], y: at[1], ..Motion::IDENTITY };
    let look = Look::around(&gray, &there);
    let (at, plain) = if look.round {
        let near = look.about[0].hypot(look.about[1]) < 0.2 * look.radius;
        (if near { look.middle(&there) } else { at }, false)
    } else {
        let (px, radius) = (cross::to_pixels(&there, w, h), cross::RADIUS * h as f32);
        let ([x, y], clear) = rveg_video::pinpoint::best_detail(&gray, px.x, px.y, radius, 0.7 * radius);
        let there = cross::from_pixels(&rveg_video::pinpoint::Pose::at(x, y), w, h);
        ([there.x, there.y], clear < PLAIN)
    };
    // A frame goes with someone rather than with a detail of their face.
    let look = Look { whole: own_picture(wish).is_some(), ..Look::around(&gray, &Motion { x: at[0], y: at[1], ..there }) };
    let id = begin(st, wish, e, at, New::Detail(look, false));
    // Said until it is followed, and after.
    st.crosses.plain = id.filter(|_| plain);
}

/// The object shown in the picture of clip `e` at the cursor, whose outline is `outline` there, is followed
/// for what it was waited for. `at`: where it was clicked.
pub(crate) fn follow_object(st: &mut State, e: &VideoEvent, at: Option<[f32; 2]>, shown: Shown, outline: Outline) -> Option<Object> {
    /// As near to its middle as this, in its radius, a click means its middle.
    const MIDDLE: f32 = 0.5;
    let wish = st.crosses.waiting.clone()?;
    let (src, i) = (st.rt.video(e.media), shown.picture);
    let c = Cutout::new(Id(0), shown, cutout::step(src.frame_rate().fps()), outline);
    let mut cross = Cross::on_object(Id(0), &c, crate::cutout_work::aspect(src.as_ref()));
    let middle = cross.at(i as f64);
    if let Some(at) = at.filter(|at| (at[0] - middle.x).hypot(at[1] - middle.y) > MIDDLE * cross.look.radius) {
        cross.put_on(i, at);
    }
    let at = cross.at(i as f64);
    let id = begin(st, &wish, e, [at.x, at.y], New::Object(Box::new((c, cross))))?;
    cross_of(&st.doc.project, e.media, id)?.cutout.map(|cutout| Object { media: e.media, cutout })
}

/// The flat surface whose corners are at `corners` in the picture of clip `e` at the cursor is followed for what
/// it was waited for. Whether it is one.
pub(crate) fn follow_surface(st: &mut State, e: &VideoEvent, corners: &Corners) -> bool {
    let Some(wish) = st.crosses.waiting.clone() else { return false };
    let seen = cross::read(st.rt.shown(e).as_ref(), picture(st, e));
    let corners = surface::sharpened(&Gray::from_frame(&seen), corners);
    begin(st, &wish, e, [0.0; 2], New::Surface(corners, Box::new(seen))).is_some()
}

/// What a new cross goes with.
enum New {
    /// A flat surface, by its corners in this picture.
    Surface(Corners, Box<Frame>),
    /// What it looks at, and whether that was chosen by hand.
    Detail(Look, bool),
    /// An object known in the picture where it was clicked, and the cross on it.
    Object(Box<(Cutout, Cross)>),
}

/// The new cross at `at` in the picture of clip `e`: `wish` goes with it, and it is followed as far as it is
/// needed.
fn begin(st: &mut State, wish: &Wish, e: &VideoEvent, at: [f32; 2], new: New) -> Option<Id> {
    let (rt, t, i, media) = (st.rt.clone(), st.cursor, picture(st, e), e.media);
    let on = |p: &Project, x: &Thing| match x {
        Thing::Clip(_) => false,
        // A window around the object stays as it is; one that waits elsewhere comes on it.
        Thing::Mask { .. } | Thing::Window { .. } => !surrounds(p, &rt, x, e, t, at),
        _ => comes_on(p, x),
    };
    let mut made = None;
    let step = if matches!(new, New::Surface(..)) { n_("Lay on a surface") } else { n_("Follow an object") };
    st.doc.edit(step, |p| {
        let before = p.clone();
        let (id, other) = (p.new_id(), if matches!(new, New::Object(_)) { Some(p.new_id()) } else { None });
        let Some(m) = p.media.iter_mut().find(|m| m.id == media) else { return };
        match (&new, other) {
            (New::Surface(corners, seen), _) => {
                let Some(mut c) = Cross::on_surface(id, corners, i) else {
                    *p = before;
                    return;
                };
                c.look_at_surface(seen, corners, true);
                m.crosses.push(c);
            }
            (New::Object(both), Some(cutout)) => {
                m.cutouts.push(Cutout { id: cutout, ..both.0.clone() });
                m.crosses.push(Cross { id, cutout: Some(cutout), ..both.1.clone() });
            }
            (New::Detail(look, sized), _) => m.crosses.push(Cross { look: *look, sized: *sized, ..Cross::new(id, at, i) }),
            _ => return,
        }
        made = Some(id);
        match wish {
            Wish::Second(x) => x.with_second(p, &rt, Some(id), t),
            Wish::Things(things) => things.iter().for_each(|x| {
                if matches!(new, New::Surface(..)) && x.lay_on(p, &rt, media, id, t) {
                    return;
                }
                let on = on(p, x);
                goes(p, &rt, x, (media, id), t, on);
            }),
            Wish::Cross => {}
        }
    });
    let id = made?;
    st.crosses.give_up();
    let held = attaching::held(&st.doc.project, media, id);
    if held.is_empty() {
        st.crosses.chosen = Some((media, id));
    }
    st.crosses.reveal = held.is_empty() || held.iter().any(|x| matches!(x, Thing::Clip(_)));
    let (from, to) = needed(st, e, &held).unwrap_or((i, i));
    let (from, to) = (from.min(i), to.max(i));
    if let Some(cutout) = cross_of(&st.doc.project, media, id).and_then(|c| c.cutout) {
        st.cutouts.follow(Object { media, cutout }, (from, to));
    } else if (from, to) != (i, i) {
        let there = cross_of(&st.doc.project, media, id).and_then(|c| c.region_in(i)).map_or(At::Detail(Motion { x: at[0], y: at[1], ..Motion::IDENTITY }), At::Surface);
        st.crosses.queue.push_back(Errand { media, cross: id, at: i, there, from, to, extension: false, before: None });
    }
    Some(id)
}

/// Window `x` goes with what it surrounds at the cursor: the cross is in its middle, and looks at as
/// much of the picture as it covers.
fn surrounded(st: &mut State, x: Thing) {
    use rveg_engine::attached::Space;
    let (from, to) = x.extent(&st.doc.project);
    if st.cursor < from || st.cursor >= to {
        st.set_cursor(from);
    }
    let (p, rt, t) = (&st.doc.project, &st.rt, st.cursor);
    let (Some(w), Some(space)) = (x.window(p), x.space(p, rt)) else { return };
    let s = w.shape_at(t - from);
    let (scene, at) = (Scene::new(p, rt), [s.x, s.y]);
    let found = match space {
        Space::Picture(e) if has_objects(p, e.media) => {
            // Before its stabilization.
            let seen = scene.in_frame(e, t, at);
            let raw = scene.in_picture(e, t, seen).1;
            Some((e.clone(), raw, 1.0))
        }
        _ => {
            let seen = if let Space::Picture(e) = space { scene.in_frame(e, t, at) } else { at };
            let img = Rect::from_center_size(Pos2::ZERO, vec2(p.settings.width as f32 / p.settings.height.max(1) as f32, 1.0));
            clip_under(st, pos2(seen[0], seen[1]), img, &[]).map(|(e, raw)| {
                let beside = scene.in_picture(&e, t, [seen[0] + 0.05, seen[1]]).1;
                let k = (beside[0] - raw[0]).hypot(beside[1] - raw[1]) / 0.05;
                (e, raw, k)
            })
        }
    };
    let Some((e, at, k)) = found.and_then(|(e, at, k)| inside(st, &e, at).map(|at| (e, at, k))) else {
        st.status = tr!("The window surrounds no video here: put it around an object of a clip that was filmed or recorded").to_owned();
        return;
    };
    // Not up to its edge, where what is behind the object shows.
    const SHARE: f32 = 0.7;
    let radius = (SHARE * 0.5 * k * (s.width.abs() * s.height.abs()).sqrt()).clamp(cross::MIN_RADIUS, cross::MAX_RADIUS);
    // By its outline, when it is one that is around.
    let gray = cross::gray(st.rt.shown(&e).as_ref(), picture(st, &e));
    let own = Look::around(&gray, &Motion { x: at[0], y: at[1], ..Motion::IDENTITY });
    let look = if own.round && (0.6..1.6).contains(&(own.radius * SHARE / radius)) { own } else { Look { radius, ..Look::default() } };
    let look = Look { whole: true, ..look };
    if let Some(id) = begin(st, &Wish::Things(vec![x.clone()]), &e, at, New::Detail(look, true)) {
        st.crosses.plain = None;
        // It is all of the object that turns.
        st.doc.note(|p| {
            if let Some(a) = x.attach_mut(p).filter(|a| a.cross == id) {
                a.rotation = true;
            }
        });
    }
}

/// Below this, a detail does not stand out enough to be followed for sure.
const PLAIN: f32 = 0.012;

/// Whether the window `x` is over the place `at` of the picture of clip `e`.
fn surrounds(p: &Project, rt: &rveg_engine::Runtime, x: &Thing, e: &VideoEvent, t: Time, at: [f32; 2]) -> bool {
    let (Some(w), Some(space)) = (x.window(p), x.space(p, rt)) else { return false };
    let scene = Scene::new(p, rt);
    let seen = scene.in_frame(e, t, at);
    let q = match space {
        rveg_engine::attached::Space::Picture(own) => scene.to_own(own, t, seen),
        _ => seen,
    };
    let placed = scene.windows(std::slice::from_ref(w), space, t);
    let w = placed.as_ref().map_or(w, |all| &all[0]);
    w.kind != rveg_core::window::WindowKind::Gradient && rveg_core::window::WindowOp::new(w, t - x.extent(p).0).distance(q[0], q[1]) <= 0.0
}

/// What is around the place `q` of the preview, four times larger, beside the mouse.
pub(crate) fn loupe(painter: &egui::Painter, tex: Option<egui::TextureId>, img: Rect, area: Rect, q: Pos2) {
    const SIDE: f32 = 132.0;
    const TIMES: f32 = 4.0;
    let Some(tex) = tex.filter(|_| area.width() > 2.5 * SIDE && area.height() > 1.6 * SIDE) else { return };
    // Away from the mouse, on the side where there is room.
    let far = 26.0;
    let x = if q.x + far + SIDE < area.right() { q.x + far } else { q.x - far - SIDE };
    // Above the hint.
    let y = if q.y + far + SIDE < img.bottom().min(area.bottom()) - 44.0 { q.y + far } else { q.y - far - SIDE };
    let rect = Rect::from_min_size(pos2(x, y), vec2(SIDE, SIDE));
    let half = vec2(SIDE / TIMES / 2.0 / img.width(), SIDE / TIMES / 2.0 / img.height());
    let at = pos2((q.x - img.left()) / img.width(), (q.y - img.top()) / img.height());
    painter.rect_filled(rect.expand(1.5), theme::ROUND, theme::EDGE);
    painter.rect_filled(rect, theme::ROUND, theme::STAGE);
    // What is out of the picture stays black.
    let uv = Rect::from_min_max(at - half, at + half);
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let kept = uv.intersect(whole);
    if kept.is_positive() {
        let to = |p: Pos2| pos2(rect.left() + (p.x - uv.left()) / uv.width() * SIDE, rect.top() + (p.y - uv.top()) / uv.height() * SIDE);
        painter.image(tex, Rect::from_min_max(to(kept.min), to(kept.max)), kept, Color32::WHITE);
    }
    mark(painter, rect.center(), theme::MARK, 13.0);
}

/// A small cross, open in its middle, that shows on any picture.
pub(crate) fn mark(painter: &egui::Painter, at: Pos2, color: Color32, arm: f32) {
    for (width, color) in [(4.0, Color32::from_black_alpha(160)), (1.8, color)] {
        for d in [vec2(1.0, 0.0), vec2(-1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, -1.0)] {
            painter.line_segment([at + d * (0.32 * arm), at + d * arm], Stroke::new(width, color));
        }
    }
}

/// The crosses to show: of what is adjusted, and of the selected clip. With the clip that shows each
/// of them now.
fn visible(st: &mut State, fx: bool, color: bool) -> Vec<(VideoEvent, Id)> {
    let fx_target = crate::inspector::fx_target(st).filter(|_| fx).and_then(host);
    let color_target = crate::color_ui::color_target(st).filter(|_| color).and_then(host);
    let p = &st.doc.project;
    let t = st.cursor;
    let there = |e: &&VideoEvent| e.start <= t && t < e.end();
    let selected = if st.selection.len() == 1 { edit::video_event(p, st.selection[0]).filter(there) } else { None };
    let mut out: Vec<(VideoEvent, Id)> = Vec::new();
    let mut add = |e: &VideoEvent, cross: Id| {
        // What is in a place has handles of its own.
        if cross_of(p, e.media, cross).is_some_and(|c| c.place.is_none()) && !out.iter().any(|(_, c)| *c == cross) {
            out.push((e.clone(), cross));
        }
    };
    let scene = Scene::new(p, &st.rt);
    let adjusted = |x: &Thing| match x {
        Thing::Clip(id) | Thing::Frame(id) => selected.is_some_and(|e| e.id == *id),
        Thing::Point { host, .. } | Thing::Mask { host, .. } => Some(*host) == fx_target,
        Thing::Window { host, .. } => Some(*host) == color_target,
    };
    for x in attaching::all(p).into_iter().filter(adjusted) {
        let (Some(a), Some(space)) = (x.attach(p), x.space(p, &st.rt)) else { continue };
        if let Some(e) = scene.shown_by(a.media, space, t).filter(there) {
            add(e, a.cross);
            a.second.into_iter().for_each(|c| add(e, c));
        }
    }
    if let Some(e) = selected {
        p.media_item(e.media).into_iter().flat_map(|m| &m.crosses).for_each(|c| add(e, c.id));
    }
    if let Some((media, cross)) = st.crosses.chosen.or(st.crosses.job.as_ref().map(|j| (j.errand.media, j.errand.cross)))
        && let Some(e) = showing(st, media).filter(|e| !st.rt.awaits_picture(e.media))
    {
        add(e, cross);
    }
    out
}

/// The crosses over the preview `img`: their way, and themselves, dragged back onto the object where
/// they drifted. `fx`, `color`: the panels on screen.
pub fn overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect, tex: Option<egui::TextureId>, (fx, color): (bool, bool)) {
    let shown = visible(st, fx, color);
    let painter = ui.painter_at(area);
    if let Some(job) = &st.crosses.job {
        let share = job.done() as f32 / job.total().max(1) as f32;
        let share = format!("{:.0}", 100.0 * share);
        let text = if matches!(job.errand.there, At::Surface(_)) { tr!("Following the surface: {share}% · Esc: stop", share = share) } else { tr!("Following the object: {share}% · Esc: stop", share = share) };
        crate::masks::hint(&painter, img.intersect(area), &text, area.width() - 24.0);
    } else if let Some((_, share)) = st.crosses.known.iter().filter_map(|k| k.object).find_map(|o| Some((o, st.cutouts.progress(o)?))) {
        let text = tr!("Following the object: {share}% · Esc: stop", share = format!("{:.0}", 100.0 * share));
        crate::masks::hint(&painter, img.intersect(area), &text, area.width() - 24.0);
    } else if let Some((_, share)) = st.crosses.objects.progress() {
        let text = tr!("Following the object: {share}%", share = format!("{:.0}", 100.0 * share));
        crate::masks::hint(&painter, img.intersect(area), &text, area.width() - 24.0);
    }
    if shown.is_empty() {
        (st.crosses.held, st.crosses.corner) = (None, None);
        return;
    }
    let several = shown.len() > 1;
    for (e, id) in shown {
        let map = picture_map(st, &e, img);
        one(ui, st, (&e, id), &map, (img, area, tex), several);
    }
}

/// The picture of clip `e` in its Pan/Crop panel, at `img` within `area`: the object its frame waits
/// for is clicked there too, and the cross it goes with is dragged there as in the preview. Returns
/// whether it has the mouse.
pub fn on_picture(ui: &mut egui::Ui, st: &mut State, e: &VideoEvent, img: Rect, area: Rect, tex: Option<egui::TextureId>) -> bool {
    let map = Map::upright(img.center(), img.height());
    let Some(wish) = st.crosses.waiting.clone().filter(|w| own_picture(w) == Some(e.id)) else {
        let thing = Thing::Frame(e.id);
        let crosses = thing.attach(&st.doc.project).map(|a| [Some(a.cross), a.second]);
        let all: Vec<Id> = crosses.into_iter().flatten().flatten().collect();
        for id in &all {
            one(ui, st, (e, *id), &map, (img, area, tex), all.len() > 1);
        }
        return st.crosses.held.is_some();
    };
    if wants_object(st) {
        cutouts::on_picture(ui, st, e, img, area);
        return true;
    }
    let resp = ui.interact(area, ui.scope_id().with("subject to follow"), Sense::click());
    let painter = ui.painter_at(area);
    if let Some(q) = resp.hover_pos().filter(|q| img.contains(*q)) {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        loupe(&painter, tex, img, area, q);
    }
    if resp.clicked()
        && let Some(at) = resp.interact_pointer_pos().and_then(|q| inside(st, e, map.window(q)))
    {
        put(st, &wish, e, at);
    }
    modes(ui, st, area);
    true
}

/// A cross where clip `e` shows it now, through `map`, on the picture `img` (what `tex` shows).
fn one(ui: &mut egui::Ui, st: &mut State, (e, id): (&VideoEvent, Id), map: &Map, (img, area, tex): (Rect, Rect, Option<egui::TextureId>), several: bool) {
    let painter = ui.painter_at(area);
    // With Alt, the mouse takes what is under the cross.
    let through = ui.input(|i| i.modifiers.alt) && st.crosses.held.is_none();
    let Some(item) = st.doc.project.media_item(e.media) else { return };
    let Some((k, c)) = item.crosses.iter().enumerate().find(|(_, c)| c.id == id) else { return };
    let (i, name) = (picture(st, e), name(item, k));
    if c.surface.is_some() {
        let c = c.clone();
        return surfaces::on_preview(ui, st, (e, &c, &name), map, (img, area, tex), several);
    }
    let object = c.cutout.map(|cutout| Object { media: e.media, cutout });
    let held = st.crosses.held.filter(|h| h.1 == id).map(|h| h.2);
    let job = st.crosses.job.as_ref().filter(|j| j.errand.cross == id);
    let c = &job.map_or_else(|| c.clone(), |j| j.learned(c));
    // Not followed up to there yet: where it is is not known.
    let following = job.is_some() || object.is_some_and(|o| st.cutouts.progress(o).is_some());
    if following && !(c.first..=c.last()).contains(&i) {
        return;
    }
    way(&painter, map, c, i, st.rt.shown(e).frame_rate().fps());
    let own = c.at(i as f64);
    let here = held.unwrap_or([own.x, own.y]);
    let at = map.screen(here);
    let seen = c.is_seen(i) || held.is_some();
    let grip = Rect::from_center_size(at, vec2(24.0, 24.0));
    let mut hot = held.is_some();
    if !through && (area.contains(at) || hot) {
        let resp = ui.interact(grip, ui.scope_id().with(("tracking cross", id)), Sense::click_and_drag());
        let text = if object.is_some() { tr!("{name}: drag it where it should be on the object, for all the pictures at once. Alt: what is under it. Right-click: more", name = name) } else if seen { tr!("{name}: drag it back onto the object where it drifted, and only that stretch is followed again. Alt: what is under it. Right-click: more", name = name) } else { tr!("{name}: the object is out of sight here. Drag it onto the object if it is there", name = name) };
        hot |= resp.hovered();
        menu_of(&resp, st, (e.media, id), object);
        // Moved, it is followed again from there: not for a click that trembles.
        crate::grip::body(&resp);
        if resp.drag_started_by(egui::PointerButton::Primary) {
            st.crosses.held = Some((e.media, id, [own.x, own.y]));
        }
        if resp.dragged_by(egui::PointerButton::Primary)
            && let (Some(q), Some(h)) = (ui.input(|i| i.pointer.interact_pos()), &mut st.crosses.held)
        {
            // Slowly with Shift.
            let slow = if ui.input(|i| i.modifiers.shift) { 0.2 } else { 1.0 };
            let (was, now) = (map.window(q - crate::grip::by(&resp)), map.window(q));
            (h.2[0], h.2[1]) = (h.2[0] + slow * (now[0] - was[0]), h.2[1] + slow * (now[1] - was[1]));
            if object.is_none() {
                loupe(&painter, tex, img, area, map.screen(h.2));
            }
            ui.ctx().set_cursor_icon(CursorIcon::None);
        } else if hot {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if resp.drag_stopped()
            && let Some((_, _, to)) = st.crosses.held.take()
        {
            if object.is_some() {
                st.doc.edit(n_("Move tracking cross"), |p| change(p, e.media, id, |c| c.put_on(i, to)));
            } else {
                correct(st, e, id, i, to, n_("Move tracking cross"));
            }
        }
        if resp.clicked() {
            st.crosses.chosen = if st.crosses.chosen == Some((e.media, id)) { None } else { Some((e.media, id)) };
        }
        if held.is_none() {
            resp.on_hover_text(text);
        }
    }
    let chosen = st.crosses.chosen == Some((e.media, id));
    let color = if !seen { theme::BAD } else if hot || chosen { theme::BRIGHT } else { theme::MARK };
    if let Some(object) = object.filter(|_| hot || chosen) {
        // The object, as it was found.
        let aspect = crate::cutout_work::aspect(st.rt.video(e.media).as_ref());
        if let Some(f) = cutouts::cutout_of(&st.doc.project, object).filter(|c| c.covers(i, i)).and_then(|c| c.at(i as f64, aspect)) {
            for line in f.lines() {
                window_overlay::draw_line(&painter, line.iter().map(|p| map.screen(*p)).collect(), theme::faded(color, 0.8));
            }
        }
    } else if hot || chosen {
        // What it looks at.
        let r = (c.look.radius * own.scale * (map.screen([0.0, 1.0]) - map.screen([0.0, 0.0])).length()).max(6.0);
        let (middle, line) = (map.screen(c.look.middle(&Motion { x: here[0], y: here[1], ..own })), Stroke::new(1.0, theme::faded(color, 0.7)));
        if c.look.round {
            painter.circle_stroke(middle, r, line);
        } else {
            painter.rect_stroke(Rect::from_center_size(middle, vec2(2.0 * r, 2.0 * r)), 1.0, line, egui::StrokeKind::Middle);
        }
    }
    mark(&painter, at, color, 10.0);
    if several || hot {
        let text = painter.layout_no_wrap(name, theme::font(theme::TINY), color);
        let plate = egui::Align2::LEFT_BOTTOM.anchor_size(at + vec2(8.0, -8.0), text.size() + vec2(8.0, 2.0));
        painter.rect_filled(plate, 2.0, Color32::from_black_alpha(170));
        painter.galley(plate.min + vec2(4.0, 1.0), text, color);
    }
}

/// Where the cross goes, a second and a half around the cursor; the pictures where it was put by
/// hand are squares.
pub(crate) fn way(painter: &egui::Painter, map: &Map, c: &Cross, now: i64, fps: f64) {
    let around = (1.5 * fps).ceil() as i64;
    let (from, to) = ((now - around).max(c.first), (now + around).min(c.last()));
    if to <= from {
        return;
    }
    let step = ((to - from) / 90).max(1);
    let at = |i: i64| {
        let m = c.at(i as f64);
        map.screen([m.x, m.y])
    };
    let points: Vec<(i64, Pos2)> = (from..=to).step_by(step as usize).map(|i| (i, at(i))).collect();
    for pair in points.windows(2) {
        let near = 1.0 - (pair[0].0 - now).abs() as f32 / around as f32;
        let color = if c.is_seen(pair[0].0) && c.is_seen(pair[1].0) { theme::MARK } else { theme::BAD };
        painter.line_segment([pair[0].1, pair[1].1], Stroke::new(2.6, Color32::from_black_alpha((70.0 * near) as u8)));
        painter.line_segment([pair[0].1, pair[1].1], Stroke::new(1.2, theme::faded(color, 0.15 + 0.75 * near)));
    }
    let moments = c.surface.iter().flat_map(|s| &s.moments).map(|m| &m.picture);
    for f in c.fixes.iter().chain(moments).filter(|f| (from..=to).contains(f) && **f != now) {
        painter.rect(Rect::from_center_size(at(*f), vec2(5.0, 5.0)), 0.5, theme::MARK, Stroke::new(1.0, Color32::from_black_alpha(150)), egui::StrokeKind::Outside);
    }
}

pub(crate) fn menu_of(resp: &egui::Response, st: &mut State, (media, cross): (Id, Id), object: Option<Object>) {
    let flat = is_flat(&st.doc.project, media, cross);
    resp.context_menu(|ui| {
        if let Some(wanted) = surfaces::menu(ui, st, (media, cross)) {
            st.crosses.ask(Request::Surface(media, cross, wanted));
            ui.close();
        }
        if let Some(object) = object {
            let button = ui.add_enabled(st.cutouts.ready, egui::Button::new(icons::with(icons::PEN, tr!("Adjust the object"))));
            if button.on_hover_text(tr!("Click in the preview what is missing from it to add it, or what is too much to take it away: the other frames follow")).on_disabled_hover_text(cutouts::missing()).clicked() {
                st.cutouts.ask(cutouts::Request::Adjust(object));
                ui.close();
            }
        }
        let again = (icons::REFRESH, tr!("Follow again from here"), tr!("From where it is at the cursor, up to the places where it was put by hand"), Request::Again(media, cross));
        for (icon, text, tip, request) in object.is_none().then_some(again).into_iter().chain([
            (icons::SEARCH, tr!("Next place out of sight"), lost_tip(flat), Request::Lost(media, cross)),
            (icons::TRASH, delete_label(flat), tr!("What is attached to it stays where it is now"), Request::Remove(media, cross)),
        ]) {
            if ui.button(icons::with(icon, text)).on_hover_text(tip).clicked() {
                st.crosses.ask(request);
                ui.close();
            }
        }
    });
}

pub(crate) fn is_flat(p: &Project, media: Id, cross: Id) -> bool {
    cross_of(p, media, cross).is_some_and(|c| c.surface.is_some())
}

/// What takes a cross away, or a surface.
fn delete_label(flat: bool) -> &'static str {
    if flat { tr!("Delete surface") } else { tr!("Delete cross") }
}

fn lost_tip(flat: bool) -> &'static str {
    if flat { tr!("Puts the cursor where the surface is next lost") } else { tr!("Puts the cursor where the object is next lost: the cross can be dragged back onto it") }
}

/// For the captures: `what` (clip, fx, second, cross; "wait": the click is waited for) goes with the
/// object at `at` in the frame (0..1), as with a click there.
pub fn automate(st: &mut State, what: &str, at: [f32; 2]) {
    if !ask_for(st, what) || what == "wait" {
        return;
    }
    let s = &st.doc.project.settings;
    let img = Rect::from_min_size(Pos2::ZERO, vec2(s.width as f32 / s.height.max(1) as f32, 1.0));
    pick(st, img.min + vec2(at[0], at[1]) * img.size(), img);
}

/// The object is about to be clicked for `what`, as with a menu. Whether there is such a thing.
pub fn ask_for(st: &mut State, what: &str) -> bool {
    let selected: Vec<Thing> = st.selection.iter().map(|id| Thing::Clip(*id)).collect();
    let effect = || {
        let target = crate::inspector::fx_target(st)?;
        let fx = crate::fx_library::chain_of(st, target)?.0.len().checked_sub(1)?;
        Some(Thing::Point { host: host(target)?, fx, point: "center".to_owned() })
    };
    // The last window of the mask of the last effect of the selected clip.
    let mask = || {
        let id = *st.selection.first()?;
        let fx = edit::video_event(&st.doc.project, id)?.fx.iter().rposition(|x| !x.mask.is_empty())?;
        let window = edit::video_event(&st.doc.project, id)?.fx[fx].mask.len() - 1;
        Some(Thing::Mask { host: Host::Clip(id), fx, window })
    };
    let wish = match what {
        "fx" => effect().map(|x| Wish::Things(vec![x])),
        "frame" => selected.first().and_then(Thing::clip).map(|id| Wish::Things(vec![Thing::Frame(id)])),
        "mask" => mask().map(|x| Wish::Things(vec![x])),
        // A surface pointed at, or put by hand.
        "surface" | "corners" => Some(Wish::Things(selected)),
        "second" => selected.first().cloned().map(Wish::Second),
        "cross" => Some(Wish::Cross),
        _ => Some(Wish::Things(selected)),
    };
    let Some(wish) = wish else { return false };
    if ["surface", "corners"].contains(&what) {
        st.crosses.by_hand = what == "corners";
        act(st, Request::AskSurface(wish));
    } else {
        act(st, Request::Ask(wish));
    }
    true
}

// ---------------------------------------------------------------------------------------------
// In the panels and the menus

/// The crosses that are there, to choose from; `but`: not this one. `of`: those of this media only.
fn choices(ui: &mut egui::Ui, known: &[Known], of: Option<Id>, but: Option<Id>, current: Option<Id>) -> Option<(Id, Id)> {
    let several = known.iter().any(|k| k.media != known[0].media);
    let mut chosen = None;
    for k in known.iter().filter(|k| of.is_none_or(|m| m == k.media) && Some(k.cross) != but) {
        let text = if several && of.is_none() { format!("{} · {}", k.name, k.of) } else { k.name.clone() };
        let icon = k.icon();
        if ui.selectable_label(current == Some(k.cross), icons::with(icon, text)).clicked() {
            chosen = Some((k.media, k.cross));
        }
    }
    chosen
}

/// The same, with the objects that are cut out already.
fn all_choices(ui: &mut egui::Ui, crosses: &Crosses, of: Option<Id>, current: Option<Id>) -> Option<Choice> {
    let mut chosen = choices(ui, &crosses.known, of, None, current).map(|(media, cross)| Choice::Cross(media, cross));
    for (object, name, _) in crosses.cut.iter().filter(|c| of.is_none_or(|m| m == c.0.media)) {
        if ui.selectable_label(false, icons::with(icons::SUBJECT, name)).on_hover_text(tr!("Cut out already: it is followed at once")).clicked() {
            chosen = Some(Choice::Object(*object));
        }
    }
    chosen
}

impl Choice {
    fn request(self, things: Vec<Thing>) -> Request {
        match self {
            Choice::Cross(media, cross) => Request::Follow(things, media, cross),
            Choice::Object(object) => Request::Object(things, object),
        }
    }
}

/// What a "Follow an object" menu offers for `things`. Returns whether something was chosen.
/// `of`: only the crosses of this media.
fn follow_items(ui: &mut egui::Ui, crosses: &mut Crosses, things: &[Thing], of: Option<Id>) -> bool {
    let ask = ui.button(icons::with(icons::TARGET, tr!("Click it in the preview…"))).on_hover_text(tr!("A cross is put on it and follows it by itself"));
    if ask.clicked() {
        crosses.ask(Request::Ask(Wish::Things(things.to_vec())));
        return true;
    }
    if !crosses.knows(of) {
        return false;
    }
    ui.separator();
    let Some(chosen) = all_choices(ui, crosses, of, None) else { return false };
    crosses.ask(chosen.request(things.to_vec()));
    true
}

/// The button that attaches `things` to an object: at once with a click in the preview, or a list
/// when there are crosses already.
pub fn follow_button(ui: &mut egui::Ui, crosses: &mut Crosses, things: &[Thing], tip: &str) {
    let text = icons::with(icons::TARGET, tr!("Follow an object"));
    if !crosses.knows(None) {
        if ui.button(text).on_hover_text(tip).clicked() {
            crosses.ask(Request::Ask(Wish::Things(things.to_vec())));
        }
    } else {
        ui.menu_button(text, |ui| {
            if follow_items(ui, crosses, things, None) {
                ui.close();
            }
        })
        .response
        .on_hover_text(tip);
    }
}

/// [`follow_button`] as an icon, `on` when `thing` goes with an object already.
pub fn follow_tool(ui: &mut egui::Ui, crosses: &mut Crosses, thing: Thing, on: bool, tip: &str) {
    let button = theme::toggle(ui, icons::TARGET, on, tip);
    if !crosses.knows(None) {
        if button.clicked() {
            crosses.ask(Request::Ask(Wish::Things(vec![thing])));
        }
    } else {
        egui::Popup::menu(&button).show(|ui| {
            if follow_items(ui, crosses, &[thing], None) {
                ui.close();
            }
        });
    }
}

/// What makes a window go with an object: what it surrounds, or a click on another.
pub fn window_buttons(ui: &mut egui::Ui, crosses: &mut Crosses, thing: &Thing, surrounds: bool) {
    theme::flow(ui, |ui| {
        let tip = tr!("Place the window over a face or an object at the cursor: a cross is put in it, and the window goes with it over the whole clip, with its size and its rotation");
        if surrounds && ui.button(icons::with(icons::ZONE, tr!("Follow what it surrounds"))).on_hover_text(tip).clicked() {
            crosses.ask(Request::Surrounded(thing.clone()));
        }
        follow_button(ui, crosses, std::slice::from_ref(thing), tr!("The window goes with a cross put on an object, as titles, pictures and effects do"));
        surfaces::lay_button(ui, crosses, std::slice::from_ref(thing), false);
    });
}

/// The buttons that make the frame of a clip of this `media` go with an object of its picture.
pub fn frame_buttons(ui: &mut egui::Ui, crosses: &mut Crosses, clip: Id, media: Id, tip: &str) {
    let thing = Thing::Frame(clip);
    if crosses.waiting.as_ref().and_then(own_picture) == Some(clip) {
        if ui.button(tr!("Cancel")).clicked() {
            crosses.give_up();
        }
        ui.style_mut().wrap_mode = None;
        ui.label(theme::note(tr!("Click the object, on this picture or in the preview.")));
    } else if crosses.knows(Some(media)) {
        ui.menu_button(icons::with(icons::TARGET, tr!("Follow a subject")), |ui| {
            if follow_items(ui, crosses, std::slice::from_ref(&thing), Some(media)) {
                ui.close();
            }
        })
        .response
        .on_hover_text(tip);
    } else if theme::main_button(ui, true, &icons::with(icons::TARGET, tr!("Follow a subject"))).on_hover_text(tip).clicked() {
        crosses.ask(Request::Ask(Wish::Things(vec![thing])));
    }
}

/// What something attached can take of its object, beyond its position.
#[derive(Clone, Copy, Debug)]
pub struct Takes {
    size: bool,
    rotation: bool,
    /// It can go out of sight with it.
    hides: bool,
}

impl Takes {
    const ALL: Takes = Takes { size: true, rotation: true, hides: true };
    pub const WINDOW: Takes = Takes { hides: false, ..Takes::ALL };

    fn point(plugin: &str, point: &str) -> Takes {
        Takes { size: rveg_engine::attached::grows(plugin, point), rotation: false, hides: true }
    }
}

/// The name of a cross of the project.
fn named(crosses: &Crosses, id: Id) -> Option<String> {
    crosses.known.iter().find(|k| k.cross == id).map(|k| k.name.clone())
}

/// Which cross `thing` goes with (`of`: one of this media only), and how to leave it.
pub fn goes_with(ui: &mut egui::Ui, crosses: &mut Crosses, thing: &Thing, a: &Attach, of: Option<Id>) {
    theme::row(ui, tr!("Goes with"), tr!("The cross on the object it follows: it is in the preview, and can be dragged where it drifted"), |ui| {
        let current = named(crosses, a.cross).unwrap_or_else(|| tr!("(deleted cross)").to_owned());
        let mut asked = None;
        let icon = crosses.known.iter().find(|k| k.cross == a.cross).map_or(icons::TARGET, Known::icon);
        theme::combo(("goes with", thing)).selected_text(icons::with(icon, &current)).show_ui(ui, |ui| {
            match all_choices(ui, crosses, of, Some(a.cross)) {
                Some(Choice::Cross(_, cross)) if cross == a.cross => {}
                Some(other) => asked = Some(other.request(vec![thing.clone()])),
                None => {}
            }
            if ui.selectable_label(false, icons::with(icons::PLUS, tr!("Another object…"))).clicked() {
                asked = Some(Request::Ask(Wish::Things(vec![thing.clone()])));
            }
        });
        if theme::tool(ui, icons::CLOSE, tr!("Detach: it stays where it is now")).clicked() {
            asked = Some(Request::Leave(vec![thing.clone()]));
        }
        crosses.requests.extend(asked);
    });
}

/// The second cross, which gives the size and the rotation.
pub fn second_cross(ui: &mut egui::Ui, crosses: &mut Crosses, thing: &Thing, a: &Attach) {
    theme::row(ui, tr!("Second cross"), tr!("On another detail of the same object: the size and the rotation are then those of the line between the two, much steadier than those of a single detail"), |ui| {
        let current = a.second.and_then(|c| named(crosses, c)).unwrap_or_else(|| trc("second cross", "None").to_owned());
        let mut asked = None;
        theme::combo(("second cross", thing)).selected_text(current).show_ui(ui, |ui| {
            if ui.selectable_label(a.second.is_none(), trc("second cross", "None")).clicked() && a.second.is_some() {
                asked = Some(Request::Second(thing.clone(), None));
            }
            if let Some((_, cross)) = choices(ui, &crosses.known, Some(a.media), Some(a.cross), a.second).filter(|c| Some(c.1) != a.second) {
                asked = Some(Request::Second(thing.clone(), Some(cross)));
            }
            if ui.selectable_label(false, icons::with(icons::PLUS, tr!("Click it in the preview…"))).clicked() {
                asked = Some(Request::Ask(Wish::Second(thing.clone())));
            }
        });
        crosses.requests.extend(asked);
    });
}

/// The settings of what is attached to an object: which cross, what is followed, how smoothly.
/// Returns whether `a` changed.
pub fn settings(ui: &mut egui::Ui, (crosses, cutouts): (&mut Crosses, Option<&mut Cutouts>), thing: &Thing, a: &mut Attach, takes: Takes) -> bool {
    let before = a.clone();
    goes_with(ui, crosses, thing, a, None);
    // On a flat surface, a clip is laid on it or goes beside it, as a window.
    let flat = crosses.known.iter().find(|k| k.media == a.media && k.cross == a.cross).and_then(|k| k.surface).filter(|_| surfaces::can_lie(thing));
    if let Some(sides) = flat {
        surfaces::placed_ui(ui, crosses, thing, a);
        if let Some(cutouts) = cutouts.filter(|_| a.lay.is_some()) {
            surfaces::lay_ui(ui, crosses, cutouts, a, &sides);
            smoothing(ui, a);
            hiding(ui, a);
            return *a != before;
        }
        if a.corners.is_some() {
            smoothing(ui, a);
            theme::flow(ui, |ui| {
                if ui.button(tr!("Take its shape")).on_hover_text(tr!("The mask becomes the outline of the surface, its round corners too: its points can then be moved")).clicked() {
                    crosses.ask(Request::Fit(thing.clone()));
                }
                to_keyframes(ui, crosses, thing);
            });
            surfaces::on_it_ui(ui, crosses, (a.media, a.cross), &sides);
            return *a != before;
        }
    }
    let (size, rotation) = (takes.size || a.second.is_some(), takes.rotation || a.second.is_some());
    if size || rotation {
        theme::row(ui, trc("tracking", "Follows"), tr!("What it takes of the motion of the object"), |ui| {
            theme::flow(ui, |ui| {
                ui.checkbox(&mut a.position, tr!("Position"));
                if size {
                    ui.checkbox(&mut a.size, tr!("Size")).on_hover_text(tr!("It grows as the object comes closer"));
                }
                if rotation {
                    ui.checkbox(&mut a.rotation, tr!("Rotation")).on_hover_text(tr!("It turns with the object"));
                }
            });
        });
    }
    if a.size || a.rotation || a.second.is_some() {
        second_cross(ui, crosses, thing, a);
    }
    smoothing(ui, a);
    if takes.hides {
        hiding(ui, a);
    }
    theme::flow(ui, |ui| {
        if ui.button(tr!("Center on the object")).on_hover_text(tr!("Its middle comes on the cross")).clicked() {
            crosses.ask(Request::Center(thing.clone()));
        }
        to_keyframes(ui, crosses, thing);
    });
    *a != before
}

fn to_keyframes(ui: &mut egui::Ui, crosses: &mut Crosses, thing: &Thing) {
    if ui.button(tr!("Turn into keyframes")).on_hover_text(tr!("The same motion, as ordinary keyframes to change by hand: it is no longer attached")).clicked() {
        crosses.ask(Request::Keys(vec![thing.clone()]));
    }
}

fn smoothing(ui: &mut egui::Ui, a: &mut Attach) {
    theme::row(ui, tr!("Smoothing"), tr!("Over how long the motion is averaged: longer is steadier, shorter follows more closely"), |ui| {
        crate::grip::slider(ui, &mut a.smooth, 0.0..=rveg_core::attach::MAX_SMOOTH, |s| s.suffix(" s").max_decimals(2));
    });
}

fn hiding(ui: &mut egui::Ui, a: &mut Attach) {
    ui.checkbox(&mut a.hides, tr!("Hide it with the object")).on_hover_text(tr!("When something passes in front of the object, it goes too, and comes back with it"));
}

/// The points of effect `i` of `host` (its center, its corners…) that can go with an object.
/// Returns whether something changed.
pub fn points_ui(ui: &mut egui::Ui, crosses: &mut Crosses, host: Host, i: usize, info: &rveg_core::PluginInfo, fx: &mut rveg_core::PluginRef) -> bool {
    let points: Vec<(&'static str, &'static str)> = crate::fx_library::points_of(info).collect();
    let thing = |point: &str| Thing::Point { host, fx: i, point: point.to_owned() };
    let tip = tr!("It goes with an object of the picture: click it in the preview, it is tracked by itself");
    match points[..] {
        [] => false,
        // Only one: beside its settings.
        [(point, _)] if !fx.attach.contains_key(point) => {
            theme::row(ui, tr!("Tracking"), tip, |ui| follow_button(ui, crosses, &[thing(point)], tip));
            false
        }
        _ => {
            let mut changed = false;
            if !theme::subfold(ui, ("effect tracking", host, i), tr!("Tracking"), !fx.attach.is_empty()) {
                return false;
            }
            for (point, what) in &points {
                let Some(a) = fx.attach.get_mut(*point) else {
                    theme::row(ui, rveg_core::i18n::tr(what), tip, |ui| follow_button(ui, crosses, &[thing(point)], tip));
                    continue;
                };
                if points.len() > 1 {
                    ui.label(theme::strong(rveg_core::i18n::tr(what)));
                }
                changed |= ui.push_id(point, |ui| settings(ui, (&mut *crosses, None), &thing(point), a, Takes::point(&fx.plugin, point))).inner;
            }
            changed
        }
    }
}

/// Window `i` of those shown for `goal`.
pub fn window(goal: crate::masks::Goal, i: usize) -> Option<Thing> {
    use crate::masks::Goal;
    match goal {
        Goal::Effect(target, fx) => Some(Thing::Mask { host: host(target)?, fx, window: i }),
        Goal::Layer(target, layer) => Some(Thing::Window { host: host(target)?, layer, window: i }),
        Goal::Clip(_) => None,
    }
}

/// The ring of what is attached to an object, around its cross.
pub fn ring(painter: &egui::Painter, at: Pos2, hot: bool) {
    painter.circle_stroke(at, 14.0, Stroke::new(3.4, Color32::from_black_alpha(130)));
    painter.circle_stroke(at, 14.0, Stroke::new(1.5, if hot { theme::MARK } else { Color32::WHITE }));
}

/// The "Follow an object" menu of clips. Returns whether something was chosen.
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let p = &st.doc.project;
    let clips: Vec<&VideoEvent> = ids.iter().filter_map(|id| edit::video_event(p, *id)).filter(|e| !p.is_adjustment(e.media)).collect();
    if clips.is_empty() {
        return false;
    }
    let things: Vec<Thing> = clips.iter().map(|e| Thing::Clip(e.id)).collect();
    let in_scene = |e: &VideoEvent| rveg_engine::filming::place_of(p, e.id).is_some();
    let attached: Vec<Thing> = clips.iter().filter(|e| e.attach.is_some() && !in_scene(e)).map(|e| Thing::Clip(e.id)).collect();
    let mut done = false;
    let menu = ui.menu_button(tr!("Follow an object"), |ui| {
        done |= follow_items(ui, &mut st.crosses, &things, None);
        if !attached.is_empty() {
            ui.separator();
            if ui.button(tr!("Detach")).on_hover_text(tr!("It stays where it is now")).clicked() {
                st.crosses.ask(Request::Leave(attached.clone()));
                done = true;
            }
            if ui.button(tr!("Turn into keyframes")).on_hover_text(tr!("The same motion, as ordinary keyframes to change by hand: it is no longer attached")).clicked() {
                st.crosses.ask(Request::Keys(attached.clone()));
                done = true;
            }
        }
    });
    menu.response.on_hover_text(tr!("The title, the picture or the video goes with an object of another clip: click the object in the preview, it is tracked by itself"));
    done |= surfaces::lay_button(ui, &mut st.crosses, &things, true);
    if let [Thing::Clip(id)] = things[..] {
        done |= in_scene::button(ui, &mut st.scene, id, true);
    }
    done
}

/// A clip, for its Tracking section.
pub struct OfClip {
    id: Id,
    media: Id,
    /// There are objects to follow in it.
    films: bool,
    adjustment: bool,
    crosses: Vec<(Cross, String)>,
    /// It is in the scene of another one.
    placed: Option<in_scene::Placed>,
    /// The cameras known for its media.
    cameras: Vec<in_scene::Known>,
}

impl OfClip {
    pub fn new(p: &Project, id: Id) -> Option<OfClip> {
        let media = edit::video_event(p, id)?.media;
        let crosses = p.media_item(media).map(|m| m.crosses.iter().enumerate().filter(|(_, c)| c.place.is_none()).map(|(i, c)| (c.clone(), name(m, i))).collect()).unwrap_or_default();
        Some(OfClip { id, media, films: has_objects(p, media), adjustment: p.is_adjustment(media), crosses, placed: in_scene::Placed::of(p, id), cameras: in_scene::Known::all(p, media) })
    }
}

/// The Tracking section, folded or not; it comes into view when something was just attached.
pub fn fold(ui: &mut egui::Ui, crosses: &mut Crosses, clip: &OfClip) -> bool {
    if std::mem::take(&mut crosses.reveal) {
        theme::set_fold(ui, "tracking", true);
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }
    let n = clip.crosses.len();
    let detail = (n > 0).then(|| trn!("{n} cross", "{n} crosses", n));
    theme::fold(ui, "tracking", &icons::with(icons::TARGET, tr!("Tracking")), detail.as_deref(), true)
}

/// The Tracking section of the properties of clip `e`: what it goes with, and the crosses on its
/// media. Returns the history step of a change.
pub fn section(ui: &mut egui::Ui, (crosses, cutouts, scene): (&mut Crosses, &mut Cutouts, &mut InScene), clip: &OfClip, e: &mut VideoEvent) -> Option<&'static str> {
    let thing = Thing::Clip(clip.id);
    let mut changed = None;
    if let Some(placed) = &clip.placed {
        in_scene::place_ui(ui, scene, clip.id, placed);
        ui.add_space(4.0);
    } else if let Some(a) = &mut e.attach {
        if settings(ui, (&mut *crosses, Some(&mut *cutouts)), &thing, a, Takes::ALL) {
            changed = Some(n_("Follow an object"));
        }
        ui.add_space(4.0);
    }
    if !clip.films {
        if clip.adjustment {
            ui.label(theme::note(tr!("An adjustment clip covers the whole picture: its effects can go with an object, in the Effects tab.")));
        } else if e.attach.is_none() {
            let tip = tr!("It goes with an object of another clip: click the object in the preview, it is tracked by itself");
            theme::flow(ui, |ui| {
                follow_button(ui, crosses, std::slice::from_ref(&thing), tip);
                surfaces::lay_button(ui, crosses, std::slice::from_ref(&thing), false);
                in_scene::button(ui, scene, clip.id, false);
            });
        }
        return changed;
    }
    for (c, name) in &clip.crosses {
        cross_ui(ui, crosses, cutouts, clip.media, c, name);
    }
    for k in &clip.cameras {
        in_scene::known_ui(ui, scene, k);
    }
    theme::flow(ui, |ui| {
        if ui.button(icons::with(icons::PLUS, tr!("Cross on an object"))).on_hover_text(tr!("Then click the object in the preview: it is followed by itself. Titles, pictures and effects can be attached to it")).clicked() {
            crosses.ask(Request::Ask(Wish::Cross));
        }
        if ui.button(icons::with(icons::SURFACE, tr!("Flat surface"))).on_hover_text(tr!("A screen, a sign, a door of this clip: point at it in the preview, it is followed by itself. Pictures and videos can then be laid on it")).clicked() {
            crosses.ask(Request::AskSurface(Wish::Cross));
        }
        if e.attach.is_none() {
            follow_button(ui, crosses, std::slice::from_ref(&thing), tr!("This clip itself goes with an object of another one"));
            surfaces::lay_button(ui, crosses, std::slice::from_ref(&thing), false);
            in_scene::button(ui, scene, clip.id, false);
        }
    });
    changed
}

/// A cross of the selected clip: its name and its buttons; once chosen, its settings.
fn cross_ui(ui: &mut egui::Ui, crosses: &mut Crosses, cutouts: &mut Cutouts, media: Id, c: &Cross, name: &str) {
    let chosen = crosses.chosen == Some((media, c.id));
    let object = c.cutout.map(|cutout| Object { media, cutout });
    let mut asked = None;
    ui.push_id(("cross", c.id), |ui| {
        theme::heading(ui, chosen, |ui| {
            let text = theme::heading_name(ui, theme::strong(icons::with(icon(object.is_some(), c.surface.is_some()), name)), 3);
            if text.on_hover_text(tr!("Click: its settings, and its box in the preview")).clicked() {
                crosses.chosen = if chosen { None } else { Some((media, c.id)) };
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::tool(ui, icons::TRASH, delete_label(c.surface.is_some())).on_hover_text(tr!("What is attached to it stays where it is now")).clicked() {
                    asked = Some(Request::Remove(media, c.id));
                }
                if object.is_none() && theme::tool(ui, icons::REFRESH, format!("{}
{}", tr!("Follow again from here"), tr!("From where it is at the cursor, up to the places where it was put by hand"))).clicked() {
                    asked = Some(Request::Again(media, c.id));
                }
                if theme::tool_if(ui, !c.hidden.is_empty(), icons::SEARCH, false, format!("{}
{}", tr!("Next place out of sight"), lost_tip(c.surface.is_some()))).clicked() {
                    asked = Some(Request::Lost(media, c.id));
                }
            });
        });
        if let Some(object) = object {
            cutouts::following(ui, cutouts, object);
        }
        if !chosen {
            return;
        }
        theme::row(ui, tr!("Name"), "", |ui| {
            let id = ui.scope_id().with("name");
            let mut draft = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| c.name.clone());
            let field = ui.add(egui::TextEdit::singleline(&mut draft).hint_text(name).desired_width(f32::INFINITY));
            if field.changed() {
                ui.data_mut(|d| d.insert_temp(id, draft.clone()));
            }
            if field.lost_focus() {
                ui.data_mut(|d| d.remove_temp::<String>(id));
                if draft.trim() != c.name {
                    asked = Some(Request::Rename(media, c.id, draft.trim().to_owned()));
                }
            }
        });
        if let Some(s) = &c.surface {
            surfaces::shape_ui(ui, crosses, (media, c.id), &surfaces::Sides::of(s));
        } else if let Some(object) = object {
            theme::row(ui, trc("object", "Outline"), tr!("What is followed: all that is inside"), |ui| cutouts::adjust_button(ui, cutouts, object));
        } else {
            theme::row(ui, tr!("Size"), tr!("How much of the object it looks at (part of the height of the picture): larger when it is lost, smaller when what is around moves differently. It is then followed again from the cursor"), |ui| {
                let id = ui.scope_id().with("radius");
                let mut percent = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(200.0 * c.look.radius);
                let slider = crate::grip::slider_log(ui, true, &mut percent, 200.0 * cross::MIN_RADIUS..=200.0 * cross::MAX_RADIUS, |s| s.suffix(" %").max_decimals(1));
                if slider.changed() {
                    ui.data_mut(|d| d.insert_temp(id, percent));
                }
                if (slider.drag_stopped() || (slider.changed() && !slider.dragged()) || slider.lost_focus()) && ui.data_mut(|d| d.remove_temp::<f32>(id)).is_some() {
                    asked = Some(Request::Radius(media, c.id, percent / 200.0));
                }
            });
        }
        let out: i64 = c.hidden.iter().map(|(a, b)| b - a + 1).sum();
        let mut note = trn!("Followed over {n} frame", "Followed over {n} frames", c.path.len());
        if out > 0 {
            note = format!("{note} · {}", trn!("out of sight in {n}", "out of sight in {n}", out as usize));
        }
        ui.label(theme::note(note));
        ui.add_space(4.0);
    });
    crosses.requests.extend(asked);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rveg_core::{FrameRate, Params, PluginInfo, PluginRef};
    use rveg_engine::{Document, ProjectSettings, Registry, Runtime, VideoTrack};
    use rveg_video::{Frame, Rgba, VideoGenerator, VideoSource};

    pub const W: u32 = 640;
    pub const H: u32 = 360;
    /// Two pixels in Full HD (picture heights).
    pub const CLOSE: f32 = 2.0 / 1080.0;

    /// A disc with its own pattern that wanders over a background with another one; a bar passes in
    /// front of it from picture 60 to 66.
    #[derive(Debug)]
    struct Film;

    /// Where the disc is in picture `i` (picture heights, from the center).
    pub fn place(i: f64) -> [f32; 2] {
        let t = i / 25.0;
        [(0.45 * (0.9 * t).sin()) as f32, (0.18 * (1.7 * t).cos()) as f32]
    }

    impl VideoSource for Film {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(Time::from_seconds(8.0))
        }
        fn frame(&self, i: i64) -> Frame {
            let [cx, cy] = place(i as f64);
            let wave = |x: f32, y: f32, k: f32| 0.5 + 0.25 * (x * 41.0 * k + (y * 23.0).sin() * 2.0).sin() + 0.25 * (y * 37.0 * k + (x * 19.0).cos() * 2.0).cos();
            Frame::from_fn(W, H, |x, y| {
                let (u, v) = ((x as f32 + 0.5 - 320.0) / 360.0, (y as f32 + 0.5 - 180.0) / 360.0);
                if (60..67).contains(&i) && (u - cx).abs() < 0.15 {
                    return Rgba::rgb(0.1, 0.1, 0.1);
                }
                let (dx, dy) = (u - cx, v - cy);
                let inside = ((0.09 - dx.hypot(dy)) * 360.0).clamp(0.0, 1.0);
                let l = 0.35 * wave(u, v, 1.0) * (1.0 - inside) + inside * (0.25 + 0.7 * wave(dx, dy, 2.3));
                Rgba::rgb(l, l, l)
            })
        }
    }

    #[derive(Debug)]
    struct FilmGenerator;

    static FILM: PluginInfo = PluginInfo { id: "test.film", name: "Film", category: "Test", params: &[] };

    impl VideoGenerator for FilmGenerator {
        fn info(&self) -> &'static PluginInfo {
            &FILM
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn VideoSource> {
            Arc::new(Film)
        }
    }

    /// The film from 1 s to 6 s, and above it a title from 1.4 s to 5 s; the cursor is at 2 s.
    pub fn shot() -> (State, Id, Id) {
        shot_of("test.film", Arc::new(FilmGenerator))
    }

    /// The same with another film, that `generator` makes.
    pub fn shot_of(film: &str, made: Arc<dyn VideoGenerator>) -> (State, Id, Id) {
        let of = film;
        let mut p = Project::new(ProjectSettings { width: W, height: H, frame_rate: FrameRate::FPS_25, ..Default::default() });
        let generator = |id: &str| MediaSource::VideoGenerator { generator: PluginRef::new(id, Default::default()), width: W, height: H };
        let (film, words) = (p.add_media("Film", generator(of)), p.add_media("Title", generator("rveg.gen.text")));
        let (clip, title) = (p.new_id(), p.new_id());
        let s = Time::from_seconds;
        for e in [VideoEvent::new(title, words, s(1.4), s(3.6)), VideoEvent::new(clip, film, s(1.0), s(5.0))] {
            let id = p.new_id();
            let mut track = VideoTrack::new(id, "V");
            track.add(e);
            p.video_tracks.push(track);
        }
        let mut registry = Registry::builtin();
        registry.video_generators.push(made);
        let mut st = State::new(Document::new(p));
        let mut rt = Runtime::new(Arc::new(registry));
        rt.sync(&st.doc.project);
        st.rt = Arc::new(rt);
        st.cursor = s(2.0);
        (st, clip, title)
    }

    pub fn work(st: &mut State) {
        let (ctx, begun) = (egui::Context::default(), Instant::now());
        poll(st, &ctx);
        while st.crosses.busy() && begun.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(st, &ctx);
        }
        poll(st, &ctx);
        assert!(!st.crosses.busy());
    }

    /// The object at the cursor, as a click on it in the preview says it.
    fn on_it(st: &State) -> [f32; 2] {
        let [x, y] = place((st.cursor - Time::from_seconds(1.0)).seconds() * 25.0);
        [0.5 + (x + 0.012) * H as f32 / W as f32, 0.5 + y - 0.01]
    }

    fn click(st: &mut State, what: &str) {
        let at = on_it(st);
        automate(st, what, at);
    }

    /// How far `thing` strays from the object it was attached to at 2 s, from `from` to `to` seconds,
    /// the bar left out.
    pub fn strays(st: &State, thing: &Thing, from: f64, to: f64) -> f32 {
        let a = place(25.0);
        let mut worst = 0.0f32;
        for f in (from * 25.0) as i64..(to * 25.0) as i64 {
            let i = f - 25;
            if (58..70).contains(&i) {
                continue;
            }
            let (m, b) = (thing.motion(&st.doc.project, &st.rt, Time::from_seconds(f as f64 / 25.0)), place(i as f64));
            let at = m.apply(a);
            worst = worst.max((at[0] - b[0]).hypot(at[1] - b[1]));
        }
        worst
    }

    #[test]
    fn a_title_goes_with_the_object_clicked_in_one_step() {
        let (mut st, clip, title) = shot();
        let (steps, before) = (st.doc.history.len(), st.doc.project.clone());
        st.selection = vec![title];
        click(&mut st, "clip");
        assert!(!st.crosses.is_waiting());
        work(&mut st);
        let thing = Thing::Clip(title);
        assert!(thing.attach(&st.doc.project).is_some());
        let film = &st.doc.project.media[0];
        assert_eq!((film.crosses.len(), st.doc.project.media[1].crosses.len()), (1, 0));
        // All that the title needs, and a second more; it knows when the bar hides the object.
        let c = &film.crosses[0];
        assert!(c.covers(10, 99) && !c.covers(0, 130), "{} {}", c.first, c.last());
        assert!(c.is_seen(30) && !c.is_seen(63) && c.is_seen(75), "{:?}", c.hidden);
        assert!(strays(&st, &thing, 1.4, 5.0) < CLOSE, "{}", strays(&st, &thing, 1.4, 5.0));
        // One step, that takes everything back.
        assert_eq!(st.doc.history.len(), steps + 1);
        // The title made longer: the object is followed on, without a step of its own.
        st.doc.edit("longer", |p| edit::video_event_mut(p, title).unwrap().length = Time::from_seconds(4.5));
        work(&mut st);
        assert!(st.doc.project.media[0].crosses[0].covers(10, 121));
        assert!(strays(&st, &thing, 1.4, 5.9) < CLOSE);
        assert_eq!(st.doc.history.len(), steps + 2);
        // The clip cut in two: both halves still show the same object.
        st.doc.edit("cut", |p| drop(edit::split(p, clip, Time::from_seconds(3.0))));
        work(&mut st);
        assert!(strays(&st, &thing, 1.4, 5.9) < CLOSE);
        for _ in 0..3 {
            st.doc.undo();
        }
        assert_eq!(st.doc.project, before);
    }

    #[test]
    fn a_cross_dragged_back_is_followed_again_from_there() {
        let (mut st, clip, title) = shot();
        st.selection = vec![title];
        click(&mut st, "clip");
        work(&mut st);
        let good = st.doc.project.media[0].crosses[0].clone();
        // It drifted for some reason, from picture 45 on.
        st.doc.edit("drift", |p| {
            let c = &mut p.media[0].crosses[0];
            let path: Vec<Option<Motion>> = (45..=c.last()).map(|i| Some(Motion { x: c.at(i as f64).x + 0.1, ..c.at(i as f64) })).collect();
            c.extend(45, &path[..1], &path);
        });
        let thing = Thing::Clip(title);
        assert!(strays(&st, &thing, 1.4, 5.0) > 0.05);
        let steps = st.doc.history.len();
        st.cursor = Time::from_seconds(1.0 + 48.0 / 25.0);
        let (e, at) = (edit::video_event(&st.doc.project, clip).unwrap().clone(), good.at(48.0));
        correct(&mut st, &e, good.id, 48, [at.x, at.y], "drag");
        work(&mut st);
        let c = st.doc.project.media[0].crosses[0].clone();
        assert_eq!(st.doc.history.len(), steps + 1);
        assert_eq!((c.fixes.contains(&48), c.first, c.last()), (true, good.first, good.last()));
        assert!(strays(&st, &thing, 1.4, 5.0) < CLOSE, "{}", strays(&st, &thing, 1.4, 5.0));
        // Undone while it is followed: nothing comes back to life.
        correct(&mut st, &e, good.id, 48, [at.x + 0.2, at.y], "drag");
        poll(&mut st, &egui::Context::default());
        assert!(st.crosses.busy());
        cancel(&mut st);
        st.doc.undo();
        work(&mut st);
        assert_eq!(st.doc.project.media[0].crosses[0], c);
    }

    #[test]
    fn an_effect_goes_on_the_object_and_the_clip_never_follows_itself() {
        let (mut st, clip, _) = shot();
        let flare = PluginRef::with_defaults(st.rt.registry.info("rveg.fx_lens_flare").expect("a lens flare"));
        st.doc.edit("flare", |p| edit::video_event_mut(p, clip).unwrap().fx.push(flare));
        st.selection = vec![clip];
        click(&mut st, "fx");
        work(&mut st);
        let thing = Thing::Point { host: Host::Clip(clip), fx: 0, point: "center".into() };
        assert!(thing.attach(&st.doc.project).is_some());
        assert!(strays(&st, &thing, 1.0, 5.9) < CLOSE, "{}", strays(&st, &thing, 1.0, 5.9));
        // Its light is on the object.
        let (at, on) = (thing.place(&st.doc.project, &st.rt, st.cursor).unwrap(), place(25.0));
        assert!((at[0] - on[0]).hypot(at[1] - on[1]) < 0.06, "{at:?} {on:?}");
        // The only clip there is itself: its object is only followed.
        let mut st = shot().0;
        st.doc.edit("alone", |p| drop(p.video_tracks.remove(0)));
        st.selection = vec![clip];
        click(&mut st, "clip");
        work(&mut st);
        assert!(edit::video_event(&st.doc.project, clip).unwrap().attach.is_none());
        assert_eq!(st.doc.project.media[0].crosses.len(), 1);
        // Nothing there: it still waits.
        let mut st = shot().0;
        st.cursor = Time::from_seconds(7.0);
        automate(&mut st, "cross", [0.5, 0.5]);
        assert!(st.crosses.is_waiting() && st.doc.project.media[0].crosses.is_empty());
    }

    #[test]
    fn a_second_cross_and_the_way_back_to_keyframes_keep_it_in_place() {
        let (mut st, _, title) = shot();
        st.selection = vec![title];
        click(&mut st, "clip");
        work(&mut st);
        let at = on_it(&st);
        automate(&mut st, "second", [at[0] + 0.025, at[1] + 0.03]);
        work(&mut st);
        let thing = Thing::Clip(title);
        let a = thing.attach(&st.doc.project).unwrap().clone();
        assert!(a.second.is_some() && a.size && a.rotation);
        let m = thing.motion(&st.doc.project, &st.rt, st.cursor);
        assert!(m.x.abs() < 1e-4 && (m.scale - 1.0).abs() < 1e-3 && m.angle.abs() < 0.05, "{m:?}");
        // The object neither grows nor turns: neither does the title.
        let later = thing.motion(&st.doc.project, &st.rt, Time::from_seconds(4.4));
        assert!((later.scale - 1.0).abs() < 0.03 && later.angle.abs() < 2.0, "{later:?}");
        // Then the crosses go away: the title stays where it is.
        let media = a.media;
        act(&mut st, Request::Keys(vec![thing.clone()]));
        assert!(thing.attach(&st.doc.project).is_none());
        assert!(edit::video_event(&st.doc.project, title).unwrap().pan_crop.as_ref().unwrap().frame.keys().len() > 3);
        let kept = st.doc.project.video_tracks.clone();
        act(&mut st, Request::Remove(media, a.cross));
        assert_eq!((st.doc.project.media[0].crosses.len(), &st.doc.project.video_tracks), (1, &kept));
    }

    /// The film, with an effect whose mask has an ellipse as large as the disc, at `beside` it.
    fn masked(beside: [f32; 2]) -> (State, Id, Thing) {
        let (mut st, clip, _) = shot();
        let [x, y] = place(25.0);
        let mut window = rveg_core::window::Window::new(rveg_core::window::WindowKind::Ellipse);
        window.shape = rveg_core::Envelope::constant(rveg_core::window::WindowShape { x: x + beside[0], y: y + beside[1], width: 0.2, height: 0.18, ..Default::default() });
        let mut fx = PluginRef::with_defaults(st.rt.registry.info("rveg.invert").expect("an effect"));
        fx.mask.push(window);
        st.doc.edit("mask", |p| edit::video_event_mut(p, clip).unwrap().fx.push(fx));
        (st, clip, Thing::Mask { host: Host::Clip(clip), fx: 0, window: 0 })
    }

    #[test]
    fn a_window_goes_with_what_it_surrounds() {
        let (mut st, clip, thing) = masked([0.008, -0.006]);
        let (steps, was) = (st.doc.history.len(), thing.window(&st.doc.project).unwrap().clone());
        // One step, that says all of it.
        act(&mut st, Request::Surrounded(thing.clone()));
        work(&mut st);
        assert_eq!(st.doc.history.len(), steps + 1);
        let a = thing.attach(&st.doc.project).expect("attached").clone();
        assert!(a.size && a.rotation && a.second.is_none());
        // It stays where it was put, and looks at as much as it surrounds.
        let now = thing.window(&st.doc.project).unwrap();
        assert_eq!((&now.shape, &now.track), (&was.shape, &None));
        let c = &st.doc.project.media[0].crosses[0];
        assert!(c.sized && (0.06..0.13).contains(&c.look.radius), "{:?}", c.look);
        assert!(strays(&st, &thing, 1.0, 5.9) < 2.0 * CLOSE, "{}", strays(&st, &thing, 1.0, 5.9));
        let m = thing.motion(&st.doc.project, &st.rt, Time::from_seconds(5.5));
        assert!((m.scale - 1.0).abs() < 0.05 && m.angle.abs() < 4.0, "{m:?}");
        // The cross deleted, it stays there.
        act(&mut st, Request::Remove(a.media, a.cross));
        assert!(thing.attach(&st.doc.project).is_none() && thing.window(&st.doc.project).is_some());
        // Out of the picture, there is nothing to follow.
        st.doc.edit("away", |p| {
            let w = &mut edit::video_event_mut(p, clip).unwrap().fx[0].mask[0];
            w.shape.each_value(|s| s.x = 3.0);
        });
        act(&mut st, Request::Surrounded(thing.clone()));
        assert!(thing.attach(&st.doc.project).is_none() && !st.crosses.busy());
    }

    #[test]
    fn the_frame_of_a_clip_goes_with_the_object_clicked() {
        let (mut st, clip, _) = shot();
        st.selection = vec![clip];
        let steps = st.doc.history.len();
        click(&mut st, "frame");
        work(&mut st);
        assert_eq!(st.doc.history.len(), steps + 1);
        let thing = Thing::Frame(clip);
        let a = thing.attach(&st.doc.project).expect("attached").clone();
        assert!(!st.crosses.is_waiting() && a.media == st.doc.project.media[0].id);
        // The object is in the middle of the frame, all along, when there is room.
        let p = &mut st.doc.project.clone();
        let f = edit::video_event_mut(p, clip).unwrap().pan_crop.as_mut().unwrap().follow.as_mut().unwrap();
        (f.smooth, f.inside) = (0.0, false);
        let (e, scene) = (edit::video_event(p, clip).unwrap(), Scene::new(p, &st.rt));
        for k in (0..125).filter(|k| !(58..70).contains(k)) {
            let (rect, _) = scene.framed(e, Time::from_seconds(1.0 + f64::from(k) / 25.0)).unwrap();
            let on = place(f64::from(k));
            let gap = [(rect.center_x as f32 - 320.0) / 360.0 - on[0], (rect.center_y as f32 - 180.0) / 360.0 - on[1]];
            assert!(gap[0].hypot(gap[1]) < 0.02, "{k}: {gap:?}");
        }
        // Another object clicked: it goes with this one instead, and the first cross stays.
        click(&mut st, "frame");
        work(&mut st);
        assert_ne!(thing.attach(&st.doc.project).unwrap().cross, a.cross);
        assert_eq!(st.doc.project.media[0].crosses.len(), 2);
        // Left, it keeps its frame at the cursor.
        let framed = |st: &State| Scene::new(&st.doc.project, &st.rt).framed(edit::video_event(&st.doc.project, clip).unwrap(), st.cursor).unwrap().0;
        let was = framed(&st);
        act(&mut st, Request::Leave(vec![thing.clone()]));
        let now = framed(&st);
        assert!(thing.window(&st.doc.project).is_none() && (was.center_x - now.center_x).abs() < 0.01 && (was.width - now.width).abs() < 0.01, "{was:?} {now:?}");
    }
}
