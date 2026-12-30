//! Autosaves: after a crash, the work that was not saved comes back.
//!
//! Two kinds, both in `%APPDATA%\Rustyveg\autosaves`, both written by a thread of their own so that
//! editing never waits for the disk, and both project files that open like any other:
//!
//! - The **work in progress** of each open editor (`open\`), rewritten a few seconds after a change
//!   ([`SOON`]) and deleted once the project is saved or closed. A file still there without its
//!   editor means a crash, a frozen window that Windows closed, or a power cut: the next start
//!   offers to bring the work back ([`Autosaves::lost_dialog`]). Whether its editor still runs is
//!   told by a lock that Windows lets go with the program ([`hold`]), so that several editors can
//!   be open together.
//! - The **[versions](crate::versions)** of each project: one every few minutes while it changes, one
//!   at each save, and what would be lost otherwise: "Don't save", "Don't recover", the state before
//!   going back to an earlier one. Nothing is lost on one click. Their pictures are drawn by another
//!   thread, once they are written: a video that does not answer never holds a project back.
//!
//! Automated checks keep nothing, except in the folder `RUSTYVEG_AUTOSAVES` if it is set.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use rveg_core::{Time, tr, trn};
use rveg_engine::document::{Autosave, View};
use rveg_engine::{Document, Id, Project, changes};

use crate::versions::{self, Eye, Version, Why};
use crate::{crash, icons, theme};

/// How long a change stays unwritten, at most (and for as long as the mouse button is held).
const SOON: Duration = Duration::from_secs(10);

/// The folder of the work in progress. Those of the versions all have something else in their name.
pub const OPEN: &str = "open";

/// What makes a project different from its last autosave (its cursor does not).
type Stamp = (u64, Option<(Time, Time)>, BTreeMap<Id, (Time, Time)>);

fn stamp(doc: &Document) -> Stamp {
    (doc.revision(), doc.view.region, doc.view.marks.clone())
}

/// When to write next.
struct Clock {
    /// What is already written.
    written: Stamp,
    due: Option<Instant>,
}

impl Clock {
    /// `true`: it is time to write `now`. The delay runs from the first change not written.
    fn tick(&mut self, now: Instant, stamp: &Stamp, delay: Duration) -> bool {
        if *stamp == self.written {
            self.due = None;
            return false;
        }
        let first = *self.due.get_or_insert(now);
        now.duration_since(first) >= delay
    }

    fn done(&mut self, stamp: Stamp) {
        (self.written, self.due) = (stamp, None);
    }
}

/// What the writing thread does, in order.
enum Job {
    /// The work in progress.
    Work(Contents),
    /// A version, in this folder. `true`: the last one is the same, if it is still there.
    Keep(Contents, PathBuf, Why, Option<Eye>, bool),
    /// The project as it was opened: a version, unless the last one is the same.
    Opened(Contents, PathBuf),
    /// The project of the first folder is now that of the second.
    Follow(PathBuf, PathBuf),
    /// Saved or closed: nothing in progress any more.
    Forget,
    /// The work of a crashed editor is now that of this one.
    Adopt(Lost),
}

struct Contents {
    project: Arc<Project>,
    view: View,
    of: Option<PathBuf>,
    at: String,
}

impl Contents {
    fn of(doc: &Document, project: Arc<Project>) -> Contents {
        Contents { project, view: doc.view.clone(), of: doc.path.clone(), at: crash::now() }
    }

    fn write(&self, file: &Path) -> Result<(), String> {
        Autosave::new(self.of.as_deref(), self.at.clone()).write(&self.project, &self.view, file)
    }
}

/// The work that an editor left when it stopped without closing.
pub struct Lost {
    pub file: PathBuf,
    lock: PathBuf,
    /// Another editor does not offer it at the same time.
    held: File,
    note: Autosave,
}

impl Lost {
    fn let_go(self) {
        drop(self.held);
        let _ = fs::remove_file(self.lock);
    }
}

/// The lock of an editor: `None` while that editor runs.
#[cfg(windows)]
fn hold(lock: &Path) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Shared with nobody: opening it again fails until the program that has it ends, however it
    // ends.
    fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(lock).ok()
}

