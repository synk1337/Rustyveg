//! The edits of other programs ([`rveg_engine::exchange`]): read in the background, with how far it
//! is, then what did not come along with them. Files that were not found can be looked for in
//! a folder: the edit is then read again, now that its files say where they start and how large they
//! are. The other way round, the timeline is written for them, and what stays behind is said.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Key};
use rveg_core::{tr, trn};
use rveg_engine::{Project, Runtime};
use rveg_engine::exchange::{self, Opened, Report, Written};

use crate::{icons, outside, theme};

/// Below this, nothing says that a file is being read.
const PATIENCE: Duration = Duration::from_millis(300);

/// An edit, and the folders its files are also looked for in.
#[derive(Clone)]
pub struct From {
    pub path: PathBuf,
    folders: Vec<PathBuf>,
}

/// An edit that has just been read.
pub struct Arrival {
    pub from: From,
    pub opened: Opened,
}

struct Coming {
    from: From,
    result: Receiver<Result<Opened, String>>,
    /// Files looked at, and how many there are.
    looked: Arc<[AtomicUsize; 2]>,
    since: Instant,
}

#[derive(Default)]
pub struct Exchange {
    coming: Option<Coming>,
    /// What did not come along with the edit that is open.
    told: Option<(From, Report)>,
    going: Option<Receiver<Result<Written, String>>>,
    /// The edit that was just written.
    gone: Option<Written>,
}

/// An edit of another program, by its name; a text file, by what it begins with.
pub fn is_edit(path: &Path) -> bool {
    exchange::is_edit(path) || exchange::is_vegas_list(path)
}

/// The endings of their names, for the dialogs.
pub fn extensions() -> Vec<&'static str> {
    exchange::EXTENSIONS.iter().copied().chain(["txt"]).collect()
}

/// Asks for one.
pub fn pick() -> Option<PathBuf> {
    outside::pick_file(rfd::FileDialog::new().set_title(tr!("Open an edit from another program")).add_filter(tr!("Edits of other programs (XML, EDL)"), &extensions()).add_filter(tr!("All files"), &["*"]))
}

/// Asks where to write the edit of the project at `project`, and in which way.
pub fn pick_to(project: Option<&Path>) -> Option<PathBuf> {
    let stem = project.and_then(Path::file_stem).map_or_else(|| rveg_core::i18n::trc("file name", "edit").to_owned(), |s| s.to_string_lossy().into_owned());
    let mut dialog = rfd::FileDialog::new()
        .set_title(tr!("Export the edit to another program"))
        .add_filter(tr!("XML: Premiere, Resolve, Vegas"), &["xml"])
        .add_filter(tr!("EDL: the cuts only"), &["edl"])
        .set_file_name(format!("{stem}.xml"));
    if let Some(folder) = project.and_then(Path::parent) {
        dialog = dialog.set_directory(folder);
    }
    let path = outside::save_file(dialog, "xml")?;
    Some(if exchange::is_written(&path) { path } else { with_ending(path) })
}

/// `path` with the ending of an XML after its name, whatever dots it has.
fn with_ending(path: PathBuf) -> PathBuf {
    let mut path = path.into_os_string();
    path.push(".xml");
    path.into()
}

