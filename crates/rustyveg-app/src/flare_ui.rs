//! The "Open Flare" panel: lens flares to choose from, and to take apart
//! ([`rveg_video::flare`]).
//!
//! It works on the Open Flare of the clip, track or output that the Effects panel shows, or else of
//! the clip at the cursor. The library has the ready-made flares by family, the favorites and the
//! user's own ones (`%APPDATA%\Rustyveg\flares.json`, and the elements kept apart in
//! `flare_elements.json`; both can be given to someone in one file, [`EXTENSION`]): hovering one shows it in the preview, a click
//! puts it there, in the place of the flare there is. The stage shows it on the picture it goes over,
//! or alone, its light and the center of its lens to drag. Under it, the stack of its elements; then
//! the settings of the chosen one, or of the whole flare.
//!
//! In a wide window all of it is side by side; docked in a column, on two pages.
//!
//! Every picture is made in the background by the processor ([`Pictures`]).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, UiBuilder, pos2, vec2};
use rveg_core::i18n::{self, n_};
use rveg_core::{ParamValue, ParamValues, Params, PluginRef, Time, tr, trn};
use rveg_engine::attached::Scene;
use rveg_engine::{Project, Quality, Runtime, VideoEvent, edit, render_at, render_event};
use rveg_video::flare::{self, Element, Family, Kind, LOOKS, Look, OpenFlare};
use rveg_video::fx::{FxContext, VideoFx};
use rveg_video::{Frame, Rgba};

use crate::app::{FxTarget, Payload, State};
use crate::dock::Tab;
use crate::fx_library::{self, Pick, Target};
use crate::shelf::{self, Shelf, UserPreset};
use crate::{icons, outside, theme};

/// Extension of the files of flares, to give to someone.
pub const EXTENSION: &str = "rvegf";
/// Largest file of flares read.
const MOST_BYTES: u64 = 64 << 20;

/// Size of a thumbnail of the library, and of those of the elements.
const TILE: (u32, u32) = (256, 144);
const SMALL: (u32, u32) = (112, 63);
/// How long a flare is hovered before the preview shows it (seconds).
const AUDITION_DELAY: f64 = 0.15;
/// From these widths on, two or three parts side by side.
const TWO: f32 = 600.0;
const THREE: f32 = 960.0;

/// The part shown in a narrow panel.
#[derive(Copy, Clone, PartialEq, Eq, Default, Debug)]
enum Page {
    #[default]
    Library,
    Edit,
}

/// A flare of the library.
struct Item {
    key: String,
    name: String,
    /// None: one of the user's.
    family: Option<Family>,
    from: Source,
}

enum Source {
    Look(&'static Look),
    Own(ParamValues),
}

impl Item {
    fn values(&self) -> ParamValues {
        match &self.from {
            Source::Look(l) => l.values(),
            Source::Own(v) => v.clone(),
        }
    }
}

/// A flare hovered, as the preview shows it.
#[derive(Clone)]
pub struct Tried {
    pub name: String,
    values: ParamValues,
    aim: Target,
    nth: usize,
}

impl Tried {
    pub fn put(&self, p: &mut Project) {
        put(p, &self.aim, Some(self.nth), &self.values);
    }
}

/// What is asked of an element of the stack.
enum Ask {
    Choose(Option<usize>),
    On(usize),
    Solo(usize),
    Brightness(usize, f32),
    Name(usize, String),
    Double(usize),
    /// From one place in the stack to another.
    Move(usize, usize),
    Copy(usize),
    Remove(usize),
    Paste,
    Add(Kind),
    /// Joins the user's elements, under this name.
    Keep(usize, String),
    /// One of the user's elements.
    Own(Element),
    Forget(String),
}

/// How a flare holds to the picture.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Hold {
    /// Where it is put.
    Hand,
    /// On the light near where it is put.
    Light,
    /// One flare for each light of the picture.
    Each,
}

impl Hold {
    fn of(values: &ParamValues, t: Time) -> Hold {
        let p = Params::new(OpenFlare::INFO.params, values);
        if p.float("lights", t) >= 1.5 {
            Hold::Each
        } else if p.toggle("stick") {
            Hold::Light
        } else {
            Hold::Hand
        }
    }

    /// The settings that go with it: they are only a start.
    fn settings(self) -> &'static [(&'static str, f32)] {
        match self {
            Hold::Hand => &[],
            Hold::Light => &[("zone", 20.0)],
            // The whole picture, only what is really bright, and flares that leave room for one another.
            Hold::Each => &[("zone", 150.0), ("threshold", 85.0), ("contrast", 40.0), ("depth", 80.0), ("size", 50.0)],
        }
    }

    /// From one way to another: what was set by hand stays.
    fn set(self, values: &mut ParamValues, t: Time) {
        let first = |id: &str| OpenFlare::INFO.params.iter().find(|s| s.id == id).map(|s| s.default_value()).unwrap_or(0.0.into());
        for (id, v) in Hold::of(values, t).settings() {
            if values.get(*id) == Some(&(*v).into()) {
                values.insert((*id).to_owned(), first(id));
            }
        }
        for (id, v) in self.settings() {
            if values.get(*id).is_none_or(|now| *now == first(id)) {
                values.insert((*id).to_owned(), (*v).into());
            }
        }
        values.insert("lights".to_owned(), if self == Hold::Each { 8.0 } else { 1.0 }.into());
        values.insert("stick".to_owned(), (self == Hold::Light).into());
    }
}

pub struct Flares {
    shelf: Shelf,
    /// The elements kept to be used again: a flare with one element each.
    own: Shelf,
    search: String,
    /// What is typed to find a flare for something that carries one.
    sought: String,
    page: Page,
    /// Which one of the flares of the chain, if there are several.
    nth: usize,
    /// The flare shown last, and the element chosen in it (none: the whole flare).
    at: Option<(FxTarget, usize)>,
    chosen: Option<usize>,
    /// The element being renamed, and what is typed.
    renamed: Option<(usize, String)>,
    copied: Option<Element>,
    /// Draws of the variations.
    seed: u32,
    hover: Option<(String, f64)>,
    /// The flare tried, and the frame of the interface that asked for it.
    tried: Option<(Item, u64)>,
    tiles: Pictures,
    stage: Pictures,
    /// The stage shows the picture beneath the flare.
    over: bool,
    /// The number of that picture, and what it was worked out from.
    beneath: Option<(Seen, u64)>,
    /// The moment the stage shows, on the timeline and in the clip: that of the cursor, except while
    /// the project plays. Reading its pictures too would hold the playback back.
    moment: Option<(Option<FxTarget>, Time, Time)>,
}

/// What the picture beneath a flare depends on: the state of the project, the cursor, the place of the
/// flare, the size of the picture, and whether its media is there.
type Seen = (u64, i64, (FxTarget, usize), (u32, u32), bool);

impl Default for Flares {
    fn default() -> Self {
        Flares {
            shelf: Shelf::new("flares.json"),
            own: Shelf::new("flare_elements.json"),
            search: String::new(),
            sought: String::new(),
            page: Page::default(),
            nth: 0,
            at: None,
            chosen: None,
            renamed: None,
            copied: None,
            seed: 0,
            hover: None,
            tried: None,
            tiles: Pictures::default(),
            stage: Pictures::default(),
            over: true,
            beneath: None,
            moment: None,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Where the flare is

/// What the panel works on: what the Effects panel shows, or what a tile of the Video FX library
/// would go on.
fn aim(st: &State) -> Target {
    match crate::inspector::fx_target(st) {
        Some(FxTarget::Event(id)) => Target::Clips(vec![id]),
        Some(FxTarget::VideoTrack(id)) => Target::Track(id),
        Some(FxTarget::VideoOutput) => Target::Output,
        _ => fx_library::target(st),
    }
}

/// The flares of a chain: their places in it.
fn flares_of(chain: &[PluginRef]) -> impl Iterator<Item = usize> + '_ {
    chain.iter().enumerate().filter(|(_, f)| f.plugin == flare::ID).map(|(i, _)| i)
}

/// Puts the flare `values` on `aim`: in the place of the `nth` one (the last one, if there are
/// fewer), or one more (`None`).
fn put(p: &mut Project, aim: &Target, nth: Option<usize>, values: &ParamValues) {
    let place = |chain: &mut Vec<PluginRef>| {
        let there: Vec<usize> = flares_of(chain).collect();
        match nth.and_then(|n| there.get(n).or(there.last())) {
            Some(&i) => chain[i].params = flare::replaced(&chain[i].params, values),
            None => chain.push(PluginRef::new(flare::ID, values.clone())),
        }
    };
    match aim {
        Target::Clips(ids) => ids.iter().for_each(|id| {
            edit::video_event_mut(p, *id).into_iter().for_each(|e| place(&mut e.fx));
        }),
        Target::Track(id) => p.video_tracks.iter_mut().filter(|t| t.id == *id).for_each(|t| place(&mut t.fx)),
        Target::Output => place(&mut p.video_output_fx),
    }
}

/// Shows the panel on the flare at `index` in the chain of `target`.
pub fn open(st: &mut State, target: FxTarget, index: usize) {
    let nth = fx_library::chain_of(st, target).map_or(0, |(c, _)| flares_of(&c[..index.min(c.len())]).count());
    st.fx_target = Some(target);
    (st.flares.nth, st.flares.page) = (nth, Page::Edit);
    st.show_tab(Tab::Flare);
}

/// The flare the preview shows in the place of the one of the project (one of the library hovered a
/// moment), and a key that changes with it. `frame`: the frame of the interface being drawn.
pub fn tried(st: &State, frame: u64) -> Option<(u64, Tried)> {
    let (item, asked) = st.flares.tried.as_ref()?;
    if *asked != u64::MAX && *asked + 1 < frame {
        return None;
    }
    let tried = Tried { name: item.name.clone(), values: item.values(), aim: aim(st), nth: st.flares.nth };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (hash_of(&tried.values), &tried.aim, tried.nth, "flare").hash(&mut h);
    Some((h.finish() | 1 << 63, tried))
}

fn hash_of(values: &ParamValues) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(values).unwrap_or_default().hash(&mut h);
    h.finish()
}

/// What `aim` is, in words.
fn aim_name(st: &State, aim: &Target) -> String {
    let p = &st.doc.project;
    match aim {
        Target::Clips(ids) if ids.len() == 1 => edit::video_event(p, ids[0]).and_then(|e| p.media_item(e.media)).map_or_else(String::new, |m| m.name.clone()),
        Target::Clips(ids) => trn!("{n} clip", "{n} clips", ids.len()),
        Target::Track(id) => tr!("Video track {number}", number = p.video_tracks.iter().position(|t| t.id == *id).map_or(0, |i| i + 1)),
        Target::Output => tr!("Video output").to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// The panel

pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let mut f = std::mem::take(&mut st.flares);
    f.show(ui, st);
    st.flares = f;
}

impl Flares {
    fn load(&mut self) {
        self.own.load();
        if self.shelf.load() {
            self.over = self.shelf.setting("stage") != Some("alone");
        }
    }

    /// The flare being edited: the chain it is in, and its place there.
    fn place(&self, st: &State) -> Option<(FxTarget, usize)> {
        let target = fx_library::panel_target(&aim(st))?;
        let there: Vec<usize> = flares_of(fx_library::chain_of(st, target)?.0).collect();
        Some((target, *there.get(self.nth).or(there.last())?))
    }

    fn effect<'a>(&self, st: &'a State, (target, index): (FxTarget, usize)) -> Option<&'a PluginRef> {
        fx_library::chain_of(st, target)?.0.get(index)
    }

