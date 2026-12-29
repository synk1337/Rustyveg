//! The project and all its files in one folder ([`rveg_engine::gather`]): where it goes, what goes in
//! it and what that weighs, then how far the copy is. One goes on editing meanwhile: the copy is that
//! of the project as it was when it was asked for.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key};
use rveg_core::i18n::decimal;
use rveg_core::{Time, tr, trn};
use rveg_engine::document::View;
use rveg_engine::gather::{self, Found, Gathered, Kind, Missing, Progress, Wish};
use rveg_engine::template::clean;
use rveg_engine::{Project, Runtime};

use crate::app::State;
use crate::exchange_ui::points;
use crate::{icons, outside, theme};

/// How wide its windows are.
const WIDTH: f32 = 540.0;
/// Names said one by one, at most.
const NAMED: usize = 6;

/// The project as it was when it was asked for.
#[derive(Clone)]
struct Subject {
    project: Arc<Project>,
    rt: Arc<Runtime>,
    view: View,
}

struct Copying {
    folder: PathBuf,
    progress: Arc<Progress>,
    result: Receiver<Result<Gathered, String>>,
    work: Option<JoinHandle<()>>,
    since: Instant,
}

#[derive(Default)]
enum Stage {
    #[default]
    Closed,
    /// Its files are looked at.
    Looking(Subject, Receiver<Found>),
    Choosing(Subject, Found),
    Copying(Copying),
    /// It is over.
    Told(Result<Gathered, String>),
}

pub struct Gather {
    stage: Stage,
    /// Its window is shown; the copy goes on without it.
    open: bool,
    /// The folder it goes in; none was chosen yet.
    folder: Option<PathBuf>,
    name: String,
    wish: Wish,
    /// Kept on each side of what is shown, in seconds.
    around: f64,
    /// Where it goes, the room there is, and when that was looked at.
    seen: Option<(PathBuf, PathBuf, Option<u64>, Instant)>,
}

impl Default for Gather {
    fn default() -> Gather {
        Gather { stage: Stage::Closed, open: false, folder: None, name: String::new(), wish: Wish::default(), around: 5.0, seen: None }
    }
}

/// "45.2 GB", "310 MB", "12 KB".
fn size(bytes: u64) -> String {
    let b = bytes as f64;
    let round = |v: f64| decimal(v, if v < 100.0 && (v - v.round()).abs() > 0.05 { 1 } else { 0 });
    if b >= 1e9 {
        tr!("{size} GB", size = round(b / 1e9))
    } else if b >= 1e6 {
        tr!("{size} MB", size = round(b / 1e6))
    } else {
        tr!("{size} KB", size = decimal((b / 1e3).ceil(), 0))
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Video => tr!("Videos"),
        Kind::Sound => tr!("Sounds"),
        Kind::Picture => tr!("Pictures"),
        Kind::Lut => tr!("LUTs"),
        Kind::Font => tr!("Fonts"),
    }
}

/// What is not on this computer, in words.
fn missing_lines<'a>(missing: impl Iterator<Item = &'a Missing>) -> Vec<String> {
    let (mut files, mut fonts) = (Vec::new(), Vec::new());
    for m in missing {
        match m {
            Missing::Media(name, _) | Missing::Lut(name) => files.push(name.as_str()),
            Missing::Font(name) => fonts.push(name.as_str()),
        }
    }
    let mut lines = Vec::new();
    if !files.is_empty() {
        lines.push(trn!("{n} file is not found on this computer, so it will not be in the folder: {names}", "{n} files are not found on this computer, so they will not be in the folder: {names}", files.len(), names = names(&files)));
    }
    if !fonts.is_empty() {
        lines.push(trn!("{n} font is not installed on this computer: {names}", "{n} fonts are not installed on this computer: {names}", fonts.len(), names = names(&fonts)));
    }
    lines
}

/// The first of them, and how many others there are.
fn names(all: &[&str]) -> String {
    let said = all.iter().take(NAMED).copied().collect::<Vec<_>>().join(", ");
    if all.len() > NAMED { format!("{said}… (+{})", all.len() - NAMED) } else { said }
}

