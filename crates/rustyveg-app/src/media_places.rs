//! Where one is among the media of the project: all of them, a type, a folder, an automatic folder, a tag,
//! a color. The list of these places is a column beside the tiles where the panel is wide enough, and takes
//! their place, for the time of a choice, where it is not.
//!
//! Media are dropped on a place to join it (also files from Explorer, which are imported there), folders in
//! one another. The automatic folders one wants everywhere are kept in
//! `%APPDATA%\Rustyveg\media_folders.json`.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::{n_, tr, trc};
use rveg_core::{tr, trn};
use rveg_engine::markers::MarkerColor;
use rveg_engine::media_folders::{self as folders, Facts, Kind, MediaFolder, Rule, Rules, Test, Type};
use rveg_engine::{Id, MediaItem, Project, Runtime};

use crate::app::{Payload, State};
use crate::media_ui::Item;
use crate::labels_ui::{self, Label};
use crate::{icons, theme, user_file};

const FILE: &str = "media_folders.json";
/// Width from which the list has room beside the tiles.
const WIDE: f32 = 420.0;
/// Step to the right of what is in a folder.
const STEP: f32 = 12.0;

/// What the panel shows of the media.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub enum Place {
    #[default]
    All,
    Type(Type),
    Unused,
    Offline,
    /// In no folder.
    Loose,
    /// One of either kind.
    Folder(Id),
    Tag(String),
    Color(MarkerColor),
}

impl Place {
    /// Those that are always there.
    pub const FIXED: [Place; 8] = [Place::All, Place::Type(Type::Videos), Place::Type(Type::Images), Place::Type(Type::Sounds), Place::Type(Type::Generated), Place::Type(Type::Timelines), Place::Unused, Place::Offline];

    /// Those it holds, by their number.
    fn holds(&self, p: &Project, facts: &[Facts], now: SystemTime) -> Vec<usize> {
        let those = |holds: &dyn Fn(&Facts) -> bool| facts.iter().enumerate().filter(|(_, f)| holds(f)).map(|(i, _)| i).collect();
        match self {
            Place::All => those(&|_| true),
            Place::Type(t) => those(&|f| t.holds(f.kind)),
            Place::Unused => those(&|f| f.uses == 0 && f.kind != Kind::Timeline),
            Place::Offline => those(&|f| f.kind == Kind::Offline),
            Place::Loose => those(&|f| f.folders.is_empty()),
            Place::Folder(id) => match folders::get(p, *id).map(|f| &f.rules) {
                Some(Some(rules)) => {
                    let asked = rules.ask(now);
                    those(&|f| asked.of(f))
                }
                _ => those(&|f| f.folders.contains(id)),
            },
            Place::Tag(tag) => {
                let rules = Rules::all_of([Rule::new(Test::Tag { tag: tag.clone() })]);
                let asked = rules.ask(now);
                those(&|f| asked.of(f))
            }
            Place::Color(c) => those(&|f| f.color == Some(*c)),
        }
    }

    pub fn name(&self, p: &Project) -> String {
        match self {
            Place::All => trc("media", "All").to_owned(),
            Place::Type(t) => t.name().to_owned(),
            Place::Unused => trc("media", "Not used yet").to_owned(),
            Place::Offline => trc("media", "Not found").to_owned(),
            Place::Loose => tr!("No folder").to_owned(),
            Place::Folder(id) => folders::get(p, *id).map_or(String::new(), |f| f.title(p)),
            Place::Tag(tag) => tag.clone(),
            Place::Color(c) => c.name().to_owned(),
        }
    }

    fn icon(&self, p: &Project) -> &'static str {
        match self {
            Place::All => icons::LIST,
            Place::Type(Type::Videos) => icons::FILM,
            Place::Type(Type::Images) => icons::IMAGE,
            Place::Type(Type::Sounds) => icons::MUSIC,
            Place::Type(Type::Generated) => icons::SHAPES,
            Place::Type(Type::Timelines) => icons::TIMELINE,
            Place::Unused => icons::STAR_OUTLINE,
            Place::Offline => icons::WARNING,
            Place::Folder(id) if !folders::is_plain(p, *id) => icons::FOLDER_AUTO,
            Place::Loose | Place::Folder(_) => icons::FOLDER,
            Place::Tag(_) => icons::TAG,
            Place::Color(_) => "",
        }
    }

    /// Something can join it.
    fn takes(&self, p: &Project, held: &Held) -> bool {
        match (self, held) {
            (Place::Folder(to), Held::Folder(id)) => folders::can_go(p, *id, Some(*to)),
            (Place::Folder(id), Held::Media(_)) => folders::is_plain(p, *id),
            (Place::Loose | Place::Tag(_) | Place::Color(_), Held::Media(_)) => true,
            _ => false,
        }
    }

    /// These media join it: a folder, a tag or a color.
    pub fn take(&self, p: &mut Project, media: &[Id]) {
        match self {
            Place::Folder(id) => folders::put(p, media, Some(*id)),
            Place::Loose => folders::put(p, media, None),
            Place::Tag(tag) => folders::set_tag(p, media, tag, true),
            Place::Color(c) => labels_ui::paint(p, media, Some(*c)),
            _ => {}
        }
    }

    /// What answers it, as a rule of a folder.
    fn rules(&self, p: &Project) -> Vec<Rule> {
        match self {
            Place::Type(is) => vec![Rule::new(Test::Type { is: *is })],
            Place::Unused => vec![Rule::no(Test::Used)],
            Place::Tag(tag) => vec![Rule::new(Test::Tag { tag: tag.clone() })],
            Place::Color(c) => vec![Rule::new(Test::Color { color: Some(*c) })],
            Place::Folder(id) => match folders::get(p, *id).map(|f| &f.rules) {
                // Those of which one is enough do not go with another one.
                Some(Some(rules)) if !rules.any || rules.list.len() == 1 => rules.list.clone(),
                Some(None) => vec![Rule::new(Test::Within { folder: *id })],
                _ => Vec::new(),
            },
            Place::All | Place::Offline | Place::Loose => Vec::new(),
        }
    }
}

/// What is held over the panel.
enum Held {
    Media(Vec<Id>),
    Folder(Id),
}

/// A folder dragged from the list.
struct HeldFolder(Id);

fn held(ctx: &egui::Context) -> Option<Held> {
    if let Some(f) = egui::DragAndDrop::payload::<HeldFolder>(ctx) {
        return Some(Held::Folder(f.0));
    }
    match &*egui::DragAndDrop::payload::<Payload>(ctx)? {
        Payload::Media(list) => Some(Held::Media(list.iter().map(|(_, piece)| piece.media).collect())),
        _ => None,
    }
}

/// What the media are, and how many each place holds: worked out again when the project changes.
struct Census {
    revision: u64,
    /// Only to know whether it is still that one: nothing is kept in memory for that.
    rt: Weak<Runtime>,
    /// With what is said in them.
    said: bool,
    facts: Vec<Facts>,
    /// Which ones each place holds, by their number.
    holds: HashMap<Place, Vec<usize>>,
    tags: Vec<String>,
}

struct Naming {
    place: Place,
    text: String,
    focused: bool,
}

/// The rules of a folder while they are set, in their window.
struct Editing {
    /// `None`: a new one.
    id: Option<Id>,
    name: String,
    rules: Rules,
}

#[derive(Default)]
pub struct Places {
    at: Place,
    /// The column was closed.
    pub no_column: bool,
    /// The list is in the place of the tiles…
    drawer: bool,
    /// … because something is held over its button.
    for_drop: bool,
    census: Option<Census>,
    naming: Option<Naming>,
    /// Where each place was drawn, in the main window, and at which frame.
    areas: (u64, Vec<(Rect, Place)>),
    editing: Option<Editing>,
    kept: Kept,
}

