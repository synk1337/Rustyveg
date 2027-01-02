//! The window of the earlier versions (File > Earlier versions): on the left when they were kept,
//! each with its picture and what was done in it; on the right the one chosen, compared with the
//! montage of now or with the version before: the same instant in both, both timelines with what
//! differs in color, and the list of it.
//!
//! Nothing here waits for a file: the versions are read, compared and drawn on threads, and what they
//! find comes back through a channel. A project is as heavy as it is, and there may be a hundred of them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Time, tr, trn};
use rveg_engine::changes::{self, Changes, What};
use rveg_engine::document::View;
use rveg_engine::{Id, Project, Quality, Runtime, plan_frame, timelines};
use rveg_video::png;

use crate::app::State;
use crate::autosave::{self, Autosaves};
use crate::sound_library::length_text;
use crate::versions::{self, Eye, Source, Version, Why};
use crate::{changes_ui, gpu, icons, theme, timelines_ui};

/// Minutes between two versions, as offered.
const MINUTES: [u32; 6] = [1, 2, 5, 10, 15, 30];

/// The list: its width, a version, the picture of one.
const LIST: f32 = 348.0;
const ROW: f32 = 64.0;
const PICTURE: Vec2 = vec2(96.0, 54.0);
/// The largest picture that is read back: ours are far smaller.
const MOST: usize = 4_000_000;

/// What the chosen version is compared with.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
enum Against {
    /// The montage of now: what was done since, and what going back would undo.
    Now,
    /// The version before it: what was done in it.
    Before,
    /// Another one, chosen in the list.
    That,
}

/// What was done in a version since the one before it.
struct Told {
    before: Option<PathBuf>,
    text: String,
    length: Time,
}

struct Row {
    v: Version,
    picture: Option<egui::TextureHandle>,
    told: Option<Told>,
}

/// One of the two states compared.
#[derive(Clone)]
struct Side {
    project: Arc<Project>,
    rt: Arc<Runtime>,
    /// "Yesterday, 22:14"; nothing: now.
    date: String,
}

/// What is compared: the version, with what, and the state of the project it was compared with.
type Pair = (PathBuf, Against, Option<PathBuf>, u64);

struct Compared {
    pair: Pair,
    a: Side,
    b: Side,
    /// Where one was in the version chosen.
    cursor: Time,
    changes: Changes,
    /// Where each change is seen ([`Compared::found`]).
    places: Vec<Vec<Time>>,
    /// Both sides on the timeline looked at last ([`Compared::seen`]).
    seen: Option<(Option<Id>, Both)>,
}

/// The project of each side, open on one timeline: nothing where it is not there.
type Both = [Option<Arc<Project>>; 2];

/// What both pictures show: the comparison they are of, the timeline and the instant.
type Seen = (Pair, Option<Id>, Time);

enum Said {
    Sources(Vec<Source>),
    Rows(PathBuf, Vec<Version>),
    Told(PathBuf, Told),
    Picture(PathBuf, (u32, u32, Vec<u8>)),
    /// A file that cannot be read: why.
    Broken(PathBuf, String),
    Compared(Pair, Result<Box<Compared>, String>),
    Pictures(Seen, [Option<egui::ColorImage>; 2]),
}

/// What the application must do.
pub enum Ask {
    /// Open this version, of another project.
    Open(PathBuf, Option<PathBuf>),
    /// Minutes between two versions.
    Every(u32),
}

/// The window, open.
struct Desk {
    /// The projects that have versions, that of the document first.
    sources: Vec<Source>,
    shown: usize,
    rows: Vec<Row>,
    /// The list was read once.
    listed: bool,
    chosen: Option<PathBuf>,
    against: Against,
    that: Option<PathBuf>,
    /// The name of the chosen version, being typed.
    name: String,
    /// The name is to be typed at once.
    typing: bool,
    /// One was just asked for: it is chosen as soon as it is there.
    asked: bool,
    /// The state of the versions on the disk that the list shows.
    news: u64,
    tx: Sender<Said>,
    rx: Receiver<Said>,
    /// Told to those who read the list that it is not needed any more.
    stop: Arc<AtomicBool>,
    compared: Option<Compared>,
    /// Being compared, and what could not be.
    comparing: Option<Pair>,
    broken: Option<(PathBuf, String)>,
    /// The timeline looked at, among several, and the instant.
    on: Option<Id>,
    at: Time,
    drawing: bool,
    drawn: Option<Seen>,
    textures: [Option<egui::TextureHandle>; 2],
    /// The list goes where the chosen one is.
    follow: bool,
}

#[derive(Default)]
pub struct Versions {
    desk: Option<Desk>,
}

impl Versions {
    pub fn is_open(&self) -> bool {
        self.desk.is_some()
    }

