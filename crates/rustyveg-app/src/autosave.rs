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
//! - **Copies**, one every few minutes while the project changes, the last [`COPIES`] of each
//!   project (File > Autosaves). They outlive a save, for whoever wants an earlier state back, and
//!   take in what is given up: "Don't save", "Don't recover". Nothing is lost on one click.
//!
//! Automated checks keep nothing, except in the folder `RUSTYVEG_AUTOSAVES` if it is set.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use rveg_core::{Time, tr, trn};
use rveg_engine::document::{Autosave, View};
use rveg_engine::{Document, Id, Project};

use crate::{crash, icons, theme};

/// How long a change stays unwritten, at most (and for as long as the mouse button is held).
const SOON: Duration = Duration::from_secs(10);

/// Copies kept for each project.
const COPIES: usize = 20;

/// Minutes between two copies, as offered.
const MINUTES: [u32; 6] = [1, 2, 5, 10, 15, 30];

/// The folder of the work in progress. Those of the copies all have something else in their name.
const OPEN: &str = "open";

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
    /// A dated copy.
    Copy(Contents),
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

/// The folder of the copies of the project at `of`: its name, and what tells it from another one of
/// the same name elsewhere.
fn folder(dir: &Path, of: Option<&Path>) -> PathBuf {
    let Some(path) = of else { return dir.join("Untitled") };
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    // FNV-1a, on what Windows takes for the same path.
    let hash = path.to_string_lossy().to_lowercase().bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    dir.join(format!("{name} ({hash:08x})"))
}

/// A new file among the copies of `of`, for the time `at`. The oldest ones go.
fn new_copy(dir: &Path, of: Option<&Path>, at: &str) -> io::Result<PathBuf> {
    let folder = folder(dir, of);
    fs::create_dir_all(&folder)?;
    let copies = copies(&folder);
    for old in copies.iter().skip(COPIES - 1) {
        let _ = fs::remove_file(old);
    }
    Ok(folder.join(format!("{}.rveg", at.replace(':', "-"))))
}

/// The copies in `folder`, the most recent first (their names are their dates).
fn copies(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "rveg")).collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files
}

/// Puts the work `file` among the copies of its project.
fn put_away(dir: &Path, file: &Path, note: &Autosave) -> io::Result<()> {
    fs::rename(file, new_copy(dir, note.of(), &note.at)?)
}

