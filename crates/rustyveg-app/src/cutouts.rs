//! Objects cut out with one click ([`rveg_engine::cutout`]). "Cut out an object" waits for a click in the
//! preview, and shows meanwhile what would be taken under the mouse: a person, a car, a weapon… It then
//! becomes a window of a mask, or of a layer of a color grade, around the object all along the clip.
//!
//! The pictures are looked at by the AI engine ([`crate::cutout_work`]); what it finds enters the project
//! as it goes, and belongs to the step of the gesture that asked for it. A clip made longer has its object
//! followed on by itself.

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
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::cutout::{self, Cutout, Shown};
use rveg_engine::{Id, Project, VideoEvent, edit};
use rveg_video::color::Grade;

use crate::app::{FxTarget, State};
use crate::crosses;
use crate::cutout_work::{self as work, Guess, Heard, Looker, News, Place, Task, Way, shown_at};
use crate::masks::Goal;
use crate::window_overlay::{self, Map};
use crate::{icons, theme};

/// Asked from a panel or a menu, done at the end of the frame.
#[derive(Clone, Debug)]
pub enum Request {
    /// An object is about to be clicked in the preview, for these windows.
    Ask(Goal),
    /// The windows get one that is cut out already.
    Use(Goal, Object),
    /// Followed on, after it was stopped.
    GoOn(Object),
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

/// What is about to be cut out: the engine looks at the picture under the mouse.
struct Asking {
    goal: Goal,
    looker: Looker,
    ready: bool,
    /// What it was asked last.
    asked: Option<(Place, Option<Shown>)>,
    /// What there is where it was asked.
    found: Option<Found>,
    /// How many times a smaller part was asked for (right click), and where the mouse was then.
    turn: usize,
    turned_at: Pos2,
    /// Where the frame being drawn starts.
    from: Option<Pos2>,
    /// The click was made: taken as soon as the engine says what is there.
    taking: Option<(Place, Shown)>,
    /// For the automated checks: a place of the preview, the other corner of a frame drawn from it, and
    /// whether the button is released.
    by_itself: Option<([f32; 2], Option<[f32; 2]>, bool)>,
    texture: Option<egui::TextureHandle>,
}

struct Found {
    place: Place,
    shown: Shown,
    guesses: Vec<Guess>,
    /// The one drawn, and its outline.
    drawn: Option<(usize, Vec<Vec<[f32; 2]>>)>,
}

/// An object to follow over the pictures `from` to `to` of its media.
struct Errand {
    object: Object,
    from: i64,
    to: i64,
}

struct Job {
    object: Object,
    stop: Arc<AtomicBool>,
    rx: Receiver<News>,
    /// Found, not in the project yet: after what is known, and before it.
    found: [Vec<Outline>; 2],
    done: usize,
    total: usize,
    /// How many times it went out of sight.
    lost: usize,
    was_seen: [bool; 2],
    started: Instant,
    noted: Instant,
}

/// The cut-outs' part of the shared state.
#[derive(Default)]
pub struct Cutouts {
    asking: Option<Asking>,
    pub requests: Vec<Request>,
    job: Option<Job>,
    queue: VecDeque<Errand>,
    pub known: Vec<Known>,
    /// What was followed further by itself already: object, first and last pictures needed.
    tried: HashSet<(Id, i64, i64)>,
    /// The state of the project then.
    looked: u64,
    /// The engine and its models are there.
    pub ready: bool,
}

impl Cutouts {
    /// A click on an object is waited for: the preview has the mouse for it.
    pub fn is_waiting(&self) -> bool {
        self.asking.is_some()
    }

    /// For the windows of `goal`.
    pub fn waits_for(&self, goal: Goal) -> bool {
        self.asking.as_ref().is_some_and(|a| a.goal == goal)
    }

    pub fn busy(&self) -> bool {
        let thinking = self.asking.as_ref().is_some_and(|a| a.taking.is_some() || (a.by_itself.is_some() && a.found.is_none()));
        self.job.is_some() || !self.queue.is_empty() || thinking
    }

    pub fn ask(&mut self, r: Request) {
        self.requests.push(r);
    }