impl Gather {
    /// Asked for: the project of `st` as it is now. While one is being copied, its window comes back.
    pub fn start(&mut self, st: &State, project: Arc<Project>, ctx: &egui::Context) {
        self.open = true;
        if matches!(self.stage, Stage::Copying(_)) {
            return;
        }
        let path = st.doc.path.as_deref();
        self.name = path.and_then(Path::file_stem).map_or_else(|| tr!("Untitled").to_owned(), |s| s.to_string_lossy().into_owned());
        self.folder.get_or_insert_with(|| outside::folder_for(path));
        self.seen = None;
        let subject = Subject { project, rt: st.rt.clone(), view: st.view() };
        let (tx, found) = channel();
        let (own, waker) = (subject.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(gather::look(&own.project, &own.rt));
            waker.request_repaint();
        });
        self.stage = Stage::Looking(subject, found);
    }

    /// Only what is shown, or everything: for captures.
    pub fn wish(&mut self, shown: bool) {
        self.wish = Wish { unused: !shown, around: shown.then(|| Time::from_seconds(self.around)) };
    }

    /// Where it goes: for captures.
    pub fn put_in(&mut self, folder: PathBuf) {
        self.folder = Some(folder);
    }

    pub fn is_running(&self) -> bool {
        matches!(self.stage, Stage::Copying(_))
    }

    /// Something is on its way: a capture waits for it.
    pub fn busy(&self) -> bool {
        matches!(self.stage, Stage::Copying(_) | Stage::Looking(..))
    }

    /// A window is waiting for an answer.
    pub fn asking(&self) -> bool {
        self.open && !matches!(self.stage, Stage::Closed)
    }

    /// Gives up the copy, and waits until nothing is left of it.
    pub fn stop(&mut self) {
        if let Stage::Copying(c) = &mut self.stage {
            c.progress.stop.store(true, Ordering::Relaxed);
            if let Some(work) = c.work.take() {
                let _ = work.join();
            }
            self.stage = Stage::Closed;
        }
    }

    /// Where the copy goes: beside what is there already.
    fn target(&mut self) -> (PathBuf, Option<u64>) {
        let folder = self.folder.clone().unwrap_or_default();
        let wanted = folder.join(clean(self.name.trim()));
        if let Some((of, to, room, _)) = self.seen.as_ref().filter(|s| s.0 == wanted && s.3.elapsed() < Duration::from_secs(1)) {
            debug_assert_eq!(*of, wanted);
            return (to.clone(), *room);
        }
        let to = std::iter::once(wanted.clone()).chain((2..).map(|n| folder.join(format!("{} ({n})", clean(self.name.trim()))))).find(|p| !p.exists()).unwrap_or_else(|| wanted.clone());
        let room = rveg_media::free_space(&folder);
        self.seen = Some((wanted, to.clone(), room, Instant::now()));
        (to, room)
    }

    fn copy(&mut self, ctx: &egui::Context) {
        let (folder, _) = self.target();
        let Stage::Choosing(subject, found) = std::mem::take(&mut self.stage) else { return };
        let (progress, (tx, result)) = (Arc::new(Progress::default()), channel());
        let (own, to, wish, waker) = (progress.clone(), folder.clone(), self.wish, ctx.clone());
        let work = std::thread::Builder::new().name("gather".into()).spawn(move || {
            let _ = tx.send(gather::gather(&subject.project, &subject.view, &subject.rt, &found, &wish, &to, &own));
            waker.request_repaint();
        });
        self.stage = Stage::Copying(Copying { folder, progress, result, work: work.ok(), since: Instant::now() });
    }

    /// What has come since the last time.
    fn poll(&mut self) {
        match &mut self.stage {
            Stage::Looking(subject, found) => match found.try_recv() {
                Ok(found) => self.stage = Stage::Choosing(subject.clone(), found),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.stage = Stage::Told(Err(tr!("its files could not be looked at").into())),
            },
            Stage::Copying(c) => match c.result.try_recv() {
                Ok(told) => {
                    // Given up: there is nothing to say about it.
                    let stopped = c.progress.stop.load(Ordering::Relaxed) && told.is_err();
                    self.stage = if stopped { Stage::Closed } else { Stage::Told(told) };
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.stage = Stage::Told(Err(tr!("the copy stopped by itself").into())),
            },
            _ => {}
        }
    }

    /// In the bar at the bottom of the editor, when its window is not there: how far it is.
    pub fn progress(&mut self, ui: &mut egui::Ui) {
        self.poll();
        if self.open {
            return;
        }
        let (text, share, tip) = match &self.stage {
            Stage::Copying(c) => {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                let share = c.share();
                (tr!("Gathering the project: {percent}%", percent = format!("{:.0}", (share * 100.0).floor())), share, c.text())
            }
            Stage::Told(Ok(done)) => (tr!("The project is gathered").to_owned(), 1.0, done.project.display().to_string()),
            Stage::Told(Err(e)) => (tr!("The project is not gathered").to_owned(), 0.0, e.clone()),
            _ => return,
        };
        self.open = theme::progress_chip(ui, &text, share).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
    }

    /// Its windows. Returns the copy of the project, when it is to be opened.
    pub fn windows(&mut self, ctx: &egui::Context, st: &State) -> Option<PathBuf> {
        self.poll();
        if !self.open {
            return None;
        }
        match &self.stage {
            Stage::Closed => {
                self.open = false;
                None
            }
            Stage::Looking(..) | Stage::Choosing(..) => {
                self.choose(ctx, st);
                None
            }
            Stage::Copying(_) => {
                self.copying(ctx);
                None
            }
            Stage::Told(_) => self.told(ctx),
        }
    }

    fn choose(&mut self, ctx: &egui::Context, st: &State) {
        let (to, room) = self.target();
        let (mut go, mut close) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("gather a project")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            theme::title(ui, icons::PROJECT, tr!("Gather the project in a folder"), "");
            ui.label(tr!("The project and everything it needs are copied in one folder: to keep it, or to go on with it on another computer. This project does not change."));
            ui.add_space(8.0);
            theme::grid(ui, "gather where", |ui| {
                theme::name(ui, tr!("Put it in"));
                ui.horizontal(|ui| {
                    if ui.button(icons::with(icons::FOLDER, tr!("Browse…"))).clicked()
                        && let Some(folder) = outside::pick_folder(rfd::FileDialog::new().set_title(tr!("Where to put the folder of the project")).set_directory(self.folder.clone().unwrap_or_default()))
                    {
                        self.folder = Some(folder);
                        self.seen = None;
                    }
                    let folder = self.folder.as_deref().unwrap_or(Path::new("")).display().to_string();
                    ui.add(egui::Label::new(theme::note(&folder)).truncate()).on_hover_text(folder);
                });
                ui.end_row();
                theme::name(ui, tr!("Name"));
                ui.vertical(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                    let taken = to.file_name().is_some_and(|n| n.to_string_lossy() != clean(self.name.trim()));
                    if taken {
                        ui.label(theme::note(tr!("There is already a folder of that name: this one will be “{name}”.", name = to.file_name().unwrap_or_default().to_string_lossy())));
                    }
                });
                ui.end_row();
                theme::name(ui, tr!("Media"));
                let options = [
                    (true, tr!("All of them"), tr!("Those that no timeline uses, too: to go on editing")),
                    (false, tr!("Only those used"), tr!("What no timeline uses is left out of the copy: to keep a project that is finished")),
                ];
                theme::choice(ui, &mut self.wish.unused, &options);
                ui.end_row();
                theme::name(ui, tr!("Long videos"));
                let mut parts = self.wish.around.is_some();
                let options = [
                    (false, tr!("Whole"), ""),
                    (true, tr!("Only what is shown"), tr!("Of an hour of recording, only the moments that the timelines show are copied, without encoding anything again. Every clip stays as it is; past what is kept, it can no longer be made longer.")),
                ];
                ui.horizontal(|ui| {
                    theme::choice(ui, &mut parts, &options);
                    if parts {
                        ui.add_space(6.0);
                        let value = egui::DragValue::new(&mut self.around).range(1.0..=120.0).speed(0.1).custom_formatter(|v, _| decimal(v, 0)).prefix("+ ").suffix(format!(" {}", tr!("s")));
                        ui.add(value).on_hover_text(tr!("Kept before and after what is shown, to adjust the cuts later"));
                    }
                });
                self.wish.around = parts.then(|| Time::from_seconds(self.around.round()));
                ui.end_row();
            });
            ui.add_space(8.0);
            let mut ready = false;
            match &self.stage {
                Stage::Choosing(_, found) => ready = contents(ui, found, &self.wish, room),
                _ => theme::progress_bar(ui, tr!("Looking at its files…"), 0.0),
            }
            // A media still being opened does not say how long it is.
            let opening = st.rt.opening() > 0;
            theme::buttons(ui, |ui| {
                let button = theme::main_button(ui, ready && !opening && !self.name.trim().is_empty(), tr!("Gather"));
                go = if opening { button.on_disabled_hover_text(tr!("The media of the project are still being opened.")) } else { button }.clicked();
                go |= ready && !opening && !self.name.trim().is_empty() && ui.input(|i| i.key_pressed(Key::Enter));
                close = theme::other_button(ui, tr!("Cancel")).clicked();
            });
        });
        if go {
            self.copy(ctx);
        } else if close || modal.should_close() {
            self.stage = Stage::Closed;
        }
    }

    fn copying(&mut self, ctx: &egui::Context) {
        let Stage::Copying(c) = &self.stage else { return };
        let (mut stop, mut hide) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("gathering a project")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            theme::title(ui, icons::PROJECT, tr!("Gathering the project"), "");
            let file = c.progress.file.lock().map(|f| f.clone()).unwrap_or_default();
            ui.add(egui::Label::new(file).truncate());
            ui.add_space(4.0);
            theme::progress_bar(ui, &c.text(), c.share());
            ui.add_space(4.0);
            let folder = c.folder.display().to_string();
            ui.add(egui::Label::new(theme::note(&folder)).truncate()).on_hover_text(folder);
            theme::buttons(ui, |ui| {
                hide = theme::main_button(ui, true, tr!("Go on editing")).on_hover_text(tr!("The copy goes on; the bar at the bottom says how far it is")).clicked();
                stop = theme::other_button(ui, tr!("Cancel")).on_hover_text(tr!("Nothing is left of what was copied")).clicked();
            });
        });
        if stop {
            c.progress.stop.store(true, Ordering::Relaxed);
        }
        if hide || modal.should_close() {
            self.open = false;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn told(&mut self, ctx: &egui::Context) -> Option<PathBuf> {
        let Stage::Told(told) = &self.stage else { return None };
        let (mut close, mut show, mut open) = (false, false, false);
        let modal = egui::Modal::new(egui::Id::unique("a gathered project")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            match told {
                Ok(done) => {
                    theme::title(ui, icons::PROJECT, tr!("The project is gathered"), "");
                    let folder = done.project.parent().unwrap_or(&done.project).display().to_string();
                    ui.label(trn!("The project and its {n} file are in this folder ({size}):", "The project and its {n} files are in this folder ({size}):", done.files, size = size(done.bytes)));
                    ui.add(egui::Label::new(theme::strong(folder)).wrap());
                    ui.add_space(4.0);
                    ui.label(theme::note(tr!("Move it wherever you want, or copy it on another computer: open the project that is in it, and everything is there.")));
                    let lines = lines_of(done, self.around);
                    if !lines.is_empty() {
                        ui.add_space(8.0);
                        points(ui, &lines);
                    }
                }
                Err(e) => {
                    theme::title(ui, icons::PROJECT, tr!("The project is not gathered"), "");
                    ui.label(theme::warning(e));
                }
            }
            theme::buttons(ui, |ui| {
                close = theme::main_button(ui, true, tr!("Close")).clicked();
                if told.is_ok() {
                    show = theme::other_button(ui, tr!("Show in File Explorer")).clicked();
                    open = theme::other_button(ui, tr!("Open this copy")).on_hover_text(tr!("To go on with the copy: the project that is open closes")).clicked();
                }
            });
        });
        let copy = told.as_ref().ok().map(|d| d.project.clone());
        if show && let Some(copy) = &copy {
            outside::show_in_explorer(copy);
        }
        if open || close || modal.should_close() || ctx.input(|i| i.key_pressed(Key::Enter)) && !show {
            self.stage = Stage::Closed;
        }
        copy.filter(|_| open)
    }
}

