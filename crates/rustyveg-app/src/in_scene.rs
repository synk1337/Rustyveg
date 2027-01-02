//! Titles, pictures and videos put in the place a clip was filmed in ([`rveg_engine::filming`]): on the ground, on a
//! wall, standing or in the air, where they stay while the camera goes by.
//!
//! "Place in the scene" first has the camera of the shot worked out, once, on a thread of its own. What is placed then
//! shows under the mouse, lying on what is there ([`pick_overlay`]), and a click leaves it. Once there, it is moved,
//! turned, raised and sized by its handles in the preview ([`overlay`]), or in the Tracking section of the properties
//! ([`place_ui`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, vec2};
use rveg_core::i18n::{decimal, n_, trc};
use rveg_core::space::{Eye, Lens, V3, add, dot, long, sub, times, unit};
use rveg_core::{Time, tr, trn};
use rveg_engine::attached::{Scene, Space};
use rveg_engine::filming::{self, Filming, Ground, Place, Spotted, Stance, Step};
use rveg_engine::vertical::filmed;
use rveg_engine::{Id, Project, Quality, VideoEvent, edit};
use rveg_video::camera::Kind;
use rveg_video::ground::{On, Under};

use crate::app::State;
use crate::crosses;
use crate::window_overlay::Map;
use crate::{icons, theme};

/// Asked from a panel or a menu, done at the end of the frame.
#[derive(Clone, Copy, Debug)]
pub enum Request {
    /// Where this clip goes is about to be clicked in the preview.
    Ask(Id),
    /// The rectangle this clip is on is changed.
    Change(Id, Change),
    /// This clip is back in its own frame.
    Leave(Id),
    /// The camera of a shot goes, with what was put in its place.
    Forget(Id, Id),
}

/// What is changed in what is in a place. All but the first are held by a slider.
#[derive(Clone, Copy, Debug)]
pub enum Change {
    Stand(Stance),
    /// How many times larger than when it was put there.
    Size(f32),
    Turned(f32),
    Raised(f32),
    /// In parts of its own height.
    Above(f32),
    /// How many times further from the camera than where it was put.
    Away(f32),
}

/// What is about to be placed.
struct Waiting {
    clip: Id,
    size: f32,
    /// What it shows, to be drawn under the mouse.
    ghost: Option<Ghost>,
}

struct Ghost {
    /// What the picture was made from.
    of: (u64, Time),
    texture: Option<egui::TextureHandle>,
    part: [f32; 4],
}

/// A camera being worked out.
struct Job {
    media: Id,
    range: (i64, i64),
    /// For what is in the place already, which needs more of the shot.
    more: Option<Id>,
    stop: Arc<AtomicBool>,
    share: Arc<AtomicU32>,
    rx: Receiver<Option<Filming>>,
    started: Instant,
}

impl Job {
    fn share(&self) -> f32 {
        self.share.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

/// What is asked of a shot: the picture it is looked at from, those that are needed, and one in how many of them.
#[derive(Clone, Copy, Debug)]
struct Shot {
    media: Id,
    at: i64,
    range: (i64, i64),
    step: i64,
}

/// The part of the shared state for what is in a scene.
#[derive(Default)]
pub struct InScene {
    waiting: Option<Waiting>,
    pub requests: Vec<Request>,
    job: Option<Job>,
    /// How the next one will stand.
    pub stance: Stance,
    /// The shots nothing could be told of: media, first and last pictures.
    lost: Vec<(Id, i64, i64)>,
    /// What was looked for already for what is in a place: its camera, first and last pictures needed.
    tried: HashSet<(Id, i64, i64)>,
    /// What the clips that are in a place show of their own, by a number.
    shown: HashMap<Id, u64>,
    /// The state of the project then.
    looked: u64,
    /// Just placed while the wheel, which goes on a little by itself, still turned: what is left of it is not for the view.
    rolling: bool,
}

impl InScene {
    /// A click is waited for: the preview has the mouse for it.
    pub fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// The wheel over the preview is for what is about to be placed.
    pub fn has_wheel(&mut self, ctx: &egui::Context) -> bool {
        self.rolling = (self.rolling || self.is_waiting()) && ctx.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO);
        self.rolling || self.is_waiting()
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn ask(&mut self, r: Request) {
        self.requests.push(r);
    }

    pub fn give_up(&mut self) {
        self.waiting = None;
    }

    /// The clip drawn under the mouse: not seen elsewhere meanwhile.
    pub fn set_aside(&self) -> Option<Id> {
        self.waiting.as_ref().filter(|w| w.ghost.is_some()).map(|w| w.clip)
    }
}

// ---------------------------------------------------------------------------------------------
// Requests and work

/// The keys while a place is waited for, taken before the shortcuts.
pub fn keys(st: &mut State, ctx: &egui::Context) {
    if (st.scene.is_waiting() || st.scene.busy()) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        if let Some(j) = st.scene.job.take() {
            j.stop.store(true, Ordering::Relaxed);
        }
        if st.scene.is_waiting() {
            st.scene.give_up();
            st.status = tr!("Nothing is placed").to_owned();
        }
    }
}

/// The step in progress is about to be undone: what was being looked for goes with it.
pub fn cancel(st: &mut State) {
    st.scene.give_up();
    if let Some(j) = st.scene.job.take() {
        j.stop.store(true, Ordering::Relaxed);
    }
}

/// Does what was asked and takes in what was found. Called at the end of each frame of the interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    // One tool at a time has the preview.
    if st.pick.is_some() || st.masks.drawing.is_some() || st.crosses.is_waiting() || st.cutouts.is_waiting() {
        st.scene.give_up();
    }
    for r in std::mem::take(&mut st.scene.requests) {
        act(st, r, ctx);
    }
    receive(st, ctx);
    // What was about to be placed is no more.
    if st.scene.waiting.as_ref().is_some_and(|w| edit::video_event(&st.doc.project, w.clip).is_none_or(|e| st.cursor < e.start || st.cursor >= e.end())) {
        st.scene.give_up();
    }
    let now = st.doc.revision();
    if st.scene.looked != now {
        refit(st);
        if !st.doc.is_live() {
            look_further(st, ctx);
        }
        st.scene.looked = st.doc.revision();
    }
}

fn act(st: &mut State, r: Request, ctx: &egui::Context) {
    match r {
        Request::Ask(clip) => {
            let Some((from, to)) = edit::video_event(&st.doc.project, clip).map(|e| (e.start, e.end())) else { return };
            if st.cursor < from || st.cursor >= to {
                st.set_cursor(from);
            }
            st.crosses.give_up();
            (st.pick, st.masks.drawing) = (None, None);
            st.source.shown = false;
            st.selection = vec![clip];
            // Asked again, a shot that told nothing is looked at again.
            st.scene.lost.clear();
            st.scene.waiting = Some(Waiting { clip, size: 1.0, ghost: None });
            match films(st, clip).first().cloned() {
                Some(e) => {
                    st.status = asked().to_owned();
                    let i = crosses::picture(st, &e);
                    if known(&st.doc.project, e.media, i).is_none() {
                        look_at(st, &e, ctx);
                    }
                }
                None => {
                    st.scene.give_up();
                    st.status = tr!("There is no scene at the cursor: put it where a clip that was filmed is seen").to_owned();
                }
            }
        }
        Request::Change(clip, change) => {
            let Some(eye) = eye_of(st, clip) else { return };
            let by = |p: &mut Place| match change {
                Change::Stand(s) => p.stand(s),
                Change::Size(k) => p.high = p.usual * k,
                Change::Turned(v) => p.turned = v,
                Change::Raised(v) => (p.raised, p.faces) = (v, p.faces && v == 90.0),
                Change::Above(k) => p.above = p.high * k,
                Change::Away(k) => p.away(k, &eye),
            };
            if let Change::Stand(_) = change {
                st.doc.edit(moved(), |p| {
                    filming::change(p, clip, by);
                });
            } else if filming::change(&mut st.doc.project, clip, by) {
                st.live(moved());
            }
        }
        Request::Leave(clip) => {
            let (rt, t) = (st.rt.clone(), st.cursor);
            st.doc.edit(n_("Take out of the scene"), |p| filming::leave(p, &rt, clip, t));
        }
        Request::Forget(media, camera) => {
            let (rt, t) = (st.rt.clone(), st.cursor);
            st.doc.edit(n_("Delete the camera of the scene"), |p| filming::remove(p, &rt, media, camera, t));
        }
    }
}

/// The camera that sees clip `clip` in its scene at the cursor, or else when the shot starts.
fn eye_of(st: &State, clip: Id) -> Option<Eye> {
    let (p, t) = (&st.doc.project, st.cursor);
    let (media, _, place) = filming::place_of(p, clip)?;
    let camera = p.media_item(media)?.filmings.iter().find(|f| f.id == place.filming)?;
    let film = edit::video_event(p, clip).and_then(|e| Scene::new(p, &st.rt).shown_by(media, Space::Whole(e), t));
    let now = film.filter(|f| f.start <= t && t < f.end() && !st.rt.awaits_picture(media)).and_then(|f| camera.eye(crosses::picture(st, f)));
    now.or_else(|| camera.eyes.iter().flatten().next().copied()).map(|(eye, _)| eye)
}

/// The step of the history for what is changed in a scene.
fn moved() -> &'static str {
    n_("Move in the scene")
}

