//! The timeline for another editing program ([`rveg_engine::exchange::send`]): which one, as what, what
//! becomes of what it does not have, then how far it is, how to open it there and what stays behind. One
//! goes on editing meanwhile: what goes is the project as it was when it was asked for.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui::{self, Key};
use rveg_core::i18n::trc;
use rveg_core::{tr, trn};
use rveg_engine::exchange::{self, Form, Program, Sending, Written};
use rveg_engine::export::{CANCELLED, Progress};
use rveg_engine::template::clean;
use rveg_engine::{Project, Runtime};
use serde_json::{Value, json};

use crate::app::State;
use crate::exchange_ui::{name, points};
use crate::{gpu, icons, outside, theme, user_file};

/// How wide its windows are.
const WIDTH: f32 = 560.0;

/// Where what was chosen last is kept.
const KEPT: &str = "send.json";

/// What was chosen the last time.
#[derive(Clone, PartialEq)]
struct Kept {
    program: String,
    /// As what, for each program.
    forms: BTreeMap<String, String>,
    render: bool,
    texts: bool,
    /// Where CapCut keeps its projects, when it was not found, or somewhere else.
    capcut: Option<PathBuf>,
}

impl Default for Kept {
    fn default() -> Kept {
        Kept { program: Program::CapCut.key().into(), forms: BTreeMap::new(), render: true, texts: true, capcut: None }
    }
}

impl Kept {
    fn read() -> Kept {
        user_file::read(KEPT).map(|t| Kept::of(&t)).unwrap_or_default()
    }

    fn of(text: &str) -> Kept {
        let v: Value = serde_json::from_str(text).unwrap_or_default();
        let usual = Kept::default();
        let forms = v["forms"].as_object().into_iter().flatten().filter_map(|(k, f)| Some((k.clone(), f.as_str()?.to_owned()))).collect();
        Kept {
            program: v["program"].as_str().map_or(usual.program, str::to_owned),
            forms,
            render: v["render"].as_bool().unwrap_or(usual.render),
            texts: v["texts"].as_bool().unwrap_or(usual.texts),
            capcut: v["capcut"].as_str().map(PathBuf::from),
        }
    }

    fn text(&self) -> String {
        json!({ "program": self.program, "forms": self.forms, "render": self.render, "texts": self.texts, "capcut": self.capcut.as_ref().map(|p| p.to_string_lossy()) }).to_string()
    }

    fn program(&self) -> Program {
        Program::of_key(&self.program).unwrap_or(Program::CapCut)
    }

    fn form(&self) -> Form {
        let forms = self.program().forms();
        let kept = self.forms.get(self.program().key());
        forms.iter().copied().find(|f| kept.is_some_and(|k| f.key() == k)).unwrap_or(forms[0])
    }
}

struct Running {
    to: Sending,
    progress: Arc<Progress>,
    work: JoinHandle<Result<Written, String>>,
}

#[derive(Default)]
enum Stage {
    #[default]
    Closed,
    Choosing(Arc<Project>, Arc<Runtime>),
    Running(Running),
    /// It is over.
    Told(Sending, Result<Box<Written>, String>),
}

pub struct Send {
    stage: Stage,
    /// Its window is shown; the work goes on without it.
    open: bool,
    kept: Kept,
    /// Where the CapCut of this computer keeps its projects.
    found: Option<PathBuf>,
    /// Where a folder of clips is put.
    folder: Option<PathBuf>,
    /// What is made is called.
    name: String,
    /// The project it is of.
    of: Option<PathBuf>,
    gpu: gpu::Shared,
}

/// A place called `name` in `folder` where nothing is yet.
fn free(folder: &Path, name: &str) -> PathBuf {
    let name = clean(name.trim());
    let wanted = folder.join(&name);
    std::iter::once(wanted.clone()).chain((2..1000).map(|n| folder.join(format!("{name} ({n})")))).find(|p| !p.exists()).unwrap_or(wanted)
}

impl Send {
    pub fn new(gpu: gpu::Shared) -> Send {
        Send { stage: Stage::Closed, open: false, kept: Kept::read(), found: None, folder: None, name: String::new(), of: None, gpu }
    }

