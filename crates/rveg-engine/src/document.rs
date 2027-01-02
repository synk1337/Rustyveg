//! `.rveg` project file, atomic save, autosave and history.
//!
//! Format: readable JSON, with a `format` / `version` header. A file from a newer version is
//! refused with a clear message rather than misinterpreted.
//!
//! **Atomic** save: the project is written to a temporary file, flushed to disk, then renamed
//! over the old one (the old one becomes `.rveg.bak`). A power cut during the save always leaves
//! a valid file.
//!
//! Undo / redo: by snapshots of the whole project. A project weighs a few kilobytes to a few
//! megabytes; it is simple, has no special cases, and can't get out of sync.
//!
//! The history is **saved with the project**, in `project.rveg.history`: on reopening,
//! Ctrl+Z goes back through the steps of previous sessions. On disk, each state is described only
//! by its difference from the next one (a few pieces of JSON), not in full. The file is only
//! used if it matches the open project exactly; otherwise it is ignored.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use rveg_core::i18n::n_;
use rveg_core::{Time, pictures, tr};

use crate::model::{Id, Project, Resample, VideoEvent};
use crate::settle;

pub const FORMAT: &str = "rustyveg-project";
pub const VERSION: u32 = 16;
pub const EXTENSION: &str = "rveg";

/// The version of the file of a project: that of the first Rustyveg that can read it whole. 2: it has
/// several timelines; 3: a clip shows one of the cameras of a timeline; 4: an object is cut out of a picture, or
/// the AI engine makes the frames a slowed-down clip lacks; 5: a sound is taken apart; 6: sounds go through a bus; 7: one
/// goes down while someone speaks; 8: a timeline is brought to a loudness; 9: a plug-in keeps more than its settings, or what
/// an effect has on or chosen in a list is animated; 10: a clip is off, or a curve is drawn by hand ([`draws_by_hand`]); 11: a bus goes to another one, or gets a part of what
/// goes elsewhere; 12: numbered pictures are one video, or the user says how a video is interlaced; 13: a sound has a
/// place around who listens, or a marker lasts; 14: a cross goes with a whole object; 15: a surface is followed;
/// 16: something is put in the place a clip was filmed in.
fn version_of(p: &Project) -> u32 {
    let any = |is: fn(&VideoEvent) -> bool| p.each_timeline().flat_map(|t| t.video).flat_map(|t| &t.events).any(is);
    let (tracks, buses) = (|| p.each_timeline().flat_map(|t| t.audio), || p.buses.iter().chain(p.timelines.iter().flat_map(|t| &t.buses)));
    let mut markers = p.markers.iter().chain(p.timelines.iter().flat_map(|t| &t.markers));
    let crosses = || p.media.iter().flat_map(|m| &m.crosses);
    if p.media.iter().any(|m| !m.filmings.is_empty()) {
        16
    } else if crosses().any(|c| c.surface.is_some()) {
        15
    } else if crosses().any(|c| c.cutout.is_some()) {
        14
    } else if tracks().any(|t| !t.around.does_nothing()) || buses().any(|b| !b.around.does_nothing()) || markers.any(|m| m.lasts()) {
        13
    } else if p.media.iter().any(|m| !m.reading.is_usual()) {
        12
    } else if tracks().any(|t| !t.sends.is_empty()) || buses().any(|b| b.bus.is_some() || !b.sends.is_empty()) {
        11
    } else if any(|e| e.off) || tracks().flat_map(|t| &t.events).any(|e| e.off) {
        10
    } else if crate::plugins::keep_more(p) || crate::plugins::switches_move(p) {
        9
    } else if p.loudness.is_some() || p.timelines.iter().any(|t| t.loudness.is_some()) {
        8
    } else if crate::duck::is_used(p) {
        7
    } else if buses().next().is_some() {
        6
    } else if p.media.iter().any(|m| !m.apart.is_empty()) {
        5
    } else if p.media.iter().any(|m| !m.cutouts.is_empty()) || any(|e| e.resample == Resample::Ai) {
        4
    } else if p.open_timeline.is_none() && p.timelines.is_empty() {
        1
    } else if any(|e| e.camera.is_some()) {
        3
    } else {
        2
    }
}

/// Whether the text of a project has a curve drawn by hand. They can be in any setting of anything: looking for
/// how one is written misses none. What a user types cannot be taken for it, as its quotes are escaped.
fn draws_by_hand(text: &str) -> bool {
    const KEY: &str = "\"curve\": {";
    text.match_indices(KEY).any(|(at, _)| text[at + KEY.len()..].trim_start().starts_with("\"free\":"))
}

/// Where one is on a timeline that is not open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Place {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<(Time, Time)>,
    #[serde(default)]
    pub cursor: Time,
}

/// What isn't the edit but is restored on reopening: the render region, the cursor position, the
/// in and out points of the media. Outside the history: as in Vegas, Ctrl+Z does not undo the
/// region.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct View {
        /// Render region (start, end).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<(Time, Time)>,
    #[serde(default)]
    pub cursor: Time,
    /// In and out points chosen on the media, in their own time: what is placed of them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub marks: BTreeMap<Id, (Time, Time)>,
    /// The timelines that have a tab, in their order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<Id>,
    /// The region and the cursor of the timelines that are not open.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<Id, Place>,
    /// The folders of tracks that are closed.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub closed: BTreeSet<Id>,
}

impl View {
    fn is_default(&self) -> bool {
        *self == View::default()
    }

    /// Leaves the timeline `from` for `to`, where one was on it.
    fn go_to(&mut self, from: Id, to: Id) {
        self.places.insert(from, Place { region: self.region, cursor: self.cursor });
        let Place { region, cursor } = self.places.remove(&to).unwrap_or_default();
        (self.region, self.cursor) = (region, cursor);
    }

    /// The timelines that have a tab, in their order: the one open always has one. Empty: there is
    /// only one timeline.
    pub fn tabs_of(&self, p: &Project) -> Vec<Id> {
        let mut tabs: Vec<Id> = self.tabs.iter().copied().filter(|id| p.is_timeline(*id)).collect();
        tabs.extend(p.open_timeline.filter(|open| !tabs.contains(open)));
        tabs
    }
}

#[derive(Serialize)]
struct FileOut<'a> {
    format: &'static str,
    version: u32,
    generator: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    autosave: Option<&'a Autosave>,
    project: &'a Project,
    #[serde(skip_serializing_if = "View::is_default")]
    view: &'a View,
    /// The pictures of the user that settings hold ([`rveg_core::pictures`]).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pictures: BTreeMap<String, String>,
}

/// What an autosave says of itself. It is a project file like any other, which opens as such.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Autosave {
    /// The project it is a copy of; empty: one that was never saved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    of: String,
    /// When it was made, in local time (`2026-12-22 14:05:03`).
    pub at: String,
}