/// The work left by the editors that no longer run, the most recent first. What the project was
/// saved after goes among its copies: there is nothing to bring back.
fn lost(dir: &Path) -> Vec<Lost> {
    let open = dir.join(OPEN);
    let mut found = Vec::new();
    let ours = |p: &PathBuf| p.extension().is_some_and(|x| x == "rveg" || x == "lock");
    let mut names: Vec<PathBuf> = fs::read_dir(&open).into_iter().flatten().flatten().map(|e| e.path()).filter(ours).map(|p| p.with_extension("")).collect();
    names.sort_unstable();
    names.dedup();
    for name in names.into_iter().rev() {
        let (file, lock) = (name.with_extension("rveg"), name.with_extension("lock"));
        let Some(held) = hold(&lock) else { continue };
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

/// A date as the lists show it: the time alone for today.
fn shown(at: &str) -> String {
    match at.split_once(' ') {
        Some((day, time)) if crash::now().starts_with(day) => tr!("Today, {time}", time = time),
        _ => at.to_owned(),
    }
}

/// The name of the project an autosave is a copy of.
fn name(of: Option<&Path>) -> String {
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
    /// `file` is there, or about to be.
    in_progress: bool,
    lost: Vec<Lost>,
    chosen: usize,
    /// The dialog about `lost` was put off.
    later: bool,
    window: Option<Browser>,
}

/// The window of the copies.
struct Browser {
    projects: Vec<Copies>,
    shown: usize,
    chosen: usize,
}

struct Copies {
    of: Option<PathBuf>,
    files: Vec<PathBuf>,
}

/// What the application must do.
pub enum Ask {
    /// Bring back this work.
    Recover(Lost),
    /// Open this copy.
    Open(PathBuf),
    /// Minutes between two copies.
    Every(u32),
}

fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("RUSTYVEG_AUTOSAVES").filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    std::env::var_os("RUSTYVEG_CAPTURE").is_none().then(|| base.join("Rustyveg").join("autosaves"))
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
            in_progress: false,
            lost: Vec::new(),
            chosen: 0,
            later: false,
            window: None,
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
        let (folder, file, failed) = (dir.clone(), a.file.clone(), a.failed.clone());
        a.worker = std::thread::Builder::new().name("autosave".into()).spawn(move || work(&todo, &folder, &file, &failed)).ok();
        a.jobs = Some(jobs);
        a.dir = Some(dir);
        a
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// Another document: what was in progress in the one before is over.
    pub fn opened(&mut self, doc: &Document) {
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
    /// `minutes`: between two copies. Returns what went wrong.
    pub fn tick(&mut self, ctx: &egui::Context, doc: &Document, project: impl FnOnce() -> Arc<Project>, busy: bool, minutes: u32) -> Option<String> {
        self.jobs.as_ref()?;
        let (now, stamp) = (Instant::now(), stamp(doc));
        if !doc.is_dirty() {
            if std::mem::take(&mut self.in_progress) {
                self.send(Job::Forget);
            }
            self.work.done(stamp.clone());
        }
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
                self.send(Job::Copy(Contents::of(doc, project)));
                self.copy.done(stamp);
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

    /// A copy right now: the project is about to be closed without being saved.
    pub fn copy_now(&mut self, doc: &Document) {
        self.send(Job::Copy(Contents::of(doc, Arc::new(doc.project.clone()))));
        self.copy.done(stamp(doc));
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
    pub fn lost_dialog(&mut self, ctx: &egui::Context) -> Option<Ask> {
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
                if row(ui, i == self.chosen, &name(lost.note.of()), &shown(&lost.note.at)) {
                    self.chosen = i;
                }
                if let Some(folder) = lost.note.of().and_then(Path::parent) {
                    ui.indent(i, |ui| theme::line(ui, theme::note(folder.display().to_string())));
                }
            }
            theme::buttons(ui, |ui| {
                recover = theme::main_button(ui, true, tr!("Recover")).clicked();
                drop_it = theme::other_button(ui, tr!("Don't recover")).on_hover_text(tr!("It stays in File > Autosaves")).clicked();
                self.later |= theme::other_button(ui, tr!("Later")).on_hover_text(tr!("Asked again at the next start")).clicked();
            });
        });
        if recover {
            self.later = self.lost.len() > 1;
            return Some(Ask::Recover(self.lost.remove(self.chosen)));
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

    // ---- The copies ----------------------------------------------------------------------------

    /// Opens the window of the copies, on those of the project at `of`.
    pub fn browse(&mut self, of: Option<&Path>) {
        let mut projects = self.dir.as_deref().map(all_copies).unwrap_or_default();
        let mine = self.dir.as_ref().map(|dir| folder(dir, of));
        projects.sort_by_key(|p| (self.dir.as_ref().map(|dir| folder(dir, p.of.as_deref())) != mine, name(p.of.as_deref()).to_lowercase()));
        // None yet for this project: the window says so rather than showing those of another.
        if projects.first().is_none_or(|p| self.dir.as_ref().map(|dir| folder(dir, p.of.as_deref())) != mine) {
            projects.insert(0, Copies { of: of.map(Path::to_path_buf), files: Vec::new() });
        }
        self.window = Some(Browser { projects, shown: 0, chosen: 0 });
    }

    /// The window of the copies. `minutes`: the current setting.
    pub fn copies_window(&mut self, ctx: &egui::Context, minutes: u32) -> Option<Ask> {
        let b = self.window.as_mut()?;
        let (mut ask, mut close) = (None, false);
        egui::Window::new(tr!("Autosaves")).title_bar(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(420.0);
            close = theme::window_head(ui, icons::RESET, tr!("Autosaves"), true);
            theme::grid(ui, "autosaves", |ui| {
                theme::name(ui, tr!("Project"));
                let before = b.shown;
                theme::combo("autosaves of").selected_text(name(b.projects[b.shown].of.as_deref())).width(230.0).truncate().show_ui(ui, |ui| {
                    for (i, p) in b.projects.iter().enumerate() {
                        let r = ui.selectable_value(&mut b.shown, i, name(p.of.as_deref()));
                        if let Some(path) = &p.of {
                            r.on_hover_text(path.display().to_string());
                        }
                    }
                });
                if b.shown != before {
                    b.chosen = 0;
                }
                ui.end_row();
                theme::name(ui, tr!("A copy every")).on_hover_text(tr!("While the project changes. The last {n} copies of each project are kept.", n = COPIES));
                let text = |m: u32| trn!("{n} minute", "{n} minutes", m);
                let mut every = minutes;
                theme::combo("autosaves every").selected_text(text(every)).show_ui(ui, |ui| {
                    for m in MINUTES {
                        ui.selectable_value(&mut every, m, text(m));
                    }
                });
                if every != minutes {
                    ask = Some(Ask::Every(every));
                }
                ui.end_row();
            });
            ui.add_space(6.0);
            let files = &b.projects[b.shown].files;
            let mut open = false;
            if files.is_empty() {
                theme::empty(ui, icons::RESET, tr!("No copy of this project yet"));
                ui.add_space(18.0);
            } else {
                egui::ScrollArea::vertical().id_salt("autosaves").max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (i, file) in files.iter().enumerate() {
                        let at = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                        let at = at.split_once(' ').map_or(at.clone(), |(day, time)| format!("{day} {}", time.replace('-', ":")));
                        // (An empty text at the right end keeps the date at the left.)
                        let r = ui.add_sized([ui.available_width(), theme::ROW], egui::Button::selectable(i == b.chosen, shown(&at)).right_text(""));
                        if r.clicked() {
                            b.chosen = i;
                        }
                        open |= r.double_clicked();
                    }
                });
            }
            theme::buttons(ui, |ui| {
                open |= theme::main_button(ui, !files.is_empty(), tr!("Open")).on_hover_text(tr!("Opens the project as it was then. Ctrl+Z gives it as it was last saved.")).clicked();
                close |= theme::other_button(ui, tr!("Close")).clicked();
            });
            if open {
                ask = files.get(b.chosen).cloned().map(Ask::Open);
                close = true;
            }
        });
        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.window = None;
        }
        ask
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

/// Every project with copies in `dir`.
fn all_copies(dir: &Path) -> Vec<Copies> {
    let folders = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n != OPEN));
    folders
        .filter_map(|folder| {
            let files = copies(&folder);
            let of = files.iter().find_map(|f| Autosave::read(f))?.of().map(Path::to_path_buf);
            Some(Copies { of, files })
        })
        .collect()
}