    /// Asked for: the project of `st` as it is now. While one is on its way, its window comes back.
    pub fn start(&mut self, st: &State, project: Arc<Project>) {
        self.open = true;
        if matches!(self.stage, Stage::Running(_)) {
            return;
        }
        self.of = st.doc.path.clone().or_else(|| st.from_edit.clone());
        self.name = self.of.as_deref().and_then(Path::file_stem).map_or_else(|| trc("file name", "edit").to_owned(), |s| s.to_string_lossy().into_owned());
        self.found = exchange::homes().into_iter().next();
        self.folder.get_or_insert_with(|| outside::folder_for(self.of.as_deref()));
        self.stage = Stage::Choosing(project, st.rt.clone());
    }

    /// For which program: for captures. Its projects, if it is CapCut, go in `into`.
    pub fn choose_for(&mut self, key: &str, into: Option<PathBuf>) {
        if let Some(p) = Program::of_key(key) {
            self.kept.program = p.key().into();
        }
        if into.is_some() {
            self.folder.clone_from(&into);
            self.kept.capcut = into;
        }
    }

    /// Writes the edit at `path`, as its name says: for captures.
    pub fn write(&mut self, path: PathBuf, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        self.open = true;
        let form = Form::of(&path).unwrap_or(Form::Fcp7);
        self.run(self.sending(self.kept.program(), form, path, &rt), project, rt, ctx);
    }

    pub fn is_running(&self) -> bool {
        matches!(self.stage, Stage::Running(_))
    }

    /// A window is waiting for an answer.
    pub fn asking(&self) -> bool {
        self.open && !matches!(self.stage, Stage::Closed)
    }