impl Autosave {
    pub fn new(of: Option<&Path>, at: String) -> Autosave {
        Autosave { of: of.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), at }
    }

    /// The project it is a copy of, if it was ever saved.
    pub fn of(&self) -> Option<&Path> {
        (!self.of.is_empty()).then(|| Path::new(&self.of))
    }

    /// What the autosave `file` says of itself; `None`: this is not one.
    pub fn read(file: &Path) -> Option<Autosave> {
        autosave_in(&fs::read_to_string(file).ok()?)
    }

    /// What `file` keeps: the project as it was then, for whoever edits it now at `now`. The files it
    /// names from its folder of then are said to be in the one it has now.
    pub fn open(file: &Path, now: Option<&Path>) -> Result<(Project, View), String> {
        let text = text_of(file)?;
        let (mut project, view) = from_json_with_view(&text)?;
        let was = autosave_in(&text);
        let (from, to) = (was.as_ref().and_then(Autosave::of).and_then(Path::parent), now.and_then(Path::parent));
        if let Some(from) = from.filter(|from| Some(*from) != to) {
            crate::gather::rebase(&mut project, from, to);
        }
        Ok((project, view))
    }

    /// Writes the project to `file` as an autosave.
    pub fn write(&self, project: &Project, view: &View, file: &Path) -> Result<(), String> {
        write_atomic(file, file_text(project, view, Some(self)).as_bytes(), false).map_err(|e| format!("{}: {e}", file.display()))
    }
}

fn autosave_in(text: &str) -> Option<Autosave> {
    #[derive(Deserialize)]
    struct Note {
        autosave: Option<Autosave>,
    }
    serde_json::from_str::<Note>(text).ok()?.autosave
}

#[derive(Deserialize)]
struct FileHeader {
    format: String,
    version: u32,
}

#[derive(Deserialize)]
struct FileIn {
    project: Project,
    #[serde(default)]
    view: View,
    #[serde(default)]
    pictures: BTreeMap<String, String>,
}

/// Project → file text.
pub fn to_json(project: &Project) -> String {
    to_json_with_view(project, &View::default())
}

/// Project and view (region, cursor) → file text.
pub fn to_json_with_view(project: &Project, view: &View) -> String {
    file_text(project, view, None)
}

fn file_text(project: &Project, view: &View, autosave: Option<&Autosave>) -> String {
    let mut out = FileOut { format: FORMAT, version: version_of(project), generator: format!("Rustyveg {}", env!("CARGO_PKG_VERSION")), autosave, project, view, pictures: BTreeMap::new() };
    let write = |out: &FileOut| serde_json::to_string_pretty(out).expect("a project is always serializable");
    let text = write(&out);
    out.pictures = pictures::used(&text);
    let by_hand = out.version < 10 && draws_by_hand(&text);
    if by_hand {
        out.version = 10;
    }
    if out.pictures.is_empty() && !by_hand { text } else { write(&out) }
}

/// File text → project.
pub fn from_json(text: &str) -> Result<Project, String> {
    from_json_with_view(text).map(|(p, _)| p)
}

/// File text → project and view (region, cursor).
pub fn from_json_with_view(text: &str) -> Result<(Project, View), String> {
    read(text).map(|(mut project, view, _)| {
        crate::edit::adopt_sounds(&mut project);
        (project, view)
    })
}

/// The same as it is in the file, sounds too, with the number of damaged things that were put right
/// ([`Project::repair`]).
fn read(text: &str) -> Result<(Project, View, usize), String> {
    let header: FileHeader = serde_json::from_str(text).map_err(|e| tr!("unreadable file: {error}", error = e))?;
    if header.format != FORMAT {
        return Err(tr!("not a Rustyveg project (format “{format}”)", format = header.format));
    }
    if header.version > VERSION {
        return Err(tr!(
            "project created by a newer version of Rustyveg (format {format}; this version reads up to format {max})",
            format = header.version,
            max = VERSION
        ));
    }
    let damaged = |e: serde_json::Error| tr!("corrupted project: {error}", error = e);
    let mut all: serde_json::Value = serde_json::from_str(text).map_err(damaged)?;
    let tamed = crate::repair::tame(&mut all);
    let file: FileIn = serde_json::from_value(all).map_err(damaged)?;
    pictures::bring(&file.pictures);
    let mut project = file.project;
    let mut view = file.view;
    // An empty or reversed region is useless.
    view.region = view.region.filter(|(a, b)| b > a && *a >= Time::ZERO);
    view.cursor = view.cursor.max(Time::ZERO);
    view.marks.retain(|_, (a, b)| *b > *a && *a >= Time::ZERO);
    for place in view.places.values_mut() {
        place.region = place.region.filter(|(a, b)| b > a && *a >= Time::ZERO);
        place.cursor = place.cursor.max(Time::ZERO);
    }
    let repaired = tamed + project.repair();
    crate::filming::sweep(&mut project);
    // Not in the file: worked out from it.
    crate::filming::link(&mut project);
    Ok((project, view, repaired))
}

/// Writes `contents` to `path` atomically, keeping the previous version as `.bak`.
pub fn write_atomic(path: &Path, contents: &[u8], keep_backup: bool) -> std::io::Result<()> {
    let tmp = sibling(path, "tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    if keep_backup && path.exists() {
        fs::copy(path, sibling(path, "bak"))?;
    }
    fs::rename(&tmp, path)
}

/// `project.rveg` → `project.rveg.<suffix>`.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

pub fn save(project: &Project, path: &Path) -> Result<(), String> {
    save_with_view(project, &View::default(), path)
}

pub fn save_with_view(project: &Project, view: &View, path: &Path) -> Result<(), String> {
    let text = to_json_with_view(project, view);
    // A project that could not be read again never takes the place of the one that can.
    from_json(&text).and_then(|_| write_atomic(path, text.as_bytes(), true).map_err(|e| e.to_string())).map_err(|e| tr!("can't save {file}: {error}", file = path.display(), error = e))
}

pub fn load(path: &Path) -> Result<Project, String> {
    load_with_view(path).map(|(p, _)| p)
}

pub fn load_with_view(path: &Path) -> Result<(Project, View), String> {
    from_json_with_view(&text_of(path)?)
}

fn text_of(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| tr!("can't open {file}: {error}", file = path.display(), error = e))?;
    // A letter damaged in a name does not lose the project.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// History file of a project: `project.rveg` → `project.rveg.history`.
pub fn history_path(path: &Path) -> PathBuf {
    sibling(path, "history")
}

pub const HISTORY_FORMAT: &str = "rustyveg-history";

/// A history state on disk: its JSON text, described by what it takes from the neighboring state.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StepFile {
    /// `size`: bytes of the state, to be sure that nothing went wrong.
    Pieces { label: String, size: usize, pieces: Vec<Piece> },
    /// Up to version 0.8.0: the lines kept at the start and at the end, the ones between them replaced.
    Lines { label: String, head: usize, tail: usize, lines: Vec<String> },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Piece {
    /// The bytes of the neighboring state between two positions.
    Same(usize, usize),
    New(String),
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    format: String,
    version: u32,
    /// State the history leads to: it must be identical to the open project.
    project: Project,
    /// From most recent to oldest; each state is described relative to the previous one in
    /// the list (the first, relative to `project`).
    undo: Vec<StepFile>,
    /// From nearest to farthest, same principle.
    redo: Vec<StepFile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pictures: BTreeMap<String, String>,
}

fn json(p: &Project) -> String {
    serde_json::to_string(p).expect("a project is always serializable")
}

/// How many bytes two texts have in common at their start.
fn common_start(a: &str, b: &str) -> usize {
    const BLOCK: usize = 1024;
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let blocks = x.chunks_exact(BLOCK).zip(y.chunks_exact(BLOCK)).take_while(|(x, y)| x == y).count() * BLOCK;
    let mut n = blocks + x[blocks..].iter().zip(&y[blocks..]).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(n) {
        n -= 1;
    }
    n
}