impl Places {
    pub fn at(&self) -> &Place {
        &self.at
    }

    /// How many media a place holds.
    fn count(&self, place: &Place) -> usize {
        self.census.as_ref().and_then(|c| c.holds.get(place)).map_or(0, Vec::len)
    }

    /// The place under the mouse that can take the files dropped there.
    pub fn under(&self, project: &Project, frame: u64, p: Pos2) -> Option<Place> {
        let (drawn, areas) = &self.areas;
        let there = areas.iter().filter(|_| *drawn + 1 >= frame).find(|(r, _)| r.contains(p));
        there.map(|(_, place)| place.clone()).filter(|place| place.takes(project, &Held::Media(Vec::new())))
    }

    /// The list is there instead of the tiles.
    pub fn is_drawer(&self) -> bool {
        self.drawer
    }

    pub fn set_drawer(&mut self, open: bool) {
        self.drawer = open;
    }

    /// The same panel, in another project.
    pub fn renewed(self) -> Places {
        Places { no_column: self.no_column, kept: self.kept, ..Places::default() }
    }

    fn close_drawer(&mut self) {
        (self.drawer, self.for_drop) = (false, false);
    }
}

/// Goes to a place.
pub fn go(st: &mut State, place: Place) {
    if st.media.places.at != place {
        st.media.places.at = place;
        // What is not in sight any more is not picked: Delete would take it.
        st.media.picked.clear();
    }
    st.media.places.close_drawer();
}

/// Brings the count up to date, and leaves the places that are gone.
pub fn follow(st: &mut State) {
    let p = &st.doc.project;
    let gone = match &st.media.places.at {
        Place::Folder(id) => folders::get(p, *id).is_none(),
        Place::Tag(tag) => !p.media.iter().any(|m| m.tags.contains(tag)) && !folders::tags(p).iter().any(|(t, _)| t == tag),
        Place::Color(c) => p.media.iter().all(|m| m.color != Some(*c)),
        Place::Loose => p.media_folders.is_empty(),
        _ => false,
    };
    if gone {
        st.media.places.at = Place::All;
    }
    let asks = |rules: &Rules| rules.list.iter().any(|r| matches!(r.test, Test::Said { .. }));
    let said = p.media_folders.iter().filter_map(|f| f.rules.as_ref()).chain(st.media.places.editing.as_ref().map(|e| &e.rules)).any(asks);
    let (revision, rt) = (st.doc.revision(), Arc::downgrade(&st.rt));
    let old = &st.media.places.census;
    // Not at every step of a gesture: nothing dragged on the timeline changes what the media are.
    if old.as_ref().is_some_and(|c| (c.revision == revision && c.rt.ptr_eq(&rt) && c.said == said) || (st.doc.is_live() && c.said == said)) {
        return;
    }
    let (facts, now) = (folders::facts(p, &st.rt, said), SystemTime::now());
    let holds = |place: Place| {
        let those = place.holds(p, &facts, now);
        (place, those)
    };
    let own = p.media_folders.iter().map(|f| Place::Folder(f.id));
    let tags: Vec<String> = folders::tags(p).into_iter().map(|(t, _)| t).collect();
    let those = tags.iter().cloned().map(Place::Tag);
    let holds = Place::FIXED.into_iter().chain([Place::Loose]).chain(own).chain(those).chain(MarkerColor::ALL.map(Place::Color)).map(holds).collect();
    st.media.places.census = Some(Census { revision, rt, said, facts, holds, tags });
}

/// The media of the place one is at, as they were added; `also`: whether one passes, for a search.
pub fn shown(st: &State, also: impl FnMut(&MediaItem, &Facts) -> bool) -> Vec<(&MediaItem, &Facts)> {
    within(&st.doc.project, &st.media.places, also)
}

pub fn within<'p, 'f>(p: &'p Project, places: &'f Places, mut also: impl FnMut(&MediaItem, &Facts) -> bool) -> Vec<(&'p MediaItem, &'f Facts)> {
    let Some(census) = &places.census else { return Vec::new() };
    let those = census.holds.get(&places.at).into_iter().flatten();
    // They were counted in the order of the project.
    let with = |f: &Facts, i: usize| p.media.get(i).filter(|m| m.id == f.id).or_else(|| p.media_item(f.id));
    those.filter_map(|i| census.facts.get(*i).and_then(|f| Some((with(f, *i)?, f)))).filter(|(m, f)| also(m, f)).collect()
}

/// Makes sure these media can be seen, all of them: elsewhere if the place one is at does not hold them.
pub fn make_visible(st: &mut State, media: &[Id]) {
    follow(st);
    let there: Vec<Id> = shown(st, |_, _| true).into_iter().map(|(m, _)| m.id).collect();
    if !media.iter().all(|m| there.contains(m)) {
        st.media.places.at = Place::All;
    }
    st.media.places.close_drawer();
}

/// Files that have just joined the project go where they were dropped (`onto`), or in the folder one was in
/// (`home`); those of a folder of the disk, in one of the same name there. `media`: with the names of these
/// folders. What was in the project already stays where it was put, unless it was dropped there.
pub fn settle_new(p: &mut Project, media: &[(Id, Vec<String>)], home: Option<&Place>, onto: Option<&Place>) {
    let place = onto.or(home);
    let base = match place {
        Some(Place::Folder(id)) => Some(*id),
        _ => None,
    };
    for (id, names) in media {
        let folder = folders::along(p, base, names);
        let free = p.media_item(*id).is_some_and(|m| m.folder.is_none());
        if folder.is_some() && (free || onto.is_some()) {
            folders::put(p, &[*id], folder);
        }
        if let Some(place @ (Place::Tag(_) | Place::Color(_))) = onto {
            place.take(p, &[*id]);
        }
    }
}

/// Where what is added now goes: the folder one is in.
pub fn home(st: &State) -> Option<Place> {
    Some(st.media.places.at.clone()).filter(|p| matches!(p, Place::Folder(id) if folders::is_plain(&st.doc.project, *id)))
}

fn join(st: &mut State, media: &[Id], place: &Place) {
    let label = match place {
        Place::Tag(_) => n_("Tag media"),
        Place::Color(_) => n_("Color media"),
        _ => n_("Put media in a folder"),
    };
    st.doc.edit(label, |p| place.take(p, media));
    let name = place.name(&st.doc.project);
    st.status = match place {
        Place::Loose => trn!("{n} media out of its folder", "{n} media out of their folder", media.len()),
        _ => trn!("{n} media put in “{name}”", "{n} media put in “{name}”", media.len(), name = name),
    };
}

// ---- The list -----------------------------------------------------------------------------------

/// The list can be a column in this width, and is not closed.
pub fn beside(st: &State, width: f32) -> Option<f32> {
    (width >= WIDE && !st.media.places.no_column).then(|| (width * 0.33).clamp(140.0, 230.0).round())
}

/// The width of the button below, in a panel `room` wide.
pub fn button_width(st: &State, room: f32) -> f32 {
    if beside(st, room).is_some() { 24.0 } else { (room * 0.42).clamp(96.0, 170.0) }
}

