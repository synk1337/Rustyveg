//! The audio plug-ins of others (CLAP and VST3) in the interface: they are looked for when the editor
//! opens, in the background, and stand among the audio effects. View → Audio plug-ins says how many there
//! are, which ones do not work here, and where else to look.
//!
//! Their settings are shown as those of the other effects, with the words of the plug-in itself. Some have
//! hundreds: by part when the plug-in has parts, with a search.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use rveg_core::{FrameRate, ParamSpec, PluginInfo, PluginRef, Time, tr, trn};
use rveg_engine::plugins::{called, fresh, used};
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
}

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
        }
    }
    let told = *p.told.get_or_insert_with(Instant::now);
    if let Some(e) = rveg_plugins::given_up_since(told).last() {
        p.told = Some(Instant::now());
        st.status = tr!("The plug-in “{name}” failed: the sound goes on without it. The Effects panel tries it again", name = e.name);
    }
    if p.seen.is_none_or(|s| s.elapsed() > Duration::from_secs(2)) {
        p.seen = Some(Instant::now());
        rveg_plugins::get_ready(used(&st.doc.project).iter().map(|fx| fx.plugin.as_str()));
        rveg_plugins::tidy();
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

/// In a chain, an effect that is not there. Returns whether it is to be removed.
pub fn absent(ui: &mut egui::Ui, fx: &PluginRef) -> bool {
    ui.horizontal(|ui| {
        let away = theme::tool(ui, icons::CLOSE, tr!("Remove")).clicked();
        if rveg_plugins::is_plugin(&fx.plugin) {
            let kind = if fx.plugin.starts_with(Format::Clap.prefix()) { tr!("CLAP plug-in") } else { tr!("VST3 plug-in") };
            ui.add(egui::Label::new(theme::warning(tr!("“{name}” is not on this computer", name = called(fx)))).wrap())
                .on_hover_text(format!("{kind}\n{}", tr!("The sound goes through it unchanged. Its settings stay in the project: once it is installed, View → Audio plug-ins → Search again")));
        } else {
            ui.label(theme::warning(tr!("{plugin} (unknown, ignored)", plugin = fx.plugin)));
        }
        away
    })
    .inner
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

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_value_leaves_room_for_the_rest() {
        for (text, short) in [("0.00 octaves", "0.00 octaves"), ("2.8 kHz, F7, -19 ct.", "2.8 kHz"), ("Very very long name", "Very very l…"), ("(a, b, c, d, e, f)", "(a, b, c, d…")] {
            assert_eq!(super::short(text), short);
        }
    }
}