/// What is to know of a copy that is made.
fn lines_of(done: &Gathered, around: f64) -> Vec<String> {
    let mut lines = Vec::new();
    if done.shortened > 0 {
        lines.push(trn!("Of {n} long video, only what is shown was copied, with {s} s before and after.", "Of {n} long videos, only what is shown was copied, with {s} s before and after.", done.shortened, s = decimal(around.round(), 0)));
    }
    if !done.whole.is_empty() {
        let whole: Vec<&str> = done.whole.iter().map(String::as_str).collect();
        lines.push(trn!("{n} long video was copied whole, because a part of it would not have been exactly the same: {names}", "{n} long videos were copied whole, because a part of them would not have been exactly the same: {names}", whole.len(), names = names(&whole)));
    }
    for (name, why) in done.left.iter().take(NAMED) {
        lines.push(tr!("“{name}” could not be copied: {error}", name = name, error = why));
    }
    if !done.plugins.is_empty() {
        let plugins: Vec<&str> = done.plugins.iter().map(String::as_str).collect();
        lines.push(trn!("This plug-in is not copied, it has to be installed on the other computer: {names}", "These plug-ins are not copied, they have to be installed on the other computer: {names}", plugins.len(), names = names(&plugins)));
    }
    if done.left.len() > NAMED {
        lines.push(trn!("{n} other file could not be copied.", "{n} other files could not be copied.", done.left.len() - NAMED));
    }
    lines
}