    /// Gives up what is being made, without waiting for it.
    pub fn give_up(&self) {
        if let Stage::Running(r) = &self.stage {
            r.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Gives up what is being made, and waits until nothing is left of it.
    pub fn stop(&mut self) {
        self.give_up();
        if let Stage::Running(r) = std::mem::take(&mut self.stage) {
            let _ = r.work.join();
        }
    }

    fn sending(&self, program: Program, form: Form, to: PathBuf, rt: &Runtime) -> Sending {
        Sending { program, form, to, base: rt.base_dir.clone(), render: self.kept.render, texts: self.kept.texts }
    }

    fn run(&mut self, to: Sending, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        let (progress, gpu) = (Arc::new(Progress::default()), self.gpu.clone());
        let (own, sending, waker) = (progress.clone(), to.clone(), ctx.clone());
        let work = move || {
            // Right after the editor opens: waiting for the card is shorter than doing without it.
            while gpu.opening() && !own.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let sent = exchange::send(&project, &rt, &sending, &own, &|_, _| {}, &|plan, coding| gpu.render_coded(plan, coding));
            waker.request_repaint();
            sent
        };
        self.stage = match std::thread::Builder::new().name("send".into()).spawn(work) {
            Ok(work) => Stage::Running(Running { to, progress, work }),
            Err(e) => Stage::Told(to, Err(e.to_string())),
        };
    }

    /// What has come since the last time; `wait`: until it is over, for captures. Returns what to say of it.
    pub fn poll(&mut self, wait: bool) -> Option<String> {
        if !matches!(&self.stage, Stage::Running(r) if wait || r.work.is_finished()) {
            return None;
        }
        let Stage::Running(r) = std::mem::take(&mut self.stage) else { return None };
        let stopped = r.progress.cancel.load(Ordering::Relaxed);
        let told = r.work.join().unwrap_or_else(|_| Err(tr!("the render crashed").into()));
        // Given up: there is nothing to say about it.
        if stopped && told.is_err() {
            return Some(rveg_core::i18n::tr(CANCELLED).to_owned());
        }
        let said = match &told {
            Ok(_) => tr!("Exported: {path}", path = r.to.to.display()),
            Err(e) => tr!("Could not export: {error}", error = e),
        };
        self.stage = Stage::Told(r.to, told.map(Box::new));
        Some(said)
    }

    /// In the bar at the bottom of the editor, when its window is not there: how far it is.
    pub fn progress(&mut self, ui: &mut egui::Ui) {
        if self.open {
            return;
        }
        let (text, share, tip) = match &self.stage {
            Stage::Running(r) => {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                let share = r.progress.fraction();
                (tr!("Export for {program}: {percent}%", program = r.to.program.name(), percent = format!("{:.0}", (share * 100.0).floor())), share, r.text())
            }
            Stage::Told(_, Ok(_)) => (tr!("The edit is exported").to_owned(), 1.0, String::new()),
            Stage::Told(_, Err(e)) => (tr!("The edit is not exported").to_owned(), 0.0, e.clone()),
            _ => return,
        };
        let chip = theme::progress_chip(ui, &text, share).on_hover_cursor(egui::CursorIcon::PointingHand);
        self.open = if tip.is_empty() { chip } else { chip.on_hover_text(tip) }.clicked();
    }

    pub fn windows(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        match self.stage {
            Stage::Closed => self.open = false,
            Stage::Choosing(..) => self.choose(ctx),
            Stage::Running(_) => self.running(ctx),
            Stage::Told(..) => self.told(ctx),
        }
    }

    fn choose(&mut self, ctx: &egui::Context) {
        let (mut go, mut close) = (false, false);
        let was = self.kept.clone();
        let modal = egui::Modal::new(egui::Id::unique("send an edit")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            theme::title(ui, icons::PROJECT, tr!("Export to another program"), "");
            theme::grid(ui, "send an edit", |ui| {
                self.for_whom(ui);
                self.as_what(ui);
            });
            let form = self.kept.form();
            ui.add_space(6.0);
            ui.label(form.note());
            if form == Form::CapCut {
                ui.add_space(4.0);
                ui.label(theme::note(tr!("CapCut opens no edit made elsewhere, so a real CapCut project is written among yours. Its format is not public and changes with its versions: if yours refuses it, choose “{clips}”, which always works.", clips = Form::Clips.label())));
            }
            ui.add_space(8.0);
            theme::grid(ui, "send an edit how", |ui| {
                self.how(ui, form);
                self.whereto(ui, form);
            });
            if let Stage::Choosing(project, _) = &self.stage
                && (form == Form::Clips || form.renders() && self.kept.render)
                && let Some(text) = rveg_engine::plugins::warning(project)
            {
                ui.add_space(6.0);
                ui.add(egui::Label::new(theme::warning(text)).wrap());
            }
            let ready = form.extension().is_some() || !self.name.trim().is_empty() && self.home(form).is_some();
            theme::buttons(ui, |ui| {
                let text = if form.extension().is_some() { tr!("Export…") } else { tr!("Export") };
                let button = theme::main_button(ui, ready, text);
                go = if ready { button } else { button.on_disabled_hover_text(tr!("Choose where it goes first.")) }.clicked();
                go |= ready && ui.input(|i| i.key_pressed(Key::Enter));
                close = theme::other_button(ui, tr!("Cancel")).clicked();
            });
        });
        if self.kept != was {
            user_file::save(KEPT, &self.kept.text());
        }
        if go && let Some(path) = self.target() {
            let Stage::Choosing(project, rt) = std::mem::take(&mut self.stage) else { return };
            self.run(self.sending(self.kept.program(), self.kept.form(), path, &rt), project, rt, ctx);
        } else if close || modal.should_close() {
            self.stage = Stage::Closed;
        }
    }

    fn for_whom(&mut self, ui: &mut egui::Ui) {
        theme::name(ui, trc("another program", "For"));
        let mut program = self.kept.program();
        let options = Program::ALL.map(|p| (p, p.name(), ""));
        if theme::choice(ui, &mut program, &options) {
            self.kept.program = program.key().into();
        }
        ui.end_row();
    }

    fn as_what(&mut self, ui: &mut egui::Ui) {
        theme::name(ui, trc("another program", "As"));
        let program = self.kept.program();
        let mut form = self.kept.form();
        let options: Vec<(Form, &str, &str)> = program.forms().iter().map(|f| (*f, f.label(), f.note())).collect();
        if theme::choice(ui, &mut form, &options) {
            self.kept.forms.insert(program.key().into(), form.key().into());
        }
        ui.end_row();
    }

    fn how(&mut self, ui: &mut egui::Ui, form: Form) {
        if form.renders() {
            theme::name(ui, tr!("What it does not have"));
            let options = [
                (true, tr!("Rendered"), tr!("Effects, colors, transitions, and all that the other program does not have: those clips become new videos, which look the same there. The others stay your own files.")),
                (false, tr!("Left out"), tr!("Nothing is rendered: it is done at once, and what stays behind is said at the end.")),
            ];
            theme::choice(ui, &mut self.kept.render, &options);
            ui.end_row();
        }
        if form.has_texts() {
            theme::name(ui, tr!("Texts"));
            let apart = if form == Form::Clips { (true, tr!("In a subtitle file"), tr!("Their words and their times, in a file that most programs import: they can still be changed")) } else { (true, tr!("Still texts"), tr!("They can be changed there; their font, their size and their color go along, not their effects")) };
            theme::choice(ui, &mut self.kept.texts, &[apart, (false, tr!("In the picture"), tr!("Exactly as they are here; they cannot be changed any more"))]);
            ui.end_row();
        }
    }

    /// The folder in which what is made is put; `None`: it is still to be chosen.
    fn home(&self, form: Form) -> Option<&Path> {
        if form == Form::CapCut { self.kept.capcut.as_deref().filter(|p| p.is_dir()).or(self.found.as_deref()) } else { self.folder.as_deref() }
    }

    /// Where it goes, when it is a folder.
    fn whereto(&mut self, ui: &mut egui::Ui, form: Form) {
        if form.extension().is_some() {
            return;
        }
        let capcut = form == Form::CapCut;
        let home = self.home(form).map(Path::to_owned);
        theme::name(ui, if capcut { tr!("CapCut projects") } else { tr!("Put it in") });
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let title = if capcut { tr!("Where CapCut keeps its projects") } else { tr!("Where to put the folder of clips") };
                if ui.button(icons::with(icons::FOLDER, tr!("Browse…"))).clicked()
                    && let Some(folder) = outside::pick_folder(rfd::FileDialog::new().set_title(title).set_directory(home.clone().unwrap_or_default()))
                {
                    *if capcut { &mut self.kept.capcut } else { &mut self.folder } = Some(folder);
                }
                if let Some(home) = &home {
                    let text = home.display().to_string();
                    ui.add(egui::Label::new(theme::note(&text)).truncate()).on_hover_text(text);
                }
            });
            if home.is_none() {
                ui.add(egui::Label::new(theme::warning(tr!("CapCut was not found on this computer. If it is there, choose the folder of its projects: it is written in its settings."))).wrap());
            }
        });
        ui.end_row();
        theme::name(ui, tr!("Name"));
        ui.vertical(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
            let to = home.map(|h| free(&h, &self.called(form)));
            if let Some(to) = to.and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned())).filter(|n| *n != clean(self.called(form).trim())) {
                ui.label(theme::note(tr!("There is already a folder of that name: this one will be “{name}”.", name = to)));
            }
        });
        ui.end_row();
    }

    fn called(&self, form: Form) -> String {
        if form == Form::Clips { tr!("{name} clips", name = self.name.trim()) } else { self.name.clone() }
    }

    /// Where it goes; a file is asked for. `None`: it was given up.
    fn target(&mut self) -> Option<PathBuf> {
        let form = self.kept.form();
        let Some(ending) = form.extension() else { return Some(free(self.home(form)?, &self.called(form))) };
        let mut dialog = rfd::FileDialog::new().set_title(tr!("Export the edit to {program}", program = self.kept.program().name())).add_filter(form.label(), &[ending]).set_file_name(format!("{}.{ending}", clean(self.name.trim())));
        if let Some(folder) = self.of.as_deref().and_then(Path::parent) {
            dialog = dialog.set_directory(folder);
        }
        let path = outside::save_file(dialog, ending)?;
        Some(if Form::of(&path) == Some(form) { path } else { with_ending(path, ending) })
    }

    fn running(&mut self, ctx: &egui::Context) {
        let Stage::Running(r) = &self.stage else { return };
        let (mut stop, mut hide) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("sending an edit")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            theme::title(ui, icons::PROJECT, &tr!("Export for {program}", program = r.to.program.name()), "");
            theme::progress_bar(ui, &r.text(), r.progress.fraction());
            ui.add_space(4.0);
            let to = r.to.to.display().to_string();
            ui.add(egui::Label::new(theme::note(&to)).truncate()).on_hover_text(to);
            theme::buttons(ui, |ui| {
                hide = theme::main_button(ui, true, tr!("Go on editing")).on_hover_text(tr!("The export goes on; the bar at the bottom says how far it is")).clicked();
                stop = theme::other_button(ui, tr!("Cancel")).on_hover_text(tr!("Nothing is left of what was made")).clicked();
            });
        });
        if stop {
            r.progress.cancel.store(true, Ordering::Relaxed);
        }
        if hide || modal.should_close() {
            self.open = false;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    /// It is made: how to open it, and what stays behind.
    fn told(&mut self, ctx: &egui::Context) {
        let Stage::Told(to, told) = &self.stage else { return };
        let (mut close, mut show) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("a sent edit")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            match told {
                Ok(written) => {
                    theme::title(ui, icons::PROJECT, tr!("The edit is exported"), "");
                    arrived(ui, to, written);
                }
                Err(e) => {
                    theme::title(ui, icons::PROJECT, tr!("The edit is not exported"), "");
                    ui.label(theme::warning(e));
                }
            }
            theme::buttons(ui, |ui| {
                close = theme::main_button(ui, true, tr!("Close")).clicked();
                show = told.is_ok() && theme::other_button(ui, tr!("Show in File Explorer")).clicked();
            });
        });
        if show {
            outside::show_in_explorer(told.as_ref().ok().and_then(|w| w.files.first()).unwrap_or(&to.to));
        }
        if close || modal.should_close() || ctx.input(|i| i.key_pressed(Key::Enter)) && !show {
            self.stage = Stage::Closed;
        }
    }
}