    /// Opens the window on the versions of the document.
    pub fn open(&mut self, st: &State, autosaves: &Autosaves) {
        let (tx, rx) = channel();
        let place = autosaves.places().map(|(_, own)| own.to_owned()).unwrap_or_default();
        self.close();
        self.desk = Some(Desk {
            sources: vec![Source { folder: place, of: st.doc.path.clone() }],
            shown: 0,
            rows: Vec::new(),
            listed: false,
            chosen: None,
            against: Against::Now,
            that: None,
            name: String::new(),
            typing: false,
            asked: false,
            news: u64::MAX,
            tx,
            rx,
            stop: Arc::default(),
            compared: None,
            comparing: None,
            broken: None,
            on: None,
            at: Time::ZERO,
            drawing: false,
            drawn: None,
            textures: [None, None],
            follow: false,
        });
        if let (Some(d), Some((dir, _))) = (&self.desk, autosaves.places()) {
            let (tx, dir) = (d.tx.clone(), dir.to_owned());
            let ctx = st.window.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Said::Sources(versions::sources(&dir, autosave::OPEN)));
                ctx.inspect(egui::Context::request_repaint);
            });
        }
    }

    pub fn close(&mut self) {
        if let Some(d) = self.desk.take() {
            d.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Automated checks: `open`, `choose=N` (from the most recent, 0), `before`, `that=N`, `at=SECONDS`,
    /// `name=TEXT`, `back`, `beside`, `keep`, `close`.
    pub fn automate(&mut self, st: &mut State, autosaves: &mut Autosaves, text: &str) {
        for word in text.split(',').map(str::trim) {
            let (name, value) = word.split_once('=').unwrap_or((word, ""));
            if name == "open" {
                self.open(st, autosaves);
                continue;
            }
            let Some(d) = &mut self.desk else { return };
            let row = |d: &Desk| value.parse::<usize>().ok().and_then(|i| d.rows.get(i)).map(|r| r.v.file.clone());
            match name {
                "choose" => {
                    if let Some(file) = row(d) {
                        d.choose(file);
                    }
                }
                "before" => d.against = Against::Before,
                "that" => (d.against, d.that) = (Against::That, row(d)),
                "at" => d.at = Time::from_seconds(value.parse().unwrap_or(0.0)),
                "name" => {
                    d.name = value.into();
                    d.rename();
                }
                "keep" => {
                    keep(st, autosaves);
                    d.asked = true;
                }
                "back" => {
                    if let Some(v) = d.chosen().cloned() {
                        go_back(st, autosaves, &v);
                    }
                    self.close();
                }
                "beside" => {
                    if let Some(v) = d.chosen().cloned() {
                        put_beside(st, &v);
                    }
                    self.close();
                }
                "close" => self.close(),
                _ => {}
            }
        }
    }

    /// The window, if it is open. `minutes`: between two versions.
    pub fn show(&mut self, ctx: &egui::Context, st: &mut State, autosaves: &mut Autosaves, gpu: &gpu::Shared, minutes: u32) -> Option<Ask> {
        let d = self.desk.as_mut()?;
        d.receive(ctx);
        d.refresh(ctx, st, autosaves, gpu);
        let screen = ctx.content_rect();
        let size = vec2((screen.width() - 60.0).clamp(760.0, 1180.0), (screen.height() - 90.0).clamp(420.0, 720.0));
        let mut done = Done::default();
        let modal = egui::Modal::new(egui::Id::unique("versions")).show(ctx, |ui| {
            ui.set_width(size.x);
            done.close = theme::window_head(ui, icons::RESET, tr!("Earlier versions"), true);
            let height = size.y - ui.min_rect().height();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                ui.allocate_ui_with_layout(vec2(LIST, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(LIST);
                    d.list(ui, minutes, autosaves.places().is_some(), &mut done);
                });
                let room = vec2(ui.available_width(), height);
                ui.allocate_ui_with_layout(room, egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(room.x);
                    ui.set_min_height(height);
                    d.details(ui, &mut done);
                });
            });
        });
        if done.keep {
            keep(st, autosaves);
            d.asked = true;
        }
        let own = d.shown == 0;
        let of = d.sources.get(d.shown).and_then(|s| s.of.clone());
        let chosen = d.chosen().cloned();
        // (A click beside does not close it: it may be to leave the name.)
        if done.close || (modal.should_close() && !modal.backdrop_response.clicked()) {
            self.close();
        } else if let Some(v) = chosen.filter(|_| done.back || done.beside) {
            self.close();
            match (own, done.back) {
                (true, true) => go_back(st, autosaves, &v),
                (true, false) => put_beside(st, &v),
                (false, _) => return Some(Ask::Open(v.file, of)),
            }
        }
        done.every.map(Ask::Every)
    }
}

/// What was asked for in the window.
#[derive(Default)]
struct Done {
    close: bool,
    keep: bool,
    back: bool,
    beside: bool,
    every: Option<u32>,
}

/// Keeps the montage of now, for good.
fn keep(st: &mut State, autosaves: &mut Autosaves) {
    st.doc.checkpoint(n_("Change"));
    st.doc.view = st.view();
    let project = Arc::new(st.doc.project.clone());
    autosaves.keep(&st.doc, project, Why::Asked, None);
}

/// The montage is as it was in `v` again; that of now is a version too, and one Ctrl+Z away.
fn go_back(st: &mut State, autosaves: &mut Autosaves, v: &Version) {
    let project = match v.open(st.doc.path.as_deref()) {
        Ok((project, _)) => project,
        Err(e) => {
            st.status = tr!("Could not open: {error}", error = e);
            return;
        }
    };
    st.doc.checkpoint(n_("Change"));
    st.doc.view = st.view();
    let now = Arc::new(st.doc.project.clone());
    if changes::same(&now, &project) {
        st.status = tr!("The montage is already as it was then").into();
        return;
    }
    autosaves.keep(&st.doc, now, Why::Before, None);
    crate::crosses::cancel(st);
    crate::in_scene::cancel(st);
    crate::cutouts::cancel(st);
    st.keeping_place(|doc| {
        doc.edit(n_("Back to an earlier version"), |p| {
            // Numbers given since are not given again: what is remembered of a clip is not told of another.
            let next = p.next_id.max(project.next_id);
            *p = Project { next_id: next, ..project };
        })
    });
    st.status = tr!("As it was: {date}  ·  Ctrl+Z, or File > Earlier versions, gives back what you had", date = versions::date(&v.at, &versions::now()));
}