/// The button that says where one is, and opens the list; `room`: the width of the panel. Beside the list,
/// it only has to close it.
pub fn button(ui: &mut egui::Ui, st: &mut State, width: f32, room: f32) {
    let place = st.media.places.at.clone();
    let wide = room >= WIDE;
    if beside(st, room).is_some() {
        if theme::toggle(ui, icons::FOLDER, true, tr!("Hide the list of folders")).clicked() {
            st.media.places.no_column = true;
            st.media.save();
        }
        return;
    }
    let open = st.media.places.drawer;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, theme::ROW), Sense::click());
    let painter = ui.painter_at(rect);
    let fill = if open { theme::CHOSEN } else if resp.hovered() { theme::HOVER } else { theme::RAISED };
    painter.rect(rect, theme::ROUND, fill, Stroke::new(1.0, if open { theme::CHOSEN } else { theme::EDGE }), StrokeKind::Inside);
    let color = if open || resp.hovered() { theme::BRIGHT } else { theme::TEXT };
    let mut x = rect.left() + 7.0;
    if let Place::Color(c) = place {
        square(&painter, pos2(x + 5.5, rect.center().y), c);
        x += 16.0;
    } else {
        let icon = painter.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, place.icon(&st.doc.project), theme::font(theme::BODY), color);
        x = icon.right() + 4.0;
    }
    let name = theme::cut(&painter, &place.name(&st.doc.project), theme::font(theme::BODY), color, rect.right() - 20.0 - x);
    painter.galley(pos2(x, rect.center().y - name.size().y / 2.0), name, color);
    painter.text(pos2(rect.right() - 11.0, rect.center().y), Align2::CENTER_CENTER, icons::CHEVRON_DOWN, theme::font(11.0), color);
    // Something held over it: the list comes, to drop it somewhere.
    if !open && (resp.contains_pointer() && held(ui.ctx()).is_some() || files_over(ui.ctx(), rect)) {
        (st.media.places.drawer, st.media.places.for_drop) = (true, true);
    }
    let resp = resp.on_hover_text(tr!("Folders, types, tags and colors: what is shown below.\nMedia dropped on one of them go there"));
    if resp.clicked() {
        if wide {
            st.media.places.no_column = false;
            st.media.places.close_drawer();
            st.media.save();
        } else {
            st.media.places.drawer = !open;
        }
    }
}

/// Files from Explorer are held there (the mouse is then only known to the system).
fn files_over(ctx: &egui::Context, rect: Rect) -> bool {
    ctx.input(|i| !i.raw.hovered_files.is_empty()) && crate::file_drop::pointer(ctx).is_some_and(|p| rect.contains(p))
}

/// The small square of a color.
fn square(painter: &egui::Painter, center: Pos2, color: MarkerColor) {
    painter.rect_filled(Rect::from_center_size(center, vec2(11.0, 11.0)), 2.0, crate::markers_ui::color_of(color));
}

struct Line {
    place: Place,
    depth: usize,
    /// It holds others, closed or not.
    closed: Option<bool>,
}

/// All the places, one under the other.
pub fn list(ui: &mut egui::Ui, st: &mut State) {
    follow(st);
    let ctx = ui.ctx().clone();
    let main = ctx.viewport_id() == egui::ViewportId::ROOT;
    st.media.places.areas = (if main { crate::windows::frame(&ctx) } else { 0 }, Vec::new());
    let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 1.0);

    let simple = |place: Place| Line { place, depth: 0, closed: None };
    for place in Place::FIXED {
        if place == Place::All || st.media.places.count(&place) > 0 || st.media.places.at == place {
            line(ui, st, simple(place));
        }
    }

    // The folders, one in another.
    let p = &st.doc.project;
    let mut lines: Vec<Line> = Vec::new();
    let mut under_closed: Option<usize> = None;
    let tree = folders::tree(p);
    for (i, (depth, f)) in tree.iter().enumerate() {
        if under_closed.is_some_and(|d| *depth > d) {
            continue;
        }
        let holds = tree.get(i + 1).is_some_and(|(d, _)| d > depth);
        let closed = holds.then(|| st.doc.view.closed.contains(&f.id));
        under_closed = (closed == Some(true)).then_some(*depth);
        lines.push(Line { place: Place::Folder(f.id), depth: *depth, closed });
    }
    let automatic: Vec<Id> = folders::automatic(p).into_iter().map(|f| f.id).collect();
    let tags = st.media.places.census.as_ref().map_or_else(Vec::new, |c| c.tags.clone());
    let none = lines.is_empty();
    title(ui, st, tr!("Folders"), true, |ui, st| {
        if theme::tool(ui, icons::PLUS, tr!("New folder")).clicked() {
            create(st, None, &[]);
        }
    });
    if none {
        ui.label(theme::note(tr!("None yet. Drop a folder from Explorer, or make one with the +")));
    }
    lines.into_iter().for_each(|l| line(ui, st, l));
    if !none {
        // Always, even with nothing in it: what is dropped there leaves its folder.
        line(ui, st, simple(Place::Loose));
    }
    title(ui, st, tr!("Automatic folders"), false, |ui, st| {
        theme::menu(ui, icons::PLUS, tr!("New folder that fills itself, by rules: for instance, everything filmed at 240 fps or more"), |ui| automatic_menu(ui, st));
    });
    if automatic.is_empty() {
        ui.label(theme::note(tr!("They fill themselves, with what you ask for")));
    }
    automatic.into_iter().for_each(|id| line(ui, st, simple(Place::Folder(id))));
    if !tags.is_empty() {
        title(ui, st, tr!("Tags"), false, |_, _| {});
        tags.into_iter().for_each(|tag| line(ui, st, simple(Place::Tag(tag))));
    }
    let used: Vec<MarkerColor> = MarkerColor::ALL.into_iter().filter(|c| st.media.places.count(&Place::Color(*c)) > 0).collect();
    if !used.is_empty() {
        title(ui, st, trc("media", "Colors"), false, |_, _| {});
        used.into_iter().for_each(|c| line(ui, st, simple(Place::Color(c))));
    }
    ui.spacing_mut().item_spacing.y = spacing;
    // Below the list, a folder goes out of the one it was in.
    ui.add_space(theme::ROW);
}

/// The title of a part of the list, with its button. `root`: a folder dropped there leaves the one it is in.
fn title(ui: &mut egui::Ui, st: &mut State, text: &str, root: bool, button: impl FnOnce(&mut egui::Ui, &mut State)) {
    ui.add_space(5.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW), Sense::hover());
    let text = theme::cut(ui.painter(), text, theme::bold(theme::SMALL), theme::DIM, rect.width() - 30.0);
    ui.painter().galley(pos2(rect.left() + 4.0, rect.center().y - text.size().y / 2.0), text, theme::DIM);
    let end = Rect::from_min_max(pos2(rect.right() - 24.0, rect.top()), rect.max);
    button(&mut ui.new_child(egui::UiBuilder::new().max_rect(end).layout(egui::Layout::left_to_right(egui::Align::Center))), st);
    if let Some(Held::Folder(id)) = held(ui.ctx()).filter(|_| root && resp.contains_pointer()) {
        theme::tile_outline(ui.painter(), rect, false, true);
        if released(ui.ctx()) && folders::get(&st.doc.project, id).is_some_and(|f| f.parent.is_some()) {
            st.doc.edit(n_("Move a folder of media"), |p| folders::move_to(p, id, None));
        }
    }
}

/// What was held is let go here.
fn released(ctx: &egui::Context) -> bool {
    let done = ctx.input(|i| i.pointer.any_released());
    if done {
        egui::DragAndDrop::clear_payload(ctx);
    }
    done
}