/// The same at their end.
fn common_end(a: &str, b: &str) -> usize {
    const BLOCK: usize = 1024;
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let blocks = x.rchunks_exact(BLOCK).zip(y.rchunks_exact(BLOCK)).take_while(|(x, y)| x == y).count() * BLOCK;
    let mut n = blocks + x[..x.len() - blocks].iter().rev().zip(y[..y.len() - blocks].iter().rev()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(a.len() - n) {
        n -= 1;
    }
    n
}

/// `to` described relative to `from`. What changed is compared object by object: moving a hundred
/// clips stores their new instants, not their curves nor what is between them.
fn pieces(from: &str, to: &str) -> Vec<Piece> {
    fn take(out: &mut Vec<Piece>, from: usize, to: usize) {
        match out.last_mut() {
            _ if from == to => {}
            Some(Piece::Same(_, end)) if *end == from => *end = to,
            _ => out.push(Piece::Same(from, to)),
        }
    }
    let mut out = Vec::new();
    let head = common_start(from, to);
    let tail = common_end(&from[head..], &to[head..]);
    take(&mut out, 0, head);
    // Its objects, and where each one starts.
    let mut at = head;
    let olds: Vec<(usize, &str)> = from[head..from.len() - tail]
        .split_inclusive('{')
        .map(|part| {
            at += part.len();
            (at - part.len(), part)
        })
        .collect();
    let mut places: HashMap<&str, usize> = HashMap::with_capacity(olds.len());
    for (k, (_, part)) in olds.iter().enumerate() {
        places.entry(part).or_insert(k);
    }
    // The one that should come now, if nothing had changed.
    let mut next = 0;
    for part in to[head..to.len() - tail].split_inclusive('{') {
        let same = if olds.get(next).is_some_and(|(_, old)| *old == part) { Some(next) } else { places.get(part).copied() };
        match (same, out.last_mut()) {
            (Some(k), _) => {
                take(&mut out, olds[k].0, olds[k].0 + part.len());
                next = k + 1;
                continue;
            }
            (None, Some(Piece::New(text))) => text.push_str(part),
            (None, _) => out.push(Piece::New(part.to_owned())),
        }
        next += 1;
    }
    take(&mut out, from.len() - tail, from.len());
    out
}

/// The state that `step` describes; `None` if it doesn't apply to `from`.
fn patched(from: &str, step: &StepFile) -> Option<String> {
    match step {
        StepFile::Pieces { size, pieces, .. } => {
            let mut out = String::with_capacity(from.len() + 1024);
            for piece in pieces {
                out.push_str(match piece {
                    Piece::Same(a, b) => from.get(*a..*b)?,
                    Piece::New(text) => text,
                });
            }
            (out.len() == *size).then_some(out)
        }
        StepFile::Lines { head, tail, lines, .. } => {
            let all: Vec<&str> = from.lines().collect();
            let end = all.len().checked_sub(*tail)?;
            let kept = (*head <= end).then(|| (&all[..*head], &all[end..]))?;
            Some(kept.0.iter().copied().chain(lines.iter().map(String::as_str)).chain(kept.1.iter().copied()).collect::<Vec<_>>().join("\n"))
        }
    }
}

/// How many states of a history are written or read together.
fn hands() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get()).min(12)
}

/// Undo history by snapshots.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<(String, Project)>,
    redo: Vec<(String, Project)>,
}

const HISTORY_LIMIT: usize = 300;

impl History {
        /// Records the state from **before** a modification named `label`.
    pub fn record(&mut self, label: &str, before: Project) {
        self.undo.push((label.to_owned(), before));
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self, current: &mut Project) -> Option<String> {
        let (label, before) = self.undo.pop()?;
        self.redo.push((label.clone(), std::mem::replace(current, before)));
        Some(label)
    }

    pub fn redo(&mut self, current: &mut Project) -> Option<String> {
        let (label, after) = self.redo.pop()?;
        self.undo.push((label.clone(), std::mem::replace(current, after)));
        Some(label)
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|(l, _)| l.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|(l, _)| l.as_str())
    }

        /// Labels of the undoable steps, from oldest to most recent.
    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.undo.iter().map(|(l, _)| l.as_str())
    }

    pub fn len(&self) -> usize {
        self.undo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }

    /// Text of the history file, for a project in state `current`.
    pub fn to_file(&self, current: &Project) -> String {
        // Three hundred states of a long project are a gigabyte of text: several threads, each
        // with two states at a time.
        let held = Mutex::new(BTreeMap::new());
        let chain = |stack: &[(String, Project)]| -> Vec<StepFile> {
            let all: Vec<&(String, Project)> = stack.iter().rev().collect();
            let part = all.len().div_ceil(hands()).max(1);
            std::thread::scope(|s| {
                let parts: Vec<_> = (0..all.len())
                    .step_by(part)
                    .map(|from| {
                        let (all, held) = (&all, &held);
                        s.spawn(move || {
                            let mut before = json(if from == 0 { current } else { &all[from - 1].1 });
                            let steps = all[from..].iter().take(part).map(|(label, p)| {
                                let text = json(p);
                                // A picture taken away since is still that of these states.
                                let used = pictures::used(&text);
                                if !used.is_empty() {
                                    held.lock().unwrap_or_else(PoisonError::into_inner).extend(used);
                                }
                                let step = StepFile::Pieces { label: label.clone(), size: text.len(), pieces: pieces(&before, &text) };
                                before = text;
                                step
                            });
                            steps.collect::<Vec<_>>()
                        })
                    })
                    .collect();
                parts.into_iter().flat_map(|t| t.join().expect("a state of the history")).collect()
            })
        };
        let version = self.undo.iter().chain(&self.redo).map(|(_, p)| version_of(p)).fold(version_of(current), u32::max);
        let file = HistoryFile { format: HISTORY_FORMAT.into(), version, project: current.clone(), undo: chain(&self.undo), redo: chain(&self.redo), pictures: BTreeMap::new() };
        let file = HistoryFile { pictures: held.into_inner().unwrap_or_else(PoisonError::into_inner), ..file };
        serde_json::to_string(&file).expect("a history is always serializable")
    }

    /// History read from a file, if it does lead to the project `current` (otherwise `None`).
    pub fn from_file(text: &str, current: &Project) -> Option<History> {
        let file: HistoryFile = serde_json::from_str(text).ok()?;
        // The steps are told from the project as it was written.
        let mut same = file.project.clone();
        crate::markers::adopt(&mut same);
        crate::filming::sweep(&mut same);
        crate::filming::link(&mut same);
        if file.format != HISTORY_FORMAT || file.version > VERSION || same != *current {
            return None;
        }
        pictures::bring(&file.pictures);
        let unchain = |steps: &[StepFile]| -> Option<Vec<(String, Project)>> {
            let mut before = match steps.first() {
                Some(StepFile::Lines { .. }) => serde_json::to_string_pretty(&file.project).ok()?,
                _ => json(&file.project),
            };
            let mut out = Vec::with_capacity(steps.len());
            for some in steps.chunks(hands()) {
                let mut texts = Vec::with_capacity(some.len());
                for step in some {
                    before = patched(&before, step)?;
                    texts.push(before.clone());
                }
                let read: Vec<Option<Project>> = std::thread::scope(|s| {
                    let all: Vec<_> = texts.iter().map(|t| s.spawn(|| serde_json::from_str(t).ok())).collect();
                    all.into_iter().map(|t| t.join().ok().flatten()).collect()
                });
                for (step, p) in some.iter().zip(read) {
                    let (StepFile::Pieces { label, .. } | StepFile::Lines { label, .. }) = step;
                    let mut p: Project = p?;
                    crate::markers::adopt(&mut p);
                    crate::filming::link(&mut p);
                    out.push((label.clone(), p));
                }
            }
            // The timelines that a step did not touch are the same ones, not others alike.
            let mut near = current;
            for (_, p) in &mut out {
                for t in &mut p.timelines {
                    if let Some(same) = near.timelines.iter().find(|n| n.media == t.media && *n == t) {
                        *t = same.clone();
                    }
                }
                near = p;
            }
            out.reverse();
            Some(out)
        };
        let mut undo = unchain(&file.undo)?;
        undo.drain(..undo.len().saturating_sub(HISTORY_LIMIT));
        Some(History { undo, redo: unchain(&file.redo)? })
    }
}