    /// How much of `object` is followed, while it is.
    fn progress(&self, object: Object) -> Option<f32> {
        let j = self.job.as_ref().filter(|j| j.object == object)?;
        Some(j.done as f32 / j.total.max(1) as f32)
    }
}

fn cutout_of(p: &Project, o: Object) -> Option<&Cutout> {
    p.media_item(o.media)?.cutouts.iter().find(|c| c.id == o.cutout)
}

fn change(p: &mut Project, o: Object, f: impl FnOnce(&mut Cutout)) {
    if let Some(c) = p.media.iter_mut().find(|m| m.id == o.media).and_then(|m| m.cutouts.iter_mut().find(|c| c.id == o.cutout)) {
        f(c);
    }
}

fn known(p: &Project) -> Vec<Known> {
    let name = |c: &Cutout, i: usize| if c.name.trim().is_empty() { tr!("Object {number}", number = i + 1) } else { c.name.clone() };
    let of = |m: &rveg_engine::MediaItem| m.cutouts.iter().enumerate().map(|(i, c)| Known { object: Object { media: m.id, cutout: c.id }, name: name(c, i), stopped: c.stopped }).collect::<Vec<_>>();
    p.media.iter().flat_map(of).collect()
}

// ---------------------------------------------------------------------------------------------
// Requests and work

/// The keys while an object is waited for, taken before the shortcuts.
pub fn keys(st: &mut State, ctx: &egui::Context) {
    if st.cutouts.is_waiting() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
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
    if st.pick.is_some() || st.masks.drawing.is_some() || st.crosses.is_waiting() {
        st.cutouts.asking = None;
    }
    if st.cutouts.job.is_some() && !st.cutouts.is_waiting() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        stop(st);
    }
    receive(st, ctx);
    let now = st.doc.revision();
    if st.cutouts.looked != now && !st.doc.is_live() {
        st.cutouts.looked = now;
        st.cutouts.ready = work::is_ready(&st.ai.engine);
        let known = known(&st.doc.project);
        if known != st.cutouts.known {
            st.cutouts.known = known;
        }
        if st.cutouts.ready {
            follow_missing(st);
        }
    }
    while st.cutouts.job.is_none()
        && let Some(e) = st.cutouts.queue.pop_front()
    {
        start(st, &e, ctx);
    }
}