/// The writing thread.
fn work(todo: &Receiver<Job>, dir: &Path, file: &Path, failed: &Mutex<Option<String>>) {
    for job in todo {
        let done = match job {
            Job::Work(c) => c.write(file).inspect(|()| crash::work_kept(true)),
            Job::Copy(c) => new_copy(dir, c.of.as_deref(), &c.at).map_err(|e| e.to_string()).and_then(|f| c.write(&f)),
            Job::Forget => {
                crash::work_kept(false);
                match fs::remove_file(file) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
                    _ => Ok(()),
                }
            }
            Job::Adopt(lost) => {
                let moved = fs::rename(&lost.file, file).map_err(|e| e.to_string());
                if moved.is_ok() {
                    crash::work_kept(true);
                    lost.let_go();
                }
                moved
            }
        };
        if let Err(e) = done {
            *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
        }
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
        assert_eq!(a.tick(&egui::Context::default(), doc, || Arc::new(doc.project.clone()), false, 5), None);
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
        assert_eq!(copies(&folder(&dir.0, Some(&path))).len(), 1);
        assert_eq!(dir.in_progress(), 0);
    }

    #[test]
    fn a_copy_is_made_every_few_minutes_and_of_what_is_given_up() {
        let dir = Folder::new("minutes");
        let mut doc = Document::new(Project::default());
        let mut a = dir.start(&doc);
        let copied = |dir: &Folder| copies(&folder(&dir.0, None)).len();
        let tick = |a: &mut Autosaves, doc: &Document, minutes: u64, busy: bool| {
            a.copy.due = a.copy.due.map(|_| Instant::now() - Duration::from_secs(minutes * 60));
            a.tick(&egui::Context::default(), doc, || Arc::new(doc.project.clone()), busy, 5)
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
        a.copy_now(&doc);
        a.end(&doc, false);
        assert_eq!(copied(&dir), 2, "Don't save");
    }

    #[test]
    fn the_last_copies_of_each_project_are_kept() {
        let dir = Folder::new("copies");
        let doc = Document::new(Project::default());
        let c = Contents::of(&doc, Arc::new(doc.project.clone()));
        let film = Path::new(r"C:\videos\film.rveg");
        for minute in 0..COPIES + 5 {
            let at = format!("2026-12-22 14:{minute:02}:00");
            let of = Some(film.to_path_buf());
            Contents { project: c.project.clone(), view: View::default(), of, at: at.clone() }.write(&new_copy(&dir.0, Some(film), &at).unwrap()).unwrap();
        }
        c.write(&new_copy(&dir.0, None, "2026-12-22 14:00:00").unwrap()).unwrap();
        let kept = copies(&folder(&dir.0, Some(film)));
        assert_eq!(kept.len(), COPIES);
        assert!(kept[0].ends_with("2026-12-22 14-24-00.rveg"), "the most recent first: {kept:?}");
        assert_eq!(folder(&dir.0, Some(Path::new(r"c:\Videos\Film.rveg"))).to_string_lossy().to_lowercase(), folder(&dir.0, Some(film)).to_string_lossy().to_lowercase());
        assert_ne!(folder(&dir.0, Some(Path::new(r"D:\film.rveg"))), folder(&dir.0, Some(film)), "the same name elsewhere");
        // The window: this project first, even without a copy.
        let mut a = dir.start(&doc);
        a.browse(Some(film));
        let of = |a: &Autosaves| a.window.as_ref().unwrap().projects.iter().map(|p| (name(p.of.as_deref()), p.files.len())).collect::<Vec<_>>();
        assert_eq!(of(&a), [("film".to_owned(), COPIES), ("Untitled".to_owned(), 1)]);
        a.browse(Some(Path::new(r"D:\new.rveg")));
        assert_eq!(of(&a)[0], ("new".to_owned(), 0));
    }
}