/// What to know of the edit `written` for `to`.
fn arrived(ui: &mut egui::Ui, to: &Sending, written: &Written) {
    ui.add(egui::Label::new(theme::strong(name(&to.to))).wrap());
    ui.add_space(4.0);
    ui.label(to.program.how(to.form));
    ui.add_space(4.0);
    if to.form != Form::Clips {
        ui.label(theme::note(tr!("It points at your videos and sounds where they are now: leave them there, or take them along.")));
    }
    if let Some(folder) = written.folder.as_ref().filter(|_| written.rendered > 0 && to.form != Form::Clips) {
        ui.label(theme::note(if to.form == Form::CapCut {
            trn!("{n} new file was rendered: it is in the project.", "{n} new files were rendered: they are in the project.", written.rendered)
        } else {
            trn!("{n} new file was rendered, in “{folder}”: keep it with the edit.", "{n} new files were rendered, in “{folder}”: keep them with the edit.", written.rendered, folder = name(folder))
        }));
    }
    let mut lines = written.left.lines();
    // They are said elsewhere after something else.
    let sentence = |said: &String| {
        let mut letters = said.chars();
        letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
    };
    lines.extend(written.plugins.iter().map(sentence));
    if to.form == Form::Edl && written.files.len() > 1 {
        let names: Vec<String> = written.files[1..].iter().map(|f| name(f)).collect();
        lines.insert(0, tr!("One EDL holds one video track and two audio tracks: the other tracks are in {names}.", names = names.join(", ")));
    }
    if !lines.is_empty() {
        ui.add_space(8.0);
        ui.label(theme::strong(tr!("What stays behind, or changes")));
        points(ui, &lines);
    }
}