/// An open project: content, path, history, "modified" state.
///
/// Two ways to modify the project:
/// - [`Document::edit`]: a one-off operation (cut, delete…), one history step;
/// - "live" modification of `project` (dragging an event, a slider), signaled by
///   [`Document::touch`] so the preview follows, then [`Document::checkpoint`] on release:
///   the whole gesture becomes **a single** undo step.
#[derive(Clone, Debug)]
pub struct Document {
    pub project: Project,
    pub path: Option<PathBuf>,
    pub history: History,
        /// Render region and cursor, saved with the project (outside the history).
    pub view: View,
        /// View at the last save (only the region counts for "modified").
    saved_view: View,
    turns: u64,
        /// State at the last history point.
    baseline: Project,
    revision: u64,
    saved_revision: u64,
    /// What was wrong with its file when it was opened.
    pub damage: Option<Damage>,
}

/// How a project opened although its file is damaged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    /// That many things were put right.
    Repaired(usize),
    /// It could not be read: here it is as it was at the save before (`.rveg.bak`).
    Former,
}

/// Version numbers unique across the whole program. The preview, the engine and the audio keep
/// their copy of the project as long as the number doesn't change: a new document (New, Open)
/// that reused the old one's number would leave the preview on the old project.
fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Default for Document {
    fn default() -> Document {
        Document::new(Project::default())
    }
}

impl Document {
    pub fn new(mut project: Project) -> Document {
        // Otherwise the first edit would do it, in a step of its own, and so would opening another timeline.
        project.each_timeline_mut(settle);
        let revision = next_revision();
        Document {
            baseline: project.clone(),
            project,
            path: None,
            history: History::default(),
            view: View::default(),
            saved_view: View::default(),
            turns: 0,
            revision,
            saved_revision: revision,
            damage: None,
        }
    }

    pub fn open(path: &Path) -> Result<Document, String> {
        let text = text_of(path)?;
        let former = |e: String| {
            // Cut short or full of holes: as it was at the save before.
            let is_project = serde_json::from_str::<FileHeader>(&text).map_or(text.is_empty() || text.contains(FORMAT) || text.starts_with('\0'), |h| h.format == FORMAT && h.version <= VERSION);
            text_of(&sibling(path, "bak")).ok().filter(|_| is_project).and_then(|t| read(&t).ok()).ok_or(e)
        };
        let (mut project, view, damage) = match read(&text) {
            Ok((project, view, 0)) => (project, view, None),
            Ok((project, view, n)) => (project, view, Some(Damage::Repaired(n))),
            Err(e) => former(e).map(|(project, view, _)| (project, view, Some(Damage::Former)))?,
        };
        // The history of previous sessions, if it was saved with this project.
        let history = fs::read_to_string(history_path(path)).ok().and_then(|t| History::from_file(&t, &project));
        crate::edit::adopt_sounds(&mut project);
        let mut d = Document::new(project);
        d.path = Some(path.to_path_buf());
        d.damage = damage;
        d.history = history.unwrap_or_default();
        (d.view, d.saved_view) = (view.clone(), view);
        if damage.is_some() {
            // What is on the disk is not this: to be saved.
            d.touch();
        }
        Ok(d)
    }

    /// The work that the autosave `file` kept, still to be saved. It goes back into the project it
    /// is a copy of as one step of its history: Ctrl+Z gives the project as it was last saved.
    /// Without that project (never saved, or gone since), it opens without a name.
    pub fn recover(file: &Path) -> Result<Document, String> {
        Document::recover_into(file, Autosave::read(file).as_ref().and_then(Autosave::of))
    }

    /// The same, into the project at `of`: that of the copy may have been saved under another name since.
    pub fn recover_into(file: &Path, of: Option<&Path>) -> Result<Document, String> {
        if let Some((of, mut d)) = of.and_then(|p| Some((p, Document::open(p).ok()?))) {
            let (project, view) = Autosave::open(file, Some(of))?;
            let before = std::mem::replace(&mut d.project, project);
            d.commit(n_("Autosave restored"), before);
            d.view = view;
            return Ok(d);
        }
        // It has no folder any more: the files it names from there are said to be there.
        let (project, view) = Autosave::open(file, None)?;
        let mut d = Document::new(project);
        d.view = view;
        d.touch();
        Ok(d)
    }

        /// Modifies the project; the step only enters the history if something changed.
    pub fn edit(&mut self, label: &str, f: impl FnOnce(&mut Project)) -> bool {
        self.checkpoint(n_("Change"));
        f(&mut self.project);
        self.checkpoint(label)
    }

        /// Signals a live modification (not in the history yet).
    pub fn touch(&mut self) {
        settle(&mut self.project);
        self.revision = next_revision();
    }

        /// State of the project at the last history point (starting point of a gesture in progress).
    pub fn baseline(&self) -> &Project {
        &self.baseline
    }

    /// Notes something found out about the project (what is said in a media): no step of the history.
    pub fn note(&mut self, f: impl Fn(&mut Project)) {
        f(&mut self.project);
        f(&mut self.baseline);
        self.touch();
    }

        /// Records the live modifications as a step named `label`.
    pub fn checkpoint(&mut self, label: &str) -> bool {
        settle(&mut self.project);
        if self.project == self.baseline {
            return false;
        }
        let before = std::mem::replace(&mut self.baseline, self.project.clone());
        self.follow(&before);
        self.history.record(label, before);
        self.revision = next_revision();
        true
    }

        /// Are live modifications waiting for a history point?
    pub fn is_live(&self) -> bool {
        self.project != self.baseline
    }

        /// Abandons the live modifications (Esc during a drag).
    pub fn revert_live(&mut self) {
        if self.project != self.baseline {
            self.project = self.baseline.clone();
            self.revision = next_revision();
        }
    }

        /// Finishes a modification started on `before`.
    pub fn commit(&mut self, label: &str, before: Project) -> bool {
        settle(&mut self.project);
        if self.project == before {
            return false;
        }
        self.follow(&before);
        self.history.record(label, before);
        self.baseline = self.project.clone();
        self.revision = next_revision();
        true
    }

    /// Opens another timeline of the project: neither a step of the history nor something to save.
    pub fn go_to(&mut self, media: Id) -> bool {
        self.checkpoint(n_("Change"));
        let dirty = self.is_dirty();
        if !self.project.go_to(media) {
            return false;
        }
        let before = std::mem::replace(&mut self.baseline, self.project.clone());
        self.follow(&before);
        self.revision = next_revision();
        if !dirty {
            self.saved_revision = self.revision;
        }
        true
    }

    /// How many times another timeline has opened, whatever opened it.
    pub fn turns(&self) -> u64 {
        self.turns
    }