impl Copying {
    fn share(&self) -> f32 {
        let (done, total) = (self.progress.done.load(Ordering::Relaxed), self.progress.total.load(Ordering::Relaxed));
        (done as f64 / total.max(1) as f64).min(1.0) as f32
    }

    /// "12.4 GB of 45.2 GB — about 3 min 05 s left".
    fn text(&self) -> String {
        if self.progress.stop.load(Ordering::Relaxed) {
            return tr!("Removing what was copied…").into();
        }
        let (done, total) = (self.progress.done.load(Ordering::Relaxed), self.progress.total.load(Ordering::Relaxed));
        let what = tr!("{done} of {total}", done = size(done), total = size(total));
        let spent = self.since.elapsed().as_secs_f64();
        if spent < 3.0 || done == 0 || done >= total {
            return what;
        }
        let left = spent * (total - done) as f64 / done as f64;
        tr!("{what} — about {time} left", what = what, time = crate::export_queue::duration(left))
    }
}

/// What goes in the folder, and what does not. Returns whether it can.
fn contents(ui: &mut egui::Ui, found: &Found, wish: &Wish, room: Option<u64>) -> bool {
    let items = found.plan(wish);
    theme::section(ui, tr!("In the folder"));
    theme::grid(ui, "gather what", |ui| {
        for kind in Kind::ALL {
            let of: Vec<_> = items.iter().filter(|i| i.source.kind == kind).collect();
            if of.is_empty() {
                continue;
            }
            theme::name(ui, kind_name(kind));
            let bytes = of.iter().map(|i| i.bytes).sum();
            let mut text = trn!("{n} file, {size}", "{n} files, {size}", of.len(), size = size(bytes));
            let short = of.iter().filter(|i| i.parts.is_some()).count();
            if short > 0 {
                text = format!("{text} · {}", trn!("{n} shortened", "{n} shortened", short));
            }
            let label = ui.label(text);
            if kind == Kind::Font {
                label.on_hover_text(tr!("The fonts of the titles, so that they look the same on another computer. A font may have a license: give it only to those who can have it."));
            } else if short > 0 {
                let whole: u64 = of.iter().map(|i| i.source.bytes).sum();
                label.on_hover_text(tr!("Whole, they weigh {size}", size = size(whole)));
            }
            ui.end_row();
        }
    });
    let total: u64 = items.iter().map(|i| i.bytes).sum();
    let fits = room.is_none_or(|r| total < r);
    ui.add_space(4.0);
    let text = match room {
        Some(room) => tr!("{size} to copy, {free} free on this disk", size = size(total), free = size(room)),
        None => tr!("{size} to copy", size = size(total)),
    };
    if fits { ui.label(theme::strong(text)) } else { ui.label(theme::warning(tr!("Not enough room: {what}", what = text))) };
    let missing = missing_lines(found.missing_of(wish));
    if !missing.is_empty() {
        ui.add_space(6.0);
        for line in missing {
            ui.add(egui::Label::new(theme::warning(line)).wrap());
        }
    }
    fits
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::{Document, MediaSource};

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-gather-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A project saved in `dir`, with a sound that nothing uses.
    fn state(dir: &Path) -> State {
        std::fs::write(dir.join("voice.wav"), vec![7u8; 3_000_000]).unwrap();
        let mut p = Project::default();
        p.add_media("voice.wav", MediaSource::File { path: dir.join("voice.wav") });
        let mut doc = Document::new(p);
        doc.save_as(&dir.join("Match.rveg")).unwrap();
        State::new(doc)
    }

    fn until(g: &mut Gather, there: impl Fn(&Stage) -> bool) {
        for _ in 0..500 {
            g.poll();
            if there(&g.stage) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never there");
    }

    #[test]
    fn weights_and_names_are_short() {
        assert_eq!([0, 900, 12_300, 4_600_000, 310_400_000, 45_230_000_000].map(size), ["0 KB", "1 KB", "13 KB", "4.6 MB", "310 MB", "45.2 GB"]);
        assert_eq!((names(&["a", "b"]), names(&["a"; 9])), ("a, b".into(), "a, a, a, a, a, a… (+3)".into()));
        let missing = [Missing::Media("a.mp4".into(), true), Missing::Lut("b.cube".into()), Missing::Font("Bebas".into())];
        let lines = missing_lines(missing.iter());
        assert!(lines.len() == 2 && lines[0].ends_with("a.mp4, b.cube") && lines[1].ends_with("Bebas"), "{lines:?}");
    }

    #[test]
    fn a_project_is_gathered_beside_itself_then_opened() {
        let dir = folder("ui");
        std::fs::create_dir_all(dir.join("Match")).unwrap();
        let (st, ctx) = (state(&dir), egui::Context::default());
        let mut g = Gather::default();
        g.start(&st, Arc::new(st.doc.project.clone()), &ctx);
        assert!(g.busy() && g.asking() && !g.is_running());
        until(&mut g, |s| matches!(s, Stage::Choosing(..)));
        // There is a folder of that name: it is left alone.
        assert_eq!(g.target().0, dir.join("Match (2)"));
        g.copy(&ctx);
        assert!(g.is_running());
        // Its window may be hidden, and asked for again.
        g.open = false;
        g.start(&st, Arc::new(Project::default()), &ctx);
        assert!(g.open);
        until(&mut g, |s| matches!(s, Stage::Told(_)));
        let Stage::Told(Ok(done)) = &g.stage else { panic!() };
        assert_eq!((done.project.clone(), done.files, done.bytes), (dir.join("Match (2)").join("Match (2).rveg"), 1, 3_000_000));
        assert!(lines_of(done, 5.0).is_empty());

        // What is imported from its folder is written as the rest is; saved elsewhere, it is found again.
        let mut st = State::new(Document::open(&done.project).unwrap());
        let media = dir.join("Match (2)").join("Media");
        assert_eq!(st.as_written(media.join("new.wav")), Path::new("Media").join("new.wav"));
        let to = dir.join("Match").join("Moved.rveg");
        st.doc.save_as(&to).unwrap();
        st.settle_in(&to);
        let MediaSource::File { path } = &st.doc.project.media[0].source else { panic!() };
        assert_eq!(st.rt.resolve(path), media.join("voice.wav"));
        assert_eq!(st.rt.base_dir.as_deref(), Some(dir.join("Match").as_path()));
        drop(st);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closing_the_editor_leaves_no_half_of_a_project() {
        let dir = folder("ui-stop");
        let (st, ctx) = (state(&dir), egui::Context::default());
        let mut g = Gather::default();
        g.start(&st, Arc::new(st.doc.project.clone()), &ctx);
        until(&mut g, |s| matches!(s, Stage::Choosing(..)));
        g.name = "Half".into();
        g.copy(&ctx);
        g.stop();
        assert!(!g.is_running() && !g.asking());
        // Whole, if it was faster than that; otherwise nothing.
        assert_eq!(dir.join("Half").exists(), dir.join("Half").join("Half.rveg").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