fn line(ui: &mut egui::Ui, st: &mut State, l: Line) {
    let Line { place, depth, closed } = l;
    let ctx = ui.ctx().clone();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    st.media.places.areas.1.push((rect.intersect(ui.clip_rect()), place.clone()));
    let own = match place {
        Place::Folder(id) => Some(id),
        _ => None,
    };
    let resp = ui.interact(rect, egui::Id::unique(("place of the media", &place)), if own.is_some() { Sense::click_and_drag() } else { Sense::click() });
    let count = st.media.places.count(&place);
    let (current, hot) = (st.media.places.at == place, resp.hovered());
    let files = files_over(&ctx, rect) && place.takes(&st.doc.project, &Held::Media(Vec::new()));
    let holding = held(&ctx).filter(|h| resp.contains_pointer() && place.takes(&st.doc.project, h));
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, theme::ROUND, if current { theme::CHOSEN } else if hot { theme::RAISED } else { Color32::TRANSPARENT });
    if holding.is_some() || files {
        theme::tile_outline(&painter, rect, false, true);
    }
    let color = if current || hot { theme::BRIGHT } else { theme::TEXT };
    let mut x = rect.left() + 4.0 + STEP * depth as f32;
    let arrow = closed.map(|c| {
        let r = Rect::from_min_size(pos2(x - 4.0, rect.top()), vec2(15.0, rect.height()));
        painter.text(r.center(), Align2::CENTER_CENTER, if c { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN }, theme::font(10.0), if current { theme::BRIGHT } else { theme::DIM });
        r
    });
    if matches!(place, Place::Folder(_)) {
        x += 10.0;
    }
    match &place {
        Place::Color(c) => square(&painter, pos2(x + 8.0, rect.center().y), *c),
        _ => {
            let tint = if place == Place::Offline && !current { theme::BAD } else if current { theme::BRIGHT } else { theme::DIM };
            painter.text(pos2(x + 8.0, rect.center().y), Align2::CENTER_CENTER, place.icon(&st.doc.project), theme::font(theme::BODY), tint);
        }
    }
    x += 20.0;
    let number = painter.layout_no_wrap(count.to_string(), theme::digits(theme::SMALL), if current { theme::BRIGHT } else { theme::FAINT });
    let end = rect.right() - 5.0 - number.size().x;
    let name = place.name(&st.doc.project);

    if let Some(n) = st.media.places.naming.as_mut().filter(|n| n.place == place) {
        let field = Rect::from_min_max(pos2(x - 3.0, rect.top() + 1.0), pos2(rect.right() - 2.0, rect.bottom() - 1.0));
        let field = ui.put(field, egui::TextEdit::singleline(&mut n.text).font(theme::font(theme::BODY)).margin(vec2(3.0, 0.0)));
        if !n.focused {
            n.focused = true;
            field.request_focus();
            theme::choose_all(ui, field.id, &n.text);
        } else if field.lost_focus() {
            let text = n.text.trim().to_owned();
            st.media.places.naming = None;
            if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && text != name {
                rename(st, &place, &text);
            }
        }
        return;
    }
    painter.galley(pos2(end, rect.center().y - number.size().y / 2.0), number, theme::FAINT);
    let text = theme::cut(&painter, &name, theme::font(theme::BODY), color, end - 5.0 - x);
    let cut = text.elided;
    painter.galley(pos2(x, rect.center().y - text.size().y / 2.0), text, color);

    if let Some(h) = holding.filter(|_| released(&ctx)) {
        match (h, own) {
            (Held::Media(media), _) => join(st, &media, &place),
            (Held::Folder(id), to) => drop(st.doc.edit(n_("Move a folder of media"), |p| folders::move_to(p, id, to))),
        }
        return;
    }
    if let Some(id) = own.filter(|id| resp.dragged() && folders::is_plain(&st.doc.project, *id)) {
        resp.dnd_set_drag_payload(HeldFolder(id));
        crate::media_ui::drag_label(&ctx, &icons::with(icons::FOLDER, &name));
        return;
    }
    let on_arrow = resp.interact_pointer_pos().is_some_and(|p| arrow.is_some_and(|r| r.contains(p)));
    if let Some(id) = own.filter(|_| resp.clicked() && on_arrow) {
        if !st.doc.view.closed.remove(&id) {
            st.doc.view.closed.insert(id);
        }
    } else if resp.double_clicked() && own.is_some() {
        change(st, &place, &name);
    } else if resp.clicked() {
        go(st, place.clone());
    }
    resp.context_menu(|ui| menu(ui, st, &place, &name));
    let tip = match own.and_then(|id| folders::get(&st.doc.project, id)?.rules.as_ref()) {
        Some(rules) => format!("{name}\n{}", rules.says(&st.doc.project)),
        None if cut => name,
        None => return,
    };
    if !resp.dragged() && held(&ctx).is_none() {
        resp.on_hover_text(tip);
    }
}

/// What a double-click does: the name of a folder, the rules of one that fills itself.
fn change(st: &mut State, place: &Place, name: &str) {
    if let Place::Folder(id) = place {
        if let Some(MediaFolder { rules: Some(rules), name, .. }) = folders::get(&st.doc.project, *id) {
            st.media.places.editing = Some(Editing { id: Some(*id), name: name.clone(), rules: rules.clone() });
            return;
        }
    }
    if matches!(place, Place::Folder(_) | Place::Tag(_)) {
        st.media.places.naming = Some(Naming { place: place.clone(), text: name.to_owned(), focused: false });
    }
}

fn rename(st: &mut State, place: &Place, name: &str) {
    match place {
        Place::Folder(id) if !name.is_empty() || !folders::is_plain(&st.doc.project, *id) => {
            st.doc.edit(n_("Rename a folder of media"), |p| {
                if let Some(f) = folders::get_mut(p, *id) {
                    f.name = name.to_owned();
                }
            });
        }
        Place::Tag(tag) => {
            // A comma would make two of it.
            let Some(name) = folders::typed(name).into_iter().next() else { return };
            st.doc.edit(n_("Rename a tag"), |p| folders::rename_tag(p, tag, &name));
            if st.media.places.at == *place {
                st.media.places.at = Place::Tag(name);
            }
        }
        _ => {}
    }
}

/// A new folder with these media in it, named at once.
pub fn create(st: &mut State, parent: Option<Id>, media: &[Id]) {
    let name = folders::free_name(&st.doc.project, parent);
    let mut id = None;
    st.doc.edit(n_("New folder of media"), |p| {
        let new = folders::add(p, &name, parent);
        if !media.is_empty() {
            folders::put(p, media, Some(new));
        }
        id = Some(new);
    });
    let Some(id) = id else { return };
    if let Some(parent) = parent {
        st.doc.view.closed.remove(&parent);
    }
    st.media.places.naming = Some(Naming { place: Place::Folder(id), text: name, focused: false });
    // Its name is typed in the list.
    st.media.places.drawer = true;
}

