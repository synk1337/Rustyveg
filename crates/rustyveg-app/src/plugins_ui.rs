//! The audio plug-ins of others (CLAP and VST3) in the interface: they are looked for when the editor
//! opens, in the background, and stand among the audio effects. View → Audio plug-ins says how many there
//! are, which ones do not work here, and where else to look.
//!
//! A project may use some that are not on this computer. It is said when it opens, once the search is over: they are
//! looked for again each time the editor is come back to, and one that is here in its other format can take the place
//! of the one that is not.
//!
//! Their settings are shown as those of the other effects, with the words of the plug-in itself. Some have
//! hundreds: by part when the plug-in has parts, with a search.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use rveg_core::i18n::n_;
use rveg_core::{FrameRate, ParamSpec, PluginInfo, PluginRef, Time, tr, trn};
use rveg_engine::plugins::{called, fresh, missing, replace, twin, used};
use rveg_plugins::{Found, Format, Known, Progress};

use crate::app::{FxTarget, State};
use crate::plugin_windows::{Is, Windows};
use crate::{icons, outside, robot, theme, user_file};

/// Where the automated checks have theirs: only these are looked for.
pub const GIVEN: &str = "RUSTYVEG_PLUGINS";

/// More settings than that are searched among.
const MANY: usize = 12;
/// Rows shown at once outside the parts that fold.
const ROWS: usize = 60;

/// The plug-ins of the computer, and the search for them.
#[derive(Default)]
pub struct Plugins {
    known: Known,
    search: Option<Search>,
    /// When those of the project were last looked after.
    seen: Option<Instant>,
    /// What happened until then was told.
    told: Option<Instant>,
    /// Those of the project that are not here: what they are in it, and their names.
    gone: Vec<(String, String)>,
    /// The project was just opened: it will be said, once the search is over.
    news: bool,
    /// The window that says it.
    window: bool,
    /// Someone was in front of the editor, and when they were last looked for because it was come back to.
    front: bool,
    back: Option<Instant>,
}

/// Coming and going from one window to another is no reason to look for them each time.
const BACK: Duration = Duration::from_secs(3);

struct Search {
    progress: Arc<Progress>,
    found: Receiver<Known>,
    /// Someone asked for it: what it finds is said.
    asked: bool,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.progress.stop.store(true, Ordering::Relaxed);
    }
}

fn checked() -> bool {
    std::env::var_os("RUSTYVEG_CAPTURE").is_some()
}

fn places(known: &Known) -> Vec<PathBuf> {
    if checked() { std::env::var_os(GIVEN).iter().flat_map(std::env::split_paths).collect() } else { known.places() }
}

impl Plugins {
    /// Once, when the editor opens: those of the last time at once, then what changed since.
    pub fn start(&mut self, ctx: &egui::Context) {
        let window = ctx.clone();
        rveg_plugins::on_news(move || window.request_repaint());
        if checked() && !robot::is_on() {
            self.known = rveg_plugins::search(&places(&self.known), &self.known, false, &Progress::default());
            rveg_plugins::publish(&self.known);
        } else if user_file::kept() {
            self.known = Known::read(&user_file::folder(rveg_plugins::KNOWN_FILE));
            rveg_plugins::publish(&self.known);
            self.look(ctx, false);
        }
    }

    /// Looks for them in the background. `asked`: by someone; those that failed are tried again.
    fn look(&mut self, ctx: &egui::Context, asked: bool) {
        let (tx, found) = channel();
        let progress = Arc::new(Progress::default());
        let (known, ctx, told) = (self.known.clone(), ctx.clone(), progress.clone());
        let work = move || {
            let _ = tx.send(rveg_plugins::search(&places(&known), &known, asked, &told));
            ctx.request_repaint();
        };
        // The one that was going on stops.
        self.search = std::thread::Builder::new().name("plug-ins".into()).spawn(work).is_ok().then_some(Search { progress, found, asked });
    }