#[cfg(not(windows))]
fn hold(lock: &Path) -> Option<File> {
    use std::io::Write;
    let runs = |pid: &str| Path::new("/proc").join(pid.trim()).exists();
    if fs::read_to_string(lock).is_ok_and(|pid| !pid.trim().is_empty() && runs(&pid)) {
        return None;
    }
    let mut file = File::create(lock).ok()?;
    write!(file, "{}", std::process::id()).ok()?;
    Some(file)
}

/// The same, a little patient: what looks at every new file, like an antivirus, may have it for an instant.
fn hold_soon(lock: &Path) -> Option<File> {
    (0..5).find_map(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(15));
        }
        hold(lock)
    })
}

/// Puts the work `file` among the versions of its project.
fn put_away(dir: &Path, file: &Path, note: &Autosave) -> io::Result<()> {
    let key = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = note.of().map_or_else(|| versions::untitled(dir, &key), |of| versions::folder(dir, of));
    let to = versions::room(&folder, &note.at)?;
    fs::rename(file, &to)?;
    Version { file: to, at: note.at.clone(), why: Why::GivenUp, name: String::new() }.say()
}

/// The work left by the editors that no longer run, the most recent first. What the project was
/// saved after goes among its versions: there is nothing to bring back.
fn lost(dir: &Path) -> Vec<Lost> {
    let open = dir.join(OPEN);
    let mut found = Vec::new();
    let ours = |p: &PathBuf| p.extension().is_some_and(|x| x == "rveg" || x == "lock");
    let mut names: Vec<PathBuf> = fs::read_dir(&open).into_iter().flatten().flatten().map(|e| e.path()).filter(ours).map(|p| p.with_extension("")).collect();
    names.sort_unstable();
    names.dedup();
    for name in names.into_iter().rev() {
        let (file, lock) = (name.with_extension("rveg"), name.with_extension("lock"));
        let Some(held) = hold_soon(&lock) else { continue };
        // Stopped while writing: the file before is whole.
        let _ = fs::remove_file(name.with_extension("rveg.tmp"));
        let Some(note) = Autosave::read(&file) else {
            // Nothing was in progress.
            drop(held);
            let _ = fs::remove_file(lock);
            continue;
        };
        let lost = Lost { file, lock, held, note };
        let date = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        let saved_since = lost.note.of().and_then(date).is_some_and(|saved| date(&lost.file).is_some_and(|kept| saved > kept));
        if saved_since && put_away(dir, &lost.file, &lost.note).is_ok() {
            lost.let_go();
        } else {
            found.push(lost);
        }
    }
    found
}

/// The name of the project an autosave is a copy of.
pub fn name(of: Option<&Path>) -> String {
    of.and_then(Path::file_stem).map_or_else(|| tr!("Untitled").to_owned(), |s| s.to_string_lossy().into_owned())
}

/// The autosaves of this editor.
pub struct Autosaves {
    /// `None`: nothing is kept.
    dir: Option<PathBuf>,
    /// The work in progress of this editor, and its lock.
    file: PathBuf,
    held: Option<File>,
    jobs: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
    /// What went wrong, until it is told.
    failed: Arc<Mutex<Option<String>>>,
    work: Clock,
    copy: Clock,
    /// Where the versions of the document go.
    place: PathBuf,
    /// The document as it was opened, while nothing changed in it.
    first: Option<(Stamp, Contents)>,
    /// What the last version sent keeps.
    kept: Option<Stamp>,
    /// Montages without a name since the start: each has its versions.
    unnamed: u32,
    /// Grows when a version was written, or its picture drawn.
    news: Arc<AtomicU64>,
    /// `file` is there, or about to be.
    in_progress: bool,
    lost: Vec<Lost>,
    chosen: usize,
    /// The dialog about `lost` was put off.
    later: bool,
}

fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("RUSTYVEG_AUTOSAVES").filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    crate::user_file::kept().then(|| base.join("Rustyveg").join("autosaves"))
}

impl Autosaves {
    pub fn new(doc: &Document) -> Autosaves {
        Autosaves::in_folder(default_dir(), doc)
    }