/// The camera known for picture `i` of a media.
fn known(p: &Project, media: Id, i: i64) -> Option<&Filming> {
    filming::of(p.media_item(media)?, i)
}

/// The clips that show a scene at the cursor, the one on top first. What was filmed before what was generated, and before
/// the pictures that are set on it.
fn films(st: &State, but: Id) -> Vec<VideoEvent> {
    let p = &st.doc.project;
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let there = |e: &&VideoEvent| e.id != but && e.start <= st.cursor && st.cursor < e.end() && crosses::has_objects(p, e.media) && !st.rt.awaits_picture(e.media);
    let mut all: Vec<VideoEvent> = p.video_tracks.iter().filter(|t| t.plays(solo) && !rveg_engine::is_matte(p, t.id)).flat_map(|t| t.on().rev().filter(there)).cloned().collect();
    let img = Rect::from_min_size(Pos2::ZERO, vec2(p.settings.width as f32, p.settings.height as f32));
    let covers = |e: &VideoEvent| {
        let (map, edge) = (crosses::picture_map(st, e, img), img.shrink2(img.size() * 0.1));
        [edge.left_top(), edge.right_top(), edge.right_bottom(), edge.left_bottom()].iter().all(|q| crosses::inside(st, e, map.window(*q)).is_some())
    };
    all.sort_by_cached_key(|e| (!filmed(p, e.media), st.rt.video(e.media).is_still() && !covers(e)));
    all
}

/// The one of them under the mouse, and where in its picture.
fn film_under(st: &State, but: Id, q: Pos2, img: Rect) -> Option<(VideoEvent, Map, [f32; 2])> {
    films(st, but).into_iter().find_map(|e| {
        let map = crosses::picture_map(st, &e, img);
        let at = crosses::inside(st, &e, map.window(q))?;
        Some((e, map, at))
    })
}

/// Has the camera of the shot that clip `e` shows at the cursor worked out, for what is about to be placed.
fn look_at(st: &mut State, e: &VideoEvent, ctx: &egui::Context) {
    let Some(clip) = st.scene.waiting.as_ref().map(|w| w.clip) else { return };
    let Some((from, to)) = edit::video_event(&st.doc.project, clip).map(|e| (e.start, e.end())) else { return };
    let i = crosses::picture(st, e);
    let Some(shot) = shot(st, e, i, (from, to)) else { return };
    if st.scene.lost.iter().any(|(m, a, b)| *m == e.media && (*a..=*b).contains(&i)) || st.scene.job.as_ref().is_some_and(|j| j.media == e.media && j.more.is_none()) {
        return;
    }
    start(st, shot, None, ctx);
}

/// What must be looked at for something that is there from `from` to `to`, seen in picture `at` of clip `e`.
fn shot(st: &State, e: &VideoEvent, at: i64, (from, to): (Time, Time)) -> Option<Shot> {
    /// Seconds of the film on each side: how the camera goes is better told by more of it.
    const AROUND: f64 = 2.5;
    let src = st.rt.video(e.media);
    if src.is_still() {
        return Some(Shot { media: e.media, at: 0, range: (0, 0), step: 1 });
    }
    let fps = src.frame_rate().fps();
    let (a, b) = crosses::pictures(st, e, from, to)?;
    let (least, second) = ((AROUND * fps) as i64, fps.ceil() as i64);
    let range = crosses::within(st, e.media, (a - second).min(at - least), (b + second).max(at + least));
    // Filmed at many pictures a second, most of them are not shown: one in some is enough, unless it is slowed down.
    let rate = st.doc.project.settings.frame_rate;
    let (from, to) = (from.max(e.start), to.min(e.end()));
    let pictures: Vec<i64> = (rate.frame_at(from)..rate.frame_at(to)).map(|f| crosses::picture_at(st, e, rate.time_of_frame(f).max(from))).collect();
    let apart = pictures.windows(2).map(|w| (w[1] - w[0]).abs()).min().unwrap_or(1);
    let step = apart.min((fps / 50.0) as i64).max(1);
    Some(Shot { media: e.media, at, range, step })
}

fn start(st: &mut State, shot: Shot, more: Option<Id>, ctx: &egui::Context) {
    /// The part of the work that is done once all the pictures were read.
    const READ: f32 = 0.7;
    if let Some(j) = st.scene.job.take() {
        j.stop.store(true, Ordering::Relaxed);
    }
    let (tx, rx) = channel();
    let (stop, share) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
    let (src, ctx, stopped, told) = (st.rt.video(shot.media), ctx.clone(), stop.clone(), share.clone());
    std::thread::spawn(move || {
        let tell = |s: Step| {
            let now = match s {
                Step::Read(_, part) => READ * part,
                Step::Solve(part) => READ + (1.0 - READ) * part,
            };
            told.store((1000.0 * now) as u32, Ordering::Relaxed);
            ctx.request_repaint();
            !stopped.load(Ordering::Relaxed)
        };
        let _ = tx.send(filming::film(src.as_ref(), Id(0), shot.at, shot.range, shot.step, &tell));
        ctx.request_repaint();
    });
    st.scene.job = Some(Job { media: shot.media, range: shot.range, more, stop, share, rx, started: Instant::now() });
}

fn receive(st: &mut State, ctx: &egui::Context) {
    let Some(job) = &st.scene.job else { return };
    let found = match job.rx.try_recv() {
        Ok(found) => found,
        Err(TryRecvError::Empty) => return ctx.request_repaint(),
        Err(TryRecvError::Disconnected) => None,
    };
    let Some(job) = st.scene.job.take() else { return };
    let Some(found) = found else {
        if job.more.is_none() {
            st.scene.lost.push((job.media, job.range.0, job.range.1));
            st.status = nothing_told().to_owned();
        }
        return;
    };
    if let Some(old) = job.more.and_then(|id| st.doc.project.media_item(job.media)?.filmings.iter().find(|f| f.id == id)) {
        // No longer than what is known: what is there stays as it is.
        if found.first > old.first || found.last() < old.last() || (found.first, found.last()) == (old.first, old.last()) {
            return;
        }
    }
    let secs = decimal(job.started.elapsed().as_secs_f64(), 1);
    st.status = match found.kind {
        Kind::Moves => trn!("The camera is known in {n} frame ({secs} s).", "The camera is known in {n} frames ({secs} s).", found.eyes.len(), secs = secs),
        kind => guessed(kind).to_owned(),
    };
    learn(st, job.media, &found);
}

/// A camera enters the project: found out, it is no step of the history.
fn learn(st: &mut State, media: Id, found: &Filming) {
    let id = Id(st.doc.project.next_id.max(st.doc.baseline().next_id));
    st.doc.note(|p| {
        if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
            filming::learn(m, Filming { id, ..found.clone() });
            p.next_id = p.next_id.max(id.0 + 1);
        }
    });
}

/// A title that is in a scene has other words: its rectangle goes around them.
fn refit(st: &mut State) {
    let now = filming::fitted(&st.doc.project);
    for (clip, print) in &now {
        if st.scene.shown.get(clip).is_none_or(|was| was == print) {
            continue;
        }
        let Some(e) = edit::video_event(&st.doc.project, *clip) else { continue };
        let t = st.cursor.clamp(e.start, (e.end() - Time(1)).max(e.start));
        let Some(part) = filming::shown_of(&st.doc.project, &st.rt, e, t) else { continue };
        // While it is being written, it belongs to the same step.
        if st.doc.is_live() {
            if filming::refit(&mut st.doc.project, *clip, part) {
                st.doc.touch();
            }
        } else if filming::refit(&mut st.doc.project.clone(), *clip, part) {
            st.doc.note(|p| {
                filming::refit(p, *clip, part);
            });
        }
    }
    st.scene.shown = now.into_iter().collect();
}

/// What is in a scene is there for longer than its camera is known: more of the shot is looked at.
fn look_further(st: &mut State, ctx: &egui::Context) {
    if st.scene.job.is_some() {
        return;
    }
    let p = &st.doc.project;
    let mut wanted: Option<(Shot, Id)> = None;
    'all: for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        let Some((media, cross, place)) = filming::place_of(p, e.id) else { continue };
        let Some(m) = p.media_item(media).filter(|_| !st.rt.awaits_picture(media)) else { continue };
        let Some(f) = m.filmings.iter().find(|f| f.id == place.filming) else { continue };
        for film in p.video_tracks.iter().flat_map(|t| &t.events).filter(|x| x.media == media && x.id != e.id) {
            let Some((a, b)) = crosses::pictures(st, film, e.start, e.end()) else { continue };
            let apart = b < f.first || a > f.last();
            if apart || (f.covers(a) && f.covers(b)) || !st.scene.tried.insert((f.id, a, b)) {
                continue;
            }
            let put = crosses::cross_of(p, media, cross).and_then(|c| c.fixes.first().copied()).unwrap_or(f.first).clamp(f.first, f.last());
            if let Some(mut shot) = shot(st, film, put, (e.start, e.end())) {
                shot.range = (shot.range.0.min(f.first), shot.range.1.max(f.last()));
                wanted = Some((shot, f.id));
                break 'all;
            }
        }
    }
    if let Some((shot, id)) = wanted {
        start(st, shot, Some(id), ctx);
    }
}

// ---------------------------------------------------------------------------------------------
// Pointed at