fn menu(ui: &mut egui::Ui, st: &mut State, place: &Place, name: &str) {
    let said = |ui: &mut egui::Ui, text: &str| {
        let clicked = ui.button(text).clicked();
        if clicked {
            ui.close();
        }
        clicked
    };
    if said(ui, tr!("Select all its media")) {
        go(st, place.clone());
        st.media.picked = shown(st, |_, _| true).into_iter().map(|(m, _)| Item::Media(m.id)).collect();
        st.selected_media = st.media.picked.last().and_then(|i| if let Item::Media(id) = i { Some(*id) } else { None });
        st.selection.clear();
    }
    match place {
        Place::Folder(id) => {
            let id = *id;
            ui.separator();
            match folders::get(&st.doc.project, id).map(|f| f.rules.clone()) {
                Some(None) => {
                    if said(ui, tr!("New folder inside")) {
                        create(st, Some(id), &[]);
                    }
                    if folders::get(&st.doc.project, id).is_some_and(|f| f.parent.is_some()) && said(ui, tr!("Take it out of the folder it is in")) {
                        st.doc.edit(n_("Move a folder of media"), |p| folders::move_to(p, id, None));
                    }
                    if said(ui, tr!("Rename")) {
                        change(st, place, name);
                    }
                }
                Some(Some(rules)) => {
                    if said(ui, tr!("Its name and its rules…")) {
                        change(st, place, name);
                    }
                    let kept = st.media.places.kept.has(name);
                    let text = if kept { tr!("Offer it no more in my other projects") } else { tr!("Offer it in my other projects") };
                    if ui.button(text).on_hover_text(tr!("Where a new automatic folder is made")).clicked() {
                        st.media.places.kept.set(name, (!kept).then_some(&rules));
                        ui.close();
                    }
                }
                None => {}
            }
            ui.separator();
            if ui.button(icons::with(icons::TRASH, tr!("Delete this folder"))).on_hover_text(tr!("Its media stay in the project")).clicked() {
                st.doc.edit(n_("Delete a folder of media"), |p| folders::remove(p, id));
                ui.close();
            }
        }
        Place::Tag(tag) => {
            ui.separator();
            if said(ui, tr!("Rename")) {
                change(st, place, name);
            }
            if said(ui, &icons::with(icons::TRASH, tr!("Take this tag off all the media"))) {
                st.doc.edit(n_("Delete a tag"), |p| {
                    let all: Vec<Id> = p.media.iter().map(|m| m.id).collect();
                    folders::set_tag(p, &all, tag, false);
                });
            }
        }
        _ => {}
    }
}

/// Once the panel is drawn: nothing is held any more, and the list that came for it goes.
pub fn settle(ctx: &egui::Context, st: &mut State) {
    if st.media.places.for_drop && held(ctx).is_none() && ctx.input(|i| i.raw.hovered_files.is_empty()) {
        st.media.places.close_drawer();
    }
}

// ---- Folders that fill themselves ---------------------------------------------------------------

/// Some that are often wanted.
fn examples() -> [(&'static str, Rules); 6] {
    [
        (n_("Slow motion"), Rules::all_of([Rule::new(Test::Rate { fps: 120.0 })])),
        (n_("Last 7 days"), Rules::all_of([Rule::new(Test::Recent { days: 7 })])),
        (n_("Long recordings"), Rules::all_of([Rule::new(Test::Type { is: Type::Videos }), Rule::new(Test::Length { seconds: 600.0 })])),
        (n_("Vertical videos"), Rules::all_of([Rule::new(Test::Type { is: Type::Videos }), Rule::new(Test::Tall)])),
        (n_("Videos without sound"), Rules::all_of([Rule::new(Test::Type { is: Type::Videos }), Rule::no(Test::Sound)])),
        (n_("With a note"), Rules::all_of([Rule::new(Test::Note)])),
    ]
}

fn automatic_menu(ui: &mut egui::Ui, st: &mut State) {
    if ui.button(tr!("New automatic folder…")).clicked() {
        let from = st.media.places.at.rules(&st.doc.project);
        let list = if from.is_empty() { vec![Rule::new(Test::Rate { fps: 120.0 })] } else { from };
        st.media.places.editing = Some(Editing { id: None, name: String::new(), rules: Rules { any: false, list } });
        ui.close();
    }
    let mut made = None;
    let mut offer = |ui: &mut egui::Ui, p: &Project, name: &str, rules: &Rules| {
        if ui.button(name).on_hover_text(rules.says(p)).clicked() {
            made = Some((name.to_owned(), rules.clone()));
            ui.close();
        }
    };
    let own = st.media.places.kept.all();
    if !own.is_empty() {
        ui.separator();
        ui.label(theme::note(trc("folders", "Yours")));
        own.iter().for_each(|f| offer(ui, &st.doc.project, &f.name, f.rules.as_ref().unwrap_or(&Rules::default())));
    }
    ui.separator();
    ui.label(theme::note(trc("folders", "Ready-made")));
    examples().iter().for_each(|(name, rules)| offer(ui, &st.doc.project, tr(name), rules));
    if let Some((name, rules)) = made {
        make(st, &name, rules);
    }
}

fn make(st: &mut State, name: &str, rules: Rules) {
    let mut id = None;
    st.doc.edit(n_("New automatic folder"), |p| id = Some(folders::add_automatic(p, name, rules)));
    if let Some(id) = id {
        go(st, Place::Folder(id));
    }
}

/// The search becomes a folder: what answers it from now on goes in by itself.
pub fn keep_search(st: &mut State, text: &str) {
    let text = text.trim();
    let words = Rule::new(Test::Words { text: text.to_owned() });
    let list = std::iter::once(words).chain(st.media.places.at.rules(&st.doc.project));
    make(st, text, Rules::all_of(list));
    st.status = tr!("The folder “{name}” fills itself with what this search finds, now and later", name = text);
}

/// The window where the rules of a folder are set.
pub fn window(st: &mut State, ctx: &egui::Context) {
    let Some(mut e) = st.media.places.editing.take() else { return };
    follow(st);
    let new = e.id.is_none();
    let (mut closed, mut ready) = (false, false);
    let title = if new { tr!("New automatic folder") } else { tr!("Automatic folder") };
    let place = ctx.viewport_rect().lerp_inside(vec2(0.5, 0.36));
    egui::Window::new(title).id(egui::Id::unique("rules of a folder")).title_bar(false).resizable(false).pivot(Align2::CENTER_CENTER).default_pos(place).show(ctx, |ui| {
        ui.set_width(520.0);
        closed = theme::window_head(ui, icons::FOLDER_AUTO, title, true);
        theme::row(ui, tr!("Name"), "", |ui| {
            let hint = RichText::new(e.rules.says(&st.doc.project)).color(theme::FAINT);
            ui.add(egui::TextEdit::singleline(&mut e.name).hint_text(hint).desired_width(ui.available_width()));
        });
        theme::row(ui, tr!("It holds"), "", |ui| {
            theme::choice(ui, &mut e.rules.any, &[(false, tr!("what matches all the rules"), ""), (true, tr!("what matches at least one"), "")]);
        });
        ui.add_space(4.0);
        let mut away = None;
        for (i, rule) in e.rules.list.iter_mut().enumerate() {
            ui.push_id(i, |ui| ui.horizontal(|ui| {
                rule_ui(ui, &st.doc.project, rule);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::tool(ui, icons::CLOSE, tr!("Remove this rule")).clicked() {
                        away = Some(i);
                    }
                });
            }));
        }
        if let Some(i) = away {
            e.rules.list.remove(i);
        }
        if ui.button(icons::with(icons::PLUS, tr!("Add a rule"))).clicked() {
            // One that is not there yet.
            let there: Vec<&str> = e.rules.list.iter().map(|r| r.test.about()).collect();
            let next = [Test::Type { is: Type::Videos }, Test::Used, Test::Words { text: String::new() }].into_iter().find(|t| !there.contains(&t.about()));
            let next = next.unwrap_or(Test::Tag { tag: String::new() });
            e.rules.list.push(Rule { not: next == Test::Used, test: next });
        }
        let asked = e.rules.ask(SystemTime::now());
        let n = st.media.places.census.iter().flat_map(|c| &c.facts).filter(|f| asked.of(f)).count();
        closed |= ui.input(|i| i.key_pressed(egui::Key::Escape));
        theme::buttons(ui, |ui| {
            ready = theme::main_button(ui, !e.rules.list.is_empty(), if new { tr!("Create") } else { tr!("Apply") }).clicked();
            closed |= theme::other_button(ui, tr!("Cancel")).clicked();
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.label(theme::note(trn!("{n} media matches now", "{n} media match now", n)));
            });
        });
    });
    match e.id {
        _ if closed && !ready => {}
        _ if !ready => st.media.places.editing = Some(e),
        None => make(st, e.name.trim(), e.rules),
        Some(id) => {
            let Editing { name, rules, .. } = e;
            let same = folders::get(&st.doc.project, id).is_none_or(|f| f.name == name.trim() && f.rules.as_ref() == Some(&rules));
            if !same {
                st.doc.edit(n_("Rules of a folder"), |p| {
                    if let Some(f) = folders::get_mut(p, id) {
                        (f.name, f.rules) = (name.trim().to_owned(), Some(rules));
                    }
                });
            }
            go(st, Place::Folder(id));
        }
    }
}