    fn in_folder(dir: Option<PathBuf>, doc: &Document) -> Autosaves {
        let clock = || Clock { written: stamp(doc), due: None };
        let mut a = Autosaves {
            dir: None,
            file: PathBuf::new(),
            held: None,
            jobs: None,
            worker: None,
            failed: Arc::default(),
            work: clock(),
            copy: clock(),
            place: PathBuf::new(),
            first: None,
            kept: None,
            unnamed: 0,
            news: Arc::default(),
            in_progress: false,
            lost: Vec::new(),
            chosen: 0,
            later: false,
        };
        let Some(dir) = dir else { return a };
        let open = dir.join(OPEN);
        if let Err(e) = fs::create_dir_all(&open) {
            a.failed = Arc::new(Mutex::new(Some(format!("{}: {e}", open.display()))));
            return a;
        }
        a.lost = lost(&dir);
        let start = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        a.file = open.join(format!("{start}-{}.rveg", std::process::id()));
        a.held = hold(&a.file.with_extension("lock"));
        let (jobs, todo) = channel();
        let (untitled, of_all, failed) = (dir.clone(), a.news.clone(), a.failed.clone());
        let (draw, to_draw) = channel::<(PathBuf, Contents, Eye)>();
        let _ = std::thread::Builder::new().name("pictures of versions".into()).spawn(move || {
            for (file, c, eye) in to_draw {
                if versions::picture(&file, &c.project, c.view.cursor, &eye).is_some() {
                    of_all.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        let writer = Writer { file: a.file.clone(), last: None, draw, news: a.news.clone() };
        a.worker = std::thread::Builder::new().name("autosave".into()).spawn(move || {
            versions::thin_untitled(&untitled);
            writer.work(&todo, &failed);
        }).ok();
        a.jobs = Some(jobs);
        a.dir = Some(dir);
        a.settle(doc);
        a
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// Where the versions of `doc`, which has just opened, go; and what it was.
    fn settle(&mut self, doc: &Document) {
        let Some(dir) = &self.dir else { return };
        self.place = match &doc.path {
            Some(of) => versions::folder(dir, of),
            None => {
                self.unnamed += 1;
                versions::untitled(dir, &format!("{} {}", self.file.display(), self.unnamed))
            }
        };
        self.kept = None;
        self.first = (doc.path.is_some() && !doc.is_dirty()).then(|| (stamp(doc), Contents::of(doc, Arc::new(doc.project.clone()))));
    }

    /// The folder of all the versions, and that of the document open; `None`: nothing is kept.
    pub fn places(&self) -> Option<(&Path, &Path)> {
        self.dir.as_deref().map(|dir| (dir, self.place.as_path()))
    }

    /// Changes when there is a new version, or a new picture.
    pub fn news(&self) -> u64 {
        self.news.load(Ordering::Relaxed)
    }

    /// As it was opened is kept before what replaces it.
    fn keep_first(&mut self, now: &Stamp) {
        if let Some((_, c)) = self.first.take_if(|f| f.0 != *now) {
            self.send(Job::Opened(c, self.place.clone()));
        }
    }

    /// Keeps a version right now, unless the last one is the same: it is then said to be `why` too.
    pub fn keep(&mut self, doc: &Document, project: Arc<Project>, why: Why, eye: Option<Eye>) {
        let now = stamp(doc);
        self.keep_first(&now);
        let same = self.kept.as_ref() == Some(&now);
        self.send(Job::Keep(Contents::of(doc, project), self.place.clone(), why, eye, same));
        self.copy.done(now.clone());
        self.kept = Some(now);
    }

    /// The document was saved, maybe under another name: its versions follow.
    pub fn saved(&mut self, doc: &Document, project: Arc<Project>, eye: Option<Eye>) {
        let Some(to) = self.dir.as_deref().zip(doc.path.as_deref()).map(|(dir, of)| versions::folder(dir, of)) else { return };
        let from = std::mem::replace(&mut self.place, to.clone());
        if from != to {
            self.send(Job::Follow(from, to));
        }
        // Saved again without a change: there is nothing to keep.
        if self.first.as_ref().is_none_or(|f| f.0 != stamp(doc)) {
            self.keep(doc, project, Why::Saved, eye);
        }
    }

    /// Another document: what was in progress in the one before is over.
    pub fn opened(&mut self, doc: &Document) {
        self.settle(doc);
        if std::mem::take(&mut self.in_progress) {
            self.send(Job::Forget);
        }
        self.work.done(stamp(doc));
        self.copy.done(stamp(doc));
        if doc.is_dirty() {
            // Recovered, still to be saved.
            self.work.written.0 = 0;
        }
    }

    /// Keeps what must be, at each frame. `busy`: a gesture is under way, it is written after it.
    /// `minutes`: between two versions; `eye`: what draws the picture of one. Returns what went wrong.
    pub fn tick(&mut self, ctx: &egui::Context, doc: &Document, project: impl FnOnce() -> Arc<Project>, eye: impl FnOnce() -> Option<Eye>, busy: bool, minutes: u32) -> Option<String> {
        self.jobs.as_ref()?;
        let (now, stamp) = (Instant::now(), stamp(doc));
        if !doc.is_dirty() {
            if std::mem::take(&mut self.in_progress) {
                self.send(Job::Forget);
            }
            self.work.done(stamp.clone());
        }
        self.keep_first(&stamp);
        let every = Duration::from_secs(u64::from(minutes.max(1)) * 60);
        let (work, copy) = (self.work.tick(now, &stamp, SOON), self.copy.tick(now, &stamp, every));
        if (work || copy) && !busy {
            let project = project();
            if work {
                self.send(Job::Work(Contents::of(doc, project.clone())));
                self.work.done(stamp.clone());
                self.in_progress = true;
            }
            if copy {
                self.keep(doc, project, Why::Timed, eye());
            }
        }
        // The interface sleeps when nothing moves: it wakes up for the last change made.
        for (clock, delay) in [(&self.work, SOON), (&self.copy, every)] {
            if let Some(first) = clock.due {
                ctx.request_repaint_after(delay.saturating_sub(now.duration_since(first)) + Duration::from_millis(50));
            }
        }
        self.failed.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// The project is about to be closed without being saved.
    pub fn given_up(&mut self, doc: &Document) {
        self.keep(doc, Arc::new(doc.project.clone()), Why::GivenUp, None);
    }

    /// `lost` is open here, still to be saved: its file is now the work in progress of this editor,
    /// until the next one is written.
    pub fn adopt(&mut self, lost: Lost) {
        self.in_progress = true;
        self.send(Job::Adopt(lost));
    }

    /// It could not be opened: it stays where it is.
    pub fn give_back(&mut self, lost: Lost) {
        self.lost.push(lost);
        self.later = true;
    }

    /// The editor closes, or crashes. `unsaved`: with work that nobody gave up; it is written one
    /// last time, as it was before the gesture under way, and stays for the next start.
    pub fn end(&mut self, doc: &Document, unsaved: bool) {
        if self.jobs.is_none() {
            return;
        }
        if unsaved {
            self.send(Job::Work(Contents::of(doc, Arc::new(doc.baseline().clone()))));
        } else {
            self.send(Job::Forget);
        }
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.held = None;
        if !unsaved {
            let _ = fs::remove_file(self.file.with_extension("lock"));
        }
    }

    // ---- What a crash left ---------------------------------------------------------------------

    /// The dialog about lost work is open: the keyboard is its own.
    pub fn asking(&self) -> bool {
        !self.lost.is_empty() && !self.later
    }

    /// At the start, after a crash: offers to bring the work back.
    pub fn lost_dialog(&mut self, ctx: &egui::Context) -> Option<Lost> {
        if !self.asking() {
            return None;
        }
        self.chosen = self.chosen.min(self.lost.len() - 1);
        let (mut recover, mut drop_it) = (false, false);
        egui::Modal::new(egui::Id::unique("lost work")).show(ctx, |ui| {
            ui.set_width(460.0);
            theme::title(ui, icons::RESET, tr!("Recover your work?"), "");
            ui.label(trn!("Rustyveg stopped before this project was saved. It was kept:", "Rustyveg stopped before these projects were saved. They were kept:", self.lost.len()));
            ui.add_space(4.0);
            for (i, lost) in self.lost.iter().enumerate() {
                if row(ui, i == self.chosen, &name(lost.note.of()), &versions::date(&lost.note.at, &crash::now())) {
                    self.chosen = i;
                }
                if let Some(folder) = lost.note.of().and_then(Path::parent) {
                    ui.indent(i, |ui| theme::line(ui, theme::note(folder.display().to_string())));
                }
            }
            theme::buttons(ui, |ui| {
                recover = theme::main_button(ui, true, tr!("Recover")).clicked();
                drop_it = theme::other_button(ui, tr!("Don't recover")).on_hover_text(tr!("It stays in File > Earlier versions")).clicked();
                self.later |= theme::other_button(ui, tr!("Later")).on_hover_text(tr!("Asked again at the next start")).clicked();
            });
        });
        if recover {
            self.later = self.lost.len() > 1;
            return Some(self.lost.remove(self.chosen));
        }
        if drop_it {
            let lost = self.lost.remove(self.chosen);
            if let Some(Err(e)) = self.dir.as_ref().map(|dir| put_away(dir, &lost.file, &lost.note)) {
                *self.failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
            } else {
                lost.let_go();
            }
        }
        None
    }
}

/// A line to choose, all of it: a name, and a date at its right end. `true` when it is clicked.
fn row(ui: &mut egui::Ui, chosen: bool, name: &str, at: &str) -> bool {
    ui.add_space(2.0);
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), theme::ROW + 4.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, theme::ROUND, if chosen { theme::CHOSEN } else if r.hovered() { theme::RAISED } else { theme::BAR });
    let date = painter.layout_no_wrap(at.to_owned(), theme::digits(theme::BODY), theme::TEXT);
    let (left, right) = (rect.left() + 7.0, rect.right() - date.size().x - 7.0);
    let name = theme::cut(&painter, name, theme::bold(theme::BODY), theme::BRIGHT, right - left - 10.0);
    painter.galley(egui::pos2(left, rect.center().y - name.size().y / 2.0), name, theme::BRIGHT);
    painter.galley(egui::pos2(right, rect.center().y - date.size().y / 2.0), date, theme::TEXT);
    r.clicked()
}

/// The last version in `folder`, if it is as `c`.
fn last_if_same(c: &Contents, folder: &Path) -> Option<Version> {
    let v = versions::list(folder).into_iter().next()?;
    let (p, _) = v.open(c.of.as_deref()).ok()?;
    changes::same(&p, &c.project).then_some(v)
}

/// The writing thread.
struct Writer {
    /// The work in progress.
    file: PathBuf,
    /// The version written last.
    last: Option<Version>,
    /// Who draws the pictures of the versions.
    draw: Sender<(PathBuf, Contents, Eye)>,
    news: Arc<AtomicU64>,
}

impl Writer {
    fn work(mut self, todo: &Receiver<Job>, failed: &Mutex<Option<String>>) {
        for job in todo {
            if let Err(e) = self.one(job) {
                *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            }
        }
    }

    fn one(&mut self, job: Job) -> Result<(), String> {
        let told = |e: io::Error| e.to_string();
        match job {
            Job::Work(c) => c.write(&self.file).inspect(|()| crash::work_kept(true)),
            Job::Keep(c, folder, why, eye, same) => {
                // (Read again: it may have been given a name since, or taken away.)
                let known = self.last.as_ref().filter(|v| same && v.file.exists()).map(|v| Version::read(v.file.clone()));
                if let Some(mut v) = known.or_else(|| last_if_same(&c, &folder)) {
                    if why == Why::Asked || v.why == Why::Timed {
                        v.why = why;
                        v.say().map_err(told)?;
                    }
                    self.last = Some(v);
                    self.news.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                let file = self.keep(&c, &folder, why)?;
                if let Some(eye) = eye {
                    let _ = self.draw.send((file, c, eye));
                }
                Ok(())
            }
            Job::Opened(c, folder) => {
                if last_if_same(&c, &folder).is_some() { Ok(()) } else { self.keep(&c, &folder, Why::Opened).map(drop) }
            }
            Job::Follow(from, to) => {
                versions::follow(&from, &to, &crash::now()).map_err(told)?;
                // Those of a montage never saved have moved.
                if let Some(v) = self.last.as_mut().filter(|v| !v.file.exists())
                    && let Some(name) = v.file.file_name()
                {
                    v.file = to.join(name);
                }
                Ok(())
            }
            Job::Forget => {
                crash::work_kept(false);
                match fs::remove_file(&self.file) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
                    _ => Ok(()),
                }
            }
            Job::Adopt(lost) => {
                fs::rename(&lost.file, &self.file).map_err(told)?;
                crash::work_kept(true);
                lost.let_go();
                Ok(())
            }
        }
    }

    fn keep(&mut self, c: &Contents, folder: &Path, why: Why) -> Result<PathBuf, String> {
        let v = Version { file: versions::room(folder, &c.at).map_err(|e| e.to_string())?, at: c.at.clone(), why, name: String::new() };
        c.write(&v.file)?;
        let file = v.file.clone();
        let said = v.say().map_err(|e| e.to_string());
        self.news.fetch_add(1, Ordering::Relaxed);
        self.last = Some(v);
        said.map(|()| file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rveg-autosaves-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Folder(dir)
        }

        fn start(&self, doc: &Document) -> Autosaves {
            Autosaves::in_folder(Some(self.0.clone()), doc)
        }

        /// The editor stops without closing: Windows lets go of its lock, its files stay.
        fn crash(mut a: Autosaves) {
            a.jobs = None;
            a.worker.take().unwrap().join().unwrap();
        }

        fn in_progress(&self) -> usize {
            fs::read_dir(self.0.join(OPEN)).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "rveg")).count()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn changed(doc: &mut Document, name: &str) {
        doc.edit("Change", |p| {
            let id = p.new_id();
            p.video_tracks.push(rveg_engine::VideoTrack::new(id, name));
        });
    }

    fn keep(a: &mut Autosaves, doc: &Document) {
        a.work.due = Some(Instant::now() - SOON);
        assert_eq!(a.tick(&egui::Context::default(), doc, || Arc::new(doc.project.clone()), || None, false, 5), None);
    }

    #[test]
    fn work_is_written_soon_after_a_change() {
        let at = |s: u64| Instant::now() + Duration::from_secs(s);
        let (a, b) = ((1, None, BTreeMap::new()), (2, None, BTreeMap::new()));
        let start = at(0);
        let mut c = Clock { written: a.clone(), due: None };
        assert!(!c.tick(start, &a, SOON));
        assert!(!c.tick(start + Duration::from_secs(60), &b, SOON), "the delay runs from the change");
        assert!(!c.tick(start + Duration::from_secs(69), &b, SOON));
        assert!(c.tick(start + Duration::from_secs(70), &b, SOON));
        c.done(b.clone());
        assert!(!c.tick(start + Duration::from_secs(900), &b, SOON), "nothing new");
    }

    #[test]
    fn work_comes_back_after_a_crash_and_only_then() {
        let dir = Folder::new("crash");
        let mut doc = Document::new(Project::default());
        let mut a = dir.start(&doc);
        assert!(!a.asking());
        changed(&mut doc, "mine");
        keep(&mut a, &doc);
        // Another editor starts meanwhile: this one still runs, there is nothing to recover.
        let empty = Document::new(Project::default());
        let mut other = dir.start(&empty);
        assert!(!other.asking());
        other.end(&empty, false);
        Folder::crash(a);
        assert_eq!(dir.in_progress(), 1);
        // The next one offers it. It crashes too before an answer: it is offered again.
        let a = dir.start(&empty);
        assert_eq!(a.lost.len(), 1);
        let third = dir.start(&empty);
        assert!(!third.asking(), "already offered by the other editor");
        Folder::crash(third);
        Folder::crash(a);
        let mut a = dir.start(&empty);
        let lost = a.lost.remove(0);
        let mut back = Document::recover(&lost.file).unwrap();
        assert_eq!(back.project, doc.project);
        a.opened(&back);
        a.adopt(lost);
        // It is never without a file, even if this editor crashes right away.
        Folder::crash(a);
        let mut a = dir.start(&empty);
        let lost = a.lost.remove(0);
        a.opened(&back);
        a.adopt(lost);
        // Saved, then closed: nothing is left.
        let path = dir.0.join("saved.rveg");
        back.save_as(&path).unwrap();
        keep(&mut a, &back);
        a.end(&back, false);
        assert_eq!(fs::read_dir(dir.0.join(OPEN)).unwrap().count(), 0);
        assert!(!dir.start(&empty).asking());
    }

    #[test]
    fn a_crash_writes_the_last_change() {
        let dir = Folder::new("last");
        let mut doc = Document::new(Project::default());
        let mut a = dir.start(&doc);
        changed(&mut doc, "just before");
        // A gesture is under way: it is left out.
        doc.project.video_tracks[0].name = "half done".into();
        a.end(&doc, true);
        drop(a);
        let a = dir.start(&doc);
        assert_eq!(Document::recover(&a.lost[0].file).unwrap().project.video_tracks[0].name, "just before");
    }

    #[test]
    fn work_saved_since_goes_among_the_copies() {
        let dir = Folder::new("since");
        fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("film.rveg");
        let mut doc = Document::new(Project::default());
        doc.save_as(&path).unwrap();
        let mut a = dir.start(&doc);
        changed(&mut doc, "lost");
        keep(&mut a, &doc);
        Folder::crash(a);
        std::thread::sleep(Duration::from_millis(30));
        doc.save_as(&path).unwrap();
        let a = dir.start(&doc);
        assert!(!a.asking());
        let kept = versions::list(&versions::folder(&dir.0, &path));
        assert_eq!(kept.iter().map(|v| v.why).collect::<Vec<_>>(), [Why::GivenUp, Why::Opened]);
        assert_eq!(dir.in_progress(), 0);
    }

    #[test]
    fn a_copy_is_made_every_few_minutes_and_of_what_is_given_up() {
        let dir = Folder::new("minutes");
        let mut doc = Document::new(Project::default());
        let mut a = dir.start(&doc);
        let copied = |dir: &Folder| versions::sources(&dir.0, OPEN).iter().map(|s| versions::list(&s.folder).len()).sum::<usize>();
        let tick = |a: &mut Autosaves, doc: &Document, minutes: u64, busy: bool| {
            a.copy.due = a.copy.due.map(|_| Instant::now() - Duration::from_secs(minutes * 60));
            a.tick(&egui::Context::default(), doc, || Arc::new(doc.project.clone()), || None, busy, 5)
        };
        assert_eq!(tick(&mut a, &doc, 0, false), None);
        changed(&mut doc, "one");
        assert_eq!(tick(&mut a, &doc, 0, false), None);
        assert_eq!(tick(&mut a, &doc, 4, false), None);
        assert!(a.copy.due.is_some(), "not yet");
        assert_eq!(tick(&mut a, &doc, 5, true), None);
        assert!(a.copy.due.is_some(), "after the gesture");
        assert_eq!(tick(&mut a, &doc, 5, false), None);
        assert!(a.copy.due.is_none());
        // Nothing changed since: no other one.
        assert_eq!(tick(&mut a, &doc, 60, false), None);
        assert!(a.copy.due.is_none());
        a.end(&doc, false);
        assert_eq!(copied(&dir), 1);
        std::thread::sleep(Duration::from_millis(1100));
        let mut a = dir.start(&doc);
        changed(&mut doc, "two");
        a.given_up(&doc);
        a.end(&doc, false);
        assert_eq!(copied(&dir), 2, "Don't save");
    }

    #[test]
    fn a_project_keeps_what_it_was_and_goes_back_to_it() {
        let dir = Folder::new("back");
        fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("film.rveg");
        let mut doc = Document::new(Project::default());
        changed(&mut doc, "yesterday");
        doc.save_as(&path).unwrap();
        let mut doc = Document::open(&path).unwrap();
        let mut a = dir.start(&doc);
        let place = versions::folder(&dir.0, &path);
        let said = || versions::list(&place).iter().map(|v| v.why).collect::<Vec<_>>();
        let tick = |a: &mut Autosaves, doc: &Document| assert_eq!(a.tick(&egui::Context::default(), doc, || Arc::new(doc.project.clone()), || None, false, 5), None);
        let wait = |a: &Autosaves, n: u64| while a.news() < n { std::thread::sleep(Duration::from_millis(5)) };
        tick(&mut a, &doc);
        // Changed: it is kept as it was opened, as nothing else tells it.
        changed(&mut doc, "today");
        tick(&mut a, &doc);
        wait(&a, 1);
        assert_eq!(said(), [Why::Opened]);
        // Saved, then saved again without a change.
        doc.save_as(&path).unwrap();
        a.saved(&doc, Arc::new(doc.project.clone()), None);
        a.saved(&doc, Arc::new(doc.project.clone()), None);
        wait(&a, 2);
        // Going back: what there is now is kept already, even if it was touched since.
        doc.edit("There", |p| p.video_tracks[0].name.push('!'));
        doc.edit("And back", |p| {
            p.video_tracks[0].name.pop();
        });
        a.keep(&doc, Arc::new(doc.project.clone()), Why::Before, None);
        let first = versions::list(&place).pop().unwrap();
        let (then, _) = first.open(Some(&path)).unwrap();
        assert_eq!(then.video_tracks.len(), 1);
        doc.edit("Back", |p| *p = then);
        tick(&mut a, &doc);
        changed(&mut doc, "instead");
        a.given_up(&doc);
        a.end(&doc, false);
        assert_eq!(said(), [Why::GivenUp, Why::Saved, Why::Opened]);
        // Opened again as it was last saved, which is not its last version: kept once more; and then no more.
        for n in [4, 4] {
            let mut doc = Document::open(&path).unwrap();
            let mut a = dir.start(&doc);
            changed(&mut doc, "again");
            tick(&mut a, &doc);
            a.end(&doc, false);
            assert_eq!(said().len(), n);
        }
    }

    #[test]
    fn the_versions_of_a_montage_follow_it_once_it_is_saved() {
        let dir = Folder::new("named");
        let mut doc = Document::new(Project::default());
        let mut a = dir.start(&doc);
        changed(&mut doc, "one");
        a.keep(&doc, Arc::new(doc.project.clone()), Why::Asked, None);
        let before = a.places().unwrap().1.to_owned();
        assert!(versions::is_untitled(&before));
        let path = dir.0.join("film.rveg");
        doc.save_as(&path).unwrap();
        a.saved(&doc, Arc::new(doc.project.clone()), None);
        let place = a.places().unwrap().1.to_owned();
        // Another project, never saved: its own.
        a.opened(&Document::new(Project::default()));
        assert!(![&before, &place].contains(&&a.places().unwrap().1.to_owned()));
        a.end(&doc, false);
        assert!(!before.exists());
        assert_eq!(versions::list(&place).iter().map(|v| v.why).collect::<Vec<_>>(), [Why::Asked], "the same state: one version");
    }

    #[test]
    fn a_version_named_keeps_its_name_and_one_taken_away_is_kept_again() {
        let dir = Folder::new("again");
        let mut doc = Document::new(Project::default());
        let mut a = dir.start(&doc);
        changed(&mut doc, "one");
        let place = a.places().unwrap().1.to_owned();
        let keep = |a: &mut Autosaves, why: Why, news: u64| {
            a.keep(&doc, Arc::new(doc.project.clone()), why, None);
            while a.news() < news {
                std::thread::sleep(Duration::from_millis(5));
            }
            versions::list(&place)
        };
        let mut v = keep(&mut a, Why::Timed, 1).remove(0);
        v.name = "Good one".into();
        v.say().unwrap();
        let all = keep(&mut a, Why::Saved, 2);
        assert_eq!(all.iter().map(|v| (v.why, v.name.as_str())).collect::<Vec<_>>(), [(Why::Saved, "Good one")]);
        all[0].remove().unwrap();
        let all = keep(&mut a, Why::GivenUp, 3);
        assert_eq!(all.iter().map(|v| (v.why, v.name.as_str())).collect::<Vec<_>>(), [(Why::GivenUp, "")]);
        a.end(&doc, false);
    }
}