    /// Changes the flare at `place`, as one step of the history until the mouse is released.
    fn change(&self, st: &mut State, (target, index): (FxTarget, usize), label: &'static str, change: impl FnOnce(&mut ParamValues)) {
        if let Some(fx) = fx_library::chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(index)) {
            change(&mut fx.params);
            st.live(label);
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        self.load();
        self.tiles.receive(ui.ctx());
        self.stage.receive(ui.ctx());
        let place = self.place(st);
        if self.at != place {
            (self.at, self.chosen, self.renamed) = (place, None, None);
        }
        let count = place.and_then(|p| self.effect(st, p)).map_or(0, |f| flare::elements(&f.params).len());
        self.chosen = self.chosen.filter(|i| *i < count);
        self.head(ui, st, place);
        ui.add_space(4.0);
        // The head may have taken it away.
        let place = self.place(st);
        let room = ui.available_rect_before_wrap();
        let width = room.width();
        if width < TWO {
            if place.is_some() {
                theme::choice(ui, &mut self.page, &[(Page::Library, tr!("Flares"), tr!("The flares to choose from")), (Page::Edit, tr!("Elements"), tr!("What this flare is made of, and its settings"))]);
                ui.add_space(3.0);
            }
            match place.filter(|_| self.page == Page::Edit) {
                Some(place) => theme::scroll(ui, "flare", |ui| {
                    self.stage(ui, st, Some(place), (room.height() * 0.38).min(260.0));
                    ui.add_space(4.0);
                    self.stack(ui, st, place);
                    ui.add_space(4.0);
                    self.settings(ui, st, place);
                }),
                None => self.library(ui, st, place),
            }
            return;
        }
        // Side by side.
        let mut x = room.left();
        let mut part = |ui: &mut egui::Ui, width: f32, last: bool| {
            let rect = Rect::from_min_max(pos2(x, room.top()), pos2(if last { room.right() } else { x + width }, room.bottom()));
            x = rect.right() + 2.0 * theme::MARGIN;
            if !last {
                theme::vline(ui.painter(), rect.right() + theme::MARGIN, rect.y_range(), 1.0, theme::LINE);
            }
            let mut part = ui.new_child(UiBuilder::new().max_rect(rect));
            part.set_clip_rect(rect.expand2(vec2(theme::MARGIN - 2.0, 0.0)).intersect(ui.clip_rect()));
            part
        };
        if width < THREE {
            let (mut left, mut right) = (part(ui, (width * 0.42).round(), false), part(ui, 0.0, true));
            left.push_id("library", |ui| self.library(ui, st, place));
            right.push_id("edit", |ui| {
                self.stage(ui, st, place, room.height() * 0.4);
                let Some(place) = place else { return };
                ui.add_space(4.0);
                theme::scroll(ui, "flare", |ui| {
                    self.stack(ui, st, place);
                    ui.add_space(4.0);
                    self.settings(ui, st, place);
                });
            });
        } else {
            let (mut left, mut middle, mut right) = (part(ui, (width * 0.32).round(), false), part(ui, (width * 0.32).round(), false), part(ui, 0.0, true));
            left.push_id("library", |ui| self.library(ui, st, place));
            middle.push_id("stack", |ui| {
                self.stage(ui, st, place, room.height() * 0.55);
                let Some(place) = place else { return };
                ui.add_space(4.0);
                theme::scroll(ui, "elements", |ui| self.stack(ui, st, place));
            });
            right.push_id("settings", |ui| match place {
                Some(place) => theme::scroll(ui, "settings", |ui| self.settings(ui, st, place)),
                None => theme::empty(ui, icons::OPTIONS, tr!("The settings of the flare, and of each of its elements, will be here.")),
            });
        }
        ui.advance_cursor_after_rect(room);
    }