/// What is asked, how, and of what.
fn rule_ui(ui: &mut egui::Ui, p: &Project, rule: &mut Rule) {
    theme::combo("about").width(146.0).height(420.0).selected_text(rule.test.about()).show_ui(ui, |ui| {
        for test in Test::all() {
            let on = test.about() == rule.test.about();
            if ui.selectable_label(on, test.about()).clicked() && !on {
                let test = match test {
                    // The first one there is.
                    Test::Within { .. } => Test::Within { folder: folders::tree(p).first().map_or(Id(0), |(_, f)| f.id) },
                    other => other,
                };
                *rule = Rule::new(test);
            }
        }
    });
    let ways = rule.test.ways();
    theme::combo("way").width(116.0).selected_text(ways[usize::from(rule.not)]).show_ui(ui, |ui| {
        for (not, text) in [false, true].into_iter().zip(ways) {
            ui.selectable_value(&mut rule.not, not, text);
        }
    });
    let room = ui.available_width() - 36.0;
    match &mut rule.test {
        Test::Words { text } | Test::Said { text } | Test::Path { text } => {
            ui.add(egui::TextEdit::singleline(text).desired_width(room));
        }
        Test::Tag { tag } => {
            let known = folders::tags(p);
            let room = if known.is_empty() { room } else { room - 30.0 };
            ui.add(egui::TextEdit::singleline(tag).desired_width(room));
            if !known.is_empty() {
                theme::menu(ui, icons::TAG, tr!("The tags in use"), |ui| {
                    for (t, _) in known {
                        if ui.button(&t).clicked() {
                            *tag = t;
                            ui.close();
                        }
                    }
                });
            }
        }
        Test::Type { is } => {
            theme::combo("type").width(room.min(150.0)).selected_text(is.name()).show_ui(ui, |ui| {
                for t in Type::ALL {
                    ui.selectable_value(is, t, t.name());
                }
            });
        }
        Test::Color { color } => {
            if let Some(c) = labels_ui::colors(ui, Some(*color)) {
                *color = c;
            }
        }
        Test::Within { folder } => {
            let tree = folders::tree(p);
            if tree.is_empty() {
                ui.label(theme::note(tr!("There is no folder yet")));
                return;
            }
            let name = folders::get(p, *folder).map_or(String::new(), |f| f.name.clone());
            theme::combo("within").width(room.min(190.0)).height(320.0).selected_text(name).show_ui(ui, |ui| {
                for (depth, f) in tree {
                    ui.selectable_value(folder, f.id, format!("{}{}", "    ".repeat(depth), f.name));
                }
            });
        }
        Test::Rate { fps } => {
            ui.add(egui::DragValue::new(fps).range(1.0..=100_000.0).speed(1.0).max_decimals(2));
            ui.label(tr!("fps"));
        }
        Test::Size { lines } => {
            let name = |n: u32| match n {
                2160 => "2160p (4K)".to_owned(),
                4320 => "4320p (8K)".to_owned(),
                n => format!("{n}p"),
            };
            theme::combo("size").width(120.0).selected_text(name(*lines)).show_ui(ui, |ui| {
                for n in [480, 720, 1080, 1440, 2160, 4320] {
                    ui.selectable_value(lines, n, name(n));
                }
            });
        }
        Test::Length { seconds } => {
            let shown = |v: f64, _: std::ops::RangeInclusive<usize>| folders::span(v);
            ui.add(egui::DragValue::new(seconds).range(1.0..=360_000.0).speed(1.0).custom_formatter(shown).custom_parser(typed_length)).on_hover_text(tr!("In seconds, or minutes and seconds: 1:30"));
        }
        Test::Recent { days } => {
            let shown = |v: f64, _: std::ops::RangeInclusive<usize>| trn!("{n} day", "{n} days", v as u32);
            let digits = |t: &str| t.chars().filter(char::is_ascii_digit).collect::<String>().parse().ok();
            ui.add(egui::DragValue::new(days).range(1..=3650).speed(0.2).custom_formatter(shown).custom_parser(digits));
        }
        Test::Note | Test::Used | Test::Tall | Test::Sound | Test::Parts => {}
    }
}

/// "90", "90 s" or "1:30".
fn typed_length(text: &str) -> Option<f64> {
    let clean: String = text.chars().filter(|c| c.is_ascii_digit() || matches!(c, ':' | '.' | ',')).collect();
    clean.split(':').try_fold(0.0, |all, part| Some(all * 60.0 + rveg_core::i18n::parse_decimal(part)?))
}

// ---- For captures -------------------------------------------------------------------------------

/// For the robot: something done to the labels and the folders of a few media, by a number.
pub fn anything(st: &mut State, n: usize) {
    let some: Vec<Id> = st.doc.project.media.iter().enumerate().filter(|(i, _)| (n >> (i % 16)) & 3 == 0).map(|(_, m)| m.id).collect();
    let all: Vec<Id> = st.doc.project.media_folders.iter().map(|f| f.id).collect();
    let one = all.get((n >> 8) % all.len().max(1)).copied();
    let word = ["ace", "Été", "round 3", "a, b ,, c", ""][n % 5];
    match (n >> 4) % 9 {
        0 => labels_ui::apply(st, &some, Label::Color(MarkerColor::ALL.get(n % 9).copied())),
        1 => labels_ui::apply(st, &some, Label::Tag(word.to_owned(), n % 3 > 0)),
        2 => labels_ui::apply(st, &some, Label::Note),
        3 => create(st, one, &some),
        4 => labels_ui::apply(st, &some, Label::Folder(one)),
        5 => drop(st.doc.edit("Move", |p| one.into_iter().for_each(|id| folders::move_to(p, id, all.get(n % (all.len() + 1)).copied())))),
        6 => {
            let all = Test::all();
            let list = [n % 16, (n >> 5) % 16].map(|i| Rule { not: n % 2 == 0, test: all[i].clone() });
            make(st, word, Rules { any: n % 3 == 0, list: list.into() });
        }
        7 => keep_search(st, word),
        _ => go(st, one.map_or(Place::Unused, Place::Folder)),
    }
}