    /// The timeline that is open may not be that of `before` any more: one is where one was on it.
    fn follow(&mut self, before: &Project) {
        // A project with a single timeline does not name it: the tracks tell which one it is.
        let named = |p: &Project, other: &Project| {
            p.open_timeline.or_else(|| {
                let tracks = |v: &[crate::VideoTrack], a: &[crate::AudioTrack]| v.iter().map(|t| t.id).chain(a.iter().map(|t| t.id)).collect::<Vec<Id>>();
                let own = tracks(&p.video_tracks, &p.audio_tracks);
                let same = other.each_timeline().find(|t| tracks(t.video, t.audio).iter().any(|id| own.contains(id))).and_then(|t| t.media);
                same.or_else(|| other.timeline_names().first().map(|t| t.0))
            })
        };
        let (Some(from), Some(to)) = (named(before, &self.project), named(&self.project, before)) else { return };
        if from == to {
            return;
        }
        self.turns += 1;
        self.view.go_to(from, to);
        self.saved_view.go_to(from, to);
        if self.project.open_timeline.is_some() && !self.view.tabs.contains(&to) {
            // The one that was open keeps its tab too.
            if !self.view.tabs.contains(&from) {
                self.view.tabs.push(from);
            }
            self.view.tabs.push(to);
        }
    }

    /// One step of the history, towards `next`: seen where it was made, whatever timeline is open
    /// since.
    fn step(&mut self, next: Option<Option<Id>>, step: impl Fn(&mut History, &mut Project) -> Option<String>) -> Option<String> {
        let there = next?.or_else(|| self.project.timeline_names().first().map(|t| t.0));
        if let Some(there) = there {
            self.go_to(there);
        }
        let label = step(&mut self.history, &mut self.project)?;
        // The states of a file repaired, or of a former version, may never have been settled: done later,
        // it would be a change, and nothing could be redone any more.
        settle(&mut self.project);
        let before = std::mem::replace(&mut self.baseline, self.project.clone());
        self.follow(&before);
        self.revision = next_revision();
        Some(label)
    }

    pub fn undo(&mut self) -> Option<String> {
        self.checkpoint(n_("Change"));
        let next = self.history.undo.last().map(|(_, p)| p.open_timeline);
        self.step(next, History::undo)
    }

    pub fn redo(&mut self) -> Option<String> {
        self.revert_live();
        let next = self.history.redo.last().map(|(_, p)| p.open_timeline);
        self.step(next, History::redo)
    }

        /// Version number of the content (changes on every modification, undo included); never
        /// the same for two different documents.
    pub fn revision(&self) -> u64 {
        self.revision
    }

        /// Modified since saving? The edit, the render region or in and out points (not the
        /// cursor).
    pub fn is_dirty(&self) -> bool {
        let region = |v: &View, id: &Id| v.places.get(id).and_then(|p| p.region);
        let elsewhere = self.view.places.keys().any(|id| region(&self.view, id) != region(&self.saved_view, id));
        self.revision != self.saved_revision || self.view.region != self.saved_view.region || self.view.marks != self.saved_view.marks || elsewhere
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        // Its folder may be another one: the files it names from there stay the same.
        let folders = self.path.as_deref().and_then(Path::parent).zip(path.parent()).filter(|(from, to)| from != to).map(|(from, to)| (from.to_owned(), to.to_owned()));
        let revision = self.revision;
        if let Some((from, to)) = &folders {
            self.rebase(from, to);
        }
        if let Err(e) = save_with_view(&self.project, &self.view, path) {
            if let Some((from, to)) = &folders {
                self.rebase(to, from);
                self.revision = revision;
            }
            return Err(e);
        }
        self.path = Some(path.to_path_buf());
        self.saved_revision = self.revision;
        self.saved_view = self.view.clone();
        // Versions up to 0.7.0 left their autosave beside the project.
        fs::remove_file(sibling(path, "autosave")).ok();
        // The history goes with the project; if it can't be written, the project still is.
        let history = history_path(path);
        if self.history.undo.is_empty() && self.history.redo.is_empty() {
            fs::remove_file(history).ok();
        } else if let Err(e) = write_atomic(&history, self.history.to_file(&self.project).as_bytes(), false) {
            eprintln!("history not saved ({}): {e}", history.display());
        }
        Ok(())
    }

    /// Every state of the project goes from the folder `from` to `to`.
    fn rebase(&mut self, from: &Path, to: &Path) {
        let before = self.project.clone();
        let states = self.history.undo.iter_mut().chain(&mut self.history.redo).map(|(_, p)| p);
        states.chain([&mut self.project, &mut self.baseline]).for_each(|p| crate::gather::rebase(p, from, Some(to)));
        if self.project != before {
            self.revision = next_revision();
        }
    }

    pub fn title(&self) -> String {
        let name = self.path.as_ref().and_then(|p| p.file_stem()).map_or(tr!("Untitled").into(), |s| s.to_string_lossy().into_owned());
        if self.is_dirty() { format!("{name} *") } else { name }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, Handles, Keyframe, Param, PluginRef, Time};