    fn keep(&self) {
        if user_file::kept() {
            let _ = self.known.write(&user_file::folder(rveg_plugins::KNOWN_FILE));
        }
    }

    pub fn busy(&self) -> bool {
        self.search.is_some()
    }

    /// Another project is open.
    pub fn arrived(&mut self) {
        (self.gone, self.news, self.window, self.seen) = (Vec::new(), true, false, None);
    }

    /// The window about those that are not here is open: the keyboard is its own.
    pub fn asking(&self) -> bool {
        self.window
    }

    /// Those that do not work here: the name, why, and where.
    fn failed(&self) -> Vec<(String, &str, &PathBuf)> {
        let name = |path: &PathBuf| path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let kind = |path: &PathBuf| rveg_plugins::format_of(path).map_or("", Format::name);
        self.known.libraries.iter().flat_map(|l| l.troubles.iter().map(move |(which, why)| (format!("{} ({})", which.clone().unwrap_or_else(|| name(&l.path)), kind(&l.path)), why.as_str(), &l.path))).collect()
    }

    /// What it all comes to.
    fn verdict(&self) -> String {
        let n = rveg_plugins::all().len();
        let bad = self.failed().len();
        let good = if n == 0 { tr!("No audio plug-in found").to_owned() } else { trn!("{n} audio plug-in found", "{n} audio plug-ins found", n) };
        if bad == 0 { good } else { format!("{good} · {}", trn!("{n} does not work here", "{n} do not work here", bad)) }
    }

    /// In a menu.
    pub fn menu(&mut self, ui: &mut egui::Ui) {
        ui.set_max_width(330.0);
        // Menus stretch their lines from edge to edge, and their buttons have no frame.
        ui.reset_style();
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| self.settings(ui));
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.add(egui::Label::new(theme::note(tr!("The CLAP and VST3 effects of this computer stand in the “Audio FX” tab, after ours. Each library runs in a program of its own: if it fails, your edit goes on without it."))).wrap());
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            if let Some(s) = &self.search {
                let (done, all) = (s.progress.done.load(Ordering::Relaxed), s.progress.all.load(Ordering::Relaxed));
                ui.spinner();
                ui.label(theme::note(tr!("Looking for them… {done}/{all}", done = done, all = all))).on_hover_text(s.progress.now.lock().unwrap_or_else(|e| e.into_inner()).as_str());
                return;
            }
            ui.label(theme::strong(self.verdict()));
        });
        if !self.gone.is_empty() {
            let text = trn!("The project misses {n} plug-in…", "The project misses {n} plug-ins…", self.gone.len());
            if ui.button(theme::warning(text)).on_hover_text(self.gone.iter().map(|g| g.1.as_str()).collect::<Vec<_>>().join("\n")).clicked() {
                self.window = true;
                ui.close();
            }
        }
        let look = self.where_to_look(ui);
        let failed = self.failed();
        if !failed.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical().id_salt("failed plug-ins").max_height(150.0).show(ui, |ui| {
                for (name, why, path) in failed {
                    ui.add(egui::Label::new(theme::note(tr!("{name}: {error}", name = name, error = why)).color(theme::WARN)).wrap()).on_hover_text(path.display().to_string());
                }
            });
        }
        if look {
            self.keep();
            self.look(&ctx, true);
        }
    }

    /// The buttons that look for them, and the folders that were added. Returns whether to look.
    fn where_to_look(&mut self, ui: &mut egui::Ui) -> bool {
        let mut look = false;
        ui.add_enabled_ui(self.search.is_none(), |ui| {
            theme::flow(ui, |ui| {
                look |= ui.button(icons::with(icons::REFRESH, tr!("Search again"))).on_hover_text(tr!("After installing one. Those that failed are tried again")).clicked();
                if ui.button(icons::with(icons::PLUS, tr!("Another folder…"))).on_hover_text(format!("{}\n{}", tr!("They are looked for in:"), rveg_plugins::usual_folders().iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n"))).clicked()
                    && let Some(folder) = outside::pick_folder(rfd::FileDialog::new().set_title(tr!("Where are the plug-ins?")))
                    && !self.known.folders.contains(&folder)
                {
                    self.known.folders.push(folder);
                    look = true;
                }
            });
        });
        let mut gone = None;
        for (i, folder) in self.known.folders.iter().enumerate() {
            ui.horizontal(|ui| {
                gone = theme::tool(ui, icons::CLOSE, tr!("No longer look in this folder")).clicked().then_some(i).or(gone);
                theme::line(ui, theme::note(icons::with(icons::FOLDER, folder.display())));
            });
        }
        if let Some(i) = gone {
            self.known.folders.remove(i);
            look = true;
        }
        look
    }
}

/// Those of the project that are not here.
fn gone(st: &State) -> Vec<(String, String)> {
    missing(used(&st.doc.project)).into_iter().map(|fx| (fx.plugin.clone(), called(fx).to_owned())).collect()
}

/// The kind of a plug-in of a project, here or not.
fn kind_of(plugin: &str) -> &'static str {
    if plugin.starts_with(Format::Clap.prefix()) { tr!("CLAP plug-in") } else { tr!("VST3 plug-in") }
}