/// The step in progress is about to be undone: what is being followed is given up with it.
pub fn cancel(st: &mut State) {
    st.cutouts.queue.clear();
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
        Request::GoOn(object) => {
            st.doc.note(|p| change(p, object, |c| c.stopped = false));
            st.cutouts.tried.retain(|t| t.0 != object.cutout);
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

fn ask(st: &mut State, goal: Goal, ctx: &egui::Context) {
    if !work::is_ready(&st.ai.engine) {
        st.status = missing().to_owned();
        return;
    }
    // It is clicked while the clip is there.
    if let Some(e) = own(goal).and_then(|id| edit::video_event(&st.doc.project, id)) {
        let (id, from, to) = (e.id, e.start, e.end());
        if !st.selection.contains(&id) {
            st.selection = vec![id];
        }
        if st.cursor < from || st.cursor >= to {
            st.set_cursor(from);
        }
    }
    (st.pick, st.masks.drawing) = (None, None);
    st.crosses.give_up();
    st.source.shown = false;
    let looker = Looker::new(st.ai.engine.clone(), ctx.clone());
    st.cutouts.asking = Some(Asking { goal, looker, ready: false, asked: None, found: None, turn: 0, turned_at: Pos2::ZERO, from: None, taking: None, by_itself: None, texture: None });
    st.status = asked().to_owned();
}

fn missing() -> &'static str {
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
fn has_objects(st: &State, media: Id) -> bool {
    crosses::has_objects(&st.doc.project, media) && st.rt.cameras(media).is_empty() && !st.rt.awaits_picture(media)
}

fn stop(st: &mut State) {
    st.cutouts.queue.clear();
    let Some(j) = &st.cutouts.job else { return };
    j.stop.store(true, Ordering::Relaxed);
    let object = j.object;
    st.doc.note(|p| change(p, object, |c| c.stopped = true));
}

/// The objects that something shows, with the clips that show them for it.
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
    out
}

/// An object was just cut out, or a clip made longer: it is followed over what is not known yet.
fn follow_missing(st: &mut State) {
    let mut errands = Vec::new();
    for (object, e, from, to) in used(&st.doc.project) {
        let Some(c) = cutout_of(&st.doc.project, object).filter(|c| !c.stopped) else { continue };
        if !has_objects(st, e.media) || st.rt.video(e.media).is_still() {
            continue;
        }
        let Some((a, b)) = crosses::pictures(st, e, from, to) else { continue };
        let (first, last) = crosses::within(st, e.media, a, b);
        // The first ones that can be known, from the picture where it was shown.
        let first = first.max(c.first.rem_euclid(c.step.max(1))).min(last);
        let far = (crosses::GAP * st.rt.video(e.media).frame_rate().fps()) as i64;
        let known = c.covers(first, last) || first > c.last() + far || last < c.first - far;
        if known || !st.cutouts.tried.insert((object.cutout, first, last)) {
            continue;
        }
        errands.push(Errand { object, from: first, to: last });
    }
    st.cutouts.queue.extend(errands);
}

/// How far `c` is known on each side of the picture where it was shown, and how far it is wanted to
/// know it from picture `from` to `to` (`end`: the last one of the file).
fn ways(c: &Cutout, shown: i64, (from, to): (i64, i64), end: i64) -> [Way; 2] {
    let step = c.step.max(1);
    let up = |n: i64| if n > 0 { (n + step - 1) / step } else { 0 };
    let way = |known: i64, wanted: i64, most: i64| {
        let known = (known / step).max(0) as usize;
        Way { known, wanted: known.max(wanted.min(most / step).max(0) as usize) }
    };
    [way(c.last() - shown, up(to - shown), end - shown), way(shown - c.first, up(shown - from), shown)]
}

fn start(st: &mut State, errand: &Errand, ctx: &egui::Context) {
    let object = errand.object;
    let Some(c) = cutout_of(&st.doc.project, object) else { return };
    let Some(shown) = c.shown.first().cloned() else { return };
    let source = st.rt.video(object.media);
    let (_, end) = crosses::within(st, object.media, 0, i64::MAX);
    let ways = ways(c, shown.picture, (errand.from, errand.to), end);
    let total = ways.iter().map(|w| w.wanted - w.known).sum();
    if total == 0 {
        return;
    }
    let was_seen = [c.is_seen(c.last()), c.is_seen(c.first)];
    let task = Task { source, shown, step: c.step, ways };
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    work::follow(st.ai.engine.clone(), task, stop.clone(), tx, ctx.clone());
    st.status = tr!("Following the object… (Esc stops)").to_owned();
    let now = Instant::now();
    st.cutouts.job = Some(Job { object, stop, rx, found: Default::default(), done: 0, total, lost: 0, was_seen, started: now, noted: now });
}

fn receive(st: &mut State, ctx: &egui::Context) {
    /// How often what is found enters the project, meanwhile: each time, the pictures are drawn again.
    const PACE: Duration = Duration::from_secs(2);
    let Some(mut job) = st.cutouts.job.take() else { return };
    if cutout_of(&st.doc.project, job.object).is_none() {
        job.stop.store(true, Ordering::Relaxed);
        return;
    }
    let over = loop {
        match job.rx.try_recv() {
            Ok(News::Found { ahead, outline }) => {
                let (k, seen) = (usize::from(!ahead), !outline.is_nothing());
                job.lost += usize::from(job.was_seen[k] && !seen);
                job.was_seen[k] = seen;
                job.done += 1;
                job.found[k].push(outline);
            }
            Ok(News::Over(result)) => break Some(result),
            Err(TryRecvError::Empty) => break None,
            Err(TryRecvError::Disconnected) => break Some(Ok(())),
        }
    };
    if (over.is_some() || job.noted.elapsed() > PACE) && job.found.iter().any(|f| !f.is_empty()) && (over.is_some() || !st.doc.is_live()) {
        job.noted = Instant::now();
        let found = std::mem::take(&mut job.found);
        st.doc.note(|p| {
            change(p, job.object, |c| {
                c.extend(true, found[0].iter().cloned());
                c.extend(false, found[1].iter().cloned());
            });
        });
    }
    match over {
        None => {
            st.cutouts.job = Some(job);
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        Some(Ok(())) => {
            let secs = decimal(job.started.elapsed().as_secs_f64(), 1);
            st.status = if job.lost == 0 {
                trn!("Object followed over {n} frame ({secs} s).", "Object followed over {n} frames ({secs} s).", job.done, secs = secs)
            } else {
                trn!("Object followed over {frames} frames ({secs} s), out of sight {n} time.", "Object followed over {frames} frames ({secs} s), out of sight {n} times.", job.lost, frames = job.done, secs = secs)
            };
        }
        Some(Err(rveg_ai::Trouble::Stopped)) => st.status = tr!("The object is followed no further").to_owned(),
        Some(Err(e)) => {
            // Not tried again and again.
            let object = job.object;
            st.doc.note(|p| change(p, object, |c| c.stopped = true));
            st.status = tr!("The AI engine could not follow the object: {error}", error = e);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Over the preview

fn asked() -> &'static str {
    tr!("Click a person or an object to cut it out · Drag a frame around it · Right-click: a part of it only · Esc: cancel")
}

/// The clip whose picture is under `q` for the windows of `goal`, and where in it.
fn under(st: &State, goal: Goal, q: Pos2, img: Rect) -> Option<(VideoEvent, [f32; 2])> {
    let Some(id) = own(goal) else {
        return crosses::clip_under(st, q, img, &[]).filter(|(e, _)| has_objects(st, e.media));
    };
    let e = edit::video_event(&st.doc.project, id).filter(|e| e.start <= st.cursor && st.cursor < e.end() && has_objects(st, e.media))?;
    Some((e.clone(), crosses::inside(st, e, crosses::picture_map(st, e, img).window(q))?))
}

/// While an object is waited for: what is under the mouse, the click, the frame. Returns whether it has
/// the mouse.
pub fn overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) -> bool {
    let Some(mut a) = st.cutouts.asking.take() else { return false };
    if own(a.goal).is_some_and(|id| !st.selection.contains(&id)) {
        return false;
    }
    let resp = ui.interact(area, ui.scope_id().with("object to cut out"), Sense::click_and_drag());
    let painter = ui.painter_at(area);
    if let Some(e) = a.listen() {
        st.status = tr!("The AI engine does not work here: {error}", error = e);
        return false;
    }
    let mut mouse = resp.hover_pos().or(resp.interact_pointer_pos());
    let mut clicked = resp.clicked();
    let mut moving = ui.input(|i| i.pointer.primary_down());
    if resp.drag_started_by(egui::PointerButton::Primary) {
        a.from = ui.input(|i| i.pointer.press_origin()).filter(|q| under(st, a.goal, *q, img).is_some());
    }
    if let Some((at, corner, click)) = a.by_itself {
        let on = |at: [f32; 2]| Some(img.min + vec2(at[0], at[1]) * img.size());
        (mouse, a.from) = corner.map_or((on(at), None), |c| (on(c), on(at)));
        (clicked, moving) = (click && a.taking.is_none(), true);
    }
    if let Some(q) = mouse.filter(|q| resp.secondary_clicked() && img.contains(*q)) {
        (a.turn, a.turned_at) = (a.turn + 1, q);
    }
    if a.turn > 0 && mouse.is_some_and(|q| q.distance(a.turned_at) > 24.0) {
        a.turn = 0;
    }
    // Where it is in the picture of its clip, and what is meant there.
    let at = a.from.or(mouse.filter(|q| img.contains(*q))).and_then(|q| under(st, a.goal, q, img));
    let mut here = None;
    if let Some((e, p)) = &at {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        let place = Place { media: e.media, picture: crosses::picture(st, e) };
        let map = crosses::picture_map(st, e, img);
        let mut shown = shown_at(place.picture, *p);
        if let (Some(from), Some(q)) = (a.from, mouse) {
            let half = 0.5 * work::aspect(st.rt.video(e.media).as_ref());
            let [x, y] = map.window(q);
            shown = Shown { frame: Some([*p, [x.clamp(-half, half), y.clamp(-0.5, 0.5)]]), clicks: Vec::new(), ..shown };
            painter.rect(Rect::from_two_pos(from, q), 0.0, Color32::TRANSPARENT, Stroke::new(1.0, theme::MARK), egui::StrokeKind::Middle);
        }
        if a.taking.is_none() {
            if a.asked.as_ref().is_none_or(|(p, s)| *p != place || s.as_ref() != Some(&shown)) {
                a.asked = Some((place, Some(shown.clone())));
                a.looker.ask(place, st.rt.video(e.media), Some(shown.clone()));
            }
            if clicked || (a.from.is_some() && resp.drag_stopped()) {
                a.taking = Some((place, shown));
            }
        }
        here = Some((place, map, work::aspect(st.rt.video(e.media).as_ref())));
    } else if a.asked.is_none()
        && let Some(e) = own(a.goal).and_then(|id| edit::video_event(&st.doc.project, id)).filter(|e| has_objects(st, e.media))
    {
        // The picture is looked at before the mouse gets there.
        let place = Place { media: e.media, picture: crosses::picture(st, e) };
        a.asked = Some((place, None));
        a.looker.ask(place, st.rt.video(e.media), None);
    } else if clicked && mouse.is_some_and(|q| img.contains(q)) {
        st.status = tr!("No video there: click an object of a clip that was filmed or recorded").to_owned();
    }
    if !moving && !resp.drag_stopped() {
        a.from = None;
    }
    if let Some((place, map, aspect)) = here {
        a.draw(ui.ctx(), &painter, place, &map, aspect);
    }
    let text = if a.ready { asked() } else { tr!("The AI engine is getting ready…") };
    crate::masks::hint(&painter, img.intersect(area), text, area.width() - 24.0);
    if resp.drag_stopped() {
        a.from = None;
    }
    // The engine said what is there: it is taken.
    let done = a.taking.as_ref().is_some_and(|(place, shown)| a.found.as_ref().is_some_and(|f| f.place == *place && f.shown == *shown));
    if done && let (Some((place, shown)), Some(found)) = (a.taking.take(), a.found.take()) {
        let turn = a.turn;
        a.looker.leave();
        take(st, a.goal, place, shown, &found.guesses, turn);
        return true;
    }
    st.cutouts.asking = Some(a);
    true
}

impl Asking {
    /// Takes in what the engine says; why it cannot, if it cannot.
    fn listen(&mut self) -> Option<rveg_ai::Trouble> {
        for h in self.looker.heard() {
            self.ready = true;
            match h {
                Heard::Ready => {}
                Heard::Guessed(place, shown, guesses) => self.found = Some(Found { place, shown, guesses, drawn: None }),
                Heard::Failed(e) => return Some(e),
            }
        }
        None
    }

    /// What would be taken, over the picture `map` leads to.
    fn draw(&mut self, ctx: &egui::Context, painter: &egui::Painter, place: Place, map: &Map, aspect: f32) {
        let Some(f) = self.found.as_mut().filter(|f| f.place == place && !f.guesses.is_empty()) else { return };
        let k = self.turn % f.guesses.len();
        if f.drawn.as_ref().is_none_or(|d| d.0 != k) {
            let mask = &f.guesses[k].mask;
            let color = theme::MARK;
            let pixels = mask.iter().map(|v| Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (110.0 * (0.5 * v + 0.5).clamp(0.0, 1.0)) as u8)).collect();
            let image = egui::ColorImage::new([MASK_SIDE, MASK_SIDE], pixels);
            match &mut self.texture {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("object to cut out", image, egui::TextureOptions::LINEAR)),
            }
            f.drawn = Some((k, Figure::of(&Outline::of(mask), aspect).lines()));
        }
        let (Some(texture), Some((_, lines))) = (&self.texture, &f.drawn) else { return };
        let mut mesh = egui::Mesh::with_texture(texture.id());
        for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            mesh.vertices.push(egui::epaint::Vertex { pos: map.screen([(u - 0.5) * aspect, v - 0.5]), uv: pos2(u, v), color: Color32::WHITE });
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(mesh);
        for line in lines {
            window_overlay::draw_line(painter, line.iter().map(|p| map.screen(*p)).collect(), theme::BRIGHT);
        }
    }
}

/// One of the guesses becomes an object of its media, and a window of `goal` around it.
fn take(st: &mut State, goal: Goal, place: Place, shown: Shown, guesses: &[Guess], turn: usize) {
    let choice = turn % guesses.len().max(1);
    let Some(guess) = guesses.get(choice).filter(|g| g.mask.iter().any(|v| *v > 0.0)) else {
        st.status = tr!("Nothing stands out there: click the middle of the object, or drag a frame around it").to_owned();
        return;
    };
    let (shown, outline) = (Shown { choice, ..shown }, Outline::of(&guess.mask));
    let step = cutout::step(st.rt.video(place.media).frame_rate().fps());
    crate::masks::give(st, goal, n_("Cut out an object"), |p| {
        let id = p.new_id();
        p.media.iter_mut().find(|m| m.id == place.media)?.cutouts.push(Cutout::new(id, shown, step, outline));
        Some(Window::around(Object { media: place.media, cutout: id }))
    });
    st.status = tr!("Cut out: the tracks beneath show around it. Softness and Expand adjust its edge, Invert keeps the rest.").to_owned();
}

/// For the automated checks: the object at `at` in the preview, for the selected clip, or in the frame
/// from there to `corner`, pointed at or clicked.
pub fn automate(st: &mut State, at: [f32; 2], corner: Option<[f32; 2]>, click: bool, ctx: &egui::Context) {
    let Some(id) = st.selection.first().copied() else { return };
    ask(st, Goal::Clip(id), ctx);
    if let Some(a) = &mut st.cutouts.asking {
        a.by_itself = Some((at, corner, click));
    }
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
        if progress.is_some() {
            if ui.button(tr!("Stop")).clicked() {
                cutouts.ask(Request::Stop);
            }
        } else if k.stopped && ui.button(icons::with(icons::REFRESH, tr!("Follow on"))).on_hover_text(tr!("It was stopped before the end: it goes on from there")).clicked() {
            cutouts.ask(Request::GoOn(object));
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

    /// The object clicked at 2 s, in picture 25 of the film; what it is made of is that of a disc.
    fn clicked(st: &mut State, clip: Id) -> Object {
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        let guesses = [0.3, 0.2, 0.1].map(|r| Guess { mask: disc(0.5, 0.5, r) });
        take(st, Goal::Clip(clip), Place { media, picture: 25 }, shown_at(25, [0.0, 0.0]), &guesses, 1);
        let cutout = st.doc.project.media[0].cutouts.last().unwrap().id;
        Object { media, cutout }
    }

    fn windows(st: &State, clip: Id) -> Vec<Object> {
        let fx = &edit::video_event(&st.doc.project, clip).unwrap().fx;
        fx.iter().flat_map(|f| &f.mask).filter(|w| w.kind == WindowKind::Cutout).filter_map(|w| w.object).collect()
    }

    /// What is to be followed, as pictures.
    fn errands(st: &mut State) -> Vec<(i64, i64)> {
        follow_missing(st);
        st.cutouts.queue.drain(..).map(|e| (e.from, e.to)).collect()
    }

    /// The engine found the object over these numbers of outlines, ahead and back.
    fn found(st: &mut State, object: Object, n: [usize; 2], over: Option<Result<(), rveg_ai::Trouble>>) {
        let (tx, rx) = channel();
        for (k, n) in n.into_iter().enumerate() {
            (0..n).for_each(|i| tx.send(News::Found { ahead: k == 0, outline: Outline::of(&disc(0.5, 0.5, if i % 10 == 9 { -1.0 } else { 0.2 })) }).unwrap());
        }
        let now = Instant::now();
        let going = over.is_none();
        if let Some(r) = over {
            tx.send(News::Over(r)).unwrap();
        }
        let started = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        st.cutouts.job = Some(Job { object, stop: Arc::default(), rx, found: Default::default(), done: 0, total: n[0] + n[1], lost: 0, was_seen: [true; 2], started, noted: started });
        receive(st, &egui::Context::default());
        // The other end is gone at the end of this function: the job ended with it, or it goes on.
        assert_eq!(st.cutouts.job.is_some(), going);
        drop(tx);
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
        take(&mut st, Goal::Clip(clip), place, shown_at(25, [0.0, 0.0]), &[Guess { mask: disc(0.5, 0.5, -1.0) }], 0);
        take(&mut st, Goal::Clip(clip), place, shown_at(25, [0.0, 0.0]), &[], 0);
        assert_eq!(st.doc.history.len(), steps);
    }

    #[test]
    fn each_side_is_followed_from_what_is_known_of_it() {
        let outline = Outline::of(&disc(0.5, 0.5, 0.2));
        let mut c = Cutout::new(rveg_core::Id(1), shown_at(101, [0.0, 0.0]), 2, outline.clone());
        let of = |c: &Cutout, from: i64, to: i64, end: i64| ways(c, 101, (from, to), end).map(|w| (w.known, w.wanted));
        assert_eq!(of(&c, 1, 201, 1000), [(0, 50), (0, 50)]);
        // Up to the outline after the last picture; never beyond the file.
        assert_eq!(of(&c, 90, 202, 1000), [(0, 51), (0, 6)]);
        assert_eq!(of(&c, -5, 202, 201), [(0, 50), (0, 50)]);
        // Elsewhere than where it was shown.
        assert_eq!(of(&c, 151, 201, 1000), [(0, 50), (0, 0)]);
        c.extend(true, vec![outline.clone(); 20]);
        c.extend(false, vec![outline; 10]);
        assert_eq!(of(&c, 95, 121, 1000), [(20, 20), (10, 10)]);
        assert_eq!(of(&c, 71, 161, 1000), [(20, 30), (10, 15)]);
    }
}