fn asked() -> &'static str {
    tr!("Click where it goes: on the ground, on a wall, in the air · Wheel: size · Right-click: standing, flat, facing the camera · Esc: cancel")
}

fn nothing_told() -> &'static str {
    tr!("How the camera moves could not be told here: too little of what is filmed stays in sight, or nearly all of it moves by itself")
}

/// What is not known when the camera stays where it is.
fn guessed(kind: Kind) -> &'static str {
    match kind {
        Kind::Moves => "",
        Kind::Turns => tr!("The camera only turns here: how far things are is a guess, what is placed stays in its place all the same"),
        Kind::Still => tr!("The camera does not move here: the ground is a guess, what is placed stays in its place all the same"),
    }
}

/// From places of the scene to the preview, and back.
struct View<'a> {
    eye: Eye,
    lens: Lens,
    map: &'a Map,
}

impl View<'_> {
    /// Nearer to the camera than this, it is not on screen.
    const NEAR: f64 = 0.03;

    fn screen(&self, p: V3) -> Option<Pos2> {
        let p = self.eye.from_here(p);
        let at = self.lens.seen(p).filter(|q| p[2] > Self::NEAR && q.iter().all(|v| v.abs() < 20.0))?;
        Some(self.map.screen(at.map(|v| v as f32))).filter(|q| q.is_finite())
    }

    /// Which way the camera looks at `q`.
    fn way(&self, q: Pos2) -> V3 {
        self.eye.out(self.lens.way(self.map.window(q).map(f64::from)))
    }

    /// Where the flat surface through `at`, which looks toward `out`, is seen at `q`.
    fn meets(&self, q: Pos2, at: V3, out: V3) -> Option<V3> {
        let way = self.way(q);
        let d = dot(way, out);
        // Nearly along it, a pixel is a long way.
        let far = dot(sub(at, self.eye.at), out) / d;
        (d.abs() > 0.004 && far > 1e-4 && far < 1e5).then(|| add(self.eye.at, times(way, far)))
    }

    /// How many points something long as 1 takes on screen there.
    fn scale(&self, p: V3) -> f64 {
        let far = self.eye.from_here(p)[2].max(Self::NEAR);
        let unit = (self.map.screen([0.0, 0.5]) - self.map.screen([0.0, -0.5])).length();
        f64::from(unit) * self.lens.focal / far
    }

    fn line(&self, painter: &egui::Painter, a: V3, b: V3, stroke: Stroke) {
        // In parts: some of it may be behind the camera.
        const PARTS: usize = 8;
        let at: Vec<Option<Pos2>> = (0..=PARTS).map(|k| self.screen(add(a, times(sub(b, a), k as f64 / PARTS as f64)))).collect();
        for w in at.windows(2) {
            if let (Some(a), Some(b)) = (w[0], w[1]) {
                painter.line_segment([a, b], stroke);
            }
        }
    }

    /// The same, seen over any picture.
    fn edge(&self, painter: &egui::Painter, a: V3, b: V3, color: Color32, wide: f32) {
        self.line(painter, a, b, Stroke::new(wide + 1.7, Color32::from_black_alpha((color.a() as f32 * 0.45) as u8)));
        self.line(painter, a, b, Stroke::new(wide, color));
    }
}

/// What is on the scene under the mouse, as it will be.
fn ghost_of(st: &State, clip: Id, was: Option<Ghost>, ctx: &egui::Context) -> Option<Ghost> {
    let p = &st.doc.project;
    let e = edit::video_event(p, clip)?;
    let of = (st.doc.revision(), if st.rt.shown(e).is_still() { Time::ZERO } else { st.cursor });
    if let Some(g) = was.filter(|g| g.of == of) {
        return Some(g);
    }
    let (w, h) = (p.settings.width as f32, p.settings.height.max(1) as f32);
    let part = filming::shown_of(p, &st.rt, e, st.cursor).unwrap_or([-0.5 * w / h, -0.5, 0.5 * w / h, 0.5]);
    let alone = VideoEvent { attach: None, opacity: rveg_core::Param::constant(1.0), ..e.clone() };
    let picture = |t: Time| {
        let f = rveg_engine::render_event(p, &st.rt, &alone, t, Quality { clear: true, ..Quality::preview((720.0 / h).min(1.0)) });
        let (fw, fh) = f.size();
        let at = |v: f32, n: u32| (v * fh as f32 + 0.5 * n as f32).round().clamp(0.0, n as f32) as u32;
        let (x0, y0, x1, y1) = (at(part[0], fw), at(part[1], fh), at(part[2], fw), at(part[3], fh));
        let size = [(x1.saturating_sub(x0)).max(1), (y1.saturating_sub(y0)).max(1)];
        let mut seen = false;
        let pixels = (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y))).map(|(x, y)| {
            let c = f.get((x0 + x).min(fw - 1), (y0 + y).min(fh - 1));
            seen |= c.a > 0.1;
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            Color32::from_rgba_premultiplied(byte(c.r), byte(c.g), byte(c.b), byte(c.a))
        }).collect();
        (egui::ColorImage::new(size.map(|v| v as usize), pixels), seen)
    };
    // What comes in little by little shows as it is in the middle.
    let (image, seen) = picture(st.cursor);
    let image = if seen { image } else { picture(e.start + e.length.scale(0.5)).0 };
    Some(Ghost { of, texture: Some(ctx.load_texture("placed in the scene", image, egui::TextureOptions::LINEAR)), part })
}

/// What is placed, as it is seen there.
fn draw_laid(painter: &egui::Painter, tex: egui::TextureId, view: &View, place: &Place, tint: Color32) {
    const SIDE: u32 = 20;
    let mut mesh = egui::Mesh::with_texture(tex);
    let [a, b, _, d] = place.corners(&view.eye);
    let (across, down) = (sub(b, a), sub(d, a));
    let part = |k: u32| f64::from(k) / f64::from(SIDE);
    let at: Vec<Option<Pos2>> = (0..=SIDE).flat_map(|y| (0..=SIDE).map(move |x| (x, y))).map(|(x, y)| view.screen(add(a, add(times(across, part(x)), times(down, part(y)))))).collect();
    for (k, q) in at.iter().enumerate() {
        let (x, y) = (k as u32 % (SIDE + 1), k as u32 / (SIDE + 1));
        mesh.vertices.push(egui::epaint::Vertex { pos: q.unwrap_or_default(), uv: egui::pos2(x as f32 / SIDE as f32, y as f32 / SIDE as f32), color: tint });
    }
    for y in 0..SIDE {
        for x in 0..SIDE {
            let k = y * (SIDE + 1) + x;
            let all = [k, k + 1, k + SIDE + 2, k + SIDE + 1];
            if all.iter().all(|k| at[*k as usize].is_some()) {
                mesh.add_triangle(all[0], all[1], all[2]);
                mesh.add_triangle(all[0], all[2], all[3]);
            }
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// What it is on, in a word.
fn on_what(on: Ground) -> &'static str {
    match on {
        Ground::Level => tr!("On the ground"),
        Ground::Wall => tr!("On a wall"),
        Ground::Slope => tr!("On a slope"),
        Ground::Air => tr!("In the air"),
    }
}

/// While a place is waited for: what is placed shows where the mouse is, and a click leaves it there. Returns whether it has
/// the mouse. `turned`: by how much the wheel was.
pub fn pick_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect, turned: f32) -> bool {
    let Some(mut w) = st.scene.waiting.take() else { return false };
    let resp = ui.interact(area, ui.scope_id().with("place in the scene"), Sense::click());
    let painter = ui.painter_at(area);
    let seen = img.intersect(area);
    let mouse = resp.hover_pos().or(resp.interact_pointer_pos()).filter(|q| img.contains(*q));
    if turned != 0.0 {
        // As the preview comes closer: 1.2 times per notch.
        w.size = (w.size * 1.0045f32.powf(turned)).clamp(0.02, 50.0);
    }
    if resp.secondary_clicked() {
        st.scene.stance = match st.scene.stance {
            Stance::Standing => Stance::Flat,
            Stance::Flat => Stance::Facing,
            Stance::Facing => Stance::Standing,
        };
    }
    let under = mouse.and_then(|q| film_under(st, w.clip, q, img));
    let here = under.as_ref().map(|(e, map, at)| (e, map, *at, crosses::picture(st, e)));
    let camera = here.as_ref().and_then(|(e, _, _, i)| known(&st.doc.project, e.media, *i)).cloned();
    let mut done = None;
    let mut text = asked().to_owned();
    if let Some(j) = st.scene.job.as_ref().filter(|j| j.more.is_none()) {
        text = progress(j);
        w.ghost = None;
    } else if let Some((e, _, _, i)) = here.as_ref().filter(|_| camera.is_none()) {
        // The mouse is on another film, or on another shot.
        w.ghost = None;
        if st.scene.lost.iter().any(|(m, a, b)| *m == e.media && (*a..=*b).contains(i)) {
            text = nothing_told().to_owned();
        } else {
            let e = (*e).clone();
            st.scene.waiting = Some(w);
            look_at(st, &e, ui.ctx());
            return true;
        }
    } else {
        w.ghost = ghost_of(st, w.clip, w.ghost.take(), ui.ctx());
    }
    if let (Some((e, map, at, i)), Some(f), Some(g), Some(q)) = (&here, &camera, &w.ghost, mouse)
        && let Some(eye) = f.eye(*i)
    {
        let src = st.rt.video(e.media);
        let fps = src.frame_rate().fps();
        if let Some(under) = f.under(*i, at.map(f64::from), fps) {
            let (pw, ph) = src.size();
            let there = Spotted { media: e.media, filming: f.id, picture: *i, under, stance: st.scene.stance, size: w.size };
            let place = there.place(&eye, filming::sides(&g.part), f64::from(pw) / f64::from(ph.max(1)));
            let view = View { eye: eye.0, lens: eye.1, map };
            details(&painter, f, *i, map, q);
            target(&painter, &view, &place, &under);
            if let Some(tex) = &g.texture {
                draw_laid(&painter, tex.id(), &view, &place, Color32::from_white_alpha(235));
            }
            outline(&painter, &view, &place, theme::MARK, 1.2);
            theme::tip_at(&painter, q + vec2(16.0, 18.0), on_what(Ground::of(under.on)).to_owned(), theme::BRIGHT);
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            if resp.clicked() {
                done = Some((w.clip, there));
            }
        }
    } else if resp.clicked() && here.is_none() && st.scene.job.is_none() {
        st.status = tr!("No video there: click an object of a clip that was filmed or recorded").to_owned();
    }
    crate::masks::hint(&painter, seen, &text, area.width() - 24.0);
    st.scene.waiting = Some(w);
    modes(ui, st, seen);
    if let Some((clip, there)) = done {
        place(st, clip, &there);
    }
    true
}

fn progress(j: &Job) -> String {
    tr!("Working out how the camera moves: {share}% · Esc: cancel", share = format!("{:.0}", 100.0 * j.share()))
}

/// A clip goes there, in one step.
fn place(st: &mut State, clip: Id, there: &Spotted) {
    let (rt, t) = (st.rt.clone(), st.cursor);
    let mut done = false;
    st.doc.edit(n_("Place in the scene"), |p| done = filming::put(p, &rt, clip, there, t).is_some());
    if done {
        st.scene.give_up();
        st.crosses.show_section();
        st.status = tr!("Placed: it stays there while the camera moves. Its handles in the preview move it, turn it, raise it and size it").to_owned();
    }
}

/// How it stands, in the corner of `seen`, and how large.
fn modes(ui: &mut egui::Ui, st: &mut State, seen: Rect) {
    let plate = ui.painter().add(egui::Shape::Noop);
    let room = Rect::from_min_max(seen.min + vec2(10.0, 10.0), seen.max);
    let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(egui::Layout::left_to_right(egui::Align::Min)));
    bar.spacing_mut().item_spacing = vec2(2.0, 3.0);
    for (stance, icon, text, tip) in [
        (Stance::Standing, icons::UPRIGHT, trc("scene", "Standing"), tr!("Upright: its bottom on the ground, or against the wall")),
        (Stance::Flat, icons::LYING, trc("scene", "Flat"), tr!("Lying on the ground, as if it were painted there")),
        (Stance::Facing, icons::TURNING, trc("scene", "Facing the camera"), facing()),
    ] {
        if theme::switch(&mut bar, icon, text, st.scene.stance == stance).on_hover_text(tip).clicked() {
            st.scene.stance = stance;
        }
    }
    ui.painter().set(plate, egui::Shape::rect_filled(bar.min_rect().expand(3.0), theme::ROUND, Color32::from_black_alpha(190)));
}