/// Asks for the one of this computer that can take the place of `fx`, that is not here, if there is one.
fn twin_button(ui: &mut egui::Ui, fx: &PluginRef) -> Option<&'static Found> {
    let twin = twin(fx)?;
    let text = if fx.plugin.starts_with(twin.format.prefix()) { tr!("Use the one that is here").to_owned() } else { tr!("Use its {format} version", format = twin.format.name()) };
    let tip = tr!("This plug-in is on this computer as {format}. It takes the place of the missing one everywhere in the project, with the settings that both have", format = twin.format.name());
    ui.button(icons::with(icons::REFRESH, text)).on_hover_text(tip).clicked().then_some(twin)
}

/// `by` takes the place of the plug-in `id`, called `name`, that is not here.
fn take_place(st: &mut State, id: &str, name: &str, by: &'static Found) {
    let mut count = (0, 0);
    st.doc.edit(n_("Replace a plug-in"), |p| count = replace(p, id, by));
    st.status = tr!("“{name}” replaced by its {format} version: {kept} of its {all} settings were kept, listen to it", name = name, format = by.format.name(), kept = count.0, all = count.1);
    st.plugins.gone = gone(st);
}

/// Says which plug-ins of the project are not on this computer, and what can be done about it.
pub fn window(st: &mut State, ctx: &egui::Context) {
    if !st.plugins.window {
        return;
    }
    let absent: Vec<PluginRef> = missing(used(&st.doc.project)).into_iter().cloned().collect();
    if absent.is_empty() {
        st.plugins.window = false;
        return;
    }
    let (mut close, mut look, mut chosen) = (false, false, None);
    let modal = egui::Modal::new(egui::Id::unique("missing plug-ins")).show(ctx, |ui| {
        ui.set_width(430.0);
        theme::title(ui, icons::PLUG, tr!("Plug-ins that are not on this computer"), "");
        ui.add(egui::Label::new(trn!("The project uses {n} audio plug-in that was not found. The sound goes through it unchanged.", "The project uses {n} audio plug-ins that were not found. The sound goes through them unchanged.", absent.len())).wrap());
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
            for fx in &absent {
                ui.horizontal(|ui| {
                    ui.set_min_height(26.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(by) = twin_button(ui, fx) {
                            chosen = Some((fx.plugin.clone(), called(fx).to_owned(), by));
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.label(theme::strong(called(fx)));
                            theme::line(ui, theme::note(kind_of(&fx.plugin)));
                        });
                    });
                });
            }
        });
        ui.add_space(6.0);
        ui.add(egui::Label::new(theme::note(tr!("Their settings stay in the project. Once a plug-in is installed, it takes its place again as soon as you come back to the editor."))).wrap());
        ui.add_space(4.0);
        if let Some(s) = &st.plugins.search {
            let (done, all) = (s.progress.done.load(Ordering::Relaxed), s.progress.all.load(Ordering::Relaxed));
            ui.horizontal(|ui| {
                ui.set_min_height(26.0);
                ui.spinner();
                ui.label(theme::note(tr!("Looking for them… {done}/{all}", done = done, all = all)));
            });
        } else {
            look = st.plugins.where_to_look(ui);
        }
        theme::buttons(ui, |ui| close = theme::main_button(ui, true, tr!("Go on without them")).clicked());
    });
    if let Some((id, name, by)) = chosen {
        take_place(st, &id, &name, by);
    }
    if look {
        st.plugins.keep();
        st.plugins.look(ctx, true);
    }
    if close || modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
        st.plugins.window = false;
    }
}