    /// The name of the flare, what it is on, and what can be done with the whole of it.
    fn head(&mut self, ui: &mut egui::Ui, st: &mut State, place: Option<(FxTarget, usize)>) {
        let on = aim_name(st, &aim(st));
        let Some((place, fx)) = place.and_then(|p| Some((p, self.effect(st, p)?.clone()))) else {
            let width = ui.available_width();
            heading(ui, tr!("Open Flare"), &on, width);
            return;
        };
        let name = self.name_of(&fx.params);
        let (target, index) = place;
        let there: Vec<usize> = fx_library::chain_of(st, target).map(|(c, _)| flares_of(c).collect()).unwrap_or_default();
        ui.horizontal(|ui| {
            let mut enabled = fx.enabled;
            let width = theme::beside(ui, 5);
            heading(ui, &name, &on, width);
            if ui.checkbox(&mut enabled, "").on_hover_text(tr!("Enable / bypass")).changed() {
                if let Some(f) = fx_library::chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(index)) {
                    f.enabled = enabled;
                    st.live(n_("Open Flare"));
                }
            }
            if theme::tool(ui, icons::DICE, tr!("Another flare like this one: its elements are drawn again. Click as many times as you like")).clicked() {
                self.seed = self.seed.wrapping_add(1);
                let values = flare::variation(&fx.params, self.seed.wrapping_add(st.doc.revision() as u32));
                self.change(st, place, n_("Vary the flare"), |v| *v = values);
            }
            let save = theme::tool(ui, icons::DOWNLOAD, tr!("Save this flare: it joins the library, under “My flares”"));
            egui::Popup::menu(&save).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                if let Some(name) = self.shelf.name_menu(ui, &name) {
                    self.keep(st, place, &name);
                }
            });
            if theme::tool(ui, icons::COPY, tr!("Copy this flare, to paste it on another clip in the Effects panel")).clicked() {
                st.fx_clipboard = vec![fx.clone()];
                st.status = tr!("“{name}” copied: Paste adds it to another chain", name = name);
            }
            if theme::tool(ui, icons::TRASH, tr!("Remove this flare")).clicked() {
                st.doc.edit(n_("Remove the flare"), |p| {
                    fx_library::chain_of_mut(p, target).into_iter().filter(|c| index < c.len()).for_each(|c| {
                        c.remove(index);
                    });
                });
                st.fx_mask = None;
            }
        });
        if there.len() > 1 {
            let names: Vec<String> = (1..=there.len()).map(|n| tr!("Flare {n}", n = n)).collect();
            let options: Vec<(usize, &str, &str)> = there.iter().zip(&names).enumerate().map(|(n, (_, name))| (n, name.as_str(), "")).collect();
            self.nth = self.nth.min(there.len() - 1);
            theme::choice(ui, &mut self.nth, &options);
        }
    }

    /// What the flare `values` is called: the one of the library it comes from.
    fn name_of(&self, values: &ParamValues) -> String {
        self.called(flare::look(values).unwrap_or_default()).unwrap_or_else(|| tr!("Open Flare").to_owned())
    }

    /// The name of the flare `key` of the library.
    fn called(&self, key: &str) -> Option<String> {
        LOOKS.iter().find(|l| l.id == key).map(|l| i18n::tr(l.name).to_owned()).or_else(|| self.shelf.presets().iter().find(|p| p.key() == key).map(|p| p.name.clone()))
    }

    /// The flare at `place` joins those of the user, as `name`.
    fn keep(&mut self, st: &mut State, place: (FxTarget, usize), name: &str) {
        let Some(fx) = self.effect(st, place).cloned() else { return };
        let key = format!("user:{}", name.trim());
        let mut kept = PluginRef::new(flare::ID, fx.params);
        // The elements of a flare without any are those of the first of the library.
        let list = flare::elements(&kept.params);
        flare::set_elements(&mut kept.params, &list);
        flare::set_look(&mut kept.params, &key);
        self.shelf.add_preset(name, &[kept]);
        self.change(st, place, n_("Open Flare"), |v| flare::set_look(v, &key));
        st.status = tr!("“{name}” saved among your flares", name = name);
    }

    // -----------------------------------------------------------------------------------------
    // Library

    /// The flares: those of the editor, then the user's.
    fn items(&self) -> Vec<Item> {
        let looks = LOOKS.iter().map(|l| Item { key: l.id.to_owned(), name: i18n::tr(l.name).to_owned(), family: Some(l.family), from: Source::Look(l) });
        let own = self.shelf.presets().iter().filter_map(|p| Some(Item { key: p.key(), name: p.name.clone(), family: None, from: Source::Own(p.chain.first()?.params.clone()) }));
        looks.chain(own).collect()
    }

    fn library(&mut self, ui: &mut egui::Ui, st: &mut State, place: Option<(FxTarget, usize)>) {
        ui.horizontal(|ui| {
            let width = theme::beside(ui, 2);
            theme::search(ui, &mut self.search, tr!("Search flares"), width);
            let more = theme::tool(ui, icons::OPTIONS, tr!("Give your flares to someone, or take theirs"));
            egui::Popup::menu(&more).show(|ui| self.sharing(ui, st));
            theme::help(ui, tr!("Hover a flare to see it in the preview, click it to put it there. It can also be dragged onto a clip, a track header or an empty spot of a track, where it becomes a clip of its own. Right-click: more."));
        });
        let on = aim_name(st, &aim(st));
        let hint = if place.is_some() { tr!("Click: takes the place of the flare of “{name}”", name = on) } else { tr!("Click: goes on “{name}”", name = on) };
        theme::line(ui, theme::note(&hint)).on_hover_text(hint);
        ui.add_space(3.0);
        theme::scroll(ui, "flares", |ui| self.grid(ui, st, place));
    }

    /// What can be done with all of the user's flares.
    fn sharing(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if ui.button(icons::with(icons::FOLDER, tr!("Import flares…"))).on_hover_text(tr!("From a file someone gave you. It can also be dropped on the window")).clicked() {
            ui.close();
            let dialog = rfd::FileDialog::new().set_title(tr!("Import flares")).add_filter(tr!("Rustyveg flares"), &[EXTENSION]);
            if let Some(path) = outside::pick_file(dialog) {
                self.bring(st, &path);
            }
        }
        let (flares, elements) = (self.shelf.presets(), self.own.presets());
        let button = ui.add_enabled(!flares.is_empty() || !elements.is_empty(), egui::Button::new(icons::with(icons::EXPORT, tr!("Export my flares…"))));
        let tip = tr!("All your flares and all the elements you kept, in one file, with their pictures");
        if button.on_hover_text(tip).on_disabled_hover_text(tr!("Save a flare first: it joins “My flares”")).clicked() {
            ui.close();
            give(st, tr!("My flares"), flares, elements);
        }
    }

    /// The flares and the elements of the file `path` join those of the user.
    fn bring(&mut self, st: &mut State, path: &Path) {
        self.load();
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let (flares, elements) = match read(path) {
            Ok(all) => all,
            Err(e) => {
                st.status = tr!("“{name}” could not be read: {error}", name = name, error = e);
                return;
            }
        };
        // The same flare, whatever it is called.
        let same = |a: &[PluginRef], b: &[PluginRef]| {
            let bare = |c: &[PluginRef]| c.first().map(|f| {
                let mut v = f.params.clone();
                flare::set_look(&mut v, "");
                v
            });
            bare(a) == bare(b)
        };
        let (all, mut new) = (flares.len() + elements.len(), 0);
        for (shelf, list, whole) in [(&mut self.shelf, flares, true), (&mut self.own, elements, false)] {
            for preset in list {
                let Some(name) = shelf.free_name(&preset, same) else { continue };
                let mut chain = preset.chain;
                if whole {
                    chain.iter_mut().for_each(|f| flare::set_look(&mut f.params, &format!("user:{name}")));
                }
                shelf.add_preset(&name, &chain);
                new += 1;
            }
        }
        st.status = match new {
            0 if all > 0 => tr!("You already have everything “{name}” holds", name = name),
            _ => trn!("{n} flare or element added from “{name}”", "{n} flares and elements added from “{name}”", new, name = name),
        };
    }

    fn grid(&mut self, ui: &mut egui::Ui, st: &mut State, place: Option<(FxTarget, usize)>) {
        let items = self.items();
        let query = crate::library::folded(self.search.trim());
        let current = place.and_then(|p| self.effect(st, p)).and_then(|f| flare::look(&f.params)).map(str::to_owned);
        let (columns, width) = theme::columns(ui, 112.0, 220.0);
        let mut hovered = None;
        let mut asked = None;
        let mut rows = |f: &mut Flares, ui: &mut egui::Ui, list: &[usize]| {
            for row in list.chunks(columns) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                    for &i in row {
                        let e = &items[i];
                        let (hot, action) = f.tile(ui, e, current.as_deref() == Some(&e.key), place.is_some(), width);
                        hovered = hovered.or(hot.then_some(i));
                        asked = asked.take().or(action.map(|a| (i, a)));
                    }
                });
                ui.add_space(2.0);
            }
        };
        if !query.is_empty() {
            let found: Vec<usize> = (0..items.len())
                .filter(|&i| {
                    let e = &items[i];
                    let look = match e.from {
                        Source::Look(l) => Some(l.name),
                        Source::Own(_) => None,
                    };
                    let family = e.family.map(Family::name);
                    [Some(e.name.as_str()), look, family, family.map(i18n::tr)].into_iter().flatten().any(|w| crate::library::folded(w).contains(&query))
                })
                .collect();
            if found.is_empty() {
                theme::empty(ui, icons::SEARCH, &tr!("No flare matches “{query}”", query = self.search.trim()));
            } else {
                rows(self, ui, &found);
            }
        } else {
            let favorites: Vec<usize> = self.shelf.favorites().iter().filter_map(|k| items.iter().position(|e| e.key == *k)).collect();
            if !favorites.is_empty() && theme::fold(ui, ("flares", "favorites"), &icons::with(icons::STAR, tr!("Favorites")), Some(&favorites.len().to_string()), true) {
                rows(self, ui, &favorites);
            }
            let own: Vec<usize> = (0..items.len()).filter(|i| items[*i].family.is_none()).collect();
            if !own.is_empty() && theme::fold(ui, ("flares", "own"), tr!("My flares"), Some(&own.len().to_string()), true) {
                rows(self, ui, &own);
            }
            for family in Family::ALL {
                let list: Vec<usize> = (0..items.len()).filter(|i| items[*i].family == Some(family)).collect();
                if theme::fold(ui, ("flares", family), i18n::tr(family.name()), Some(&list.len().to_string()), true) {
                    rows(self, ui, &list);
                }
            }
        }
        self.follow_mouse(ui, items, hovered, st, asked);
    }

    /// The flare hovered a moment shows in the preview; then what was asked of one is done.
    fn follow_mouse(&mut self, ui: &egui::Ui, mut items: Vec<Item>, hovered: Option<usize>, st: &mut State, asked: Option<(usize, Asked)>) {
        let now = ui.input(|i| i.time);
        let again = || ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(AUDITION_DELAY));
        if let Some((i, asked)) = asked {
            let item = &items[i];
            match asked {
                Asked::Put { another } => {
                    self.tried = None;
                    self.apply(st, &item.name, &item.values(), another);
                    // It is in the preview for good: not to be tried until the mouse goes elsewhere.
                    self.hover = Some((item.key.clone(), f64::MAX));
                    return;
                }
                Asked::Favorite => self.shelf.toggle_favorite(&item.key),
                Asked::Share => {
                    let one: Vec<UserPreset> = self.shelf.presets().iter().filter(|p| p.key() == item.key).cloned().collect();
                    give(st, &item.name, &one, &[]);
                }
                Asked::Delete => {
                    self.shelf.remove_preset(&item.name);
                    self.tiles.forget(&item.key);
                    st.status = tr!("Flare “{name}” deleted", name = item.name);
                    return;
                }
            }
        }
        match hovered {
            Some(i) => {
                let since = self.hover.as_ref().filter(|h| h.0 == items[i].key).map(|h| h.1);
                match since {
                    Some(t) if now - t >= AUDITION_DELAY => self.tried = Some((items.swap_remove(i), crate::windows::frame(ui.ctx()))),
                    Some(t) if t == f64::MAX => {}
                    Some(_) => again(),
                    None => {
                        (self.hover, self.tried) = (Some((items[i].key.clone(), now)), None);
                        again();
                    }
                }
            }
            None => {
                self.hover = None;
                self.tried.take_if(|t| t.1 != u64::MAX);
            }
        }
    }

    /// Puts a flare where the panel works.
    fn apply(&mut self, st: &mut State, name: &str, values: &ParamValues, another: bool) {
        let aim = aim(st);
        let nth = (!another).then_some(self.nth);
        let replaces = !another && self.place(st).is_some();
        st.doc.edit(if replaces { n_("Choose a flare") } else { n_("Add effect") }, |p| put(p, &aim, nth, values));
        if let Some(target) = fx_library::panel_target(&aim) {
            if let FxTarget::Event(id) = target {
                st.selection = vec![id];
            }
            st.fx_target = Some(target);
            if another {
                self.nth = usize::MAX;
            }
        }
        let on = aim_name(st, &aim);
        st.status = if replaces { tr!("“{name}” in the place of the flare of “{clip}”", name = name, clip = on) } else { tr!("“{name}” added to “{clip}”: drag its light in the preview", name = name, clip = on) };
    }

    fn tile(&mut self, ui: &mut egui::Ui, e: &Item, chosen: bool, replaces: bool, width: f32) -> (bool, Option<Asked>) {
        let high = width * TILE.1 as f32 / TILE.0 as f32;
        let id = egui::Id::unique(("flare tile", &e.key));
        let dragged = ui.ctx().is_being_dragged(id);
        let busy = egui::DragAndDrop::has_any_payload(ui.ctx());
        let payload = || Payload::VideoFx(Pick { chain: vec![PluginRef::new(flare::ID, e.values())], name: e.name.clone() });
        let draw = |ui: &mut egui::Ui| {
            if dragged {
                theme::dragged(ui, icons::FLARE, &e.name);
                return false;
            }
            let (rect, _) = ui.allocate_exact_size(vec2(width, high + 20.0), Sense::hover());
            if !ui.is_rect_visible(rect) {
                return false;
            }
            let painter = ui.painter_at(rect.expand(1.0));
            let thumb = Rect::from_min_size(rect.min, vec2(width, high));
            let hot = ui.rect_contains_pointer(rect) && !busy;
            let number = match &e.from {
                Source::Look(_) => 0,
                Source::Own(v) => hash_of(v),
            };
            self.tiles.paint(&painter, thumb, &e.key, number, TILE, || flare::unmoved(&e.values()));
            theme::tile_outline(&painter, thumb, hot, chosen);
            if self.shelf.is_favorite(&e.key) {
                theme::badge(&painter, thumb.right_top() + vec2(-4.0, 4.0), Align2::RIGHT_TOP, icons::STAR, theme::MARK);
            }
            let color = if hot || chosen { theme::BRIGHT } else { theme::TEXT };
            painter.galley(pos2(thumb.left() + 1.0, thumb.bottom() + 2.0), theme::cut(&painter, &e.name, theme::font(12.0), color, width - 2.0), color);
            hot
        };
        // What is dragged is only made when it is.
        let inner = if dragged { ui.dnd_drag_source(id, payload(), draw) } else {
            let egui::InnerResponse { inner, response } = ui.scope(draw);
            let response = ui.interact(response.rect, id, Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::PointingHand);
            egui::InnerResponse::new(inner, response)
        };
        let (hot, resp) = (inner.inner, inner.response);
        let mut asked = resp.clicked().then_some(Asked::Put { another: false });
        let resp = resp.on_hover_text(e.name.as_str());
        resp.context_menu(|ui| {
            if replaces && ui.button(tr!("Add it as one more flare")).clicked() {
                asked = Some(Asked::Put { another: true });
                ui.close();
            }
            if ui.button(if self.shelf.is_favorite(&e.key) { tr!("Remove from favorites") } else { tr!("Add to favorites") }).clicked() {
                asked = Some(Asked::Favorite);
                ui.close();
            }
            if e.family.is_none() {
                if ui.button(tr!("Export this flare…")).on_hover_text(tr!("A file to give to someone, with its pictures")).clicked() {
                    asked = Some(Asked::Share);
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("Delete this flare")).clicked() {
                    asked = Some(Asked::Delete);
                    ui.close();
                }
            }
        });
        (hot, asked)
    }

    // -----------------------------------------------------------------------------------------
    // Stage

    /// The flare alone, its light, the center of its lens and the chosen element to drag. A flare of
    /// the library while it is hovered.
    fn stage(&mut self, ui: &mut egui::Ui, st: &mut State, place: Option<(FxTarget, usize)>, most: f32) {
        let (target, rate) = (place.map(|p| p.0), st.doc.project.settings.frame_rate);
        let settings = &st.doc.project.settings;
        let (wide, aspect) = (settings.width.max(1) as f32, target.and_then(|t| fx_library::chain_of(st, t)).map_or(settings.width as f32 / settings.height.max(1) as f32, |c| c.1).clamp(0.2, 5.0));
        let room = ui.available_width();
        let high = (room / aspect).min(most.max(90.0));
        let (area, _) = ui.allocate_exact_size(vec2(room, high.round()), Sense::hover());
        let rect = Rect::from_center_size(area.center(), vec2((high * aspect).min(room), high));
        let painter = ui.painter_at(area);
        painter.rect_filled(area, theme::ROUND, theme::STAGE);
        if !st.playing || self.moment.is_none_or(|m| m.0 != target) {
            self.moment = Some((target, st.cursor, target.map_or(Time::ZERO, |t| crate::color_ui::local_time(st, t))));
        }
        let (cursor, local) = self.moment.map_or((st.cursor, Time::ZERO), |m| (m.1, m.2));
        let length = match target {
            Some(FxTarget::Event(id)) => edit::video_event(&st.doc.project, id).map(|e| e.length),
            _ => None,
        };
        let now = place.and_then(|p| self.effect(st, p).map(|f| self.carried(st, p, f, (cursor, local))));
        let shown = match (&self.tried, now) {
            (Some((item, _)), Some(now)) => Some(flare::replaced(&now, &item.values())),
            (Some((item, _)), None) => Some(item.values()),
            (None, now) => now,
        };
        // Without a flare, the picture alone.
        let values = shown.clone().unwrap_or_else(|| {
            let mut none = ParamValues::new();
            flare::set_elements(&mut none, &[]);
            none
        });
        let k = ui.ctx().pixels_per_point().min(720.0 / rect.width().max(1.0));
        let size = (((rect.width() * k) as u32).max(32) & !1, ((rect.height() * k) as u32).max(18) & !1);
        // Where the picture comes from: what reaches the flare, or the end of the chain it would join.
        let end = || fx_library::panel_target(&aim(st)).and_then(|t| Some((t, fx_library::chain_of(st, t)?.0.len())));
        let source = if self.over { place.or_else(end) } else { None };
        let beneath = source.map(|at| (self.number_beneath(st, at, cursor, size), at));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (hash_of(&values), size, local.0, beneath.map(|b| b.0)).hash(&mut h);
        let ctx = FxContext { time: local, scale: size.0 as f32 / wide, frame_rate: rate, length };
        let picture = beneath.map(|(number, at)| {
            let (project, rt) = (&st.doc.project, &st.rt);
            (number, move || {
                let (project, rt) = (project.clone(), rt.clone());
                Box::new(move || picture_beneath(project, &rt, at, cursor, size)) as Box<dyn FnOnce() -> Frame + Send>
            })
        });
        let alone = picture.is_none();
        self.stage.paint_at(&painter, rect, "stage", (h.finish(), size), ctx, picture, || if alone { flare::unmoved(&values) } else { values.clone() });
        painter.rect_stroke(rect, theme::ROUND, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
        if shown.is_none() {
            theme::caption(ui, rect, tr!("Choose a flare"), theme::BRIGHT);
        }
        if let (Some(place), None, false) = (place, &self.tried, st.playing) {
            self.handles(ui, st, place, &values, (rect, local));
        }
        let light = place.and_then(|(target, index)| fx_library::thing_of(target, index, "center_x"));
        let wide = if light.is_some() { 54.0 } else { 26.0 };
        let corner = Rect::from_min_size(area.right_top() + vec2(-4.0 - wide, 4.0), vec2(wide, 24.0));
        ui.painter().rect_filled(corner, theme::ROUND, Color32::from_black_alpha(150));
        let mut corner = ui.new_child(UiBuilder::new().max_rect(corner.shrink(1.0)).layout(egui::Layout::left_to_right(egui::Align::Center)));
        corner.spacing_mut().item_spacing.x = 4.0;
        if let Some(light) = light {
            let on = place.and_then(|p| self.effect(st, p)).is_some_and(|f| f.attach.contains_key("center"));
            crate::crosses::follow_tool(&mut corner, &mut st.crosses, light, on, tr!("The light follows an object: click it in the preview, a cross follows it by itself"));
        }
        if theme::toggle(&mut corner, icons::IMAGE, self.over, tr!("On the picture, or alone on black")).clicked() {
            self.over = !self.over;
            self.shelf.set("stage", if self.over { "picture" } else { "alone" });
        }
    }

    /// The number of the picture that reaches the flare at `at` at time `t`: another one when it changes.
    fn number_beneath(&mut self, st: &State, at: (FxTarget, usize), t: Time, size: (u32, u32)) -> u64 {
        let p = &st.doc.project;
        let clip = match at.0 {
            FxTarget::Event(id) => edit::video_event(p, id),
            _ => None,
        };
        let seen: Seen = (st.doc.revision(), t.0, at, size, clip.is_some_and(|e| st.rt.awaits_picture(e.media)));
        if let Some((s, number)) = self.beneath
            && s == seen
        {
            return number;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (seen.1, seen.2, seen.3, seen.4).hash(&mut h);
        let mut say = |e: &VideoEvent| {
            let own = at.0 == FxTarget::Event(e.id);
            let mut e = e.clone();
            if own {
                e = bare(e, at.1);
            }
            serde_json::to_string(&e).unwrap_or_default().hash(&mut h);
        };
        match clip.filter(|e| !p.is_adjustment(e.media)) {
            Some(e) => say(e),
            None => p.video_tracks.iter().flat_map(|track| &track.events).filter(|e| t >= e.start && t < e.end()).for_each(say),
        }
        let number = h.finish();
        self.beneath = Some((seen, number));
        number
    }

    /// The settings of the flare as it is shown at `t`: its light where the object it goes with brings
    /// it.
    fn carried(&self, st: &State, (target, index): (FxTarget, usize), fx: &PluginRef, (t, local): (Time, Time)) -> ParamValues {
        let space = fx_library::thing_of(target, index, "center_x").and_then(|t| t.space(&st.doc.project, &st.rt));
        space.and_then(|s| Scene::new(&st.doc.project, &st.rt).params(&OpenFlare::INFO, fx, s, t, local)).map_or_else(|| fx.params.clone(), |c| c.0)
    }

    fn handles(&mut self, ui: &mut egui::Ui, st: &mut State, place: (FxTarget, usize), values: &ParamValues, (rect, local): (Rect, Time)) {
        let painter = ui.painter_at(rect);
        let attached = |id: &str| self.effect(st, place).is_some_and(|f| f.attach.contains_key(id));
        let (with_object, lens_with_object) = (attached("center"), attached("lens"));
        let p = Params::new(OpenFlare::INFO.params, values);
        let at = |x: &str, y: &str| rect.center() + vec2(p.float(x, local) / 100.0 * rect.width(), p.float(y, local) / 100.0 * rect.height());
        let (light, lens) = (at("center_x", "center_y"), at("lens_x", "lens_y"));
        let half = crate::inspector::half_frame(st.doc.project.settings.frame_rate);
        let axis = lens - light;
        if axis.length() > 8.0 {
            let reach = [light, light + axis * 2.4];
            painter.extend(egui::Shape::dashed_line(&reach, Stroke::new(1.0, Color32::from_white_alpha(46)), 4.0, 5.0));
        }
        // Out of the picture, a handle waits at its edge.
        let edge = rect.shrink(6.0);
        let grab = |ui: &mut egui::Ui, id: &str, at: Pos2, tip: &str| {
            let resp = ui.interact(Rect::from_center_size(edge.clamp(at), vec2(24.0, 24.0)), ui.scope_id().with(("flare stage", id)), Sense::click_and_drag()).on_hover_text(tip);
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
            }
            resp
        };
        // The center of the lens.
        let resp = grab(ui, "lens", lens, tr!("The center of the lens: the ghosts line up through it. Double-click: back to the middle"));
        draw_lens(&painter, edge.clamp(lens), resp.hovered() || resp.dragged());
        let placed = |pos: Pos2| ((pos.x - rect.center().x) / rect.width() * 100.0, (pos.y - rect.center().y) / rect.height() * 100.0);
        let set = |v: &mut ParamValues, id: &'static str, value: f32| {
            let spec = OpenFlare::INFO.params.iter().find(|s| s.id == id);
            let Some(rveg_core::ParamKind::Float { min, max, .. }) = spec.map(|s| &s.kind) else { return };
            crate::library::set_at(v, id, local, half, value.clamp(*min, *max));
        };
        let moved = if resp.double_clicked() { Some((0.0, 0.0)) } else { resp.interact_pointer_pos().filter(|_| resp.dragged()).map(placed) };
        if let Some((x, y)) = moved.filter(|_| !lens_with_object) {
            self.change(st, place, n_("Lens center"), |v| {
                set(v, "lens_x", x);
                set(v, "lens_y", y);
            });
        }
        // Where it looks for a light.
        let reads = p.float("lights", local) >= 1.5 || p.choice("react") > 0 || p.toggle("stick") || p.float("sampled", local) > 0.0;
        if reads && self.chosen.is_none() {
            let r = p.float("zone", local) / 100.0 * rect.height();
            let resp = grab(ui, "zone", light + vec2(r, 0.0), tr!("The zone where the flare looks for its light: drag to make it larger or smaller"));
            let hot = resp.hovered() || resp.dragged();
            for (width, color) in [(3.0, Color32::from_black_alpha(90)), (1.2, if hot { theme::MARK } else { Color32::from_white_alpha(120) })] {
                painter.circle_stroke(light, r, Stroke::new(width, color));
            }
            let knob = Rect::from_center_size(edge.clamp(light + vec2(r, 0.0)), vec2(8.0, 8.0));
            painter.rect(knob, 1.0, if hot { theme::MARK } else { Color32::WHITE }, Stroke::new(1.0, Color32::from_black_alpha(160)), StrokeKind::Outside);
            if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
                self.change(st, place, n_("Zone of the flare"), |v| set(v, "zone", (pos - light).length() / rect.height() * 100.0));
            }
        }
        // The chosen element, along the axis.
        if let Some(i) = self.chosen
            && let Some(e) = flare::elements(values).get(i)
            && axis.length() > 8.0
        {
            let ep = e.params();
            let d = ep.float("distance", local) / 100.0;
            let shift = vec2(ep.float("offset_x", local), ep.float("offset_y", local)) / 100.0 * rect.height();
            let pos = light + axis * d + shift;
            let resp = grab(ui, "element", pos, tr!("The chosen element: drag it along the axis"));
            let c = edge.clamp(pos);
            let diamond = [vec2(0.0, -6.0), vec2(6.0, 0.0), vec2(0.0, 6.0), vec2(-6.0, 0.0)].map(|v| c + v).to_vec();
            painter.add(egui::Shape::closed_line(diamond.clone(), Stroke::new(3.4, Color32::from_black_alpha(140))));
            painter.add(egui::Shape::closed_line(diamond, Stroke::new(1.5, if resp.hovered() || resp.dragged() { theme::MARK } else { theme::ACCENT })));
            if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
                let d = (pos - shift - light).dot(axis) / axis.length_sq() * 100.0;
                self.change(st, place, n_("Move an element of the flare"), |v| {
                    let mut list = flare::elements(v);
                    if let Some(e) = list.get_mut(i) {
                        let own = e.values.entry("distance".to_owned()).or_insert_with(|| e.kind.specs().iter().find(|s| s.id == "distance").map_or(0.0.into(), |s| s.default_value()));
                        if let ParamValue::Float(env) = own {
                            crate::inspector::set_at(env, local, half, d.clamp(-200.0, 400.0));
                        }
                    }
                    flare::set_elements(v, &list);
                });
            }
        }
        // The light, over the others.
        let tip = if with_object { tr!("The light goes with an object: drag it in the preview") } else { tr!("The light: drag it. Double-click: back to its place") };
        let resp = grab(ui, "light", light, tip);
        // The flare is seen without its handle while the mouse is elsewhere.
        if resp.dragged() || ui.rect_contains_pointer(rect) {
            crate::library::draw_target(ui, rect, edge.clamp(light), resp.hovered() || resp.dragged());
        } else {
            painter.circle_stroke(edge.clamp(light), 5.0, Stroke::new(2.6, Color32::from_black_alpha(110)));
            painter.circle_stroke(edge.clamp(light), 5.0, Stroke::new(1.2, Color32::from_white_alpha(200)));
        }
        let moved = if resp.double_clicked() { Some((-25.0, -20.0)) } else { resp.interact_pointer_pos().filter(|_| resp.dragged()).map(placed) };
        if let Some((x, y)) = moved.filter(|_| !with_object) {
            self.change(st, place, n_("Move the light of the flare"), |v| {
                set(v, "center_x", x);
                set(v, "center_y", y);
            });
        }
    }

    // -----------------------------------------------------------------------------------------
    // Stack

    fn stack(&mut self, ui: &mut egui::Ui, st: &mut State, place: (FxTarget, usize)) {
        let Some(fx) = self.effect(st, place) else { return };
        let (values, local) = (fx.params.clone(), crate::color_ui::local_time(st, place.0));
        let list = flare::elements(&values);
        let names = flare::names(&list);
        let mut asks: Vec<Ask> = Vec::new();
        // The whole flare comes first.
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
        self.strip(ui, rect, resp.hovered(), self.chosen.is_none());
        ui.painter().text(pos2(rect.left() + 8.0, rect.center().y), Align2::LEFT_CENTER, icons::with(icons::FLARE, tr!("The whole flare")), theme::bold(theme::BODY), if self.chosen.is_none() { theme::BRIGHT } else { theme::TEXT });
        ui.painter().text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, trn!("{n} element", "{n} elements", list.len()), theme::font(theme::SMALL), if self.chosen.is_none() { theme::BRIGHT } else { theme::DIM });
        if resp.on_hover_text(tr!("The light, the color, the lens, how it flickers, how it reacts to the picture")).clicked() {
            asks.push(Ask::Choose(None));
        }
        let solo = list.iter().any(|e| e.solo && e.on);
        let mut rows: Vec<Rect> = Vec::with_capacity(list.len());
        let mut held = None;
        for (i, e) in list.iter().enumerate() {
            let resp = ui.push_id(("element", i), |ui| self.row(ui, (i, list.len()), e, &names[i], (&values, solo, local), &mut asks)).inner;
            if resp.dragged() || resp.drag_stopped() {
                held = Some((i, resp.drag_stopped()));
            }
            rows.push(resp.rect);
        }
        // One is dragged to another place of the stack.
        if let Some((from, dropped)) = held
            && let Some(pos) = ui.ctx().pointer_latest_pos()
        {
            let slot = rows.iter().filter(|r| r.center().y < pos.y).count();
            let to = if slot > from { slot - 1 } else { slot };
            if dropped {
                if to != from {
                    asks.push(Ask::Move(from, to));
                }
            } else {
                let gap = ui.spacing().item_spacing.y / 2.0;
                let y = rows.get(slot).map_or_else(|| rows[rows.len() - 1].bottom() + gap, |r| r.top() - gap);
                ui.painter().hline(rows[from].x_range(), y, Stroke::new(2.0, theme::MARK));
                let over = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with("dragged element")));
                theme::dragged_at(&over, pos + vec2(12.0, 6.0), &icons::with(icons::FLARE, &names[from]));
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if !ui.clip_rect().y_range().contains(pos.y) {
                    ui.scroll_to_rect(Rect::from_center_size(pos, vec2(1.0, 60.0)), None);
                }
            }
        }
        ui.add_space(3.0);
        theme::flow(ui, |ui| {
            let button = ui.add_enabled(list.len() < flare::MOST, egui::Button::new(icons::with(icons::PLUS, tr!("Add element"))));
            egui::Popup::menu(&button).show(|ui| self.kinds(ui, &mut asks));
            if let Some(e) = &self.copied
                && ui.button(tr!("Paste")).on_hover_text(tr!("Adds the element copied: {name}", name = i18n::tr(e.kind.name()))).clicked()
            {
                asks.push(Ask::Paste);
            }
        });
        for ask in asks {
            self.answer(st, place, ask, local);
        }
    }

    fn strip(&self, ui: &egui::Ui, rect: Rect, hot: bool, chosen: bool) {
        ui.painter().rect_filled(rect, theme::ROUND, if chosen { theme::CHOSEN } else if hot { theme::RAISED } else { theme::BAR });
    }

    /// An element of the stack: its picture, on or off, alone or not, its name, its brightness.
    fn row(&mut self, ui: &mut egui::Ui, (i, n): (usize, usize), e: &Element, name: &str, (all, solo, local): (&ParamValues, bool, Time), asks: &mut Vec<Ask>) -> egui::Response {
        let chosen = self.chosen == Some(i);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click_and_drag());
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        self.strip(ui, rect, resp.hovered(), chosen);
        let painter = ui.painter_at(rect);
        let thumb = Rect::from_min_size(rect.min + vec2(3.0, 3.0), vec2(28.0 * SMALL.0 as f32 / SMALL.1 as f32, 28.0));
        let one = flare::alone(all, i);
        self.tiles.paint(&painter, thumb, &format!("element {i}"), hash_of(&one), SMALL, || one.clone());
        let lit = e.on && (!solo || e.solo);
        if !lit {
            painter.rect_filled(thumb, 0.0, Color32::from_black_alpha(170));
        }
        // On the right: its brightness, then its menu.
        let mut x = rect.right() - 5.0;
        let mut take = |w: f32| {
            let r = Rect::from_center_size(pos2(x - w / 2.0, rect.center().y), vec2(w, 20.0));
            x -= w + 5.0;
            r
        };
        let more = take(20.0);
        let light = take(56.0);
        let (s, m) = (take(20.0), take(20.0));
        let left = thumb.right() + 8.0;
        let child = |ui: &mut egui::Ui, r: Rect| ui.new_child(UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        // The name, or what is typed for it.
        let title = Rect::from_min_max(pos2(left, rect.top() + 6.0), pos2(m.left() - 6.0, rect.bottom() - 6.0));
        if let Some((_, text)) = self.renamed.as_mut().filter(|r| r.0 == i) {
            let field = child(ui, title).add(egui::TextEdit::singleline(text).hint_text(i18n::tr(e.kind.name())).desired_width(title.width()));
            if field.lost_focus() {
                let kept = if ui.input(|i| i.key_pressed(egui::Key::Escape)) { e.name.clone() } else { text.trim().to_owned() };
                asks.push(Ask::Name(i, kept));
            } else {
                field.request_focus();
            }
        } else {
            let color = if chosen { theme::BRIGHT } else if lit { theme::TEXT } else { theme::FAINT };
            let galley = theme::cut(&painter, name, theme::font(theme::BODY), color, title.width());
            painter.galley(pos2(title.left(), title.center().y - galley.size().y / 2.0), galley, color);
        }
        for (r, text, lit, tip, ask) in [(m, "M", (!e.on).then_some(theme::MUTE), tr!("Hide or show this element"), Ask::On(i)), (s, "S", e.solo.then_some(theme::SOLO), tr!("Only the elements in solo show"), Ask::Solo(i))] {
            let resp = ui.interact(r, ui.scope_id().with(text), Sense::click()).on_hover_text(tip);
            theme::small_key(&painter, r, text, lit, resp.hovered());
            if resp.clicked() {
                asks.push(ask);
            }
        }
        let mut bright = e.params().float("brightness", local);
        let field = child(ui, light).add_sized(light.size(), egui::DragValue::new(&mut bright).range(0.0..=1000.0).speed(1.0).fixed_decimals(0).suffix(" %"));
        if field.on_hover_text(tr!("Brightness")).changed() {
            asks.push(Ask::Brightness(i, bright));
        }
        let button = child(ui, more).add(egui::Button::new(icons::OPTIONS).frame(false)).on_hover_text(tr!("What can be done with it"));
        let mut kept = None;
        let mut menu = |ui: &mut egui::Ui| {
            let mut entry = |ui: &mut egui::Ui, on: bool, text: &str, ask: Ask| {
                if ui.add_enabled(on, egui::Button::new(text)).clicked() {
                    asks.push(ask);
                    ui.close();
                }
            };
            if ui.button(tr!("Rename")).clicked() {
                self.renamed = Some((i, e.name.clone()));
                ui.close();
            }
            entry(ui, n < flare::MOST, tr!("Duplicate"), Ask::Double(i));
            entry(ui, true, tr!("Copy"), Ask::Copy(i));
            ui.menu_button(tr!("Keep this element…"), |ui| kept = self.own.name_menu(ui, name).or(kept.take())).response.on_hover_text(tr!("It joins “My elements”, in “Add element”, for your other flares"));
            entry(ui, i > 0, tr!("Move up"), Ask::Move(i, i.saturating_sub(1)));
            entry(ui, i + 1 < n, tr!("Move down"), Ask::Move(i, i + 1));
            ui.separator();
            entry(ui, true, tr!("Delete this element"), Ask::Remove(i));
        };
        egui::Popup::menu(&button).show(&mut menu);
        let resp = resp.on_hover_text(i18n::tr(e.kind.hint()));
        resp.context_menu(&mut menu);
        asks.extend(kept.map(|name| Ask::Keep(i, name)));
        if resp.double_clicked() {
            self.renamed = Some((i, e.name.clone()));
        } else if resp.clicked() {
            asks.push(Ask::Choose(Some(i)));
        }
        resp
    }

    /// The elements that the user kept, then every kind, each with its picture.
    fn kinds(&mut self, ui: &mut egui::Ui, asks: &mut Vec<Ask>) {
        let high = ui.ctx().content_rect().height() * 0.7;
        egui::ScrollArea::vertical().max_height(high).show(ui, |ui| {
            let own: Vec<(String, Element)> = self.own.presets().iter().filter_map(|p| Some((p.name.clone(), flare::elements(&p.chain.first()?.params).into_iter().next()?))).collect();
            if !own.is_empty() {
                ui.label(theme::note(tr!("My elements")));
            }
            for row in own.chunks(4) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                    for (name, e) in row {
                        let values = with_one(e.clone());
                        let (rect, resp) = self.picture(ui, &format!("own {name}"), hash_of(&values), name, false, || values.clone());
                        if ui.rect_contains_pointer(rect) {
                            let at = Rect::from_min_size(rect.right_top() + vec2(-22.0, 2.0), vec2(20.0, 20.0));
                            let forget = ui.interact(at, ui.scope_id().with(("forget", name)), Sense::click()).on_hover_text(tr!("Remove from my elements"));
                            ui.painter().rect_filled(at, theme::ROUND, Color32::from_black_alpha(170));
                            ui.painter().text(at.center(), Align2::CENTER_CENTER, icons::TRASH, theme::font(13.0), if forget.hovered() { theme::BRIGHT } else { theme::TEXT });
                            if forget.clicked() {
                                asks.push(Ask::Forget(name.clone()));
                            }
                        }
                        if resp.on_hover_text(format!("{name}\n{}", i18n::tr(e.kind.name()))).clicked() {
                            asks.push(Ask::Own(e.clone()));
                            ui.close();
                        }
                    }
                });
            }
            if !own.is_empty() {
                ui.add_space(4.0);
            }
            for (title, lens) in [(tr!("Of the light"), false), (tr!("Of the lens"), true)] {
                ui.label(theme::note(title));
                let kinds: Vec<Kind> = Kind::ALL.into_iter().filter(|k| k.is_lens() == lens).collect();
                for row in kinds.chunks(4) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                        for &kind in row {
                            let (rect, resp) = self.picture(ui, kind.id(), 0, i18n::tr(kind.name()), false, || with_one(Element::new(kind)));
                            if kind == Kind::Picture {
                                ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::IMAGE, theme::font(24.0), if resp.hovered() { theme::BRIGHT } else { theme::DIM });
                            }
                            if resp.on_hover_text(i18n::tr(kind.hint())).clicked() {
                                asks.push(Ask::Add(kind));
                                ui.close();
                            }
                        }
                    });
                }
                ui.add_space(4.0);
            }
        });
    }

    /// A small tile: the picture of `values`, and what it is called.
    fn picture(&mut self, ui: &mut egui::Ui, key: &str, number: u64, name: &str, chosen: bool, values: impl FnOnce() -> ParamValues) -> (Rect, egui::Response) {
        const WIDTH: f32 = 104.0;
        let high = WIDTH * TILE.1 as f32 / TILE.0 as f32;
        let (rect, resp) = ui.allocate_exact_size(vec2(WIDTH, high + 20.0), Sense::click());
        let thumb = Rect::from_min_size(rect.min, vec2(WIDTH, high));
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            self.tiles.paint(painter, thumb, key, number, TILE, values);
            theme::tile_outline(painter, thumb, resp.hovered(), chosen);
            let color = if resp.hovered() || chosen { theme::BRIGHT } else { theme::TEXT };
            painter.galley(pos2(thumb.left() + 1.0, thumb.bottom() + 2.0), theme::cut(painter, name, theme::font(12.0), color, WIDTH - 2.0), color);
        }
        (thumb, resp)
    }

    fn answer(&mut self, st: &mut State, place: (FxTarget, usize), ask: Ask, local: Time) {
        let Some(mut list) = self.effect(st, place).map(|f| flare::elements(&f.params)) else { return };
        let label = match ask {
            Ask::Choose(i) => {
                (self.chosen, self.renamed) = (i, None);
                return;
            }
            Ask::Copy(i) => {
                self.copied = list.get(i).cloned();
                st.status = tr!("Element copied: Paste adds it to another flare").to_owned();
                return;
            }
            Ask::Keep(i, name) => {
                let Some(e) = list.into_iter().nth(i) else { return };
                let mut values = ParamValues::new();
                flare::set_elements(&mut values, &[Element { name: name.trim().to_owned(), on: true, solo: false, ..e }]);
                self.own.add_preset(&name, &[PluginRef::new(flare::ID, values)]);
                st.status = tr!("“{name}” kept: it is in “Add element”, under “My elements”", name = name.trim());
                return;
            }
            Ask::Forget(name) => {
                self.own.remove_preset(&name);
                self.tiles.forget(&format!("own {name}"));
                return;
            }
            Ask::On(i) => {
                list[i].on = !list[i].on;
                n_("Show or hide an element of the flare")
            }
            Ask::Solo(i) => {
                list[i].solo = !list[i].solo;
                n_("Show an element of the flare alone")
            }
            Ask::Brightness(i, v) => {
                let e = &mut list[i];
                let mut env = match e.values.get("brightness") {
                    Some(ParamValue::Float(env)) => env.clone(),
                    _ => rveg_core::Envelope::constant(v),
                };
                crate::inspector::set_at(&mut env, local, crate::inspector::half_frame(st.doc.project.settings.frame_rate), v);
                e.values.insert("brightness".to_owned(), ParamValue::Float(env));
                n_("Brightness of an element of the flare")
            }
            Ask::Name(i, name) => {
                self.renamed = None;
                if list[i].name == name {
                    return;
                }
                list[i].name = name;
                n_("Rename an element of the flare")
            }
            Ask::Double(i) => {
                list.insert(i + 1, list[i].clone());
                self.chosen = Some(i + 1);
                n_("Duplicate an element of the flare")
            }
            Ask::Move(from, to) => {
                let e = list.remove(from);
                list.insert(to, e);
                self.chosen = self.chosen.map(|c| {
                    if c == from {
                        to
                    } else {
                        // Those in between make room.
                        c - usize::from(from < c && c <= to) + usize::from(to <= c && c < from)
                    }
                });
                n_("Move an element of the flare")
            }
            Ask::Remove(i) => {
                list.remove(i);
                self.chosen = self.chosen.filter(|c| *c != i).map(|c| if c > i { c - 1 } else { c });
                n_("Delete an element of the flare")
            }
            Ask::Paste | Ask::Add(_) | Ask::Own(_) => {
                let e = match (ask, &self.copied) {
                    // Which one, to begin with: without it, nothing shows.
                    (Ask::Add(Kind::Picture), _) => match crate::picture_ui::choose() {
                        Some(Ok(name)) => Element { values: rveg_core::params::values([("file", name.as_str().into())]), ..Element::new(Kind::Picture) },
                        Some(Err(e)) => {
                            st.status = tr!("This picture could not be read: {error}", error = e);
                            return;
                        }
                        None => return,
                    },
                    (Ask::Add(kind), _) => Element::new(kind),
                    (Ask::Own(e), _) => e,
                    (_, Some(e)) => e.clone(),
                    _ => return,
                };
                list.push(e);
                list.truncate(flare::MOST);
                self.chosen = Some(list.len() - 1);
                n_("Add an element to the flare")
            }
        };
        self.change(st, place, label, |v| flare::set_elements(v, &list));
    }

    // -----------------------------------------------------------------------------------------
    // Settings

    /// Where the flare is: put by hand, on a light of the picture, or on each of them.
    fn hold(&self, ui: &mut egui::Ui, st: &mut State, place: (FxTarget, usize)) {
        let local = crate::color_ui::local_time(st, place.0);
        let Some(now) = self.effect(st, place).map(|f| Hold::of(&f.params, local)) else { return };
        let mut chosen = now;
        let options = [
            (Hold::Hand, tr!("Where I put it"), tr!("Its light stays where you put it, or follows its keyframes, or its object")),
            (Hold::Light, tr!("On its light"), tr!("Put it near a lamp, a headlight, the sun: it settles on it and follows it, as long as it stays in the zone (the circle, on the picture)")),
            (Hold::Each, tr!("On every light"), tr!("It looks for the lights of the picture by itself, and each one gets its flare. Threshold and “Stands out” say what counts as a light")),
        ];
        if theme::choice(ui, &mut chosen, &options) && chosen != now {
            self.change(st, place, n_("Where the flare is"), |v| chosen.set(v, local));
        }
        ui.add_space(4.0);
    }

    /// The settings of the chosen element, or of the whole flare.
    fn settings(&mut self, ui: &mut egui::Ui, st: &mut State, place: (FxTarget, usize)) {
        let Some(i) = self.chosen else {
            theme::section(ui, tr!("The whole flare"));
            self.hold(ui, st, place);
            if ui.push_id("whole", |ui| crate::inspector::effect_ui(ui, st, place.0, place.1)).inner {
                st.live(n_("Open Flare"));
            }
            return;
        };
        let (local, rate) = (crate::color_ui::local_time(st, place.0), st.doc.project.settings.frame_rate);
        let Some(mut list) = self.effect(st, place).map(|f| flare::elements(&f.params)) else { return };
        let names = flare::names(&list);
        let Some(e) = list.get_mut(i) else { return };
        theme::section(ui, &names[i]);
        ui.label(theme::note(i18n::tr(e.kind.hint())));
        ui.add_space(2.0);
        if ui.push_id(("settings of", i, e.kind), |ui| crate::inspector::element_ui(ui, e, local, rate)).inner {
            self.change(st, place, n_("Element of the flare"), |v| flare::set_elements(v, &list));
        }
    }
}

