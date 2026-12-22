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
//! by its difference from the next one (a few lines of JSON), not in full. The file is only
//! used if it matches the open project exactly; otherwise it is ignored.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use rveg_core::Time;
use rveg_core::i18n::n_;
use rveg_core::tr;

use crate::model::{Id, Project};

pub const FORMAT: &str = "rustyveg-project";
pub const VERSION: u32 = 1;
pub const EXTENSION: &str = "rveg";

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
}

impl View {
    fn is_default(&self) -> bool {
        *self == View::default()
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
    let out = FileOut { format: FORMAT, version: VERSION, generator: format!("Rustyveg {}", env!("CARGO_PKG_VERSION")), autosave, project, view };
    serde_json::to_string_pretty(&out).expect("a project is always serializable")
}

/// File text → project.
pub fn from_json(text: &str) -> Result<Project, String> {
    from_json_with_view(text).map(|(p, _)| p)
}

/// File text → project and view (region, cursor).
pub fn from_json_with_view(text: &str) -> Result<(Project, View), String> {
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
    let file: FileIn = serde_json::from_str(text).map_err(|e| tr!("corrupted project: {error}", error = e))?;
    let mut project = file.project;
    let mut view = file.view;
    // An empty or reversed region is useless.
    view.region = view.region.filter(|(a, b)| b > a && *a >= Time::ZERO);
    view.cursor = view.cursor.max(Time::ZERO);
    view.marks.retain(|_, (a, b)| *b > *a && *a >= Time::ZERO);
    // Risk-free repairs: event order and identifier counter.
    for t in &mut project.video_tracks {
        t.sort();
    }
    for t in &mut project.audio_tracks {
        t.sort();
    }
    let max_id = project
        .media
        .iter()
        .flat_map(|m| std::iter::once(m.id.0).chain(m.parts.iter().map(|part| part.id.0)))
        .chain(project.video_tracks.iter().flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().map(|e| e.id.0))))
        .chain(project.audio_tracks.iter().flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().map(|e| e.id.0))))
        .max()
        .unwrap_or(0);
    project.next_id = project.next_id.max(max_id + 1);
    Ok((project, view))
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
    write_atomic(path, to_json_with_view(project, view).as_bytes(), true).map_err(|e| tr!("can't save {file}: {error}", file = path.display(), error = e))
}

pub fn load(path: &Path) -> Result<Project, String> {
    load_with_view(path).map(|(p, _)| p)
}

pub fn load_with_view(path: &Path) -> Result<(Project, View), String> {
    let text = fs::read_to_string(path).map_err(|e| tr!("can't open {file}: {error}", file = path.display(), error = e))?;
    from_json_with_view(&text)
}

/// History file of a project: `project.rveg` → `project.rveg.history`.
pub fn history_path(path: &Path) -> PathBuf {
    sibling(path, "history")
}

pub const HISTORY_FORMAT: &str = "rustyveg-history";

/// A history state on disk: its JSON text, described by its difference from the neighboring state
/// (common lines kept at the start and end, the middle replaced).
#[derive(Serialize, Deserialize)]
struct StepFile {
    label: String,
    head: usize,
    tail: usize,
    lines: Vec<String>,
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
}

fn json_lines(p: &Project) -> Vec<String> {
    serde_json::to_string_pretty(p).expect("a project is always serializable").lines().map(str::to_owned).collect()
}