/// Words of `RUSTYVEG_SETUP` (`_` for a space): `mlabels:MEDIA=COLOR=TAGS=FOLDER=NOTE` (what the media of
/// these numbers get: `mlabels:0+1=red=ace+round_3=Day_1/Best=`), `mrules:N` (the N-th ready-made folder;
/// `mrules:open`, the window for a new one; `mrules:edit`, for the one shown), `mplace:` (`N`, one of those
/// always there; `loose`, `folder/NAME`, `tag/NAME`, `color/NAME`), `mlist` (the list over the tiles),
/// `mcolumn:0` (no list beside them).
pub fn setup(st: &mut State, word: &str, text: &str) {
    let text = text.replace('_', " ");
    let p = &st.doc.project;
    let color = |name: &str| MarkerColor::ALL.into_iter().find(|c| format!("{c:?}").eq_ignore_ascii_case(name));
    match word {
        "mlabels" => {
            let mut parts = text.split('=');
            let mut next = || parts.next().unwrap_or("").to_owned();
            let (media, paint, tags, path, note) = (next(), next(), next(), next(), next());
            let media: Vec<Id> = media.split('+').filter_map(|n| p.media.get(n.parse::<usize>().ok()?)).map(|m| m.id).collect();
            st.doc.edit("Labels", |p| {
                if let Some(c) = color(&paint) {
                    labels_ui::paint(p, &media, Some(c));
                }
                tags.split('+').filter(|t| !t.is_empty()).for_each(|t| folders::set_tag(p, &media, t, true));
                let names: Vec<String> = path.split('/').filter(|n| !n.is_empty()).map(str::to_owned).collect();
                if let Some(folder) = folders::along(p, None, &names) {
                    folders::put(p, &media, Some(folder));
                }
                if !note.is_empty() {
                    p.media.iter_mut().filter(|m| media.contains(&m.id)).for_each(|m| m.note = note.clone());
                }
            });
        }
        "mrules" => match text.parse::<usize>() {
            Ok(n) => {
                let (name, rules) = examples()[n.min(5)].clone();
                make(st, tr(name), rules);
            }
            _ if text == "edit" => change(st, &st.media.places.at.clone(), ""),
            _ => {
                let rules = Rules::all_of([Rule::new(Test::Rate { fps: 120.0 }), Rule::no(Test::Used)]);
                st.media.places.editing = Some(Editing { id: None, name: String::new(), rules });
            }
        },
        "mplace" => {
            let (kind, name) = text.split_once('/').unwrap_or((&text, ""));
            let place = match kind {
                "loose" => Some(Place::Loose),
                "folder" => p.media_folders.iter().find(|f| f.title(p) == name).map(|f| Place::Folder(f.id)),
                "tag" => Some(Place::Tag(name.to_owned())),
                "color" => color(name).map(Place::Color),
                n => n.parse::<usize>().ok().and_then(|n| Place::FIXED.get(n)).cloned(),
            };
            go(st, place.unwrap_or_default());
        }
        "mlist" => st.media.places.drawer = true,
        _ => st.media.places.no_column = text == "0",
    }
}

// ---- Those of the user, for every project -------------------------------------------------------

#[derive(Default)]
struct Kept {
    loaded: bool,
    list: Vec<MediaFolder>,
}

impl Kept {
    fn load(&mut self) {
        if !std::mem::replace(&mut self.loaded, true)
            && let Some(text) = user_file::read(FILE)
        {
            self.list = read(&text);
        }
    }

    fn all(&mut self) -> Vec<MediaFolder> {
        self.load();
        self.list.clone()
    }

    fn has(&mut self, name: &str) -> bool {
        self.load();
        self.list.iter().any(|f| f.name == name)
    }

    fn set(&mut self, name: &str, rules: Option<&Rules>) {
        self.load();
        self.list.retain(|f| f.name != name);
        if let Some(rules) = rules {
            self.list.push(MediaFolder { id: Id(0), name: name.to_owned(), parent: None, rules: Some(rules.abroad()) });
            self.list.sort_by(|a, b| folders::by_name(&a.name, &b.name));
        }
        user_file::save(FILE, &serde_json::to_string_pretty(&self.list).unwrap_or_default());
    }
}