/// Follows the search, and keeps the programs of the project's plug-ins ready. Called at every frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    let p = &mut st.plugins;
    match p.search.as_ref().map(|s| (s.found.try_recv(), s.asked)) {
        None => {}
        Some((Err(TryRecvError::Empty), _)) => ctx.request_repaint_after(Duration::from_millis(100)),
        Some((Err(TryRecvError::Disconnected), _)) => p.search = None,
        Some((Ok(mut known), asked)) => {
            p.search = None;
            // A folder may have been added or taken away meanwhile.
            known.folders.clone_from(&p.known.folders);
            if known != p.known {
                p.known = known;
                p.keep();
            }
            rveg_plugins::publish(&p.known);
            if asked {
                st.status = p.verdict();
            }
            let back: Vec<String> = p.gone.iter().filter(|(id, _)| rveg_plugins::found(id).is_some()).map(|(_, name)| name.clone()).collect();
            if !back.is_empty() {
                st.status = trn!("{names} is on this computer now: the project has it back", "{names} are on this computer now: the project has them back", back.len(), names = back.join(", "));
            }
            st.plugins.gone = gone(st);
        }
    }
    if let Some((id, name, by)) = st.windows.swap.take() {
        take_place(st, &id, &name, by);
    }
    let p = &mut st.plugins;
    let told = *p.told.get_or_insert_with(Instant::now);
    if let Some(e) = rveg_plugins::given_up_since(told).last() {
        p.told = Some(Instant::now());
        st.status = tr!("The plug-in “{name}” failed: the sound goes on without it. The Effects panel tries it again", name = e.name);
    }
    if p.seen.is_none_or(|s| s.elapsed() > Duration::from_secs(2)) {
        p.seen = Some(Instant::now());
        rveg_plugins::get_ready(used(&st.doc.project).iter().map(|fx| fx.plugin.as_str()));
        rveg_plugins::tidy();
        st.plugins.gone = gone(st);
    }
    let front = ctx.input(|i| i.viewport().focused.unwrap_or(true));
    let p = &mut st.plugins;
    let back = front && !std::mem::replace(&mut p.front, front);
    if p.search.is_some() {
        return;
    }
    if std::mem::take(&mut p.news) {
        p.window = !p.gone.is_empty();
    }
    // Something may have been installed meanwhile. The checks have what they were given.
    if back && !p.gone.is_empty() && !checked() && p.back.is_none_or(|t| t.elapsed() > BACK) {
        p.back = Some(Instant::now());
        p.look(ctx, false);
    }
}