impl Exchange {
    /// Writes `project` at `to`, its files being beside `base`.
    pub fn write(&mut self, to: PathBuf, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        let (tx, result) = channel();
        let waker = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(exchange::write(&exchange::settled(&project, &rt), rt.base_dir.as_deref(), &to, &|_, _| {}));
            waker.request_repaint();
        });
        self.gone = None;
        self.going = Some(result);
    }

    /// Where the edit that was being written is, once it is; `wait`: now, for captures.
    pub fn written(&mut self, wait: bool) -> Option<Result<PathBuf, String>> {
        let going = self.going.as_ref()?;
        let result = if wait { going.recv().map_err(|_| TryRecvError::Disconnected) } else { going.try_recv() };
        let result = match result {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(tr!("it could not be written").to_owned()),
            Ok(result) => result,
        };
        self.going = None;
        Some(result.map(|w| {
            let path = w.files.first().cloned().unwrap_or_default();
            self.gone = Some(w);
            path
        }))
    }

    pub fn is_writing(&self) -> bool {
        self.going.is_some()
    }

    /// Reads the edit at `path`.
    pub fn open(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.read(From { path, folders: Vec::new() }, ctx);
    }

    fn read(&mut self, from: From, ctx: &egui::Context) {
        let (tx, result) = channel();
        let looked: Arc<[AtomicUsize; 2]> = Arc::default();
        let (own, seen, waker) = (from.clone(), looked.clone(), ctx.clone());
        std::thread::spawn(move || {
            let step = |done: usize, all: usize| {
                seen[0].fetch_max(done, Ordering::Relaxed);
                seen[1].store(all, Ordering::Relaxed);
                waker.request_repaint();
            };
            let _ = tx.send(exchange::open(&own.path, &own.folders, &step));
            waker.request_repaint();
        });
        self.told = None;
        self.coming = Some(Coming { from, result, looked, since: Instant::now() });
        ctx.request_repaint_after(PATIENCE);
    }

    /// The edit that was being read, once it is; `wait`: now, for captures.
    pub fn arrived(&mut self, wait: bool) -> Option<Result<Arrival, String>> {
        let coming = self.coming.as_ref()?;
        let result = if wait { coming.result.recv().map_err(|_| TryRecvError::Disconnected) } else { coming.result.try_recv() };
        let result = match result {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(tr!("it could not be read").to_owned()),
            Ok(result) => result,
        };
        let from = self.coming.take()?.from;
        Some(result.map(|opened| Arrival { from, opened }))
    }

    /// The edit is open: says what did not come along, if anything.
    pub fn tell(&mut self, from: From, report: Report) {
        self.told = (!report.is_empty()).then_some((from, report));
    }

    pub fn is_reading(&self) -> bool {
        self.coming.is_some()
    }

    /// A window is waiting for an answer.
    pub fn asking(&self) -> bool {
        self.told.is_some() || self.gone.is_some() || self.is_slow()
    }

    fn is_slow(&self) -> bool {
        self.coming.as_ref().is_some_and(|c| c.since.elapsed() >= PATIENCE)
    }

    pub fn windows(&mut self, ctx: &egui::Context) {
        if self.is_slow() {
            self.progress(ctx);
        }
        self.report(ctx);
        self.sent(ctx);
    }

    fn progress(&mut self, ctx: &egui::Context) {
        let Some(coming) = &self.coming else { return };
        let mut stop = false;
        let modal = egui::Modal::new(egui::Id::unique("reading an edit")).show(ctx, |ui| {
            ui.set_width(400.0);
            theme::title(ui, icons::PROJECT, tr!("Opening an edit"), "");
            ui.label(name(&coming.from.path));
            ui.add_space(6.0);
            let [done, all] = [&coming.looked[0], &coming.looked[1]].map(|n| n.load(Ordering::Relaxed));
            let text = if all == 0 { tr!("Looking for its files…").to_owned() } else { tr!("{done} of {total} files", done = done, total = all) };
            theme::progress_bar(ui, &text, done as f32 / all.max(1) as f32);
            theme::buttons(ui, |ui| stop = theme::other_button(ui, tr!("Cancel")).clicked());
        });
        // What is read goes on, and nobody listens to it.
        if stop || modal.should_close() {
            self.coming = None;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn report(&mut self, ctx: &egui::Context) {
        let Some((from, report)) = &self.told else { return };
        let (mut close, mut search) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("what came along")).show(ctx, |ui| {
            ui.set_width(520.0);
            theme::title(ui, icons::PROJECT, tr!("The edit is open"), "");
            ui.label(tr!("“{name}”: its tracks, its cuts and its fades are there. This did not come along as it was:", name = name(&from.path)));
            ui.add_space(6.0);
            points(ui, &report.lines());
            theme::buttons(ui, |ui| {
                let missing = report.missing > 0;
                // What there is to do first.
                if missing {
                    let find = theme::main_button(ui, true, tr!("Look in a folder…"));
                    search = find.on_hover_text(tr!("Choose the folder where the files are now, or one above it: they are looked for in all its folders")).clicked();
                    close = theme::other_button(ui, tr!("Later")).clicked();
                } else {
                    close = theme::main_button(ui, true, tr!("Start editing")).clicked();
                }
            });
        });
        close |= modal.should_close() || ctx.input(|i| i.key_pressed(Key::Enter)) && !search;
        if search && let Some(folder) = outside::pick_folder(rfd::FileDialog::new().set_title(trn!("Where is the missing file?", "Where are the {n} missing files?", report.missing))) {
            let mut from = from.clone();
            from.folders.push(folder);
            self.read(from, ctx);
        } else if close {
            self.told = None;
        }
    }

    /// The edit is written: how to open it, and what stays behind.
    fn sent(&mut self, ctx: &egui::Context) {
        let Some((written, first)) = self.gone.as_ref().and_then(|w| Some((w, w.files.first()?))) else { return };
        let (mut close, mut show) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("what stays behind")).show(ctx, |ui| {
            ui.set_width(520.0);
            theme::title(ui, icons::PROJECT, tr!("The edit is exported"), "");
            ui.label(tr!("Open “{name}” in the other program: in Premiere, File › Import; in Resolve, File › Import › Timeline; in Vegas, File › Import.", name = name(first)));
            ui.add_space(4.0);
            ui.label(theme::note(tr!("It points at your videos and sounds where they are now: leave them there, or take them along.")));
            let mut lines = written.left.lines();
            if written.files.len() > 1 {
                let names: Vec<String> = written.files[1..].iter().map(|f| name(f)).collect();
                lines.insert(0, tr!("One EDL holds one video track and two audio tracks: the other tracks are in {names}.", names = names.join(", ")));
            }
            if !lines.is_empty() {
                ui.add_space(8.0);
                ui.label(theme::strong(tr!("What stays behind, or changes")));
                points(ui, &lines);
            }
            theme::buttons(ui, |ui| {
                close = theme::main_button(ui, true, tr!("Close")).clicked();
                show = theme::other_button(ui, tr!("Show in File Explorer")).clicked();
            });
        });
        if show {
            outside::show_in_explorer(first);
        }
        if close || modal.should_close() || ctx.input(|i| i.key_pressed(Key::Enter)) && !show {
            self.gone = None;
        }
    }
}

/// Things to know, one under the other.
pub fn points(ui: &mut egui::Ui, lines: &[String]) {
    let most = (ui.ctx().viewport_rect().height() * 0.5).max(120.0);
    egui::ScrollArea::vertical().max_height(most).show(ui, |ui| {
        for line in lines {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(theme::note("•"));
                ui.add(egui::Label::new(line).wrap());
            });
        }
    });
}

/// The name of a file, without where it is.
pub fn name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}