/// The version in a timeline of its own, beside the one that is open.
fn put_beside(st: &mut State, v: &Version) {
    let project = match v.open(st.doc.path.as_deref()) {
        Ok((project, _)) => project,
        Err(e) => {
            st.status = tr!("Could not open: {error}", error = e);
            return;
        }
    };
    let date = if v.name.is_empty() { versions::date(&v.at, &versions::now()) } else { v.name.clone() };
    let mut new = None;
    st.doc.edit(n_("Earlier version in a timeline of its own"), |p| new = Some(timelines::bring(p, &project, &|own| format!("{own} ({date})"))));
    if let Some(new) = new {
        timelines_ui::open_version(st, None, new);
        st.status = tr!("The earlier version is in its own tab: copy from it what you want to take back").into();
    }
}

/// Reads the versions of a folder, and what goes with each. Those in `known` were told already.
struct Reading {
    folder: PathBuf,
    of: Option<PathBuf>,
    /// The pictures already shown, and what was already told: of which one, since which one.
    pictures: Vec<PathBuf>,
    told: Vec<(PathBuf, Option<PathBuf>)>,
    eye: Eye,
    tx: Sender<Said>,
    stop: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl Reading {
    /// `false`: nobody listens any more.
    fn say(&self, said: Said) -> bool {
        let heard = !self.stop.load(Ordering::Relaxed) && self.tx.send(said).is_ok();
        self.ctx.request_repaint();
        heard
    }

    fn read(mut self) {
        let all = versions::list(&self.folder);
        if !self.say(Said::Rows(self.folder.clone(), all.clone())) {
            return;
        }
        let mut without = Vec::new();
        for v in all.iter().filter(|v| !self.pictures.contains(&v.file)) {
            match std::fs::read(v.picture()).ok().and_then(|data| png::decode_rgb8(&data, MOST)) {
                Some(picture) => {
                    if !self.say(Said::Picture(v.file.clone(), picture)) {
                        return;
                    }
                }
                None => without.push(v.file.clone()),
            }
        }
        // From the last one to the first: each is read once, and told once the one before it is.
        let mut rt = Runtime::clone(&self.eye.rt);
        let mut later: Option<(&Version, Project)> = None;
        for i in 0..=all.len() {
            let v = all.get(i);
            let is_told = |i: usize| all.get(i).is_some_and(|v| self.told.iter().any(|t| t.0 == v.file && t.1.as_ref() == all.get(i + 1).map(|v| &v.file)));
            let needed = v.is_some_and(|v| without.contains(&v.file)) || (i < all.len() && !is_told(i)) || (i > 0 && i < all.len() && !is_told(i - 1));
            let read = v.filter(|_| needed).map(|v| v.open(self.of.as_deref()));
            let now = match read {
                Some(Ok(p)) => Some(p),
                Some(Err(e)) => {
                    let file = all[i].file.clone();
                    if !self.say(Said::Broken(file, e)) {
                        return;
                    }
                    None
                }
                None => None,
            };
            if let Some((v, p)) = later.take().filter(|_| !is_told(i - 1)) {
                let before = all.get(i).map(|v| v.file.clone());
                let text = match (&now, &before) {
                    (Some((was, _)), _) => {
                        let c = changes::between(was, &p);
                        if c.is_empty() { tr!("Nothing changed since the one before").into() } else { changes_ui::summary(&c.all, [was, &p]) }
                    }
                    (None, None) => tr!("The first one").into(),
                    (None, Some(_)) => String::new(),
                };
                if !self.say(Said::Told(v.file.clone(), Told { before, text, length: p.ends() })) {
                    return;
                }
            }
            let Some((project, view)) = now else { continue };
            let v = &all[i];
            if without.contains(&v.file) {
                rt.sync(&project);
                self.eye.rt = Arc::new(rt.clone());
                if let Some(picture) = versions::picture(&v.file, &project, view.cursor, &self.eye)
                    && !self.say(Said::Picture(v.file.clone(), picture))
                {
                    return;
                }
            }
            later = Some((v, project));
        }
    }
}

/// Reads both sides, and compares them.
fn compare(pair: Pair, v: &Version, other: Option<&Version>, now: Arc<Project>, rt: &Runtime, of: Option<&Path>) -> Result<Box<Compared>, String> {
    let read = |v: &Version| -> Result<(Side, View), String> {
        let (project, view) = v.open(of)?;
        let mut rt = rt.clone();
        rt.sync(&project);
        Ok((Side { project: Arc::new(project), rt: Arc::new(rt), date: versions::date(&v.at, &versions::now()) }, view))
    };
    let (own, view) = read(v)?;
    let (a, b) = match other {
        // The older one is on the left.
        Some(o) if o.at > v.at => (own, read(o)?.0),
        Some(o) => (read(o)?.0, own),
        None => (own, Side { project: now, rt: Arc::new(rt.clone()), date: String::new() }),
    };
    let changes = changes::between(&a.project, &b.project);
    let mut c = Compared { pair, changes, a, b, cursor: view.cursor, places: Vec::new(), seen: None };
    c.places = (0..c.changes.all.len()).map(|i| c.found(i)).collect();
    Ok(Box::new(c))
}

impl Compared {
    /// Compared with itself: there is nothing before it.
    fn alone(&self) -> bool {
        self.pair.2.as_ref() == Some(&self.pair.0)
    }

    /// The timelines there are on one side or the other, by their media: those of after first. Empty: each
    /// has only one.
    fn timelines(&self) -> Vec<(Id, String)> {
        let mut all: Vec<(Id, String)> = Vec::new();
        for p in [&self.b.project, &self.a.project] {
            for (id, name) in p.timeline_names() {
                if !all.iter().any(|t| t.0 == id) {
                    all.push((id, name.to_owned()));
                }
            }
        }
        if all.len() > 1 { all } else { Vec::new() }
    }