/// The details that tell where things are, around the mouse.
fn details(painter: &egui::Painter, f: &Filming, i: i64, map: &Map, q: Pos2) {
    const AROUND: f32 = 130.0;
    for p in f.seen(i) {
        let at = map.screen(p.map(|v| v as f32));
        let near = 1.0 - at.distance(q) / AROUND;
        if near > 0.0 {
            painter.circle_filled(at, 1.6, theme::faded(theme::MARK, 0.8 * near));
        }
    }
}

/// Squares lying on what is under the mouse: they say how it lies.
fn target(painter: &egui::Painter, view: &View, place: &Place, under: &Under) {
    const SQUARES: i32 = 6;
    let [across, down, _] = under.flat(&view.eye).0;
    // As large on screen wherever it is.
    let side = 26.0 / view.scale(under.at).max(1e-6);
    let color = theme::faded(theme::MARK, if place.on == Ground::Air { 0.2 } else { 0.45 });
    let half = 0.5 * f64::from(SQUARES) * side;
    for k in 0..=SQUARES {
        let d = f64::from(k) * side - half;
        for (along, aside) in [(across, down), (down, across)] {
            let middle = add(under.at, times(aside, d));
            view.line(painter, sub(middle, times(along, half)), add(middle, times(along, half)), Stroke::new(1.0, color));
        }
    }
    if under.on == On::Air {
        return;
    }
    let up = add(under.at, times(under.out, 1.6 * side));
    view.edge(painter, under.at, up, theme::MARK, 1.3);
}

fn outline(painter: &egui::Painter, view: &View, place: &Place, color: Color32, wide: f32) {
    let c = place.corners(&view.eye);
    (0..4).for_each(|k| view.edge(painter, c[k], c[(k + 1) % 4], color, wide));
}

// ---------------------------------------------------------------------------------------------
// Over the preview

/// What is taken by the mouse of something that is in a scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Handle {
    Move,
    /// A corner: its size.
    Size(usize),
    Turn,
    Raise,
}

/// Whether what it is on is seen from its side or from beneath, as what floats above the eyes: it cannot be pointed at then.
fn aside(place: &Place, view: &View) -> bool {
    let (_, middle) = place.lies(&view.eye);
    dot(unit(sub(middle, view.eye.at)), place.ground(&view.eye).0[2]) < 0.15
}

/// Where the handles are on screen, for what is seen by `view`.
fn handles(place: &Place, view: &View) -> Vec<(Handle, Pos2)> {
    let (_, middle) = place.lies(&view.eye);
    let corners = place.corners(&view.eye);
    let [_, down, into] = place.ground(&view.eye).0;
    // Away from it, as far as the mouse needs.
    let scale = view.scale(middle).max(1e-6);
    let size = f64::from(place.high.max(0.3 * place.high * place.wide));
    let away = (0.28 * size).clamp(26.0 / scale, 70.0 / scale);
    let base = add(place.spot(), times(into, -f64::from(place.above)));
    let lying = 0.5 * f64::from(place.high) * f64::from(place.raised).to_radians().cos().abs();
    let top = corners.iter().map(|c| -dot(sub(*c, middle), into)).fold(0.0, f64::max);
    let mut all = vec![(Handle::Raise, add(middle, times(into, -(top + away))))];
    if !place.faces {
        all.push((Handle::Turn, add(base, times(down, lying + away))));
    }
    all.extend((0..4).map(|k| (Handle::Size(k), corners[k])));
    // On top of the others: it is what is taken most.
    all.push((Handle::Move, middle));
    let mut all: Vec<(Handle, Pos2)> = all.into_iter().filter_map(|(h, at)| Some((h, view.screen(at)?))).collect();
    // Away from the one that moves it, and lower when what it is on is not seen.
    if let Some(from) = all.last().filter(|h| h.0 == Handle::Move).map(|h| h.1)
        && let Some((_, at)) = all.iter_mut().find(|h| h.0 == Handle::Turn)
    {
        const APART: f32 = 30.0;
        if aside(place, view) {
            let low = corners.iter().filter_map(|c| view.screen(*c)).fold(from.y, |y, c| y.max(c.y));
            *at = Pos2::new(from.x, (low + 16.0).max(from.y + APART));
        } else if at.distance(from) < APART {
            let way = *at - from;
            *at = from + APART * if way.length() > 1.0 { way.normalized() } else { vec2(0.0, 1.0) };
        }
    }
    all
}

/// Changes `place` as handle `handle` goes from `was` to `now` on screen.
fn drag(place: &mut Place, view: &View, handle: Handle, was: Pos2, now: Pos2) {
    let [across, down, into] = place.ground(&view.eye).0;
    let (turn, middle) = place.lies(&view.eye);
    let base = add(place.spot(), times(into, -f64::from(place.above)));
    let between = |at: V3, out: V3| Some((view.meets(was, at, out)?, view.meets(now, at, out)?));
    match handle {
        Handle::Move => {
            // Along what it is on; on nothing, as far from the camera as it is.
            let out = if place.on == Ground::Air { view.eye.out([0.0, 0.0, 1.0]) } else { into };
            if let Some((a, b)) = between(middle, out) {
                place.go(sub(b, a));
            }
        }
        Handle::Size(_) => {
            // Its bottom stays where it is, or its middle when it lies.
            let from = if place.on == Ground::Air || place.raised == 0.0 { middle } else { base };
            let facing = dot(view.way(was), turn.0[2]).abs() > 0.1;
            let k = match between(middle, turn.0[2]).filter(|_| facing) {
                Some((a, b)) => dot(sub(b, from), sub(a, from)) / dot(sub(a, from), sub(a, from)).max(1e-12),
                // Seen from its side: by how far the mouse is from it.
                None => {
                    let Some(at) = view.screen(from) else { return };
                    f64::from(now.distance(at) / was.distance(at).max(1.0))
                }
            };
            place.high = (f64::from(place.high) * k.clamp(0.2, 5.0)) as f32;
        }
        // As if its near side was taken.
        Handle::Turn if aside(place, view) => place.turned = (place.turned - 0.6 * (now.x - was.x) + 180.0).rem_euclid(360.0) - 180.0,
        Handle::Turn => {
            if let Some((a, b)) = between(base, into) {
                let angle = |p: V3| { let d = sub(p, base); dot(d, down).atan2(dot(d, across)) };
                let by = (angle(b) - angle(a)).to_degrees() as f32;
                place.turned = (place.turned + by + 180.0).rem_euclid(360.0) - 180.0;
            }
        }
        Handle::Raise => {
            // The place of the line that goes up which is the nearest to where the mouse looks.
            let along = |q: Pos2| {
                let (way, from) = (view.way(q), sub(view.eye.at, middle));
                let (b, d, e) = (dot(into, way), dot(into, from), dot(way, from));
                let den = 1.0 - b * b;
                (den > 0.003).then(|| (d - b * e) / den)
            };
            if let (Some(a), Some(b)) = (along(was), along(now)) {
                place.above -= (b - a) as f32;
            }
        }
    }
}