/// A flare with the element `e` alone, for its picture: the light in the middle, unless it shows
/// something of the lens.
fn with_one(e: Element) -> ParamValues {
    let mut v = rveg_core::params::defaults(OpenFlare::INFO.params);
    if !e.kind.is_lens() {
        for id in ["center_x", "center_y"] {
            v.insert(id.to_owned(), 0.0.into());
        }
    }
    flare::set_elements(&mut v, &[Element { name: String::new(), ..e }]);
    v
}

/// The flare that something else carries (the lens flare transition, whose own settings are
/// `own`): which one, to change among those of the library and the user's. `true`: another one.
pub fn carried_ui(ui: &mut egui::Ui, flares: &mut Flares, values: &mut ParamValues, own: &[rveg_core::ParamSpec]) -> bool {
    flares.load();
    flares.tiles.receive(ui.ctx());
    let key = flare::carried_look(values).to_owned();
    let name = flares.called(&key).unwrap_or_else(|| key.strip_prefix("user:").unwrap_or(tr!("Open Flare")).to_owned());
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width().min(320.0), 50.0), Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, theme::ROUND, if resp.hovered() { theme::HOVER } else { theme::RAISED });
    let thumb = Rect::from_min_size(rect.min + vec2(4.0, 4.0), vec2(42.0 * TILE.0 as f32 / TILE.1 as f32, 42.0));
    let shown = flare::carried(values);
    flares.tiles.paint(&painter, thumb, "carried", hash_of(&shown), TILE, || shown.clone());
    theme::tile_outline(&painter, thumb, resp.hovered(), false);
    let left = thumb.right() + 10.0;
    painter.text(pos2(left, rect.top() + 9.0), Align2::LEFT_TOP, tr!("Flare"), theme::font(theme::SMALL), theme::DIM);
    let text = theme::cut(&painter, &name, theme::font(theme::BODY), theme::BRIGHT, rect.right() - left - 26.0);
    painter.galley(pos2(left, rect.top() + 23.0), text, theme::BRIGHT);
    painter.text(pos2(rect.right() - 13.0, rect.center().y), Align2::CENTER_CENTER, icons::CHEVRON_DOWN, theme::font(12.0), theme::TEXT);
    let mut chosen = None;
    let popup = egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    popup.show(|ui| {
        // Four tiles, and the scroll bar.
        let width = 4.0 * 104.0 + 3.0 * theme::TILE_GAP + 14.0;
        ui.set_width(width);
        theme::search(ui, &mut flares.sought, tr!("Search flares"), width);
        ui.add_space(3.0);
        let query = crate::library::folded(flares.sought.trim());
        let high = ui.ctx().content_rect().height() * 0.6;
        egui::ScrollArea::vertical().max_height(high).auto_shrink([false, true]).show(ui, |ui| {
            let items = flares.items();
            let groups = [None].into_iter().chain(Family::ALL.map(Some));
            for family in groups {
                let title = family.map_or(tr!("My flares"), |f| i18n::tr(f.name()));
                let of = |i: &&Item| i.family == family && (query.is_empty() || [i.name.as_str(), title].into_iter().any(|w| crate::library::folded(w).contains(&query)));
                let list: Vec<&Item> = items.iter().filter(of).collect();
                if list.is_empty() {
                    continue;
                }
                ui.label(theme::note(title));
                for row in list.chunks(4) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                        for item in row {
                            let number = match &item.from {
                                Source::Look(_) => 0,
                                Source::Own(v) => hash_of(v),
                            };
                            let (_, resp) = flares.picture(ui, &item.key, number, &item.name, item.key == key, || flare::unmoved(&item.values()));
                            if resp.on_hover_text(item.name.as_str()).clicked() {
                                chosen = Some(item.values());
                                ui.close();
                            }
                        }
                    });
                }
                ui.add_space(4.0);
            }
        });
    });
    resp.on_hover_text(tr!("Which flare crosses the picture: one of the library, or one of yours (Open Flare panel, “Save this flare”)"));
    ui.add_space(4.0);
    let Some(new) = chosen else { return false };
    flare::carry(values, &new, own);
    true
}