    /// Both sides, the timeline `on` open. A side that had a single one shows it for whichever has its tracks.
    fn seen(&mut self, on: Option<Id>) -> Both {
        if let Some((was, both)) = &self.seen
            && *was == on
        {
            return both.clone();
        }
        let both = self.open_on(on);
        self.seen = Some((on, both.clone()));
        both
    }

    fn open_on(&self, on: Option<Id>) -> Both {
        let tracks = |p: &Project, id: Id| p.timeline(id).map(|t| t.video.iter().map(|t| t.id).chain(t.audio.iter().map(|t| t.id)).collect::<Vec<_>>()).unwrap_or_default();
        let show = |p: &'_ Arc<Project>, other: &Arc<Project>| -> Option<Option<Id>> {
            let Some(on) = on else { return Some(None) };
            if p.timeline(on).is_some() {
                return Some(Some(on));
            }
            let own: Vec<Id> = p.video_tracks.iter().map(|t| t.id).chain(p.audio_tracks.iter().map(|t| t.id)).collect();
            (p.open_timeline.is_none() && tracks(other, on).iter().any(|t| own.contains(t))).then_some(None)
        };
        let of = |p, other| show(p, other).map(|on| (p, on));
        [of(&self.a.project, &self.b.project), of(&self.b.project, &self.a.project)].map(|side| {
            side.map(|(p, on): (&Arc<Project>, Option<Id>)| match on.map(|on| timelines::seen_on(p, on)) {
                Some(std::borrow::Cow::Owned(p)) => Arc::new(p),
                _ => p.clone(),
            })
        })
    }

    /// Where a change is seen: where the edge of a clip was moved, and otherwise in the middle of each clip,
    /// or a little after its start if it is long.
    fn found(&mut self, change: usize) -> Vec<Time> {
        let on = self.changes.all[change].timeline;
        let sides = self.seen(on);
        let c = &self.changes.all[change];
        let ids: HashSet<Id> = c.ids.iter().copied().collect();
        let [a, b] = sides.map(|p| {
            p.map_or_else(HashMap::new, |p| {
                let clips = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.start, e.end())).chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.start, e.end())));
                clips.chain(p.markers.iter().map(|m| (m.id, m.time, m.time))).filter(|s| ids.contains(&s.0)).map(|s| (s.0, (s.1, s.2))).collect()
            })
        });
        let edges = matches!(c.what, What::Trimmed | What::Cut { .. });
        let inside = |(from, to): (Time, Time)| from + (to - from).scale(0.5).min(Time::from_seconds(1.0));
        let mut out: Vec<Time> = b.iter().map(|(id, now)| match a.get(id) {
            Some(was) if edges && was.0 != now.0 => was.0.min(now.0),
            Some(was) if edges && was.1 != now.1 => was.1.min(now.1),
            _ => inside(*now),
        }).chain(a.iter().filter(|(id, _)| !b.contains_key(id)).map(|(_, was)| inside(*was))).collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

impl Desk {
    fn chosen(&self) -> Option<&Version> {
        self.rows.iter().map(|r| &r.v).find(|v| Some(&v.file) == self.chosen.as_ref())
    }

    fn choose(&mut self, file: PathBuf) {
        if self.chosen.as_ref() == Some(&file) {
            return;
        }
        // The name being typed is that of the one that is left.
        self.rename();
        self.chosen = Some(file);
        self.name = self.chosen().map(|v| v.name.clone()).unwrap_or_default();
        if self.against == Against::That {
            (self.against, self.that) = (Against::Now, None);
        }
    }