impl Running {
    /// "42% — about 3 min 05 s left".
    fn text(&self) -> String {
        if self.progress.cancel.load(Ordering::Relaxed) {
            return tr!("Removing what was made…").into();
        }
        if self.progress.total.load(Ordering::Relaxed) <= 0 {
            return tr!("Looking at its files…").into();
        }
        let what = format!("{:.0}%", (self.progress.fraction() * 100.0).floor());
        self.progress.left().map_or(what.clone(), |s| tr!("{what} — about {time} left", what = what, time = crate::export_queue::duration(s)))
    }
}

/// `path` with `ending` after its name, whatever dots it has.
fn with_ending(path: PathBuf, ending: &str) -> PathBuf {
    let mut path = path.into_os_string();
    path.push(format!(".{ending}"));
    path.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_chosen_is_kept_for_each_program() {
        let mut k = Kept::default();
        assert_eq!((k.program(), k.form(), k.render), (Program::CapCut, Form::CapCut, true));
        k.forms.insert("capcut".into(), "clips".into());
        k.program = "resolve".into();
        assert_eq!(k.form(), Form::Fcp7);
        // As what this one is not opened as, or something unknown.
        k.forms.insert("resolve".into(), "capcut".into());
        k.capcut = Some("C:/My projects".into());
        assert!(Kept::of(&k.text()) == k && Kept::of("") == Kept::default());
        assert_eq!(k.form(), Form::Fcp7);
        assert_eq!(Kept { program: "capcut".into(), ..k.clone() }.form(), Form::Clips);
        assert_eq!(Kept { program: "?".into(), ..k }.program(), Program::CapCut);
        assert_eq!(with_ending("a/Round 2.5".into(), "xml"), PathBuf::from("a/Round 2.5.xml"));
    }

    #[test]
    fn a_folder_that_is_there_is_never_written_in() {
        let dir = std::env::temp_dir().join(format!("rustyveg-send-ui-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Mine")).unwrap();
        assert_eq!((free(&dir, " Mine "), free(&dir, "Other")), (dir.join("Mine (2)"), dir.join("Other")));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