/// The selected clip, when it is in a scene: its outline and its handles, over the preview `img`. `tex`: what it shows.
pub fn overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) {
    let painter = ui.painter_at(area);
    if let Some(j) = &st.scene.job {
        crate::masks::hint(&painter, img.intersect(area), &progress(j), area.width() - 24.0);
    }
    let [clip] = st.selection[..] else { return };
    let (p, t) = (&st.doc.project, st.cursor);
    let Some(e) = edit::video_event(p, clip).filter(|e| e.start <= t && t < e.end()) else { return };
    let Some((media, _, place)) = filming::place_of(p, clip) else { return };
    let (mut place, scene) = (place.clone(), Scene::new(p, &st.rt));
    let Some(film) = scene.shown_by(media, Space::Whole(e), t).filter(|f| f.start <= t && t < f.end() && !st.rt.awaits_picture(media)).cloned() else { return };
    let i = crosses::picture(st, &film);
    let Some((eye, lens)) = p.media_item(media).and_then(|m| m.filmings.iter().find(|f| f.id == place.filming)).and_then(|f| f.eye(i)) else { return };
    let map = crosses::picture_map(st, &film, img);
    let view = View { eye, lens, map: &map };
    let through = ui.input(|i| i.modifiers.alt);
    let mut hot = None;
    let all = handles(&place, &view);
    for &(handle, at) in &all {
        let id = ui.scope_id().with(("in the scene", clip, handle));
        let held = ui.ctx().is_being_dragged(id);
        if (through || !area.contains(at)) && !held {
            continue;
        }
        let side = if handle == Handle::Move { 24.0 } else { 18.0 };
        let resp = ui.interact(Rect::from_center_size(at, vec2(side, side)), id, Sense::click_and_drag());
        crate::grip::point(&resp);
        if handle == Handle::Move {
            resp.context_menu(|ui| {
                if let Some(r) = menu_of(ui, clip, &place) {
                    st.scene.ask(r);
                    ui.close();
                }
            });
        }
        if resp.hovered() || held {
            hot = Some(handle);
            ui.ctx().set_cursor_icon(match handle {
                Handle::Move => if held { CursorIcon::Grabbing } else { CursorIcon::Grab },
                Handle::Size(_) => CursorIcon::ResizeNwSe,
                Handle::Turn => CursorIcon::ResizeHorizontal,
                Handle::Raise => CursorIcon::ResizeVertical,
            });
        }
        if resp.dragged_by(egui::PointerButton::Primary)
            && let Some(q) = ui.input(|i| i.pointer.interact_pos())
        {
            // Slowly with Shift.
            let slow = if ui.input(|i| i.modifiers.shift) { 0.2 } else { 1.0 };
            // From where it is rather than from the mouse, which may be beside it.
            let by = crate::grip::by(&resp) * slow;
            let on = ui.input(|i| i.modifiers.command) && handle == Handle::Move;
            let before = place.clone();
            if on {
                // With Ctrl, onto what is under the mouse.
                let fps = st.rt.video(media).frame_rate().fps();
                let at = map.window(q).map(f64::from);
                let camera = st.doc.project.media_item(media).and_then(|m| m.filmings.iter().find(|f| f.id == place.filming));
                if let Some(under) = camera.and_then(|f| f.under(i, at, fps)) {
                    place.onto(&under, &eye);
                }
            } else if by != egui::Vec2::ZERO {
                drag(&mut place, &view, handle, at, at + by);
            }
            if place != before {
                let now = place.clone();
                filming::change(&mut st.doc.project, clip, |p| *p = now);
                st.live(moved());
            }
        }
        if !held {
            resp.on_hover_text(tip_of(handle));
        }
    }
    let color = if hot.is_some() { theme::BRIGHT } else { theme::MARK };
    outline(&painter, &view, &place, color, 1.3);
    let middle = place.lies(&eye).1;
    let [_, down, into] = place.ground(&eye).0;
    let base = add(place.spot(), times(into, -f64::from(place.above)));
    // What is raised: how far above its place it is.
    if place.above.abs() > 1e-3 {
        view.edge(&painter, place.spot(), base, theme::faded(theme::MARK, 0.5), 1.0);
    }
    for (handle, q) in handles(&place, &view) {
        let lit = hot == Some(handle);
        let fill = if lit { Color32::WHITE } else { color };
        let edge = Stroke::new(1.0, Color32::from_black_alpha(190));
        match handle {
            Handle::Move => crosses::mark(&painter, q, color, 9.0),
            Handle::Size(_) => {
                let side = if lit { 10.0 } else { 7.0 };
                painter.rect(Rect::from_center_size(q, vec2(side, side)), 0.5, fill, edge, egui::StrokeKind::Outside);
            }
            Handle::Turn => {
                // A part of the circle it goes around on.
                if let Some(at) = view.meets(q, base, into).filter(|_| !aside(&place, &view)) {
                    let (far, across) = (long(sub(at, base)), place.ground(&eye).0[0]);
                    let arc: Vec<V3> = (-6..=6).map(|k| { let (s, c) = (f64::from(k) * 0.05).sin_cos(); add(base, add(times(down, c * far), times(across, s * far))) }).collect();
                    arc.windows(2).for_each(|w| view.edge(&painter, w[0], w[1], theme::faded(color, 0.8), 1.2));
                } else {
                    painter.line_segment([q - vec2(14.0, 0.0), q + vec2(14.0, 0.0)], Stroke::new(1.2, theme::faded(color, 0.8)));
                }
                painter.circle(q, if lit { 6.0 } else { 4.5 }, fill, edge);
            }
            Handle::Raise => {
                if let Some(from) = view.screen(middle) {
                    painter.line_segment([from + 0.55 * (q - from), q], Stroke::new(1.2, theme::faded(color, 0.8)));
                }
                let r = if lit { 7.0 } else { 5.5 };
                painter.add(egui::Shape::convex_polygon(vec![q + vec2(0.0, -r), q + vec2(r, r * 0.7), q + vec2(-r, r * 0.7)], fill, edge));
            }
        }
    }
}

fn tip_of(handle: Handle) -> &'static str {
    match handle {
        Handle::Move => tr!("Drag it along what it is on. Ctrl: onto what is under the mouse. Shift: slowly. Alt: what is under it. Right-click: more"),
        Handle::Size(_) => tr!("Drag this corner: its size. Shift: slowly"),
        Handle::Turn => tr!("Drag it around: which way it is turned. Shift: slowly"),
        Handle::Raise => tr!("Drag it up or down: how far above the ground it is, or away from the wall. Shift: slowly"),
    }
}

fn menu_of(ui: &mut egui::Ui, clip: Id, place: &Place) -> Option<Request> {
    let mut asked = None;
    for (stance, text, tip) in stances(place.on) {
        if ui.selectable_label(place.stance() == Some(stance), text).on_hover_text(tip).clicked() {
            asked = Some(Request::Change(clip, Change::Stand(stance)));
        }
    }
    ui.separator();
    if ui.button(icons::with(icons::TARGET, tr!("Place it elsewhere…"))).clicked() {
        asked = Some(Request::Ask(clip));
    }
    if ui.button(icons::with(icons::CLOSE, tr!("Take it out of the scene"))).on_hover_text(out()).clicked() {
        asked = Some(Request::Leave(clip));
    }
    asked
}

fn out() -> &'static str {
    tr!("It goes back to its own place in the frame")
}

/// The ways to stand on `on`.
fn stances(on: Ground) -> [(Stance, &'static str, &'static str); 3] {
    let standing = (Stance::Standing, trc("scene", "Standing"), tr!("Upright, its bottom on the ground"));
    let flat = (Stance::Flat, trc("scene", "Flat"), tr!("Lying on the ground, as if it were painted there"));
    let facing = (Stance::Facing, trc("scene", "Facing the camera"), facing());
    match on {
        Ground::Wall => [
            (Stance::Flat, trc("scene", "Against the wall"), tr!("As if it were painted there")),
            (Stance::Standing, trc("scene", "Sticking out"), tr!("Square to the wall, like a shop sign")),
            facing,
        ],
        _ => [standing, flat, facing],
    }
}

fn facing() -> &'static str {
    tr!("Upright, it always turns toward the camera: it can be read from everywhere")
}