/// Those that are not such folders are left out.
fn read(text: &str) -> Vec<MediaFolder> {
    let all = serde_json::from_str::<Vec<serde_json::Value>>(text).unwrap_or_default();
    all.into_iter().filter_map(|v| serde_json::from_value::<MediaFolder>(v).ok()).filter(|f| f.rules.is_some() && !f.name.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use rveg_engine::pieces::Piece;
    use rveg_engine::{Document, MediaSource, ProjectSettings};

    use super::*;

    /// Three sounds and a timeline of one clip, in the panel `width` wide.
    struct Bench {
        ctx: egui::Context,
        st: State,
        ids: Vec<Id>,
        size: egui::Vec2,
    }

    impl Bench {
        fn new(width: f32) -> Bench {
            let mut p = Project::new(ProjectSettings::default());
            let generator = rveg_audio::sounds::library()[0].generator.clone();
            let ids = ["Clip 10", "Clip 2", "Song"].map(|n| p.add_media(n, MediaSource::AudioGenerator { generator: generator.clone() })).to_vec();
            let mut st = State::new(Document::new(p));
            st.sync_runtime();
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let mut b = Bench { ctx, st, ids, size: vec2(width, 700.0) };
            (0..3).for_each(|_| b.frame(vec![]));
            b
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)), events, ..Default::default() };
            let st = &mut self.st;
            let _ = self.ctx.clone().run_ui(input, |ui| {
                crate::media_ui::show(ui, st);
                window(st, ui.ctx());
                labels_ui::window(st, ui.ctx());
            });
        }

        fn at(&self, place: &Place) -> Pos2 {
            self.st.media.places.areas.1.iter().find(|(_, p)| p == place).unwrap_or_else(|| panic!("{place:?} is not in the list")).0.center()
        }

        fn tile(&self, id: Id) -> Pos2 {
            self.ctx.read_response(egui::Id::unique(("media tile", Item::Media(id)))).expect("its tile").rect.center()
        }

        fn button(&mut self, pos: Pos2, button: egui::PointerButton, pressed: bool) {
            self.frame(vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() }]);
        }

        fn click(&mut self, p: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(p)]);
            self.button(p, egui::PointerButton::Primary, true);
            self.button(p, egui::PointerButton::Primary, false);
            self.frame(vec![]);
        }

        fn drag(&mut self, from: Pos2, to: impl FnOnce(&Bench) -> Pos2) {
            self.button(from, egui::PointerButton::Primary, true);
            self.frame(vec![egui::Event::PointerMoved(from + vec2(12.0, 0.0))]);
            let to = to(self);
            self.frame(vec![egui::Event::PointerMoved(to)]);
            self.frame(vec![]);
            self.button(to, egui::PointerButton::Primary, false);
            self.frame(vec![]);
        }

        fn folder(&self, id: Id) -> Option<Id> {
            self.st.doc.project.media_item(id).unwrap().folder
        }

        fn shown(&self) -> Vec<Id> {
            shown(&self.st, |_, _| true).iter().map(|(m, _)| m.id).collect()
        }
    }

    #[test]
    fn media_are_dragged_into_a_folder_and_folders_into_one_another() {
        let mut b = Bench::new(700.0);
        let mut made = Vec::new();
        b.st.doc.edit("Folders", |p| made = ["A", "B"].map(|n| folders::add(p, n, None)).to_vec());
        let (a, c) = (Place::Folder(made[0]), Place::Folder(made[1]));
        (0..2).for_each(|_| b.frame(vec![]));
        let from = b.tile(b.ids[2]);
        b.drag(from, |b| b.at(&a));
        assert_eq!((b.folder(b.ids[2]), b.folder(b.ids[0])), (Some(made[0]), None));
        assert_eq!(b.st.doc.undo().as_deref(), Some("Put media in a folder"), "one step");
        b.st.doc.redo();
        let from = b.at(&c);
        b.drag(from, |b| b.at(&a));
        assert_eq!(folders::get(&b.st.doc.project, made[1]).unwrap().parent, Some(made[0]));
        // Not in itself; and out again, on the title.
        let from = b.at(&a);
        b.drag(from, |b| b.at(&c));
        assert_eq!(folders::get(&b.st.doc.project, made[0]).unwrap().parent, None);
        let from = b.at(&c);
        b.drag(from, |b| b.at(&a) - vec2(0.0, theme::ROW));
        assert_eq!(folders::get(&b.st.doc.project, made[1]).unwrap().parent, None);
        // A click shows what is in it.
        let at = b.at(&a);
        b.click(at);
        assert_eq!((b.st.media.places.at(), b.shown()), (&a, vec![b.ids[2]]));
    }

    #[test]
    fn a_narrow_panel_shows_the_list_for_the_time_of_a_choice() {
        let mut b = Bench::new(320.0);
        let mut made = None;
        b.st.doc.edit("Folder", |p| made = Some(folders::add(p, "A", None)));
        let a = Place::Folder(made.unwrap());
        b.frame(vec![]);
        assert!(b.st.media.places.areas.1.is_empty() && !b.st.media.places.is_drawer());
        // Held over the button, the list comes; dropped on a folder, it goes.
        let button = pos2(280.0, 44.0);
        let from = b.tile(b.ids[1]);
        b.button(from, egui::PointerButton::Primary, true);
        for p in [from + vec2(12.0, 0.0), button, button] {
            b.frame(vec![egui::Event::PointerMoved(p)]);
        }
        b.frame(vec![]);
        assert!(b.st.media.places.is_drawer());
        let to = b.at(&a);
        b.frame(vec![egui::Event::PointerMoved(to)]);
        b.button(to, egui::PointerButton::Primary, false);
        b.frame(vec![]);
        assert_eq!((b.folder(b.ids[1]), b.st.media.places.is_drawer()), (made, false));
        // Clicked: it stays until something is chosen.
        b.click(button);
        assert!(b.st.media.places.is_drawer());
        let at = b.at(&a);
        b.click(at);
        assert_eq!((b.st.media.places.at(), b.st.media.places.is_drawer(), b.shown()), (&a, false, vec![b.ids[1]]));
    }

    #[test]
    fn what_joins_the_project_is_put_where_one_is_and_can_be_seen() {
        let mut b = Bench::new(700.0);
        let ids = b.ids.clone();
        let names = |s: &str| s.split('/').filter(|n| !n.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        let p = &mut b.st.doc.project;
        let day = folders::add(p, "Day", None);
        let other = folders::add(p, "Other", None);
        folders::put(p, &[ids[2]], Some(other));
        let home = Place::Folder(day);
        // The folders of the disk are made in the one that is shown; what is put elsewhere already stays.
        settle_new(p, &[(ids[0], names("")), (ids[1], names("Rushs/Cam A")), (ids[2], names("Rushs"))], Some(&home), None);
        let path = |p: &Project, id: Id| {
            let mut at = p.media_item(id).unwrap().folder;
            let mut out = Vec::new();
            while let Some(f) = at.and_then(|id| folders::get(p, id)) {
                out.insert(0, f.name.clone());
                at = f.parent;
            }
            out.join("/")
        };
        assert_eq!(ids.iter().map(|id| path(p, *id)).collect::<Vec<_>>(), ["Day", "Day/Rushs/Cam A", "Other"]);
        // Dropped on one, it moves there; on a tag, it gets it.
        settle_new(p, &[(ids[2], names(""))], None, Some(&home));
        settle_new(p, &[(ids[2], names(""))], Some(&home), Some(&Place::Tag("ace".into())));
        assert_eq!((path(p, ids[2]).as_str(), p.media_item(ids[2]).unwrap().tags.clone()), ("Day", vec!["ace".to_owned()]));
        b.st.doc.checkpoint("Import");
        // Shown where one is if it is there, among all the media otherwise.
        go(&mut b.st, home.clone());
        make_visible(&mut b.st, &ids);
        assert_eq!(b.st.media.places.at(), &home);
        go(&mut b.st, Place::Folder(other));
        crate::media_ui::show_new(&mut b.st, &ids[..1]);
        assert_eq!((b.st.media.places.at(), b.st.media.picked.len()), (&Place::All, 1));
    }

    #[test]
    fn a_place_that_goes_away_leaves_one_among_all_the_media() {
        let mut b = Bench::new(700.0);
        let ids = b.ids.clone();
        labels_ui::apply(&mut b.st, &ids[..2], Label::Tag("ace, Été".into(), true));
        labels_ui::apply(&mut b.st, &ids[..1], Label::Color(Some(MarkerColor::Pink)));
        for place in [Place::Tag("Été".into()), Place::Color(MarkerColor::Pink)] {
            go(&mut b.st, place.clone());
            b.frame(vec![]);
            assert_eq!(b.st.media.places.at(), &place);
        }
        // What is picked is not taken along where it is out of sight.
        b.st.media.picked = vec![Item::Media(ids[0])];
        go(&mut b.st, Place::Tag("Été".into()));
        assert!(b.st.media.picked.is_empty());
        // Another name: one stays there.
        rename(&mut b.st, &Place::Tag("Été".into()), "Summer");
        b.frame(vec![]);
        assert_eq!((b.st.media.places.at(), b.shown().len()), (&Place::Tag("Summer".into()), 2));
        b.st.doc.undo();
        b.frame(vec![]);
        assert_eq!(b.st.media.places.at(), &Place::All);
        // Not used: a clip more, and it is gone from there.
        go(&mut b.st, Place::Unused);
        b.frame(vec![]);
        assert_eq!(b.shown().len(), 3);
        crate::media_ui::place(&mut b.st, &[Piece::whole(ids[0])], crate::media_ui::Where::Cursor);
        b.frame(vec![]);
        assert_eq!(b.shown(), ids[1..]);
    }

    #[test]
    fn a_search_is_kept_as_a_folder_that_fills_itself() {
        let mut b = Bench::new(700.0);
        let ids = b.ids.clone();
        labels_ui::apply(&mut b.st, &ids[..1], Label::Tag("ace".into(), true));
        go(&mut b.st, Place::Tag("ace".into()));
        keep_search(&mut b.st, " CLIP ");
        b.frame(vec![]);
        assert_eq!(b.shown(), ids[..1], "what it is searched in counts");
        labels_ui::apply(&mut b.st, &ids[1..], Label::Tag("ace".into(), true));
        b.frame(vec![]);
        assert_eq!(b.shown(), ids[..2], "and what comes later");
        // Its rules in their window; the name is that of the search.
        let Place::Folder(id) = b.st.media.places.at().clone() else { panic!("a folder") };
        change(&mut b.st, &Place::Folder(id), "");
        (0..2).for_each(|_| b.frame(vec![]));
        let e = b.st.media.places.editing.as_ref().expect("the window");
        assert_eq!((e.name.as_str(), e.rules.list.len()), ("CLIP", 2));
    }

    #[test]
    fn folders_for_every_project_are_read_with_care() {
        let mut kept = Kept::default();
        let rules = Rules::all_of([Rule::new(Test::Within { folder: Id(4) }), Rule::new(Test::Tall)]);
        kept.set("Mine", Some(&rules));
        kept.set("clip 10", Some(&rules));
        kept.set("Clip 2", Some(&rules));
        assert_eq!(kept.all().iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Clip 2", "clip 10", "Mine"]);
        assert_eq!(kept.all()[0].rules.as_ref().unwrap().list.len(), 1, "a folder of this project means nothing elsewhere");
        let text = serde_json::to_string(&kept.list).unwrap();
        assert_eq!(read(&text), kept.list);
        kept.set("Mine", None);
        assert!(!kept.has("Mine") && kept.has("Clip 2"));
        assert_eq!(read(&text.replacen("\"name\":\"Clip 2\"", "\"name\":5", 1)).len(), 2);
        assert!(read("nonsense").is_empty() && read("{}").is_empty());
        assert_eq!([typed_length("90"), typed_length("1:30"), typed_length("1:00:05"), typed_length("x")], [Some(90.0), Some(90.0), Some(3605.0), None]);
    }
}