// ---------------------------------------------------------------------------------------------
// Files

/// Whether `path` is a file of flares.
pub fn is_flares(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

/// The flares of the file `path`, dropped on the window, join those of the user.
pub fn bring(st: &mut State, path: &Path) {
    let mut f = std::mem::take(&mut st.flares);
    f.bring(st, path);
    st.flares = f;
    st.show_tab(Tab::Flare);
}

/// Asks where, and writes these flares and these elements in a file.
fn give(st: &mut State, name: &str, flares: &[UserPreset], elements: &[UserPreset]) {
    let name: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let dialog = rfd::FileDialog::new().set_title(tr!("Export flares")).add_filter(tr!("Rustyveg flares"), &[EXTENSION]).set_file_name(format!("{name}.{EXTENSION}"));
    let Some(path) = outside::save_file(dialog, EXTENSION) else { return };
    let file = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    st.status = match std::fs::write(&path, shared(flares, elements)) {
        Ok(()) => tr!("“{name}” written: whoever drops it on their window has these flares", name = file),
        Err(e) => tr!("“{name}” could not be written: {error}", name = file, error = e),
    };
}

/// The text of a file of flares.
fn shared(flares: &[UserPreset], elements: &[UserPreset]) -> String {
    let mut all = serde_json::Map::new();
    all.insert("format".into(), "rustyveg-flares".into());
    all.insert("version".into(), 1.into());
    all.insert("flares".into(), shelf::list_of(flares));
    all.insert("elements".into(), shelf::list_of(elements));
    shelf::with_pictures(all)
}

/// The flares and the elements of a file. It comes from someone else: only flares are taken from it.
fn read(path: &Path) -> Result<(Vec<UserPreset>, Vec<UserPreset>), String> {
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > MOST_BYTES {
        return Err(tr!("the file is too large").to_owned());
    }
    held_by(&std::fs::read_to_string(path).map_err(|e| e.to_string())?).ok_or_else(|| tr!("it is not a file of flares").to_owned())
}

fn held_by(text: &str) -> Option<(Vec<UserPreset>, Vec<UserPreset>)> {
    let Ok(serde_json::Value::Object(mut all)) = serde_json::from_str(text) else { return None };
    if all.get("format")?.as_str()? != "rustyveg-flares" {
        return None;
    }
    shelf::bring_pictures(&mut all);
    let mut list = |key: &str, one: bool| -> Vec<UserPreset> {
        let Some(serde_json::Value::Array(list)) = all.remove(key) else { return Vec::new() };
        let mut out = shelf::presets_in(&list);
        out.retain_mut(|p| {
            p.chain.retain(|f| f.plugin == flare::ID);
            p.chain.truncate(1);
            p.name = p.name.trim().chars().filter(|c| !c.is_control()).take(80).collect();
            for f in &mut p.chain {
                f.enabled = true;
                f.mask.clear();
                f.attach.clear();
                let mut list = flare::elements(&f.params);
                list.truncate(if one { 1 } else { flare::MOST });
                flare::set_elements(&mut f.params, &list);
            }
            !p.chain.is_empty() && !p.name.is_empty()
        });
        out
    };
    Some((list("flares", false), list("elements", true)))
}

/// The center of the lens: a small cross.
pub fn draw_lens(painter: &egui::Painter, at: Pos2, hot: bool) {
    let arm = if hot { 7.0 } else { 5.0 };
    for (width, color) in [(3.0, Color32::from_black_alpha(140)), (1.3, if hot { theme::MARK } else { Color32::from_white_alpha(190) })] {
        painter.line_segment([at - vec2(arm, 0.0), at + vec2(arm, 0.0)], Stroke::new(width, color));
        painter.line_segment([at - vec2(0.0, arm), at + vec2(0.0, arm)], Stroke::new(width, color));
    }
}

/// The name of the flare, then what it is on.
fn heading(ui: &mut egui::Ui, name: &str, on: &str, width: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    painter.text(pos2(rect.left() + 10.0, y), Align2::CENTER_CENTER, icons::FLARE, theme::font(16.0), theme::ACCENT);
    let left = rect.left() + 26.0;
    let text = theme::cut(&painter, name, theme::bold(14.5), theme::BRIGHT, rect.right() - left);
    let after = left + text.size().x + 12.0;
    painter.galley(pos2(left, y - text.size().y / 2.0), text, theme::BRIGHT);
    if rect.right() - after > 60.0 {
        let text = theme::cut(&painter, &icons::with(icons::FILM, on), theme::font(theme::SMALL), theme::DIM, rect.right() - after);
        painter.galley(pos2(after, y - text.size().y / 2.0 + 1.0), text, theme::DIM);
    }
    resp.on_hover_text(format!("{name}\n{on}"));
}

/// What a tile asks for.
#[derive(Copy, Clone)]
enum Asked {
    /// In the place of the flare there is, or as one more.
    Put { another: bool },
    Favorite,
    /// In a file to give to someone.
    Share,
    Delete,
}

// ---------------------------------------------------------------------------------------------
// Pictures

/// Clip `e` as its picture reaches the effect at `index`: before it, and not framed yet.
fn bare(e: VideoEvent, index: usize) -> VideoEvent {
    let mut e = VideoEvent { pan_crop: None, attach: None, ..e };
    e.fx.truncate(index);
    e
}

/// The picture that reaches the effect at `index` in the chain of `target` at `t`, `size` large.
fn picture_beneath(mut p: Project, rt: &Runtime, (target, index): (FxTarget, usize), t: Time, (w, h): (u32, u32)) -> Frame {
    let aspect = w as f32 / h as f32;
    let (pw, ph) = (p.settings.width as f32, p.settings.height as f32);
    // The clip fits in the frame of the project: that part of it is as large as asked.
    let q = Quality::preview(w as f32 / pw.min(ph * aspect).max(1.0));
    let frame = match target {
        FxTarget::Event(id) => {
            let Some(e) = edit::video_event_mut(&mut p, id) else { return Frame::filled(w, h, Rgba::BLACK) };
            *e = bare(e.clone(), index);
            let e = e.clone();
            render_event(&p, rt, &e, t.max(e.start).min(e.end() - Time(1)), q)
        }
        _ => {
            if let FxTarget::VideoTrack(id) = target {
                // Neither what is over the track, nor the effects of the output.
                let own = p.video_tracks.iter().position(|x| x.id == id).unwrap_or(0);
                p.video_tracks.drain(..own);
                p.video_output_fx.clear();
            }
            if let Some(chain) = fx_library::chain_of_mut(&mut p, target) {
                chain.truncate(index);
            }
            render_at(&p, rt, t, q)
        }
    };
    let (fw, fh) = frame.size();
    let (rw, rh) = ((fw as f32).min(fh as f32 * aspect), (fh as f32).min(fw as f32 / aspect));
    let (x0, y0) = ((fw as f32 - rw) / 2.0, (fh as f32 - rh) / 2.0);
    let at = |v: u32, n: u32, from: f32, room: f32, most: u32| ((from + (v as f32 + 0.5) / n as f32 * room) as u32).min(most - 1);
    Frame::from_fn(w, h, |x, y| frame.get(at(x, w, x0, rw, fw), at(y, h, y0, rh, fh)))
}

/// A picture to draw the flare over, made only if it is not the last one: its number, and how.
type Under = (u64, Option<Box<dyn FnOnce() -> Frame + Send>>);

struct Job {
    key: String,
    number: u64,
    values: ParamValues,
    size: (u32, u32),
    ctx: FxContext,
    under: Option<Under>,
    /// Nothing is shown for it yet.
    first: bool,
    window: egui::Context,
}

/// A picture made: its key, its number.
type Done = (String, u64, egui::ColorImage);

/// Pictures of flares, made in the background: each has a key, and a number that changes with what
/// it shows. The one there is stays until the next one arrives; one at a time is asked for each key,
/// so what is dragged is followed as fast as it can be drawn, and no faster.
#[derive(Default)]
struct Pictures {
    textures: HashMap<String, (egui::TextureHandle, u64)>,
    pending: HashMap<String, u64>,
    /// The last picture sent to draw over.
    under: Option<u64>,
    worker: Option<(Sender<Job>, Receiver<Done>)>,
}

impl Pictures {
    fn receive(&mut self, ctx: &egui::Context) {
        let Some((_, done)) = &self.worker else { return };
        while let Ok((key, number, image)) = done.try_recv() {
            if self.pending.get(&key) == Some(&number) {
                self.pending.remove(&key);
            }
            match self.textures.get_mut(&key) {
                Some((t, n)) => {
                    t.set(image, egui::TextureOptions::LINEAR);
                    *n = number;
                }
                None => {
                    let texture = ctx.load_texture(format!("flare {key}"), image, egui::TextureOptions::LINEAR);
                    self.textures.insert(key, (texture, number));
                }
            }
        }
    }

    fn forget(&mut self, key: &str) {
        self.textures.remove(key);
    }

    /// A thumbnail, a moment after the start of a clip.
    fn paint(&mut self, painter: &egui::Painter, rect: Rect, key: &str, number: u64, size: (u32, u32), values: impl FnOnce() -> ParamValues) {
        let ctx = FxContext { scale: size.0 as f32 / 1920.0, ..FxContext::at(Time::from_seconds(0.4)) };
        type Never = fn() -> Box<dyn FnOnce() -> Frame + Send>;
        self.paint_at(painter, rect, key, (number, size), ctx, None::<(u64, Never)>, values);
    }

    /// `under`: the number of the picture to draw it over, and what makes it.
    #[allow(clippy::too_many_arguments)]
    fn paint_at<U: FnOnce() -> Box<dyn FnOnce() -> Frame + Send>>(&mut self, painter: &egui::Painter, rect: Rect, key: &str, (number, size): (u64, (u32, u32)), ctx: FxContext, under: Option<(u64, U)>, values: impl FnOnce() -> ParamValues) {
        let there = self.textures.get(key);
        painter.rect_filled(rect, egui::CornerRadius::same(2), theme::STAGE);
        if let Some((texture, _)) = there {
            painter.image(texture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        if there.is_some_and(|t| t.1 == number) || self.pending.contains_key(key) {
            return;
        }
        let under = under.map(|(n, make)| (n, (self.under != Some(n)).then(make)));
        self.under = under.as_ref().map(|u| u.0).or(self.under);
        let job = Job { key: key.to_owned(), number, values: values(), size, ctx, under, first: there.is_none(), window: painter.ctx().clone() };
        if self.worker().is_some_and(|w| w.send(job).is_ok()) {
            self.pending.insert(key.to_owned(), number);
        }
    }

    fn worker(&mut self) -> Option<&Sender<Job>> {
        if self.worker.is_none() {
            let (jobs, asked) = channel::<Job>();
            let (tx, done) = channel();
            let work = move || {
                let mut held: Option<(u64, Frame)> = None;
                while let Ok(job) = asked.recv() {
                    let (w, h) = job.size;
                    let dark = || Frame::filled(w, h, Rgba::rgb(0.012, 0.013, 0.018));
                    // One that cannot be read leaves the flare alone, and the next ones to be made.
                    let read = |make: Box<dyn FnOnce() -> Frame + Send>| std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).unwrap_or_else(|_| dark());
                    let draw = |mut frame: Frame, values: &ParamValues| {
                        OpenFlare.apply(&mut frame, &Params::new(OpenFlare::INFO.params, values), &job.ctx);
                        egui::ColorImage::from_rgb([w as usize, h as usize], &frame.to_rgb8(Rgba::BLACK))
                    };
                    // A picture may take its time to be read: the flare is shown alone meanwhile.
                    if job.first && job.under.as_ref().is_some_and(|u| u.1.is_some()) {
                        if tx.send((job.key.clone(), 0, draw(dark(), &flare::unmoved(&job.values)))).is_err() {
                            return;
                        }
                        job.window.request_repaint();
                    }
                    let frame = match job.under {
                        Some((number, make)) => {
                            if let Some(make) = make {
                                held = Some((number, read(make)));
                            }
                            held.as_ref().map(|h| h.1.clone())
                        }
                        None => None,
                    }
                    .unwrap_or_else(dark);
                    if tx.send((job.key, job.number, draw(frame, &job.values))).is_err() {
                        return;
                    }
                    job.window.request_repaint();
                }
            };
            std::thread::Builder::new().name("flares".into()).spawn(work).ok()?;
            self.worker = Some((jobs, done));
        }
        self.worker.as_ref().map(|w| &w.0)
    }
}

/// Automated checks: words separated by commas. `library`, `edit`, `use=ID` (a flare of the library),
/// `try=ID` (as if it was hovered), `pick=N` (an element, from 1; 0: the whole flare), `add=KIND`,
/// `solo=N`, `search=WORD`, `hold=hand|light|each`, `save=NAME`, `keep=N` (an element).
pub fn automate(st: &mut State, text: &str) {
    let mut f = std::mem::take(&mut st.flares);
    f.load();
    for word in text.split(',') {
        let (name, value) = word.trim().split_once('=').unwrap_or((word.trim(), ""));
        let n = value.parse::<usize>().unwrap_or(0);
        let item = f.items().into_iter().find(|i| i.key == value || i.key.strip_prefix("flare.") == Some(value));
        let place = f.place(st);
        match (name, item, place) {
            ("library", ..) => f.page = Page::Library,
            ("edit", ..) => f.page = Page::Edit,
            ("search", ..) => f.search = value.to_owned(),
            ("use", Some(item), _) => f.apply(st, &item.name, &item.values(), false),
            ("try", Some(item), _) => f.tried = Some((item, u64::MAX)),
            ("pick", _, place) => (f.at, f.chosen) = (place, n.checked_sub(1)),
            ("hold", _, Some(place)) => {
                let to = [("light", Hold::Light), ("each", Hold::Each)].iter().find(|h| h.0 == value).map_or(Hold::Hand, |h| h.1);
                f.change(st, place, n_("Where the flare is"), |v| to.set(v, Time::ZERO));
            }
            ("save", _, Some(place)) => f.keep(st, place, &value.replace('_', " ")),
            ("keep", _, Some(place)) => {
                let i = n.saturating_sub(1);
                let name = f.effect(st, place).and_then(|x| flare::names(&flare::elements(&x.params)).get(i).cloned());
                name.into_iter().for_each(|name| f.answer(st, place, Ask::Keep(i, name), Time::ZERO));
            }
            ("solo", _, Some(place)) => f.answer(st, place, Ask::Solo(n.saturating_sub(1)), Time::ZERO),
            ("add", _, Some(place)) => {
                f.at = Some(place);
                Kind::of(value).into_iter().for_each(|k| f.answer(st, place, Ask::Add(k), Time::ZERO));
            }
            _ => {}
        }
    }
    st.flares = f;
    st.show_tab(Tab::Flare);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{Curve, Envelope};
    use rveg_engine::{Document, Id};

    /// The demo at 4.5 s, its photo selected.
    fn demo() -> (State, Id) {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        st.cursor = Time::from_seconds(4.5);
        let id = st.doc.project.video_tracks[1].events.iter().find(|e| st.cursor >= e.start && st.cursor < e.end()).expect("a clip at the cursor").id;
        st.selection = vec![id];
        (st, id)
    }

    fn use_look(st: &mut State, id: &str, another: bool) {
        let look = LOOKS.iter().find(|l| l.id == id).expect("a flare of the library");
        let mut f = std::mem::take(&mut st.flares);
        f.apply(st, look.name, &look.values(), another);
        st.flares = f;
    }

    fn flares(st: &State, id: Id) -> Vec<ParamValues> {
        edit::video_event(&st.doc.project, id).unwrap().fx.iter().filter(|f| f.plugin == flare::ID).map(|f| f.params.clone()).collect()
    }

    fn ask(st: &mut State, ask: Ask) {
        let mut f = std::mem::take(&mut st.flares);
        let place = f.place(st).expect("a flare");
        f.answer(st, place, ask, Time::ZERO);
        st.flares = f;
        // As the editor does once the mouse is released.
        if let Some(label) = st.live_label.take() {
            st.doc.checkpoint(label);
        }
    }

    #[test]
    fn a_flare_takes_the_place_of_the_other_one_where_its_light_is() {
        let (mut st, id) = demo();
        use_look(&mut st, "flare.golden_hour", false);
        assert_eq!(flares(&st, id).len(), 1);
        // Its light goes across.
        let path = ParamValue::Float(Envelope::ramp(Time::ZERO, -40.0, Time::from_seconds(1.0), 40.0, Curve::Smooth));
        st.doc.edit("Test", |p| {
            edit::video_event_mut(p, id).unwrap().fx[0].params.insert("center_x".to_owned(), path.clone());
        });
        let steps = st.doc.history.labels().count();
        use_look(&mut st, "flare.blue_line", false);
        let now = flares(&st, id);
        assert_eq!((now.len(), flare::look(&now[0])), (1, Some("flare.blue_line")));
        assert_eq!(now[0].get("center_x"), Some(&path));
        assert_eq!(st.doc.history.labels().count(), steps + 1);
        // One more, then another in the place of that one only.
        use_look(&mut st, "flare.portal", true);
        use_look(&mut st, "flare.electric", false);
        let looks: Vec<_> = flares(&st, id).iter().map(|v| flare::look(v).unwrap().to_owned()).collect();
        assert_eq!(looks, ["flare.blue_line", "flare.electric"]);
        st.doc.undo();
        assert_eq!(flare::look(&flares(&st, id)[1]), Some("flare.portal"));
    }

    #[test]
    fn each_gesture_on_the_elements_is_a_step_of_the_history() {
        let (mut st, id) = demo();
        use_look(&mut st, "flare.golden_hour", false);
        let list = |st: &State| flare::elements(&flares(st, id)[0]);
        let (first, steps) = (list(&st), st.doc.history.labels().count());
        ask(&mut st, Ask::Add(Kind::Streak));
        assert_eq!((list(&st).len(), st.flares.chosen), (first.len() + 1, Some(first.len())));
        ask(&mut st, Ask::Double(0));
        ask(&mut st, Ask::Move(1, 2));
        ask(&mut st, Ask::Name(2, "Sun".to_owned()));
        ask(&mut st, Ask::On(2));
        ask(&mut st, Ask::Solo(0));
        ask(&mut st, Ask::Brightness(0, 40.0));
        ask(&mut st, Ask::Copy(2));
        ask(&mut st, Ask::Remove(2));
        ask(&mut st, Ask::Paste);
        let now = list(&st);
        assert_eq!(now.len(), first.len() + 2);
        assert!(now[0].solo && now[0].params().float("brightness", Time::ZERO) == 40.0);
        let last = now.last().unwrap();
        assert_eq!((last.name.as_str(), last.on), ("Sun", false));
        // Ten asks, of which copying changes nothing.
        assert_eq!(st.doc.history.labels().count(), steps + 9);
        (0..9).for_each(|_| {
            st.doc.undo();
        });
        assert_eq!(list(&st), first);
    }

    #[test]
    fn an_element_dragged_goes_where_it_is_dropped() {
        let (mut st, id) = demo();
        use_look(&mut st, "flare.golden_hour", false);
        let list = |st: &State| flare::elements(&flares(st, id)[0]);
        let first = list(&st);
        ask(&mut st, Ask::Choose(Some(2)));
        ask(&mut st, Ask::Move(0, 3));
        let mut moved = first.clone();
        moved[..4].rotate_left(1);
        assert_eq!((list(&st), st.flares.chosen), (moved, Some(1)));
        ask(&mut st, Ask::Move(3, 0));
        assert_eq!((list(&st), st.flares.chosen), (first.clone(), Some(2)));
        ask(&mut st, Ask::Move(2, 0));
        assert_eq!((list(&st)[0].clone(), st.flares.chosen), (first[2].clone(), Some(0)));
    }

    #[test]
    fn an_element_kept_is_there_for_other_flares() {
        let (mut st, id) = demo();
        use_look(&mut st, "flare.golden_hour", false);
        ask(&mut st, Ask::Brightness(1, 33.0));
        ask(&mut st, Ask::Solo(1));
        let mine = flare::elements(&flares(&st, id)[0])[1].clone();
        let steps = st.doc.history.labels().count();
        ask(&mut st, Ask::Keep(1, " Mine ".to_owned()));
        assert_eq!(st.doc.history.labels().count(), steps);
        use_look(&mut st, "flare.electric", false);
        let kept = flare::elements(&st.flares.own.presets()[0].chain[0].params);
        assert_eq!(kept, [Element { name: "Mine".to_owned(), solo: false, ..mine }]);
        ask(&mut st, Ask::Own(kept[0].clone()));
        assert_eq!(flare::elements(&flares(&st, id)[0]).last(), Some(&kept[0]));
        ask(&mut st, Ask::Forget("Mine".to_owned()));
        assert!(st.flares.own.presets().is_empty());
    }

    #[test]
    fn flares_given_in_a_file_are_the_same_for_someone_else() {
        let picture = rveg_core::pictures::keep(rveg_video::png::encode_rgb8(2, 1, &[255, 0, 0, 0, 9, 255]));
        let element = |name: &str, light: f32| {
            let mut v = ParamValues::new();
            let e = Element { name: name.to_owned(), values: rveg_core::params::values([("file", picture.as_str().into()), ("brightness", light.into())]), ..Element::new(Kind::Picture) };
            flare::set_elements(&mut v, &[e]);
            [PluginRef::new(flare::ID, v)]
        };
        let mut mine = Flares::default();
        for (name, look) in [("Sunset", "flare.golden_hour"), ("Storm", "flare.electric")] {
            let mut values = LOOKS.iter().find(|l| l.id == look).unwrap().values();
            flare::set_look(&mut values, &format!("user:{name}"));
            mine.shelf.add_preset(name, &[PluginRef::new(flare::ID, values)]);
        }
        mine.own.add_preset("Logo", &element("Logo", 80.0));
        let text = shared(mine.shelf.presets(), mine.own.presets());
        assert!(text.contains(&picture) && text.contains("\"pictures\""));
        assert_eq!(held_by(&text), Some((mine.shelf.presets().to_vec(), mine.own.presets().to_vec())));
        // Someone who has another "Storm", and the same "Sunset".
        let path = std::env::temp_dir().join(format!("rustyveg-flares-{}.{EXTENSION}", std::process::id()));
        std::fs::write(&path, &text).unwrap();
        let (mut st, _) = demo();
        let mut theirs = Flares::default();
        theirs.shelf.add_preset("Storm", &[PluginRef::new(flare::ID, LOOKS[3].values())]);
        theirs.shelf.add_preset("Sunset", &mine.shelf.presets()[0].chain);
        theirs.bring(&mut st, &path);
        let names = |f: &Flares| f.shelf.presets().iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        assert_eq!((names(&theirs), theirs.own.presets().len()), (vec!["Storm".to_owned(), "Sunset".to_owned(), "Storm 2".to_owned()], 1));
        assert_eq!(flare::look(&theirs.shelf.presets()[2].chain[0].params), Some("user:Storm 2"));
        // The same file again brings nothing.
        theirs.bring(&mut st, &path);
        assert_eq!((names(&theirs).len(), theirs.own.presets().len()), (3, 1));
        std::fs::remove_file(&path).unwrap();
        // What is not a flare is left out.
        assert_eq!(held_by("{}"), None);
        let odd = r#"{"format": "rustyveg-flares", "flares": [{"name": "x", "effects": [{"plugin": "rveg.invert", "params": {}}]}, 3], "elements": "?"}"#;
        assert_eq!(held_by(odd), Some((Vec::new(), Vec::new())));
    }

    #[test]
    fn on_every_light_and_back_leaves_what_was_set_by_hand() {
        let first = LOOKS[0].values();
        let get = |v: &ParamValues, id: &str| Params::new(OpenFlare::INFO.params, v).float(id, Time::ZERO);
        let mut v = first.clone();
        Hold::Each.set(&mut v, Time::ZERO);
        assert_eq!((Hold::of(&v, Time::ZERO), get(&v, "zone"), get(&v, "threshold")), (Hold::Each, 150.0, 85.0));
        v.insert("threshold".to_owned(), 90.0.into());
        Hold::Light.set(&mut v, Time::ZERO);
        assert_eq!((Hold::of(&v, Time::ZERO), get(&v, "zone"), get(&v, "threshold")), (Hold::Light, 20.0, 90.0));
        Hold::Hand.set(&mut v, Time::ZERO);
        v.insert("threshold".to_owned(), first["threshold"].clone());
        assert_eq!(v, first);
    }

    #[test]
    fn the_flare_hovered_shows_only_while_it_is_asked() {
        let (mut st, id) = demo();
        assert!(tried(&st, 10).is_none());
        let look = LOOKS.iter().find(|l| l.id == "flare.portal").unwrap();
        let item = || Item { key: look.id.to_owned(), name: look.name.to_owned(), family: Some(look.family), from: Source::Look(look) };
        st.flares.tried = Some((item(), 10));
        let (key, shown) = tried(&st, 11).expect("shown");
        assert_eq!(shown.name, look.name);
        let mut p = st.doc.project.clone();
        shown.put(&mut p);
        assert_eq!(edit::video_event(&p, id).unwrap().fx.last().map(|f| f.plugin.as_str()), Some(flare::ID));
        // The project itself did not change; and another flare is another picture.
        assert!(flares(&st, id).is_empty());
        assert!(tried(&st, 12).is_none());
        let other = LOOKS.iter().find(|l| l.id == "flare.electric").unwrap();
        st.flares.tried = Some((Item { from: Source::Look(other), ..item() }, 11));
        assert_ne!(tried(&st, 11).unwrap().0, key);
    }

    #[test]
    fn what_reaches_the_flare_is_the_picture_before_it() {
        let (mut st, id) = demo();
        use_look(&mut st, "flare.flashbang", false);
        let index = edit::video_event(&st.doc.project, id).unwrap().fx.len() - 1;
        let at = (FxTarget::Event(id), index);
        let picture = |st: &State| picture_beneath(st.doc.project.clone(), &st.rt, at, st.cursor, (64, 36));
        let before = picture(&st);
        assert_eq!(before.size(), (64, 36));
        // Neither the flare nor what comes after it changes it; what comes before does.
        let mut f = std::mem::take(&mut st.flares);
        let number = |f: &mut Flares, st: &State| f.number_beneath(st, at, st.cursor, (64, 36));
        let first = number(&mut f, &st);
        st.doc.edit("Test", |p| {
            let e = edit::video_event_mut(p, id).unwrap();
            e.fx[index].params.insert("intensity".to_owned(), 300.0.into());
            e.fx.push(PluginRef::new("rveg.invert", ParamValues::new()));
        });
        assert_eq!(number(&mut f, &st), first);
        assert_eq!(picture(&st), before);
        st.doc.edit("Test", |p| edit::video_event_mut(p, id).unwrap().start += Time::from_seconds(0.5));
        assert_ne!(number(&mut f, &st), first);
    }
}