/// Its name in a list: with its kind when it is there in both.
pub fn shown_name(f: &Found, all: &[&'static Found]) -> String {
    let twice = all.iter().any(|o| o.info.id != f.info.id && o.info.name == f.info.name);
    if twice { format!("{} ({})", f.info.name, f.format.name()) } else { f.info.name.to_owned() }
}

/// Where it comes from.
pub fn about(f: &Found) -> String {
    let kind = if f.format == Format::Clap { tr!("CLAP plug-in") } else { tr!("VST3 plug-in") };
    format!("{kind} · {}\n{}", f.info.category, f.library.display())
}

/// Those of each maker, in the order of their names.
pub fn by_maker(all: &[&'static Found]) -> Vec<(&'static str, Vec<&'static Found>)> {
    let mut makers: Vec<(&'static str, Vec<&'static Found>)> = Vec::new();
    for f in all {
        match makers.iter_mut().find(|m| m.0 == f.info.category) {
            Some(m) => m.1.push(f),
            None => makers.push((f.info.category, vec![f])),
        }
    }
    makers.sort_by_key(|m| m.0.to_lowercase());
    makers
}

/// The end of the menu that adds an audio effect: what was chosen.
pub fn add_menu(ui: &mut egui::Ui) -> Option<PluginRef> {
    let all = rveg_plugins::all();
    if all.is_empty() {
        return None;
    }
    let mut chosen = None;
    let list = |ui: &mut egui::Ui, some: &[&'static Found], chosen: &mut Option<PluginRef>| {
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            for f in some {
                if ui.button(shown_name(f, &all)).on_hover_text(about(f)).clicked() {
                    *chosen = Some(fresh(&f.info));
                    ui.close();
                }
            }
        });
    };
    ui.separator();
    ui.menu_button(icons::with(icons::PLUG, tr!("Plug-ins")), |ui| {
        let makers = by_maker(&all);
        if all.len() <= 20 || makers.len() == 1 {
            return list(ui, &all, &mut chosen);
        }
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            for (maker, some) in &makers {
                ui.menu_button(*maker, |ui| list(ui, some, &mut chosen));
            }
        });
    });
    chosen
}