// ---------------------------------------------------------------------------------------------
// In the panels and the menus

/// The button, or the menu entry, that puts a clip in the scene of another one. Whether it was chosen.
pub fn button(ui: &mut egui::Ui, scene: &mut InScene, clip: Id, in_menu: bool) -> bool {
    let tip = tr!("In the place another clip was filmed in: on the ground, on a wall, in the air. It stays there while the camera moves, as if it had been filmed");
    let text = tr!("Place in the scene…");
    let text = if in_menu { text.to_owned() } else { icons::with(icons::SCENE, text) };
    let clicked = ui.button(text).on_hover_text(tip).clicked();
    if clicked {
        scene.ask(Request::Ask(clip));
    }
    clicked
}

/// What is in a scene, for the properties of its clip.
pub struct Placed {
    place: Place,
    kind: Kind,
}

impl Placed {
    pub fn of(p: &Project, clip: Id) -> Option<Placed> {
        let (media, _, place) = filming::place_of(p, clip)?;
        let kind = p.media_item(media)?.filmings.iter().find(|f| f.id == place.filming)?.kind;
        Some(Placed { place: place.clone(), kind })
    }
}

/// Its settings.
pub fn place_ui(ui: &mut egui::Ui, scene: &mut InScene, clip: Id, of: &Placed) {
    let p = &of.place;
    let mut asked = None;
    theme::row(ui, tr!("In the scene"), tr!("It stays there while the camera moves. Its handles are in the preview"), |ui| {
        ui.label(on_what(p.on));
        if theme::tool(ui, icons::TARGET, tr!("Place it elsewhere…")).clicked() {
            asked = Some(Request::Ask(clip));
        }
        if theme::tool(ui, icons::CLOSE, format!("{}\n{}", tr!("Take it out of the scene"), out())).clicked() {
            asked = Some(Request::Leave(clip));
        }
    });
    let mut set = |c: Change| asked = Some(Request::Change(clip, c));
    theme::row(ui, trc("scene", "Stands"), "", |ui| {
        theme::flow(ui, |ui| {
            for (stance, text, tip) in stances(p.on) {
                let on = p.stance() == Some(stance);
                if ui.selectable_label(on, text).on_hover_text(tip).clicked() && !on {
                    set(Change::Stand(stance));
                }
            }
        });
    });
    theme::row(ui, tr!("Size"), tr!("100%: as large as when it was placed"), |ui| {
        let mut v = 100.0 * p.high / p.usual.max(1e-6);
        if crate::grip::slider_log(ui, true, &mut v, 5.0..=2000.0, |s| s.suffix(" %").max_decimals(0)).changed() {
            set(Change::Size(v / 100.0));
        }
    });
    if p.on == Ground::Air {
        theme::row(ui, trc("scene", "Distance"), tr!("100%: as far as when it was placed. Further, it moves less when the camera does; it looks as large in this picture"), |ui| {
            let mut v = 100.0 * p.far;
            if crate::grip::slider_log(ui, true, &mut v, 100.0 * Place::AWAY.0..=100.0 * Place::AWAY.1, |s| s.suffix(" %").max_decimals(0)).changed() {
                set(Change::Away(v / 100.0));
            }
        });
    }
    theme::row(ui, tr!("Rotation"), tr!("Which way it is turned on what it is on"), |ui| {
        let mut v = p.turned;
        if crate::grip::slider(ui, &mut v, -180.0..=180.0, |s| s.suffix("°").max_decimals(1)).changed() {
            set(Change::Turned(v));
        }
    });
    theme::row(ui, trc("scene", "Tilt"), tr!("0°: it lies flat; 90°: it stands"), |ui| {
        let mut v = p.raised;
        if crate::grip::slider(ui, &mut v, 0.0..=180.0, |s| s.suffix("°").max_decimals(1)).changed() {
            set(Change::Raised(v));
        }
    });
    theme::row(ui, trc("scene", "Height"), tr!("How far above the ground it is, or away from the wall: 100% is its own height"), |ui| {
        let mut v = 100.0 * p.above / p.high.max(1e-6);
        if crate::grip::slider(ui, &mut v, -200.0..=500.0, |s| s.suffix(" %").max_decimals(0)).changed() {
            set(Change::Above(v / 100.0));
        }
    });
    if of.kind != Kind::Moves {
        ui.label(theme::note(guessed(of.kind)));
    }
    scene.requests.extend(asked);
}

/// A camera known for a clip, in its properties: its pictures, and what is in its scene.
pub struct Known {
    media: Id,
    id: Id,
    pictures: usize,
    kind: Kind,
    holds: usize,
}

impl Known {
    pub fn all(p: &Project, media: Id) -> Vec<Known> {
        let Some(m) = p.media_item(media) else { return Vec::new() };
        let holds = |id: Id| m.crosses.iter().filter(|c| c.place.as_ref().is_some_and(|x| x.filming == id) && !rveg_engine::attaching::held(p, media, c.id).is_empty()).count();
        m.filmings.iter().map(|f| Known { media, id: f.id, pictures: f.eyes.iter().flatten().count(), kind: f.kind, holds: holds(f.id) }).collect()
    }
}

pub fn known_ui(ui: &mut egui::Ui, scene: &mut InScene, k: &Known) {
    let mut asked = None;
    ui.push_id(("camera of the scene", k.id), |ui| {
        theme::heading(ui, false, |ui| {
            let text = theme::heading_name(ui, theme::strong(icons::with(icons::SCENE, tr!("Camera of the scene"))), 1);
            text.on_hover_text(match k.kind {
                Kind::Moves => tr!("How the camera moved was worked out from the picture: titles and pictures can be placed in the scene"),
                kind => guessed(kind),
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tip = format!("{}\n{}", tr!("Delete the camera of the scene"), tr!("What was placed in the scene goes back to its own place in the frame"));
                if theme::tool(ui, icons::TRASH, tip).clicked() {
                    asked = Some(Request::Forget(k.media, k.id));
                }
            });
        });
        let note = trn!("Known in {n} frame", "Known in {n} frames", k.pictures);
        let note = if k.holds > 0 { format!("{note} · {}", trn!("{n} clip in the scene", "{n} clips in the scene", k.holds)) } else { note };
        ui.label(theme::note(note));
        ui.add_space(4.0);
    });
    scene.requests.extend(asked);
}

/// For the captures: `what` (standing, flat, facing; "wait": it is only pointed at) is how the selected clip goes at `at` in
/// the frame (0..1), `size` times as large as usual. Without the camera, it is worked out first: `false`.
pub fn automate(st: &mut State, what: &str, at: [f32; 2], size: f32, ctx: &egui::Context) -> bool {
    let Some(clip) = st.selection.first().copied() else { return true };
    st.scene.stance = match what {
        "flat" => Stance::Flat,
        "facing" => Stance::Facing,
        _ => Stance::Standing,
    };
    if !st.scene.is_waiting() {
        act(st, Request::Ask(clip), ctx);
    }
    let img = Rect::from_min_size(Pos2::ZERO, vec2(st.doc.project.settings.width as f32, st.doc.project.settings.height as f32));
    let q = img.min + vec2(at[0], at[1]) * img.size();
    let Some((e, _, at)) = film_under(st, clip, q, img) else { return !st.scene.busy() };
    let i = crosses::picture(st, &e);
    let Some(f) = known(&st.doc.project, e.media, i) else { return !st.scene.busy() };
    let (id, under) = (f.id, f.under(i, at.map(f64::from), st.rt.video(e.media).frame_rate().fps()));
    if let (Some(under), true) = (under, what != "wait") {
        place(st, clip, &Spotted { media: e.media, filming: id, picture: i, under, stance: st.scene.stance, size });
    }
    true
}

/// What the robot of the bench does here: a clip goes somewhere in the scene, or is about to.
pub fn anything(st: &mut State, n: usize, ctx: &egui::Context) {
    let clips: Vec<Id> = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
    let Some(clip) = n.checked_rem(clips.len()).map(|i| clips[i]) else { return };
    st.selection = vec![clip];
    let part = |k: u32| ((n >> k) % 100) as f32 / 100.0;
    let what = ["wait", "standing", "flat", "facing"][(n >> 40) % 4];
    automate(st, what, [part(8), part(16)], 0.3 + 3.0 * part(24), ctx);
}

#[cfg(test)]
mod tests {
    use eframe::egui::pos2;
    use rveg_core::space::Turn;
    use rveg_core::{FrameRate, Params, PluginInfo};
    use rveg_video::camera::Camera;
    use rveg_video::{Frame, Rgba, VideoGenerator, VideoSource};

    use super::*;
    use crate::crosses::tests::{H, W, shot_of};

    /// A street filmed on foot: its ground at 0 and its walls, for two seconds and a half.
    #[derive(Debug)]
    struct Street;

    const COUNT: i64 = 62;

    fn truth(i: f64) -> (Eye, Lens) {
        let turn = Turn::around([0.0, (5.0 * (0.06 * i).sin()).to_radians(), 0.0]).then(&Turn::around([(12.0 + (0.3 * i).sin()).to_radians(), 0.0, 0.0]));
        (Eye { turn, at: [0.02 * i - 0.5, -1.6 + 0.02 * (0.4 * i).sin(), 0.09 * i] }, Lens { focal: 0.9, bend: 0.0 })
    }