    /// The version chosen has the name that was typed.
    fn rename(&mut self) {
        let name = self.name.trim().to_owned();
        let chosen = self.chosen.clone();
        if let Some(r) = self.rows.iter_mut().find(|r| Some(&r.v.file) == chosen.as_ref() && r.v.name != name) {
            r.v.name = name;
            if let Err(e) = r.v.say() {
                self.broken = Some((r.v.file.clone(), e.to_string()));
            }
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(said) = self.rx.try_recv() {
            let texture = |name: &str, image: egui::ColorImage| ctx.load_texture(name.to_owned(), image, egui::TextureOptions::LINEAR);
            match said {
                Said::Sources(mut all) => {
                    let own = self.sources[0].clone();
                    all.retain(|s| s.folder != own.folder);
                    all.sort_by_key(|s| (s.of.is_none(), autosave::name(s.of.as_deref()).to_lowercase()));
                    let shown = self.sources[self.shown].folder.clone();
                    self.sources = std::iter::once(own).chain(all).collect();
                    self.shown = self.sources.iter().position(|s| s.folder == shown).unwrap_or(0);
                }
                Said::Rows(folder, all) if folder == self.sources[self.shown].folder => {
                    let mut old = std::mem::take(&mut self.rows);
                    self.rows = all.into_iter().map(|v| {
                        let was = old.iter().position(|r| r.v.file == v.file).map(|i| old.swap_remove(i));
                        let (picture, told) = was.map_or((None, None), |r| (r.picture, r.told));
                        Row { v, picture, told }
                    }).collect();
                    self.listed = true;
                    if self.asked && self.rows.first().is_some_and(|r| r.v.why == Why::Asked) {
                        (self.asked, self.typing, self.chosen) = (false, true, None);
                    }
                    // The one that was chosen, unless it is gone; otherwise the last one.
                    if self.chosen().is_none() {
                        self.chosen = None;
                        if let Some(r) = self.rows.first() {
                            let file = r.v.file.clone();
                            self.choose(file);
                            self.follow = true;
                        }
                    }
                }
                Said::Told(file, told) => {
                    if let Some(r) = self.rows.iter_mut().find(|r| r.v.file == file) {
                        r.told = Some(told);
                    }
                }
                Said::Picture(file, (w, h, rgb)) => {
                    if let Some(r) = self.rows.iter_mut().find(|r| r.v.file == file) {
                        r.picture = Some(texture("version", egui::ColorImage::from_rgb([w as usize, h as usize], &rgb)));
                    }
                }
                Said::Broken(file, why) => self.broken = Some((file, why)),
                Said::Compared(pair, found) => {
                    if self.comparing.as_ref() != Some(&pair) {
                        continue;
                    }
                    match found {
                        Ok(c) => self.arrived(*c),
                        Err(e) => self.broken = Some((pair.0, e)),
                    }
                }
                Said::Pictures(seen, images) => {
                    self.drawing = false;
                    for (t, image) in self.textures.iter_mut().zip(images) {
                        match (t.as_mut(), image) {
                            (Some(t), Some(image)) => t.set(image, egui::TextureOptions::LINEAR),
                            (_, image) => *t = image.map(|i| texture("compared", i)),
                        }
                    }
                    self.drawn = Some(seen);
                }
                Said::Rows(..) => {}
            }
        }
    }

    /// Two states were compared: they are seen where they differ first, or where one was if one looks at
    /// the same version still.
    fn arrived(&mut self, c: Compared) {
        let again = self.compared.as_ref().is_some_and(|was| was.pair.0 == c.pair.0);
        if !again {
            let first = c.changes.all.iter().zip(&c.places).find_map(|(x, places)| Some((x.timeline, *places.first()?)));
            (self.on, self.at) = first.unwrap_or((c.b.project.open_timeline, versions::telling(&c.a.project, c.cursor).unwrap_or(c.cursor)));
        }
        let all = c.timelines();
        if !all.iter().any(|t| Some(t.0) == self.on) {
            self.on = c.b.project.open_timeline.filter(|id| all.iter().any(|t| t.0 == *id));
        }
        self.compared = Some(c);
    }

    /// Asks for what is not known yet.
    fn refresh(&mut self, ctx: &egui::Context, st: &State, autosaves: &Autosaves, gpu: &gpu::Shared) {
        let Some(source) = self.sources.get(self.shown).cloned() else { return };
        if self.news != autosaves.news() && autosaves.places().is_some() {
            self.news = autosaves.news();
            self.stop.store(true, Ordering::Relaxed);
            self.stop = Arc::default();
            let pictures = self.rows.iter().filter(|r| r.picture.is_some()).map(|r| r.v.file.clone()).collect();
            let told = self.rows.iter().filter_map(|r| Some((r.v.file.clone(), r.told.as_ref()?.before.clone()))).collect();
            let eye = Eye { rt: st.rt.clone(), gpu: gpu.clone() };
            let r = Reading { folder: source.folder.clone(), of: source.of.clone(), pictures, told, eye, tx: self.tx.clone(), stop: self.stop.clone(), ctx: ctx.clone() };
            std::thread::spawn(move || r.read());
        }
        let Some(v) = self.chosen().cloned() else { return };
        let own = self.shown == 0;
        if !own && self.against == Against::Now {
            // The montage of now is another project.
            self.against = Against::Before;
        }
        let before = || self.rows.iter().position(|r| r.v.file == v.file).and_then(|i| self.rows.get(i + 1)).map(|r| r.v.clone());
        let other = match self.against {
            Against::Now => None,
            Against::Before => before(),
            Against::That => self.rows.iter().map(|r| &r.v).find(|x| Some(&x.file) == self.that.as_ref()).cloned(),
        };
        // The first one has none before it: it is shown by itself.
        let other = if self.against == Against::Now { None } else { Some(other.unwrap_or_else(|| v.clone())) };
        let now = if self.against == Against::Now { st.doc.revision() } else { 0 };
        let pair: Pair = (v.file.clone(), self.against, other.as_ref().map(|o| o.file.clone()), now);
        let known = self.compared.as_ref().is_some_and(|c| c.pair == pair) || self.comparing.as_ref() == Some(&pair);
        if !known && !st.doc.is_live() {
            self.comparing = Some(pair.clone());
            let (tx, ctx, rt, of) = (self.tx.clone(), ctx.clone(), st.rt.clone(), source.of);
            let project = if now == 0 { Arc::default() } else { Arc::new(st.doc.project.clone()) };
            std::thread::spawn(move || {
                let found = compare(pair.clone(), &v, other.as_ref(), project, &rt, of.as_deref());
                let _ = tx.send(Said::Compared(pair, found));
                ctx.request_repaint();
            });
        }
        let Some(c) = &mut self.compared else { return };
        let asked: Seen = (c.pair.clone(), self.on, self.at);
        if self.drawing || self.drawn.as_ref() == Some(&asked) {
            return;
        }
        self.drawing = true;
        let [a, b] = c.seen(self.on);
        let sides = [(a, c.a.rt.clone()), (b, c.b.rt.clone())];
        let (tx, ctx, gpu, at) = (self.tx.clone(), ctx.clone(), gpu.clone(), self.at);
        let lines = 230.0 * ctx.pixels_per_point().clamp(1.0, 2.0);
        std::thread::spawn(move || {
            let images = sides.map(|(p, rt)| {
                let p = p?;
                let s = &p.settings;
                let q = Quality::preview(lines / s.height.min(s.width).max(1) as f32);
                Some(gpu.picture(&|| plan_frame(&p, &rt, s.frame_rate.frame_at(at), q), s.hdr.as_ref()))
            });
            let _ = tx.send(Said::Pictures(asked, images));
            ctx.request_repaint();
        });
    }

    // ---- The list ------------------------------------------------------------------------------

    fn list(&mut self, ui: &mut egui::Ui, minutes: u32, kept: bool, done: &mut Done) {
        ui.horizontal(|ui| {
            let before = self.shown;
            theme::combo("versions of").selected_text(autosave::name(self.sources[self.shown].of.as_deref())).width(LIST - 40.0).truncate().show_ui(ui, |ui| {
                for (i, s) in self.sources.iter().enumerate() {
                    let r = ui.selectable_value(&mut self.shown, i, autosave::name(s.of.as_deref()));
                    if let Some(path) = &s.of {
                        r.on_hover_text(path.display().to_string());
                    }
                }
            });
            if self.shown != before {
                self.rename();
                self.rows.clear();
                (self.listed, self.chosen, self.compared, self.comparing, self.broken, self.drawn, self.news) = (false, None, None, None, None, None, u64::MAX);
                (self.textures, self.against, self.that) = ([None, None], Against::Now, None);
            }
            theme::menu(ui, icons::OPTIONS, tr!("How often a version is kept"), |ui| {
                ui.label(theme::note(tr!("A version every")));
                for m in MINUTES {
                    if ui.radio(m == minutes, trn!("{n} minute", "{n} minutes", m)).on_hover_text(tr!("While the project changes, and at each save. All those of the last three hours are kept, then one an hour for a week, one a day for three months, one a week")).clicked() {
                        done.every = Some(m);
                    }
                }
            });
        });
        let keep = egui::Button::new(icons::with(icons::STAR, tr!("Keep the montage as it is now"))).min_size(vec2(LIST, 26.0));
        if ui.add_enabled(kept && self.shown == 0, keep).on_hover_text(tr!("A version that stays for good: before trying something, or once a part is done")).clicked() {
            done.keep = true;
        }
        ui.add_space(2.0);
        if self.rows.is_empty() {
            if self.listed || !kept {
                theme::empty(ui, icons::RESET, tr!("No earlier version of this project yet"));
            }
            return;
        }
        let now = versions::now();
        let (mut choose, mut that, mut remove) = (None, None, None);
        let height = ui.available_height();
        egui::ScrollArea::vertical().id_salt("versions").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut last = String::new();
            for r in &self.rows {
                let (day, time) = versions::when(&r.v.at, &now);
                if day != last {
                    theme::section(ui, &day);
                    last = day;
                }
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let chosen = Some(&r.v.file) == self.chosen.as_ref();
                if chosen && self.follow {
                    ui.scroll_to_rect(rect, None);
                }
                if ui.is_rect_visible(rect) {
                    let other = self.against == Against::That && Some(&r.v.file) == self.that.as_ref();
                    row(ui, rect, r, &time, (chosen, other, resp.hovered()));
                }
                if resp.clicked() {
                    choose = Some(r.v.file.clone());
                }
                resp.context_menu(|ui| {
                    if ui.add_enabled(!chosen, egui::Button::new(tr!("Compare with the chosen one"))).clicked() {
                        that = Some(r.v.file.clone());
                    }
                    ui.separator();
                    ui.menu_button(tr!("Delete…"), |ui| {
                        if ui.button(tr!("Delete this version for good")).clicked() {
                            remove = Some(r.v.clone());
                        }
                    });
                });
            }
        });
        self.follow = false;
        if let Some(file) = choose {
            self.choose(file);
        }
        if let Some(file) = that {
            (self.against, self.that) = (Against::That, Some(file));
        }
        if let Some(v) = remove {
            match v.remove() {
                Ok(()) => self.rows.retain(|r| r.v.file != v.file),
                Err(e) => self.broken = Some((v.file.clone(), e.to_string())),
            }
            self.news = u64::MAX;
        }
        // From one to the next with the arrows.
        if !ui.ctx().egui_wants_keyboard_input() {
            let by = ui.input(|i| i32::from(i.key_pressed(egui::Key::ArrowDown)) - i32::from(i.key_pressed(egui::Key::ArrowUp)));
            if let Some(i) = self.rows.iter().position(|r| Some(&r.v.file) == self.chosen.as_ref()).filter(|_| by != 0)
                && let Some(r) = self.rows.get(i.saturating_add_signed(by as isize))
            {
                let file = r.v.file.clone();
                self.choose(file);
                self.follow = true;
            }
        }
    }

    // ---- The one chosen ------------------------------------------------------------------------

    fn details(&mut self, ui: &mut egui::Ui, done: &mut Done) {
        let Some(v) = self.chosen().cloned() else { return };
        let own = self.shown == 0;
        ui.horizontal(|ui| {
            ui.label(theme::strong(versions::date(&v.at, &versions::now())).size(14.0));
            if !v.why.text().is_empty() {
                ui.label(theme::note(v.why.text()));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut options = vec![(Against::Before, tr!("The version before"), tr!("What was done in it"))];
                if own {
                    options.insert(0, (Against::Now, tr!("Now"), tr!("What was done since, and what going back would undo")));
                }
                if self.against == Against::That {
                    options.push((Against::That, tr!("Another one"), ""));
                }
                let width = theme::choice_width(ui, &options);
                ui.allocate_ui_with_layout(vec2(width, theme::ROW), egui::Layout::left_to_right(egui::Align::Center), |ui| theme::choice(ui, &mut self.against, &options));
                ui.label(theme::note(tr!("Compared with")));
            });
        });
        ui.horizontal(|ui| {
            let field = egui::TextEdit::singleline(&mut self.name).id(egui::Id::unique("name of a version")).hint_text(tr!("Give it a name: it then stays for good")).desired_width(300.0).char_limit(80);
            let r = ui.add(field);
            if std::mem::take(&mut self.typing) {
                r.request_focus();
            }
            if !r.has_focus() {
                self.rename();
            }
            if r.lost_focus() {
                // Escape leaves the name; once more, the window.
                ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            }
            if let Some(c) = &self.compared {
                let all = c.timelines();
                if !all.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let name = |id: Option<Id>| all.iter().find(|t| Some(t.0) == id).map_or("", |t| t.1.as_str());
                        theme::combo("timeline of versions").selected_text(name(self.on)).width(180.0).truncate().show_ui(ui, |ui| {
                            for (id, text) in &all {
                                ui.selectable_value(&mut self.on, Some(*id), text.as_str());
                            }
                        });
                        ui.label(theme::note(tr!("Timeline")));
                    });
                }
            }
        });
        ui.add_space(4.0);
        if let Some((_, why)) = self.broken.as_ref().filter(|b| b.0 == v.file) {
            ui.label(theme::warning(why));
        }
        let shown = self.compared.is_some();
        if shown {
            self.both(ui);
        } else if self.broken.is_none() {
            ui.label(theme::note(tr!("Reading…")));
        }
        // The rest of the room, down to the buttons.
        let height = (ui.available_height() - 40.0).max(40.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), height), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_height(height);
            if shown {
                self.told(ui);
            }
        });
        theme::buttons(ui, |ui| {
            if own {
                done.back |= theme::main_button(ui, true, &icons::with(icons::RESET, tr!("Go back to this version"))).on_hover_text(tr!("The montage is as it was then. What you have now is kept as a version too, and Ctrl+Z gives it back")).clicked();
                done.beside |= theme::other_button(ui, tr!("Open it beside")).on_hover_text(tr!("In a timeline of its own, in this project: to look through it, and copy back only what you miss")).clicked();
            } else {
                done.back |= theme::main_button(ui, true, tr!("Open")).on_hover_text(tr!("Opens the project as it was then. Ctrl+Z gives it as it was last saved.")).clicked();
            }
            done.close |= theme::other_button(ui, tr!("Close")).clicked();
        });
    }

    /// The same instant on both sides, and both timelines.
    fn both(&mut self, ui: &mut egui::Ui) {
        let Some(c) = &mut self.compared else { return };
        let sides = c.seen(self.on);
        // The first version has none before it: it is there once.
        let count = if c.alone() { 1 } else { 2 };
        let width = (ui.available_width() - 8.0) / 2.0;
        // (Room is left for the list of the changes.)
        let height = (width * 9.0 / 16.0).min(ui.available_height() - 250.0).max(90.0);
        let end = sides.iter().flatten().map(|p| p.ends()).max().unwrap_or(Time::ZERO);
        let dates = [&c.a.date, &c.b.date].map(|d| if d.is_empty() { tr!("Now").to_owned() } else { d.clone() });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for (i, date) in dates.iter().enumerate().take(count) {
                let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
                let p = ui.painter_at(rect);
                p.rect_filled(rect, theme::ROUND, theme::STAGE);
                match (&sides[i], &self.textures[i]) {
                    (None, _) => {
                        p.text(rect.center(), Align2::CENTER_CENTER, tr!("This timeline was not there"), theme::font(theme::BODY), theme::DIM);
                    }
                    (Some(_), Some(t)) => {
                        let size = t.resolution_vec2();
                        let img = Rect::from_center_size(rect.center(), size * (rect.width() / size.x).min(rect.height() / size.y));
                        p.image(t.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    _ => {}
                }
                theme::badge(&p, rect.left_top() + vec2(6.0, 6.0), Align2::LEFT_TOP, date, theme::BRIGHT);
            }
        });
        ui.add_space(4.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), count as f32 * 42.0 - 2.0), Sense::click_and_drag());
        let p = ui.painter_at(rect.expand(2.0));
        let names = 96.0;
        for (i, date) in dates.iter().enumerate().take(count) {
            let r = Rect::from_min_size(rect.min + vec2(names, i as f32 * 42.0), vec2(rect.width() - names, 40.0));
            let name = theme::cut(&p, date, theme::font(theme::SMALL), theme::DIM, names - 8.0);
            p.galley(pos2(rect.left() + 2.0, r.center().y - name.size().y / 2.0), name, theme::DIM);
            match &sides[i] {
                Some(project) => changes_ui::lanes(&p, r, project, if i == 0 { &c.changes.before } else { &c.changes.after }, i == 1, end),
                None => drop(p.rect_filled(r, theme::ROUND, theme::FIELD)),
            }
        }
        let time = Rect::from_min_max(rect.min + vec2(names, 0.0), rect.max);
        let rate = c.b.project.settings.frame_rate;
        if end > Time::ZERO {
            if (resp.is_pointer_button_down_on() || resp.clicked())
                && let Some(q) = resp.interact_pointer_pos()
            {
                let share = f64::from(((q.x - time.left()) / time.width()).clamp(0.0, 1.0));
                self.at = rate.time_of_frame(rate.frame_at(end.scale(share))).min(end - rate.frame_duration()).max(Time::ZERO);
            }
            if !ui.ctx().egui_wants_keyboard_input() {
                let by = ui.input(|i| i.num_presses(egui::Key::ArrowRight) as i64 - i.num_presses(egui::Key::ArrowLeft) as i64);
                if by != 0 {
                    self.at = rate.time_of_frame((rate.frame_at(self.at) + by).max(0)).min(end - rate.frame_duration()).max(Time::ZERO);
                }
            }
            let x = time.left() + (self.at.seconds() / end.seconds()) as f32 * time.width();
            theme::playhead(&p, x, time.y_range(), resp.hovered() || resp.dragged(), None);
        }
        ui.horizontal(|ui| {
            ui.add_space(names);
            if count > 1 {
                changes_ui::legend(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(rate.timecode(self.at)).font(theme::digits(theme::SMALL)).color(theme::DIM));
            });
        });
    }

    /// The list of what differs.
    fn told(&mut self, ui: &mut egui::Ui) {
        let Some(c) = &self.compared else { return };
        ui.add_space(2.0);
        if c.changes.is_empty() {
            let text = match self.against {
                Against::Now => tr!("Nothing changed since: the montage is as it was then"),
                _ if c.alone() => tr!("The first one: there is none before it"),
                _ => tr!("The two are the same"),
            };
            theme::empty(ui, icons::CHECK, text);
            return;
        }
        let states = [c.a.project.as_ref(), c.b.project.as_ref()];
        let mut go = None;
        theme::scroll(ui, "changes", |ui| {
            let mut on = None;
            let several = !c.timelines().is_empty();
            for (x, places) in c.changes.all.iter().zip(&c.places) {
                // (Those that name their timeline have no need of it above.)
                if several && x.timeline != on && !matches!(x.what, What::TimelineAdded | What::TimelineRemoved) {
                    if let Some(id) = x.timeline {
                        let name = states.iter().rev().find_map(|p| p.media_item(id)).map_or("", |m| m.name.as_str());
                        theme::section(ui, name);
                    }
                    on = x.timeline;
                }
                let sense = if places.is_empty() { Sense::hover() } else { Sense::click() };
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW), sense);
                let p = ui.painter_at(rect);
                if r.hovered() && !places.is_empty() {
                    p.rect_filled(rect, theme::ROUND, theme::RAISED);
                }
                let y = rect.center().y;
                p.rect_filled(Rect::from_center_size(pos2(rect.left() + 11.0, y), Vec2::splat(8.0)), 1.0, changes_ui::color(&x.what));
                let text = theme::cut(&p, &changes_ui::text(x, states), theme::font(theme::BODY), theme::TEXT, rect.width() - 34.0);
                p.galley(pos2(rect.left() + 24.0, y - text.size().y / 2.0), text, theme::TEXT);
                if r.clicked() {
                    // The next one after where one is; round again after the last.
                    let next = places.iter().find(|t| **t > self.at && x.timeline == self.on).or(places.first()).copied();
                    go = next.map(|t| (x.timeline, t));
                }
                if !places.is_empty() {
                    r.on_hover_text(if places.len() > 1 { tr!("Click: shows them one after another") } else { tr!("Click: shows it") });
                }
            }
        });
        if let Some((on, at)) = go {
            self.at = at;
            if on.is_some() {
                self.on = on;
            }
        }
    }
}