/// What to do of an effect that is not there.
pub enum Do {
    Nothing,
    Remove,
    /// This one takes its place, everywhere.
    Replace(&'static Found),
}

/// In a chain, an effect that is not there.
pub fn absent(ui: &mut egui::Ui, fx: &PluginRef) -> Do {
    let away = ui.horizontal(|ui| {
        let away = theme::tool(ui, icons::CLOSE, tr!("Remove")).clicked();
        if rveg_plugins::is_plugin(&fx.plugin) {
            ui.add(egui::Label::new(theme::warning(tr!("“{name}” is not on this computer", name = called(fx)))).wrap())
                .on_hover_text(format!("{}\n{}", kind_of(&fx.plugin), tr!("The sound goes through it unchanged. Its settings stay in the project: once it is installed, it takes its place again")));
        } else {
            ui.label(theme::warning(tr!("{plugin} (unknown, ignored)", plugin = fx.plugin)));
        }
        away
    })
    .inner;
    match twin_button(ui, fx) {
        _ if away => Do::Remove,
        Some(by) => Do::Replace(by),
        None => Do::Nothing,
    }
}

/// A value as its plug-in writes it, or its beginning: the rest of the row must stay in the panel.
pub fn short(text: &str) -> String {
    const MOST: usize = 12;
    if text.chars().count() <= MOST {
        return text.to_owned();
    }
    // “2.8 kHz, F7, −19 ct.”: the first part says enough.
    let first = text.split([',', '(', ';', '/']).next().unwrap_or_default().trim_end();
    if !first.is_empty() && first.chars().count() <= MOST { first.to_owned() } else { text.chars().take(MOST - 1).chain(['…']).collect() }
}

/// Opens and closes the window of a plug-in, if it has one.
pub fn window_button(ui: &mut egui::Ui, windows: &mut Windows, target: FxTarget, index: usize, plugin: &str) {
    if !rveg_plugins::seats::has_window(plugin) {
        return;
    }
    let tip = tr!("Its own buttons and displays, as its maker drew them. What you do there goes into the project, as from here");
    match windows.is(target, index) {
        Is::Closed => {
            if theme::main_button(ui, true, &icons::with(icons::DETACH, tr!("Open its window"))).on_hover_text(tip).clicked() {
                windows.open(target, index);
            }
        }
        now => {
            let text = if now == Is::Open { tr!("Close its window") } else { tr!("Its window is coming…") };
            if ui.add(egui::Button::new(icons::with(icons::DETACH, text)).min_size(egui::vec2(90.0, 26.0))).on_hover_text(tip).clicked() {
                windows.close(target, index);
            }
        }
    }
    ui.add_space(3.0);
}

/// The settings of a plug-in: `rows` shows some of them. Returns whether something changed.
pub fn settings(ui: &mut egui::Ui, info: &'static PluginInfo, fx: &mut PluginRef, t: Time, rate: FrameRate, rows: impl Fn(&mut egui::Ui, usize, &[&ParamSpec], &mut rveg_core::ParamValues, Time, FrameRate) -> bool) -> bool {
    if let Some(why) = rveg_plugins::trouble(info.id) {
        ui.horizontal(|ui| {
            if theme::tool(ui, icons::REFRESH, tr!("Try it again")).clicked() {
                rveg_plugins::forgive(info.id);
            }
            ui.add(egui::Label::new(theme::warning(tr!("It failed, the sound goes through it unchanged: {why}", why = why))).wrap());
        });
    }
    let Some(found) = rveg_plugins::found(info.id) else { return false };
    if info.params.is_empty() {
        ui.label(theme::note(tr!("It has no setting.")));
        return false;
    }
    let mut changed = false;
    let mut query = String::new();
    if info.params.len() > MANY {
        let id = ui.scope_id().with("search a setting");
        query = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let hint = trn!("Search among its {n} setting", "Search among its {n} settings", info.params.len());
        theme::search_as(ui, id.with("text"), &mut query, &hint, ui.available_width());
        ui.data_mut(|d| d.insert_temp(id, query.clone()));
        ui.add_space(2.0);
    }
    let query = crate::library::folded(query.trim());
    let set = |fx: &PluginRef, s: &ParamSpec| fx.params.get(s.id).is_some_and(|v| *v != s.default_value());
    let few = |ui: &mut egui::Ui, part: usize, mut some: Vec<&ParamSpec>, fx: &mut PluginRef| {
        let hidden = some.len().saturating_sub(ROWS);
        some.truncate(ROWS);
        let changed = rows(ui, part, &some, &mut fx.params, t, rate);
        if hidden > 0 {
            ui.label(theme::note(trn!("… and {n} other: search for it", "… and {n} others: search for them", hidden)));
        }
        changed
    };
    if !query.is_empty() {
        let some: Vec<&ParamSpec> = info.params.iter().filter(|s| crate::library::folded(s.label).contains(&query) || crate::library::folded(found.part(s.id)).contains(&query)).collect();
        if some.is_empty() {
            ui.label(theme::note(tr!("Nothing found")));
        }
        return few(ui, usize::MAX, some, fx);
    }
    // By part, in the order they come.
    let mut parts: Vec<(&str, Vec<&ParamSpec>)> = Vec::new();
    for s in info.params {
        let part = found.part(s.id);
        match parts.iter_mut().find(|p| p.0 == part) {
            Some(p) => p.1.push(s),
            None => parts.push((part, vec![s])),
        }
    }
    parts.sort_by_key(|p| !p.0.is_empty());
    if info.params.len() <= MANY || parts.len() == 1 {
        return few(ui, 0, info.params.iter().collect(), fx);
    }
    for (k, (part, some)) in parts.into_iter().enumerate() {
        let open = part.is_empty() || {
            let first = some.iter().any(|s| set(fx, s)) || info.params.len() <= 2 * MANY;
            theme::subfold(ui, (info.id, part), &part.replace('/', " · "), first)
        };
        if open {
            changed |= few(ui, k, some, fx);
        }
    }
    changed
}

/// Plug-ins for the tests, that all of them share: there is one list of them for the whole program.
#[cfg(test)]
pub mod made_up {
    use rveg_plugins::Known;
    use serde_json::json;

    pub const WARM: &str = "clap:test.warm";
    pub const HALL: &str = "Hall for the test";