    fn sample() -> Project {
        let mut p = Project::default();
        let m = p.add_media("Title", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.text", values([("text", "HELLO".into())])), width: 1920, height: 1080 });
        let (eid, tid) = (p.new_id(), p.new_id());
        let mut t = VideoTrack::new(tid, "V1");
        t.add(
            VideoEvent::new(eid, m, Time::from_seconds(1.0), Time::from_seconds(4.0))
                .with_velocity(Envelope::ramp(Time::ZERO, 1.0, Time::from_seconds(2.0), 0.25, Curve::Smooth))
                .with_fx(PluginRef::new("rveg.gaussian_blur", values([("radius", 4.0.into())]))),
        );
        p.video_tracks.push(t);
        p
    }

    #[test]
    fn the_pictures_of_the_user_go_with_the_project() {
        let dir = std::env::temp_dir().join(format!("rustyveg-pictures-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.rveg");
        let mut d = Document::new(crate::demo::build());
        let (first, second) = (pictures::keep(b"one picture".to_vec()), pictures::keep(b"another".to_vec()));
        for name in [&first, &second] {
            let name = name.clone();
            d.edit("Picture", |p| {
                let mut fx = rveg_core::PluginRef::new("rveg.open_flare", Default::default());
                fx.params.insert("e01.picture.file".into(), name.as_str().into());
                p.video_output_fx = vec![fx];
            });
        }
        d.save_as(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let held: serde_json::Value = serde_json::from_str(&text).unwrap();
        let names: Vec<&String> = held["pictures"].as_object().unwrap().keys().collect();
        // The one it shows, and in its history the one it showed before.
        assert_eq!(names, [&second]);
        let past: serde_json::Value = serde_json::from_str(&fs::read_to_string(history_path(&path)).unwrap()).unwrap();
        assert!(past["pictures"].as_object().unwrap().contains_key(&first));
        let mut back = Document::open(&path).unwrap();
        assert_eq!((&back.project, back.damage), (&d.project, None));
        assert!(back.undo().is_some());
        // Without any, nothing more in the file.
        back.edit("None", |p| p.video_output_fx.clear());
        assert!(!to_json(&back.project).contains("pictures"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn json_round_trip_is_exact() {
        let p = sample();
        let text = to_json(&p);
        assert!(text.contains("\"format\": \"rustyveg-project\""));
        assert!(text.contains("rveg.gaussian_blur"));
        assert_eq!(from_json(&text).unwrap(), p);
    }

        /// New project after an unmodified open project: the preview only restarts if the
        /// version number changes, so it must never be carried over from one document to another.
    #[test]
    fn a_new_document_never_reuses_another_documents_revision() {
        let opened = Document::new(sample());
        let fresh = Document::new(Project::default());
        assert_ne!(fresh.revision(), opened.revision());
        assert!(!fresh.is_dirty() && !Document::default().is_dirty(), "a new document is not modified");
        // As many modifications on each side: always different numbers.
        let (mut a, mut b) = (Document::new(sample()), Document::new(sample()));
        let mut seen = std::collections::HashSet::from([a.revision(), b.revision()]);
        for k in 0..3 {
            a.edit("a", |p| p.video_tracks[0].name = format!("A{k}"));
            b.edit("b", |p| p.video_tracks[0].name = format!("B{k}"));
            assert!(seen.insert(a.revision()) && seen.insert(b.revision()));
        }
        // Undo also changes the number, without going back to an old one.
        a.undo();
        assert!(seen.insert(a.revision()));
    }

    #[test]
    fn region_and_cursor_are_saved_outside_the_history() {
        let s = Time::from_seconds;
        let dir = std::env::temp_dir().join(format!("rveg-vue-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vue.rveg");
        let mut d = Document::new(sample());
        // Without a region, the file stays as before (no "view" section).
        assert!(!to_json_with_view(&d.project, &d.view).contains("\"view\""));
        d.view = View { region: Some((s(1.5), s(3.0))), cursor: s(2.0), ..Default::default() };
        assert!(d.is_dirty(), "a changed region needs saving");
        assert!(d.history.is_empty(), "the region stays out of the history");
        d.save_as(&path).unwrap();
        assert!(!d.is_dirty());
        d.view.cursor = s(4.0);
        assert!(!d.is_dirty(), "moving the cursor does not modify the project");
        let back = Document::open(&path).unwrap();
        assert_eq!(back.view, View { region: Some((s(1.5), s(3.0))), cursor: s(2.0), ..Default::default() });
        assert_eq!(back.project, sample());
        assert!(!back.is_dirty());
        // Old files (without a view) open; an absurd region is ignored.
        assert_eq!(from_json_with_view(&to_json(&sample())).unwrap().1, View::default());
        let bad = to_json_with_view(&sample(), &View { region: Some((s(3.0), s(1.0))), ..Default::default() });
        assert_eq!(from_json_with_view(&bad).unwrap().1.region, None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn newer_or_foreign_files_are_refused_clearly() {
        let newer = to_json(&sample()).replace("\"version\": 1", "\"version\": 99");
        assert!(from_json(&newer).unwrap_err().contains("newer version"));
        // A place that an older one would forget; what is only shown, or kept while it is off, changes nothing.
        let mut p = sample();
        let usual = version_of(&p);
        let around = &mut p.add_audio_track("Around").around;
        (around.show, around.low_db) = (true, -3.0);
        assert_eq!(version_of(&p), usual);
        p.audio_tracks.last_mut().unwrap().around.depth = 1.0.into();
        assert_eq!(version_of(&p), 13);
        assert_eq!(from_json(&to_json(&p)).unwrap(), p);
        // The end of a marker, too.
        let mut p = sample();
        let id = p.add_marker(Marker::new(Time::from_seconds(1.0), "Round 1"));
        assert_eq!(version_of(&p), usual);
        crate::markers::pull(&mut p, id, crate::markers::Edge::End, Time::from_seconds(3.0));
        assert_eq!(version_of(&p), 13);
        assert_eq!(from_json(&to_json(&p)).unwrap(), p);
        // A curve drawn by hand, wherever it is: an older one cannot read the word, and would say that the file is damaged.
        let said = |p: &Project| serde_json::from_str::<FileHeader>(&to_json(p)).unwrap().version;
        let mut p = sample();
        p.video_tracks[0].name = r#""curve": {"free": [0, 0, 1, 1]}"#.into();
        assert_eq!(said(&p), usual);
        let mut by_hand = p.clone();
        let handles = Handles::new([0.5, 0.0], [0.4, 1.0]);
        by_hand.master_volume_db = Param::from_keys([Keyframe::new(Time::ZERO, 0.0, Curve::Free(handles)), Keyframe::new(Time::from_seconds(2.0), -6.0, Curve::Linear)]);
        assert_eq!((said(&by_hand), from_json(&to_json(&by_hand)).unwrap() == by_hand), (10, true));
        // What needs more says more.
        by_hand.add_audio_track("Around").around.depth = 1.0.into();
        assert_eq!(said(&by_hand), 13);
        assert!(from_json(r#"{"format":"autre","version":1}"#).unwrap_err().contains("not a Rustyveg project"));
        assert!(from_json("{{{").is_err());
    }

    #[test]
    fn loading_repairs_id_counter() {
        let mut text = to_json(&sample());
        let next = format!("\"next_id\": {}", sample().next_id);
        text = text.replace(&next, "\"next_id\": 1");
        let p = from_json(&text).unwrap();
        assert_eq!(p.next_id, sample().next_id);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn undo_redo_and_dirty_state() {
        let mut d = Document::new(sample());
        assert!(!d.is_dirty());
        assert!(!d.edit("Nothing", |_| {}), "a step without effect is not recorded");
        d.edit("Move", |p| p.video_tracks[0].events[0].start = Time::from_seconds(2.0));
        d.edit("Rename", |p| p.video_tracks[0].name = "Images".into());
        assert!(d.is_dirty());
        assert_eq!(d.history.undo_label(), Some("Rename"));
        assert_eq!(d.undo().as_deref(), Some("Rename"));
        assert_eq!(d.undo().as_deref(), Some("Move"));
        assert_eq!(d.project, sample());
        assert_eq!(d.redo().as_deref(), Some("Move"));
        assert_eq!(d.project.video_tracks[0].events[0].start, Time::from_seconds(2.0));
        // A new modification erases the "redo" branch.
        d.edit("Cut", |p| p.video_tracks[0].events[0].length = Time::from_seconds(1.0));
        assert!(d.redo().is_none());
    }

    #[test]
    fn everything_can_be_redone_from_a_state_that_was_never_settled() {
        use crate::{AudioEvent, VideoEvent};
        let mut p = Project::default();
        let media = p.add_media("m", crate::MediaSource::AudioGenerator { generator: rveg_core::PluginRef::new("rveg.gen.tone", Default::default()) });
        p.add_video_track("V");
        p.add_audio_track("A");
        let (picture, sound) = (p.new_id(), p.new_id());
        let ramp = |to: f64| Some(rveg_core::Envelope::ramp(Time::ZERO, 1.0, Time::from_seconds(1.0), to, rveg_core::Curve::Smooth));
        // The sound does not go at the speed of its picture.
        p.video_tracks[0].events.push(VideoEvent { group: Some(Id(900)), velocity: ramp(2.0), ..VideoEvent::new(picture, media, Time::ZERO, Time::from_seconds(2.0)) });
        p.audio_tracks[0].events.push(AudioEvent { group: Some(Id(900)), velocity: ramp(3.0), ..AudioEvent::new(sound, media, Time::ZERO, Time::from_seconds(2.0)) });
        let mut d = Document::new(p.clone());
        let last = d.project.clone();
        assert_ne!(last, p, "the sound at the speed of its picture");
        assert_eq!(d.undo(), None, "no step of its own");
        // As a history written by a former version has them.
        (0..2).for_each(|_| d.history.record("Before", p.clone()));
        let undone = std::iter::from_fn(|| d.undo()).take(9).count();
        assert_eq!(undone, 2);
        assert_eq!(d.project.audio_tracks[0].events[0].velocity, d.project.video_tracks[0].events[0].velocity);
        assert_eq!(std::iter::from_fn(|| d.redo()).take(9).count(), undone);
        assert!(d.project == last);
    }

    #[test]
    fn a_live_gesture_is_one_undo_step() {
        let mut d = Document::new(sample());
        // Drag: 30 intermediate positions, a single step.
        for k in 1..=30 {
            d.project = d.baseline().clone();
            d.project.video_tracks[0].events[0].start = Time::from_seconds(1.0 + k as f64 * 0.1);
            d.touch();
        }
        assert!(d.checkpoint("Move"));
        assert!(!d.checkpoint("Move"), "nothing new");
        assert_eq!(d.history.len(), 1);
        assert_eq!(d.project.video_tracks[0].events[0].start, Time::from_seconds(4.0));
        d.undo();
        assert_eq!(d.project, sample());
        // Esc during a gesture: back to the starting state, nothing in the history.
        d.project.video_tracks[0].name = "temp".into();
        d.revert_live();
        assert_eq!(d.project, sample());
        assert!(d.history.is_empty());
    }

    /// A project from before sounds followed their picture opens as it was, without anything to
    /// save, its history whole; its sounds are ready to follow.
    #[test]
    fn older_projects_open_with_sounds_that_follow() {
        let dir = std::env::temp_dir().join(format!("rustyveg-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.rveg");
        let mut d = Document::new(sample());
        d.edit("Old sounds", |p| {
            let (media, id) = (p.add_media("Voice", MediaSource::File { path: "voice.wav".into() }), p.new_id());
            p.add_audio_track("A1").add(AudioEvent::new(id, media, Time::ZERO, Time::from_seconds(2.0)));
            for e in p.audio_tracks.iter_mut().flat_map(|t| &mut t.events) {
                (e.follows, e.pitch) = (false, Pitch::Tape);
            }
            p.sounds_follow = false;
        });
        d.edit("Rename", |p| p.settings.width += 2);
        d.save_as(&path).unwrap();
        let mut old = Document::open(&path).unwrap();
        assert!(!old.is_dirty() && !old.is_live());
        let sounds: Vec<_> = old.project.audio_tracks.iter().flat_map(|t| &t.events).collect();
        assert!(!sounds.is_empty() && sounds.iter().all(|e| e.follows && e.at_own_speed()));
        assert_eq!(old.undo().as_deref(), Some("Rename"));
        assert_eq!(old.project.settings.width, d.project.settings.width - 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A project cut short by a full disk opens as it was at the save before; one with a few wrong
    /// numbers opens repaired; what is no project, or comes from a later version, says so.
    #[test]
    fn a_damaged_project_opens_from_its_backup() {
        let dir = std::env::temp_dir().join(format!("rustyveg-damaged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("film.rveg");
        let mut d = Document::new(sample());
        d.save_as(&path).unwrap();
        d.edit("Rename", |p| p.video_tracks[0].name = "Later".into());
        d.save_as(&path).unwrap();
        let whole = std::fs::read(&path).unwrap();
        assert_eq!(Document::open(&path).unwrap().damage, None);
        for cut in [0, 300, whole.len() / 2, whole.len() - 3] {
            std::fs::write(&path, &whole[..cut]).unwrap();
            let back = Document::open(&path).unwrap();
            assert_eq!((back.damage, back.is_dirty(), back.is_live()), (Some(Damage::Former), true, false), "cut at {cut}");
            assert_eq!((back.project, back.path.as_deref()), (sample(), Some(path.as_path())));
        }
        std::fs::write(&path, vec![0; 5000]).unwrap();
        assert_eq!(Document::open(&path).unwrap().damage, Some(Damage::Former));
        let text = String::from_utf8(whole.clone()).unwrap();
        std::fs::write(&path, text.replacen("\"num\": 30", "\"num\": 0", 1)).unwrap();
        let back = Document::open(&path).unwrap();
        assert!(matches!(back.damage, Some(Damage::Repaired(1..))) && back.is_dirty() && back.project.video_tracks[0].name == "Later");
        // A name with a broken letter.
        let mut broken = whole.clone();
        let at = text.find("Later").unwrap();
        broken[at] = 0xff;
        std::fs::write(&path, &broken).unwrap();
        assert!(Document::open(&path).unwrap().project.video_tracks[0].name.ends_with("ater"));
        for (other, says) in [("Dear diary".to_owned(), "unreadable"), (text.replacen("\"version\": ", "\"version\": 9", 1), "newer version")] {
            std::fs::write(&path, other).unwrap();
            assert!(Document::open(&path).unwrap_err().contains(says));
        }
        // Without a backup, there is only the reason.
        std::fs::remove_file(sibling(&path, "bak")).unwrap();
        std::fs::write(&path, &whole[..400]).unwrap();
        assert!(Document::open(&path).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// What could not be read again is not written over what can.
    #[test]
    fn an_unreadable_project_is_not_saved_over_the_former_one() {
        let dir = std::env::temp_dir().join(format!("rustyveg-unreadable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("film.rveg");
        let mut d = Document::new(sample());
        d.save_as(&path).unwrap();
        d.edit("Broken", |p| p.master_volume_db = rveg_core::Param::constant(f32::NAN));
        assert!(d.save_as(&path).is_err() && d.is_dirty());
        assert_eq!(load(&path).unwrap(), sample());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_state_is_described_by_what_changed() {
        let step = |a: &str, b: &str| StepFile::Pieces { label: String::new(), size: b.len(), pieces: pieces(a, b) };
        for (a, b) in [
            ("{a{b{c", "{a{b{c"),
            ("{a{b{c", "{a{x{c"),
            ("{a{b{c", "{a{c"),
            ("{a{c", "{a{b{c"),
            ("", "{a"),
            ("{a", ""),
            ("{a{a{a", "{a{a"),
            ("{a{b", "x{y{z"),
            ("{a{b{a", "{a{b{a{b{a"),
            ("{é{è{ê", "{é{ê{è"),
            ("été", "êtê"),
        ] {
            assert_eq!(patched(a, &step(a, b)).as_deref(), Some(b), "{a} → {b}");
        }
        assert_eq!(patched("{a{b", &step("{a{b{c", "{a{b{d")), None, "not the state it was made from");
        // Everything moved: what the clips contain is not stored again.
        let clip = |k: usize, start: usize| format!("{{\"id\":{k},\"start\":{start},\"keys\":[{{\"value\":{k},\"curve\":\"{}\"}}]}},", "smooth".repeat(50));
        let all = |by: usize| (0..100).map(|k| clip(k, 1000 * k + by)).collect::<String>();
        let (a, b) = (all(0), all(7));
        let moved = step(&a, &b);
        assert_eq!(patched(&a, &moved).as_deref(), Some(b.as_str()));
        assert!(serde_json::to_string(&moved).unwrap().len() < b.len() / 5);
    }

    /// The history written by a version up to 0.8.0 is still read.
    #[test]
    fn an_older_history_is_read() {
        let (mut now, mut before) = (sample(), sample());
        now.video_tracks[0].name = "Now".into();
        before.video_tracks[0].events[0].start = Time::from_seconds(2.0);
        before.markers.clear();
        let lines = |p: &Project| serde_json::to_string_pretty(p).unwrap().lines().map(str::to_owned).collect::<Vec<_>>();
        let (from, to) = (lines(&now), lines(&before));
        let head = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
        let tail = from.iter().rev().zip(to.iter().rev()).take_while(|(a, b)| a == b).count();
        let step = serde_json::json!({ "label": "Move", "head": head, "tail": tail, "lines": to[head..to.len() - tail] });
        let file = serde_json::json!({ "format": HISTORY_FORMAT, "version": 1, "project": now, "undo": [step], "redo": [] });
        let mut history = History::from_file(&file.to_string(), &now).unwrap();
        assert_eq!(history.undo(&mut now).as_deref(), Some("Move"));
        assert_eq!(now, before);
    }

    #[test]
    fn history_survives_save_and_reopen() {
        let dir = std::env::temp_dir().join(format!("rustyveg-hist-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("essai.rveg");
        let mut d = Document::new(sample());
        let mut states = vec![d.project.clone()];
        for k in 1..=40 {
            d.edit(&format!("Step {k}"), |p| p.video_tracks[0].events[0].start = Time::from_seconds(1.0 + k as f64 / 10.0));
            states.push(d.project.clone());
        }
        d.edit("Rename", |p| p.video_tracks[0].name = "Images".into());
        states.push(d.project.clone());
        d.undo();
        d.save_as(&path).unwrap();
        // On disk, states are only differences: much smaller than 41 projects.
        let size = fs::metadata(history_path(&path)).unwrap().len() as usize;
        assert!(size < to_json(&d.project).len() * 8, "history too large: {size} bytes");

        let mut r = Document::open(&path).unwrap();
        assert!(!r.is_dirty());
        assert_eq!(r.history.labels().collect::<Vec<_>>(), d.history.labels().collect::<Vec<_>>());
        assert_eq!(r.history.redo_label(), Some("Rename"));
        assert_eq!(r.redo().as_deref(), Some("Rename"));
        assert_eq!(r.project, states[41]);
        r.undo();
        for k in (0..40).rev() {
            assert_eq!(r.undo().as_deref(), Some(format!("Step {}", k + 1).as_str()));
            assert_eq!(r.project, states[k]);
        }
        assert!(r.undo().is_none());

        // Project modified elsewhere (without its history): the history is ignored.
        save(&states[3], &path).unwrap();
        assert!(Document::open(&path).unwrap().history.is_empty());
        // Project saved without history: the old history file disappears.
        let mut fresh = Document::new(sample());
        fresh.save_as(&path).unwrap();
        assert!(!history_path(&path).exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn atomic_save_keeps_a_backup() {
        let dir = std::env::temp_dir().join(format!("rustyveg-doc-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("essai.rveg");
        let mut d = Document::new(sample());
        d.save_as(&path).unwrap();
        assert!(!d.is_dirty());
        d.edit("Rename", |p| p.video_tracks[0].name = "B".into());
        assert_eq!(d.title(), "essai *");
        d.save_as(&path).unwrap();
        assert_eq!(load(&path).unwrap().video_tracks[0].name, "B");
        assert_eq!(load(&sibling(&path, "bak")).unwrap().video_tracks[0].name, "V1");
        assert!(!sibling(&path, "tmp").exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_autosave_goes_back_into_its_project() {
        let dir = std::env::temp_dir().join(format!("rustyveg-recover-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (path, auto) = (dir.join("essai.rveg"), dir.join("auto.rveg"));
        let mut d = Document::new(sample());
        d.edit("First", |p| p.video_tracks[0].name = "A".into());
        d.save_as(&path).unwrap();
        d.edit("Second", |p| p.video_tracks[0].name = "B".into());
        let view = View { region: Some((Time::ZERO, Time::from_seconds(2.0))), ..View::default() };
        Autosave::new(Some(&path), "2026-12-22 14:05:03".into()).write(&d.project, &view, &auto).unwrap();
        assert_eq!(Autosave::read(&auto).unwrap().of(), Some(path.as_path()));
        assert_eq!(Autosave::read(&path), None, "a project is not an autosave");
        // The work is back, still to be saved, and Ctrl+Z goes through what was saved to the
        // steps before it.
        let mut r = Document::recover(&auto).unwrap();
        assert_eq!((r.path.as_deref(), r.project.video_tracks[0].name.as_str(), r.is_dirty()), (Some(path.as_path()), "B", true));
        assert_eq!(r.view.region, view.region);
        r.undo().unwrap();
        assert_eq!(r.project.video_tracks[0].name, "A");
        r.undo().unwrap();
        assert_eq!(r.project.video_tracks[0].name, "V1");
        // Its project is gone: it opens without a name, still to be saved.
        fs::remove_file(&path).unwrap();
        let r = Document::recover(&auto).unwrap();
        assert_eq!((r.path.as_deref(), r.project.video_tracks[0].name.as_str(), r.is_dirty()), (None, "B", true));
        // What it named from its folder is still there.
        let mut gathered = d.project.clone();
        let id = gathered.add_media("voice", crate::MediaSource::File { path: "Media/voice.wav".into() });
        Autosave::new(Some(&path), String::new()).write(&gathered, &view, &auto).unwrap();
        let r = Document::recover(&auto).unwrap();
        assert_eq!(r.project.media_item(id).unwrap().source, crate::MediaSource::File { path: dir.join("Media/voice.wav") });
        // It never had one; an autosave opens as a project too.
        Autosave::new(None, String::new()).write(&d.project, &View::default(), &auto).unwrap();
        assert!(Autosave::read(&auto).unwrap().of().is_none());
        assert!(Document::recover(&auto).unwrap().is_dirty());
        assert_eq!(load(&auto).unwrap(), d.project);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_version_is_read_for_the_project_wherever_it_went() {
        let dir = std::env::temp_dir().join(format!("rustyveg-version-{}", std::process::id()));
        let (old, new, auto) = (dir.join("old/film.rveg"), dir.join("new/film 2.rveg"), dir.join("version.rveg"));
        for f in [&old, &new] {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
        }
        let mut then = sample();
        let id = then.add_media("voice", crate::MediaSource::File { path: "Media/voice.wav".into() });
        let view = View { cursor: Time::from_seconds(3.0), ..View::default() };
        Autosave::new(Some(&old), String::new()).write(&then, &view, &auto).unwrap();
        let file = |p: &Project| p.media_item(id).unwrap().source.clone();
        // The same folder, whatever its name: as it says. Elsewhere: from where it was.
        let (p, v) = Autosave::open(&auto, Some(&old.with_file_name("other.rveg"))).unwrap();
        assert_eq!((file(&p), v.cursor), (crate::MediaSource::File { path: "Media/voice.wav".into() }, view.cursor));
        let (p, _) = Autosave::open(&auto, Some(&new)).unwrap();
        assert_eq!(file(&p), crate::MediaSource::File { path: dir.join("old/Media/voice.wav") });
        // Back into the project under its new name, which knows nothing of the old one.
        let mut now = Document::new(sample());
        now.edit("Since", |p| p.video_tracks[0].name = "Now".into());
        now.save_as(&new).unwrap();
        let mut d = Document::recover_into(&auto, Some(&new)).unwrap();
        assert_eq!((d.path.as_deref(), d.is_dirty(), d.view.cursor), (Some(new.as_path()), true, view.cursor));
        assert_eq!(file(&d.project), crate::MediaSource::File { path: dir.join("old/Media/voice.wav") });
        d.undo().unwrap();
        assert_eq!(d.project.video_tracks[0].name, "Now");
        // What cannot be read says why.
        fs::write(&auto, "{").unwrap();
        assert!(Autosave::open(&auto, Some(&new)).is_err());
        assert!(Document::recover_into(&auto, Some(&new)).is_err());
        fs::remove_dir_all(dir).ok();
    }
}