/// A version in the list: its picture, its time, why it was kept or its name, and what was done in it.
fn row(ui: &egui::Ui, rect: Rect, r: &Row, time: &str, (chosen, other, hot): (bool, bool, bool)) {
    let p = ui.painter_at(rect);
    p.rect_filled(rect, theme::ROUND, if chosen { theme::CHOSEN } else if hot { theme::RAISED } else { theme::BAR });
    if other {
        p.rect_stroke(rect, theme::ROUND, Stroke::new(1.5, theme::ACCENT), StrokeKind::Inside);
    }
    let place = Rect::from_min_size(rect.min + vec2(5.0, 5.0), PICTURE);
    p.rect_filled(place, 2.0, theme::STAGE);
    if let Some(t) = &r.picture {
        let size = t.resolution_vec2();
        let img = Rect::from_center_size(place.center(), size * (place.width() / size.x).min(place.height() / size.y));
        p.image(t.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    }
    let (left, right) = (place.right() + 9.0, rect.right() - 8.0);
    let y = rect.top() + 14.0;
    let clock = p.text(pos2(left, y), Align2::LEFT_CENTER, time, theme::digits(theme::BODY + 0.5), theme::BRIGHT);
    let dim = if chosen { theme::TEXT } else { theme::DIM };
    let mut end = right;
    if let Some(t) = r.told.as_ref().filter(|t| t.length > Time::ZERO) {
        end = p.text(pos2(right, y), Align2::RIGHT_CENTER, length_text(t.length), theme::digits(theme::SMALL), dim).left() - 8.0;
    }
    let mut x = clock.right() + 9.0;
    if r.v.stays() {
        x = p.text(pos2(x, y), Align2::LEFT_CENTER, icons::STAR, theme::font(theme::SMALL), theme::MARK).right() + 4.0;
    }
    let (text, color) = if r.v.name.is_empty() { (r.v.why.text(), dim) } else { (r.v.name.as_str(), theme::BRIGHT) };
    if !text.is_empty() && end - x > 20.0 {
        let text = theme::cut(&p, text, theme::font(theme::SMALL), color, end - x);
        p.galley(pos2(x, y - text.size().y / 2.0), text, color);
    }
    // What was done, on two lines.
    if let Some(t) = &r.told {
        let mut job = egui::text::LayoutJob::simple(t.text.clone(), theme::font(theme::SMALL), dim, right - left);
        (job.wrap.max_rows, job.wrap.overflow_character) = (2, Some('…'));
        p.galley(pos2(left, rect.top() + 26.0), p.layout_job(job), dim);
    }
}