    /// Those that are always there, and `more`.
    pub fn known(more: Option<&str>) -> Known {
        let setting = |id: u32, name: &str, choices: &[&str], max: f32| json!({ "id": id, "name": name, "group": "", "unit": "", "min": 0.0, "max": max, "default": max / 2.0, "steps": choices.len().saturating_sub(1), "choices": choices });
        let library = |key: &str, name: &str, window: bool, settings: &[serde_json::Value]| {
            let card = json!({ "key": key, "name": name, "vendor": "", "version": "", "kinds": [], "settings": settings, "window": window });
            json!({ "path": format!("nowhere/{key}.clap"), "stamp": [0, 0], "cards": [card], "troubles": [] })
        };
        let room = [setting(1, "Room", &[], 10.0)];
        let mut all = vec![
            library("test.warm", "Warm", true, &[setting(1, "Heat", &[], 1.0), setting(2, "Glow", &[], 1.0), setting(3, "Fan", &["Off", "On"], 1.0)]),
            library("test.hall", HALL, false, &room),
        ];
        all.extend(more.map(|key| library(key, key, false, &room)));
        serde_json::from_value(json!({ "version": 0, "folders": [], "libraries": all })).unwrap()
    }

    pub fn are_here() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| rveg_plugins::publish(&known(None)));
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::{ParamValues, PluginRef};
    use rveg_engine::{Document, Project};

    use super::made_up::{self, HALL};
    use super::*;

    #[test]
    fn a_project_says_what_it_misses_and_another_format_takes_its_place() {
        made_up::are_here();
        let (ctx, mut st) = (egui::Context::default(), State::open(Document::new(Project::default()), None));
        let frame = |st: &mut State| {
            poll(st, &ctx);
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| window(st, ui.ctx()));
        };
        st.plugins.arrived();
        frame(&mut st);
        assert!(!st.plugins.asking(), "it misses nothing");
        let absent = |id: &str, name: &str| PluginRef { name: name.into(), ..PluginRef::new(id, ParamValues::from([("1".to_owned(), 0.3.into())])) };
        st.doc.project.master_fx = vec![absent("vst3:0f", HALL), absent("clap:not there", "Not there")];
        st.plugins.arrived();
        frame(&mut st);
        assert!(st.plugins.asking() && st.plugins.gone.len() == 2);
        let before = st.doc.project.clone();
        // Asked for in the Effects panel, or in this window: it is one step, that can be undone.
        st.windows.swap = Some(("vst3:0f".into(), HALL.into(), twin(&before.master_fx[0]).unwrap()));
        frame(&mut st);
        let new = &st.doc.project.master_fx[0];
        assert_eq!((new.plugin.as_str(), new.params["1"].clone()), ("clap:test.hall", 3.0.into()));
        assert!(st.status.contains("1 of its 1"), "{}", st.status);
        assert!(st.plugins.asking() && st.plugins.gone.len() == 1);
        st.doc.undo();
        assert_eq!(st.doc.project, before);
        // Installed meanwhile: it is said, and the window goes.
        st.doc.project.master_fx.remove(0);
        let (tx, found) = channel();
        tx.send(made_up::known(Some("not there"))).unwrap();
        st.plugins.search = Some(Search { progress: Default::default(), found, asked: false });
        st.plugins.gone = gone(&st);
        frame(&mut st);
        assert!(st.status.contains("Not there is on this computer now"), "{}", st.status);
        assert!(st.plugins.gone.is_empty() && !st.plugins.asking());
    }

    #[test]
    fn a_long_value_leaves_room_for_the_rest() {
        for (text, short) in [("0.00 octaves", "0.00 octaves"), ("2.8 kHz, F7, -19 ct.", "2.8 kHz"), ("Very very long name", "Very very l…"), ("(a, b, c, d, e, f)", "(a, b, c, d…")] {
            assert_eq!(super::short(text), short);
        }
    }
}