/// `to` described relative to `from`.
fn diff_lines(label: &str, from: &[String], to: &[String]) -> StepFile {
    let head = from.iter().zip(to).take_while(|(a, b)| a == b).count();
    let room = from.len().min(to.len()) - head;
    let tail = from.iter().rev().zip(to.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    StepFile { label: label.to_owned(), head, tail, lines: to[head..to.len() - tail].to_vec() }
}

/// Inverse of [`diff_lines`]; `None` if the step doesn't apply to `from`.
fn patch_lines(from: &[String], step: &StepFile) -> Option<Vec<String>> {
    if step.head + step.tail > from.len() {
        return None;
    }
    let mut out = Vec::with_capacity(step.head + step.lines.len() + step.tail);
    out.extend_from_slice(&from[..step.head]);
    out.extend(step.lines.iter().cloned());
    out.extend_from_slice(&from[from.len() - step.tail..]);
    Some(out)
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
        let base = json_lines(current);
        let chain = |stack: &[(String, Project)]| {
            let mut prev = base.clone();
            stack
                .iter()
                .rev()
                .map(|(label, p)| {
                    let next = json_lines(p);
                    let step = diff_lines(label, &prev, &next);
                    prev = next;
                    step
                })
                .collect()
        };
        let file = HistoryFile { format: HISTORY_FORMAT.into(), version: VERSION, project: current.clone(), undo: chain(&self.undo), redo: chain(&self.redo) };
        serde_json::to_string(&file).expect("a history is always serializable")
    }

        /// History read from a file, if it does lead to the project `current` (otherwise `None`).
    pub fn from_file(text: &str, current: &Project) -> Option<History> {
        let file: HistoryFile = serde_json::from_str(text).ok()?;
        if file.format != HISTORY_FORMAT || file.version > VERSION || file.project != *current {
            return None;
        }
        let base = json_lines(current);
        let unchain = |steps: &[StepFile]| -> Option<Vec<(String, Project)>> {
            let mut prev = base.clone();
            let mut out = Vec::with_capacity(steps.len());
            for step in steps {
                let next = patch_lines(&prev, step)?;
                out.push((step.label.clone(), serde_json::from_str(&next.join("\n")).ok()?));
                prev = next;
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
        /// State at the last history point.
    baseline: Project,
    revision: u64,
    saved_revision: u64,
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
    pub fn new(project: Project) -> Document {
        let revision = next_revision();
        Document {
            baseline: project.clone(),
            project,
            path: None,
            history: History::default(),
            view: View::default(),
            saved_view: View::default(),
            revision,
            saved_revision: revision,
        }
    }

    pub fn open(path: &Path) -> Result<Document, String> {
        let (project, view) = load_with_view(path)?;
        let mut d = Document::new(project);
        d.path = Some(path.to_path_buf());
        (d.view, d.saved_view) = (view.clone(), view);
        // The history of previous sessions, if it was saved with this project.
        if let Some(h) = fs::read_to_string(history_path(path)).ok().and_then(|t| History::from_file(&t, &d.project)) {
            d.history = h;
        }
        crate::edit::adopt_sounds(&mut d.project);
        d.baseline = d.project.clone();
        Ok(d)
    }

    /// The work that the autosave `file` kept, still to be saved. It goes back into the project it
    /// is a copy of as one step of its history: Ctrl+Z gives the project as it was last saved.
    /// Without that project (never saved, or gone since), it opens without a name.
    pub fn recover(file: &Path) -> Result<Document, String> {
        let text = fs::read_to_string(file).map_err(|e| tr!("can't open {file}: {error}", file = file.display(), error = e))?;
        let (mut project, view) = from_json_with_view(&text)?;
        crate::edit::adopt_sounds(&mut project);
        let of = autosave_in(&text);
        if let Some(mut d) = of.as_ref().and_then(Autosave::of).and_then(|p| Document::open(p).ok()) {
            let before = std::mem::replace(&mut d.project, project);
            d.commit(n_("Autosave restored"), before);
            d.view = view;
            return Ok(d);
        }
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
        crate::edit::follow_pictures(&mut self.project);
        self.revision = next_revision();
    }

        /// State of the project at the last history point (starting point of a gesture in progress).
    pub fn baseline(&self) -> &Project {
        &self.baseline
    }

        /// Records the live modifications as a step named `label`.
    pub fn checkpoint(&mut self, label: &str) -> bool {
        crate::edit::follow_pictures(&mut self.project);
        if self.project == self.baseline {
            return false;
        }
        let before = std::mem::replace(&mut self.baseline, self.project.clone());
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
        crate::edit::follow_pictures(&mut self.project);
        if self.project == before {
            return false;
        }
        self.history.record(label, before);
        self.baseline = self.project.clone();
        self.revision = next_revision();
        true
    }

    pub fn undo(&mut self) -> Option<String> {
        self.checkpoint(n_("Change"));
        let l = self.history.undo(&mut self.project)?;
        self.baseline = self.project.clone();
        self.revision = next_revision();
        Some(l)
    }

    pub fn redo(&mut self) -> Option<String> {
        self.revert_live();
        let l = self.history.redo(&mut self.project)?;
        self.baseline = self.project.clone();
        self.revision = next_revision();
        Some(l)
    }

        /// Version number of the content (changes on every modification, undo included); never
        /// the same for two different documents.
    pub fn revision(&self) -> u64 {
        self.revision
    }

        /// Modified since saving? The edit, the render region or in and out points (not the
        /// cursor).
    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision || self.view.region != self.saved_view.region || self.view.marks != self.saved_view.marks
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        save_with_view(&self.project, &self.view, path)?;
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
    use rveg_core::{Curve, Envelope, PluginRef, Time};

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

    #[test]
    fn line_diffs_round_trip() {
        let l = |s: &str| s.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        for (a, b) in [("a b c", "a b c"), ("a b c", "a x c"), ("a b c", "a c"), ("a c", "a b c"), ("", "a"), ("a", ""), ("a a a", "a a"), ("a b", "x y z"), ("a b a", "a b a b a")] {
            let (a, b) = (l(a), l(b));
            let step = diff_lines("", &a, &b);
            assert_eq!(patch_lines(&a, &step).unwrap(), b, "{a:?} → {b:?}");
        }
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
        // It never had one; an autosave opens as a project too.
        Autosave::new(None, String::new()).write(&d.project, &View::default(), &auto).unwrap();
        assert!(Autosave::read(&auto).unwrap().of().is_none());
        assert!(Document::recover(&auto).unwrap().is_dirty());
        assert_eq!(load(&auto).unwrap(), d.project);
        fs::remove_dir_all(dir).ok();
    }
}