    impl VideoSource for Street {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(FrameRate::FPS_25.time_of_frame(COUNT))
        }
        fn frame(&self, i: i64) -> Frame {
            let cell = |a: f64, b: f64, k: f64| {
                let n = ((a * k).floor() * 12.9898 + (b * k).floor() * 78.233 + k).sin() * 43758.5453;
                n - n.floor()
            };
            let (eye, lens) = truth(i as f64);
            let seen = |x: f64, y: f64| {
                let way = eye.out(lens.way([(x - 0.5 * f64::from(W)) / f64::from(H), (y - 0.5 * f64::from(H)) / f64::from(H)]));
                let to = |k: usize, at: f64| Some((at - eye.at[k]) / way[k]).filter(|t| *t > 1e-6).unwrap_or(f64::MAX);
                let hits = [(to(1, 0.0), 0), (to(0, -3.0), 1), (to(0, 3.0), 2), (to(2, 40.0), 3)];
                let (t, side) = hits.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
                let p = add(eye.at, times(way, t));
                let (u, v) = match side { 0 => (p[0], p[2]), 1 | 2 => (p[2], p[1]), _ => (p[0], p[1]) };
                if side > 0 && p[1] < -5.0 { 0.9 } else { 0.25 + 0.3 * cell(u, v, 3.0) + 0.2 * cell(u + 9.0, v, 9.0) * (8.0 / t).min(1.0) + 0.05 * f64::from(side) }
            };
            // As a lens sees it: no pixel is all in a cell, or all out of it.
            const PARTS: u32 = 3;
            Frame::from_fn(W, H, |x, y| {
                let part = |k: u32| (f64::from(k) + 0.5) / f64::from(PARTS);
                let l = (0..PARTS * PARTS).map(|k| seen(f64::from(x) + part(k % PARTS), f64::from(y) + part(k / PARTS))).sum::<f64>() / f64::from(PARTS * PARTS);
                Rgba::rgb(l as f32, l as f32, l as f32)
            })
        }
    }

    #[derive(Debug)]
    struct StreetGenerator;

    static STREET: PluginInfo = PluginInfo { id: "test.street", name: "Street", category: "Test", params: &[] };

    impl VideoGenerator for StreetGenerator {
        fn info(&self) -> &'static PluginInfo {
            &STREET
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn VideoSource> {
            Arc::new(Street)
        }
    }

    /// The street from 1 s on; above it, a title selected, from 1.4 s on. The cursor is at 2 s.
    fn shot() -> (State, Id, Id) {
        let (mut st, clip, title) = shot_of("test.street", Arc::new(StreetGenerator));
        for id in [clip, title] {
            let from = edit::video_event(&st.doc.project, id).unwrap().start;
            edit::video_event_mut(&mut st.doc.project, id).unwrap().length = Time::from_seconds(3.4) - from;
        }
        st.doc = rveg_engine::Document::new(st.doc.project.clone());
        st.selection = vec![title];
        (st, clip, title)
    }

    /// The same, its camera known.
    fn known_shot() -> (State, Id, Id) {
        let (mut st, clip, title) = shot();
        let eyes = (0..COUNT).map(|i| Some(truth(i as f64))).collect();
        let spots = (0..40).map(|k| rveg_video::camera::Spot { at: [f64::from(k % 5) - 2.0, 0.0, 3.0 + f64::from(k / 5)], first: 0, end: COUNT as usize }).collect();
        let found = Filming::new(Id(0), 0, Camera { kind: Kind::Moves, eyes, zooms: false, spots, off: 0.0 });
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        learn(&mut st, media, &found);
        (st, clip, title)
    }

    const IMG: Rect = Rect { min: pos2(40.0, 30.0), max: pos2(40.0 + W as f32 * 1.5, 30.0 + H as f32 * 1.5) };

    fn on_screen(p: [f64; 2]) -> Pos2 {
        IMG.center() + vec2(p[0] as f32, p[1] as f32) * IMG.height()
    }

    /// The preview, and the mouse over it.
    struct Hand {
        ctx: egui::Context,
        time: f64,
        held: egui::Modifiers,
    }

    impl Hand {
        fn new() -> Hand {
            let ctx = egui::Context::default();
            crate::grip::install(&ctx, false);
            Hand { ctx, time: 0.0, held: Default::default() }
        }

        fn frame(&mut self, st: &mut State, mut events: Vec<egui::Event>, turned: f32) {
            self.time += 0.05;
            let area = IMG.expand(25.0);
            events.insert(0, egui::Event::ModifiersChanged(self.held));
            let input = egui::RawInput { screen_rect: Some(area.expand(5.0)), time: Some(self.time), events, ..Default::default() };
            let _ = self.ctx.clone().run_ui(input, |ui| {
                keys(st, ui.ctx());
                if !pick_overlay(ui, st, IMG, area, turned) {
                    overlay(ui, st, IMG, area);
                }
                if let Some(label) = st.live_label.take_if(|_| !ui.input(|i| i.pointer.any_down())) {
                    st.doc.checkpoint(label);
                }
            });
            poll(st, &self.ctx.clone());
        }

        fn to(&mut self, st: &mut State, q: Pos2) {
            self.frame(st, vec![egui::Event::PointerMoved(q)], 0.0);
        }

        fn button(&mut self, st: &mut State, pos: Pos2, button: egui::PointerButton, pressed: bool) {
            self.to(st, pos);
            self.frame(st, vec![egui::Event::PointerButton { pos, button, pressed, modifiers: self.held }], 0.0);
        }

        fn click(&mut self, st: &mut State, q: Pos2, button: egui::PointerButton) {
            self.button(st, q, button, true);
            self.button(st, q, button, false);
        }

        fn drag(&mut self, st: &mut State, a: Pos2, b: Pos2) {
            self.button(st, a, egui::PointerButton::Primary, true);
            for k in 1..=6 {
                self.to(st, a + (b - a) * (k as f32 / 6.0));
            }
            self.button(st, b, egui::PointerButton::Primary, false);
            self.frame(st, Vec::new(), 0.0);
        }

        fn work(&mut self, st: &mut State) {
            let begun = Instant::now();
            while st.scene.busy() && begun.elapsed().as_secs() < 90 {
                std::thread::sleep(std::time::Duration::from_millis(5));
                self.frame(st, Vec::new(), 0.0);
            }
            assert!(!st.scene.busy());
        }
    }

    /// Where a place of the street is on screen, at the cursor.
    fn street(p: V3) -> Pos2 {
        let (eye, lens) = truth(25.0);
        on_screen(lens.seen(eye.from_here(p)).unwrap())
    }

    fn place_of(st: &State, clip: Id) -> Place {
        filming::place_of(&st.doc.project, clip).expect("in the scene").2.clone()
    }

    fn handle(st: &State, clip: Id, film: Id, which: Handle) -> Pos2 {
        let e = edit::video_event(&st.doc.project, film).unwrap();
        let map = crosses::picture_map(st, e, IMG);
        let i = crosses::picture(st, e);
        let (eye, lens) = known(&st.doc.project, e.media, i).unwrap().eye(i).unwrap();
        let view = View { eye, lens, map: &map };
        handles(&place_of(st, clip), &view).into_iter().find(|h| h.0 == which).expect("on screen").1
    }

    #[test]
    fn a_title_is_placed_in_one_step_once_the_camera_is_known() {
        let (mut st, clip, title) = shot();
        let (steps, mut hand) = (st.doc.history.len(), Hand::new());
        let q = street([0.5, 0.0, 6.0]);
        st.scene.ask(Request::Ask(title));
        hand.to(&mut st, q);
        hand.to(&mut st, q);
        assert!(st.scene.is_waiting() && st.scene.busy() && st.scene.set_aside().is_none());
        // Clicked too soon, nothing happens.
        hand.click(&mut st, q, egui::PointerButton::Primary);
        assert!(st.scene.is_waiting() && filming::place_of(&st.doc.project, title).is_none());
        hand.work(&mut st);
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        let f = known(&st.doc.project, media, 25).expect("the camera");
        assert!(f.kind == Kind::Moves && f.first == 0 && f.last() == COUNT - 1 && f.ground, "{:?} {} {}", f.kind, f.first, f.last());
        assert!(st.doc.history.len() == steps && st.scene.is_waiting(), "found out: no step");
        hand.to(&mut st, q);
        assert_eq!(st.scene.set_aside(), Some(title));
        hand.click(&mut st, q, egui::PointerButton::Primary);
        assert!(!st.scene.is_waiting() && st.doc.history.len() == steps + 1);
        let p = place_of(&st, title);
        assert!(p.on == Ground::Level && p.stance() == Some(Stance::Standing) && p.high == p.usual, "{p:?}");
        // It is on the ground where it was clicked, all along.
        let (scene, e) = (Scene::new(&st.doc.project, &st.rt), edit::video_event(&st.doc.project, title).unwrap());
        for i in [2, 12, 20, 25, 30, 35, 40, 45, 50, 55] {
            let foot = scene.laid(e, Time::from_seconds(1.0 + (i as f64 + 0.5) / 25.0)).and_then(|l| l.place([0.5, 1.0])).expect("seen");
            let (eye, lens) = truth(i as f64);
            let wanted = lens.seen(eye.from_here([0.5, 0.0, 6.0])).unwrap();
            assert!((foot[0] - wanted[0]).hypot(foot[1] - wanted[1]) < if i < 50 { 0.0012 } else { 0.004 }, "{i}: {foot:?} {wanted:?}");
        }
        st.doc.undo();
        assert!(filming::place_of(&st.doc.project, title).is_none() && known(&st.doc.project, media, 25).is_some(), "the camera stays known");
    }

    #[test]
    fn the_wheel_and_the_right_button_say_how_it_will_be() {
        let (mut st, _, title) = known_shot();
        let (mut hand, q) = (Hand::new(), street([-0.4, 0.0, 5.0]));
        st.scene.ask(Request::Ask(title));
        hand.to(&mut st, q);
        hand.frame(&mut st, Vec::new(), 200.0);
        hand.click(&mut st, q, egui::PointerButton::Secondary);
        assert!(st.scene.stance == Stance::Flat && st.scene.is_waiting());
        hand.click(&mut st, q, egui::PointerButton::Primary);
        let p = place_of(&st, title);
        assert!(p.stance() == Some(Stance::Flat) && p.high == p.usual, "{p:?}");
        // Without the wheel, it is smaller.
        st.scene.ask(Request::Ask(title));
        hand.to(&mut st, q);
        hand.click(&mut st, q, egui::PointerButton::Primary);
        let k = p.high / place_of(&st, title).high;
        assert!((k - 1.0045f32.powf(200.0)).abs() < 1e-3, "{k}");
        // Escape: nothing is placed.
        st.scene.ask(Request::Ask(title));
        hand.to(&mut st, q);
        let steps = st.doc.history.len();
        hand.frame(&mut st, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }], 0.0);
        assert!(!st.scene.is_waiting() && st.doc.history.len() == steps);
    }

    #[test]
    fn its_handles_move_it_turn_it_raise_it_and_size_it() {
        let (mut st, clip, title) = known_shot();
        let (mut hand, q) = (Hand::new(), street([0.0, 0.0, 5.0]));
        st.scene.ask(Request::Ask(title));
        hand.to(&mut st, q);
        hand.click(&mut st, q, egui::PointerButton::Primary);
        hand.to(&mut st, q);
        let first = place_of(&st, title);
        let steps = st.doc.history.len();
        // Moved: it stays on the ground, its middle is under the mouse.
        let from = handle(&st, title, clip, Handle::Move);
        let to = from + vec2(70.0, 25.0);
        hand.drag(&mut st, from, to);
        let moved = place_of(&st, title);
        assert!(moved.at[1].abs() < 1e-3 && moved.at[0] > first.at[0] + 0.2 && moved.at[2] < first.at[2] - 0.2, "{moved:?}");
        assert!(handle(&st, title, clip, Handle::Move).distance(to) < 1.5);
        assert_eq!(st.doc.history.len(), steps + 1);
        // A pixel moves it at once.
        let from = handle(&st, title, clip, Handle::Move);
        hand.button(&mut st, from, egui::PointerButton::Primary, true);
        hand.to(&mut st, from + vec2(1.0, 0.0));
        (0..6).for_each(|_| hand.frame(&mut st, Vec::new(), 0.0));
        assert!(place_of(&st, title).at != moved.at);
        hand.button(&mut st, from, egui::PointerButton::Primary, false);
        // Sized: the corner is under the mouse, its bottom where it was.
        let (from, was) = (handle(&st, title, clip, Handle::Size(1)), place_of(&st, title));
        let to = from + vec2(40.0, -12.0);
        hand.drag(&mut st, from, to);
        let sized = place_of(&st, title);
        assert!(sized.high > 1.1 * was.high && sized.at == was.at && sized.wide == was.wide && handle(&st, title, clip, Handle::Size(1)).distance(to) < 12.0, "{sized:?}");
        // Raised, then turned.
        let from = handle(&st, title, clip, Handle::Raise);
        hand.drag(&mut st, from, from - vec2(0.0, 60.0));
        let raised = place_of(&st, title);
        assert!(raised.above > 0.1 && raised.at == sized.at && handle(&st, title, clip, Handle::Raise).distance(from - vec2(0.0, 60.0)) < 4.0, "{raised:?}");
        let from = handle(&st, title, clip, Handle::Turn);
        hand.drag(&mut st, from, from + vec2(25.0, -4.0));
        let turned = place_of(&st, title);
        assert!(turned.turned.abs() > 5.0 && turned.at == raised.at && handle(&st, title, clip, Handle::Turn).distance(from + vec2(25.0, -4.0)) < 12.0, "{turned:?}");
        // With Ctrl, onto what is under the mouse, as large.
        hand.held = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
        let from = handle(&st, title, clip, Handle::Move);
        hand.drag(&mut st, from, street([-1.0, 0.0, 6.5]));
        let there = place_of(&st, title);
        // Places are told from beneath the camera of the first picture, which was half a meter on the left.
        assert!((there.at[0] + 0.5).abs() < 0.15 && (there.at[2] - 6.5).abs() < 0.3 && there.above == 0.0 && there.high == turned.high, "{there:?}");
    }

    #[test]
    fn its_settings_change_it_and_it_leaves_the_scene_in_a_step() {
        let (mut st, clip, title) = known_shot();
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        let ctx = egui::Context::default();
        automate(&mut st, "standing", [0.5, 0.75], 1.0, &ctx);
        let was = place_of(&st, title);
        let steps = st.doc.history.len();
        for c in [Change::Size(2.0), Change::Turned(30.0), Change::Above(0.5)] {
            act(&mut st, Request::Change(title, c), &ctx);
            st.doc.checkpoint(moved());
        }
        let p = place_of(&st, title);
        assert!(p.high == 2.0 * was.usual && p.turned == 30.0 && p.above == 0.5 * p.high && st.doc.history.len() == steps + 3);
        act(&mut st, Request::Change(title, Change::Stand(Stance::Facing)), &ctx);
        assert!(place_of(&st, title).faces);
        act(&mut st, Request::Leave(title), &ctx);
        assert!(edit::video_event(&st.doc.project, title).unwrap().attach.is_none() && st.doc.project.media_item(media).unwrap().crosses.is_empty());
        st.doc.undo();
        assert!(place_of(&st, title).faces);
        // Without its camera, nothing is in the scene.
        let camera = place_of(&st, title).filming;
        act(&mut st, Request::Forget(media, camera), &ctx);
        assert!(filming::place_of(&st.doc.project, title).is_none() && st.doc.project.media_item(media).unwrap().filmings.is_empty());
    }

    #[test]
    fn a_title_that_is_written_again_keeps_the_size_of_its_letters() {
        let (mut st, _, title) = known_shot();
        let ctx = egui::Context::default();
        automate(&mut st, "standing", [0.5, 0.75], 1.0, &ctx);
        poll(&mut st, &ctx);
        let was = place_of(&st, title);
        let media = edit::video_event(&st.doc.project, title).unwrap().media;
        let steps = st.doc.history.len();
        st.doc.edit("Text", |p| {
            if let Some(rveg_engine::MediaSource::VideoGenerator { generator, .. }) = p.media.iter_mut().find(|m| m.id == media).map(|m| &mut m.source) {
                generator.params.insert("text".into(), "A MUCH LONGER TITLE THAN IT WAS".into());
            }
        });
        st.sync_runtime();
        poll(&mut st, &ctx);
        let now = place_of(&st, title);
        assert!(now.wide > 1.8 * was.wide && (now.high / was.high - 1.0).abs() < 0.1 && now.at == was.at, "{was:?} {now:?}");
        assert_eq!(st.doc.history.len(), steps + 1, "it belongs to the same step");
    }

    #[test]
    fn what_is_there_longer_has_more_of_the_shot_looked_at() {
        let (mut st, clip, title) = known_shot();
        let media = edit::video_event(&st.doc.project, clip).unwrap().media;
        // Known until its 40th picture only.
        st.doc.note(|p| {
            let f = &mut p.media.iter_mut().find(|m| m.id == media).unwrap().filmings[0];
            f.eyes = Arc::new(f.eyes[..40].to_vec());
        });
        st.doc.edit("Shorter", |p| edit::video_event_mut(p, title).unwrap().length = Time::from_seconds(0.9));
        let ctx = egui::Context::default();
        automate(&mut st, "standing", [0.5, 0.75], 1.0, &ctx);
        poll(&mut st, &ctx);
        assert!(!st.scene.busy());
        let (camera, steps) = (place_of(&st, title).filming, st.doc.history.len());
        st.doc.edit("Longer", |p| edit::video_event_mut(p, title).unwrap().length = Time::from_seconds(2.0));
        let mut hand = Hand::new();
        hand.frame(&mut st, Vec::new(), 0.0);
        assert!(st.scene.busy());
        hand.work(&mut st);
        let f = known(&st.doc.project, media, 55).expect("looked at further");
        assert!(f.id != camera && place_of(&st, title).filming == f.id && f.first == 0 && st.doc.history.len() == steps + 1);
        // Where it was put, it is still seen there.
        let (scene, e) = (Scene::new(&st.doc.project, &st.rt), edit::video_event(&st.doc.project, title).unwrap());
        let foot = scene.laid(e, st.cursor).and_then(|l| l.place([0.5, 1.0])).expect("seen");
        assert!(foot[0].abs() < 0.01 && (foot[1] - 0.25).abs() < 0.01, "{foot:?}");
    }
}
