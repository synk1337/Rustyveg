//! Panel layout: tabs that you arrange wherever you want.
//!
//! Two columns, left and right of the preview, made of stacked tab groups (the boundary between
//! two groups can be dragged), and as many **windows of their own** as wanted, for the other screens:
//! each is a column of groups too. A tab is **dragged by its title**:
//! - onto the bar or the middle of a group: it joins that group;
//! - onto the top or bottom of a group: new group above or below;
//! - onto the left or right edge of the preview: it docks into that column;
//! - anywhere else, on any screen: it becomes a window.
//!
//! The button at the end of the tabs does the same for the one in front, and puts it back in its
//! place. Right-click on a tab: the same choices as a menu, the other screens (which it fills), and
//! "Close"; the "Window" menu reopens what was closed and offers ready-made layouts ([`Preset`]). A
//! panel that is reopened comes back where its window was. The preview and the timeline stay in the
//! center. The layout is saved and restored at the next launch. (`windows`: what the system and the
//! keyboard need for that.)

use std::path::PathBuf;

use eframe::egui::{self, Align2, Color32, CursorIcon, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, ViewportBuilder, ViewportClass, ViewportCommand, ViewportId, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::tr;

use crate::icons;
use crate::keys::Cmd;
use crate::theme::{self, ACCENT};
use crate::windows::{self, Beside, Handle, Relay, Spot};

/// A panel of the interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Tab {
    Media,
    Effects,
    Transitions,
    AudioFx,
    Sounds,
    Properties,
    Mixer,
    PanCrop,
    Fx,
    Project,
    Color,
    Scopes,
    Gallery,
    Text,
    Highlights,
    Templates,
    Flare,
    Markers,
    Curves,
}

impl Tab {
    pub const ALL: [Tab; 19] = [Tab::Media, Tab::Text, Tab::Highlights, Tab::Templates, Tab::Sounds, Tab::Effects, Tab::Transitions, Tab::AudioFx, Tab::Mixer, Tab::Properties, Tab::Fx, Tab::Flare, Tab::PanCrop, Tab::Curves, Tab::Color, Tab::Scopes, Tab::Gallery, Tab::Markers, Tab::Project];

    pub fn title(self) -> &'static str {
        tr(match self {
            Tab::Media => n_("Project media"),
            Tab::Effects => n_("Video FX"),
            Tab::Transitions => n_("Transitions"),
            Tab::AudioFx => n_("Audio FX"),
            Tab::Sounds => n_("Sound effects"),
            Tab::Properties => n_("Properties"),
            Tab::Mixer => n_("Mixer"),
            Tab::PanCrop => n_("Pan/Crop"),
            Tab::Fx => n_("Effects"),
            Tab::Project => n_("Project"),
            Tab::Color => n_("Color"),
            Tab::Scopes => n_("Scopes"),
            Tab::Gallery => n_("Gallery"),
            Tab::Text => n_("Transcript"),
            Tab::Highlights => n_("Best moments"),
            Tab::Templates => n_("Templates"),
            Tab::Flare => n_("Open Flare"),
            Tab::Markers => n_("Markers"),
            Tab::Curves => n_("Curves"),
        })
    }

    /// Name in the layout file.
    fn key(self) -> &'static str {
        match self {
            Tab::Media => "medias",
            Tab::Effects => "effets-video",
            Tab::Transitions => "transitions",
            Tab::AudioFx => "effets-audio",
            Tab::Sounds => "bruitages",
            Tab::Properties => "proprietes",
            Tab::Mixer => "mixeur",
            Tab::PanCrop => "pancrop",
            Tab::Fx => "effets",
            Tab::Project => "projet",
            Tab::Color => "couleur",
            Tab::Scopes => "oscilloscopes",
            Tab::Gallery => "galerie",
            Tab::Text => "texte",
            Tab::Highlights => "moments",
            Tab::Templates => "modeles",
            Tab::Flare => "open-flare",
            Tab::Markers => "marqueurs",
            Tab::Curves => "courbes",
        }
    }

    fn from_key(key: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.key() == key)
    }

    /// Size of a new window.
    fn window_size(self) -> Vec2 {
        match self {
            Tab::PanCrop => vec2(900.0, 700.0),
            Tab::Curves => vec2(860.0, 460.0),
            Tab::Flare => vec2(1180.0, 760.0),
            Tab::Project => vec2(470.0, 620.0),
            Tab::Fx => vec2(380.0, 520.0),
            Tab::Mixer => vec2(460.0, 420.0),
            Tab::Color => vec2(440.0, 820.0),
            Tab::Scopes => vec2(520.0, 360.0),
            Tab::Gallery => vec2(440.0, 520.0),
            Tab::Sounds => vec2(360.0, 600.0),
            Tab::Text | Tab::Highlights | Tab::Templates => vec2(420.0, 620.0),
            _ => vec2(300.0, 460.0),
        }
    }

    /// The panel manages its own space (otherwise: automatic vertical scrolling).
    fn fills(self) -> bool {
        matches!(self, Tab::Media | Tab::Effects | Tab::Transitions | Tab::AudioFx | Tab::Sounds | Tab::Fx | Tab::PanCrop | Tab::Mixer | Tab::Scopes | Tab::Text | Tab::Highlights | Tab::Templates | Tab::Flare | Tab::Markers | Tab::Curves)
    }

    /// It opens in a window of its own, large enough for all it has: the ready-made layouts leave it
    /// out. It can be docked like the others.
    fn apart(self) -> bool {
        self == Tab::Flare
    }
}

/// Ready-made layouts: all tabs docked, arranged by use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    /// Edit on the left, finish on the right (color and sound), scopes always visible.
    Finishing,
    /// What you drag on the left (media and effects visible together), the clip on the right.
    Sources,
    /// Like Vegas Pro: docking area on the left, narrow mixer on the right.
    Vegas,
    /// Everything in one column on the right, the preview as large as possible.
    OneSide,
    /// The transcript over the whole height on the left.
    Text,
}

/// A group of a layout: share of the height, front tab, tabs.
type PresetGroup = (f32, Tab, &'static [Tab]);

impl Preset {
    pub const ALL: [Preset; 5] = [Preset::Finishing, Preset::Sources, Preset::Vegas, Preset::OneSide, Preset::Text];
    /// The original layout (first launch, Alt+D then D).
    pub const DEFAULT: Preset = Preset::Sources;

    pub fn title(self) -> &'static str {
        tr(match self {
            Preset::Finishing => n_("Editing | finishing"),
            Preset::Sources => n_("Sources | clip settings"),
            Preset::Vegas => n_("Like Vegas Pro"),
            Preset::OneSide => n_("All on the right"),
            Preset::Text => n_("Edit by the text"),
        })
    }

    pub fn hint(self) -> &'static str {
        tr(match self {
            Preset::Finishing => n_("Left, editing: media, transitions and effects to add; the clip's properties, effect settings and Pan/Crop. Right, finishing: color, mixer and gallery together, scopes always visible below."),
            Preset::Sources => n_("Left, everything you drag onto the timeline, with media and effects visible at the same time. Right, everything that adjusts the selected clip in one place; mixer and scopes below."),
            Preset::Vegas => n_("Like Vegas Pro: a wide tab area left of the preview (libraries at the top, settings at the bottom), the mixer in a narrow column on the right like the master bus."),
            Preset::OneSide => n_("The preview as large as possible, on the left; all panels in one column on the right, from top (what you add) to bottom (what you measure)."),
            Preset::Text => n_("The transcript over the whole height on the left: for an interview, a tutorial, a podcast. The clip's properties and the mixer on the right."),
        })
    }

    /// Left and right columns: share of the window width, groups from top to bottom.
    fn columns(self) -> [(f32, &'static [PresetGroup]); 2] {
        use Tab::*;
        match self {
            Preset::Finishing => [
                (0.21, &[(0.58, Media, &[Media, Text, Highlights, Templates, Sounds, Transitions, Effects, AudioFx]), (0.42, Properties, &[Properties, Fx, PanCrop, Curves, Markers, Project])]),
                (0.30, &[(0.64, Color, &[Color, Mixer, Gallery]), (0.36, Scopes, &[Scopes])]),
            ],
            Preset::Sources => [
                (0.21, &[(0.45, Media, &[Media, Text, Highlights, Templates, Sounds, Gallery]), (0.55, Transitions, &[Transitions, Effects, AudioFx])]),
                (0.30, &[(0.62, Properties, &[Properties, Fx, PanCrop, Curves, Color, Markers, Project]), (0.38, Mixer, &[Mixer, Scopes])]),
            ],
            Preset::Vegas => [
                (0.30, &[(0.5, Media, &[Media, Text, Highlights, Templates, Sounds, Transitions, Effects, AudioFx, Gallery]), (0.5, Properties, &[Properties, Fx, PanCrop, Curves, Color, Scopes, Markers, Project])]),
                (0.11, &[(1.0, Mixer, &[Mixer])]),
            ],
            Preset::Text => [
                (0.30, &[(1.0, Text, &[Text, Media, Highlights, Templates, Sounds, Transitions, Effects, AudioFx, Gallery])]),
                (0.22, &[(0.62, Properties, &[Properties, Fx, PanCrop, Curves, Color, Markers, Project]), (0.38, Mixer, &[Mixer, Scopes])]),
            ],
            Preset::OneSide => [
                (0.0, &[]),
                (0.34, &[(0.36, Media, &[Media, Text, Highlights, Templates, Sounds, Transitions, Effects, AudioFx, Gallery]), (0.40, Properties, &[Properties, Fx, PanCrop, Curves, Color, Markers, Project]), (0.24, Mixer, &[Mixer, Scopes])]),
            ],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Side {
    Left,
    Right,
    /// A window of its own.
    Window(u32),
}

impl Side {
    fn key(self) -> &'static str {
        match self {
            Side::Left => "gauche",
            Side::Right => "droite",
            Side::Window(_) => "fenetre",
        }
    }
}

/// Tabs stacked in the same place (only one visible at a time).
#[derive(Clone, Debug, PartialEq)]
struct Group {
    tabs: Vec<Tab>,
    active: usize,
    /// Share of the column height.
    weight: f32,
    /// Tab that was in front before a shortcut showed another one (to go back to it).
    back: Option<Tab>,
}

impl Group {
    fn new(tabs: Vec<Tab>) -> Group {
        Group { tabs, active: 0, weight: 1.0, back: None }
    }

    fn active_tab(&self) -> Tab {
        self.tabs[self.active.min(self.tabs.len() - 1)]
    }
}

/// A window of its own: groups of tabs, like a column.
#[derive(Clone, Debug, Default)]
struct Window {
    id: u32,
    groups: Vec<Group>,
    /// Where it is; where to put it, as long as it is not open.
    spot: Spot,
    /// To bring to the front on the next frame.
    raise: bool,
    /// Open, it goes to `spot`.
    moved: bool,
    handle: Handle,
    /// It is made, and in its place: it can show.
    ready: bool,
    /// It was there at the last launch: it does not take the keyboard from the main window.
    restored: bool,
    /// The last frame it had the keyboard: the one that had it last is above the others.
    used: u64,
}

impl Window {
    fn viewport(&self) -> ViewportId {
        ViewportId::from_hash_of(("rveg_window", self.id))
    }

    /// What its panels in front are.
    fn title(&self) -> String {
        self.groups.iter().map(|g| g.active_tab().title()).collect::<Vec<_>>().join(" · ")
    }

    fn size(&self) -> Vec2 {
        let sizes = self.groups.iter().map(|g| g.active_tab().window_size());
        sizes.reduce(|a, b| vec2(a.x.max(b.x), a.y + b.y)).unwrap_or(vec2(400.0, 500.0)).min(vec2(1400.0, 900.0))
    }
}

/// Where a tab was docked before it left for a window, to go back there.
#[derive(Clone, Debug, PartialEq)]
struct Home {
    side: Side,
    group: usize,
    at: usize,
    /// The tabs it was with: the group is known by them.
    with: Vec<Tab>,
}

/// Where a dragged tab (or one moved through the menu) lands.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Drop {
    /// In an existing group.
    Join(Side, usize),
    /// New group at position `n` of the column (0: at the very top).
    Insert(Side, usize),
    /// A window of its own.
    Alone(Spot),
}

enum Action {
    Close(Tab),
    Move(Tab, Drop),
    /// Out in a window of its own, where it was the last time.
    Out(Tab),
    /// Back where it was docked.
    Back(Tab),
}

/// A tab being dragged, and the window it left from: that one has the mouse until it is released.
#[derive(Clone, Copy)]
struct Dragged {
    tab: Tab,
    from: ViewportId,
}

/// Where the dragged tab is: the window under the mouse, the mouse in it, and what it would do there.
#[derive(Clone, Copy)]
struct Hover {
    window: ViewportId,
    at: Pos2,
    target: Option<(Rect, Drop)>,
}

pub struct Dock {
    left: Vec<Group>,
    right: Vec<Group>,
    windows: Vec<Window>,
    /// How many windows were made: each has a number of its own.
    made: u32,
    /// Where the window of each tab was the last time.
    spots: Vec<(Tab, Spot)>,
    homes: Vec<(Tab, Home)>,
    left_width: f32,
    right_width: f32,
    dragging: Option<Dragged>,
    hover: Option<Hover>,
    /// Drop zones of the current frame (computed while drawing), in each window.
    targets: Vec<(ViewportId, Rect, Drop)>,
    /// What follows the mouse between the windows, and its size.
    label: Option<(Handle, Vec2)>,
    /// The layout not saved yet, and since when.
    changed: (String, f64),
    actions: Vec<Action>,
    /// What goes from the windows to the main one.
    pub relay: Relay,
    /// Other windows than the main one can be drawn in this frame; see [`Dock::one_pass`].
    apart: bool,
    /// Commands asked for by the keyboard while typing in a window.
    pub asked: Vec<Cmd>,
    /// Files dropped on a window.
    pub files: Vec<PathBuf>,
    /// Something is being typed in a window.
    pub typing: bool,
    /// Last layout written (the file is only written if something changed).
    saved: String,
    persist: bool,
    /// Column widths to set on the next frame, as a share of the window.
    widths: Option<(f32, f32)>,
    /// Changes with every new layout: the columns then take their intended width again.
    generation: u32,
    /// Layout replaced by the last ready-made layout (to go back to it).
    previous: Option<String>,
}

/// Between two panels, wherever they are.
const GAP: f32 = 4.0;

/// Width of the button that lists the tabs without room.
const MORE: f32 = 26.0;

/// The tabs of a bar `room` wide that show, with their width: all of them where they fit (closer
/// together if need be), else the first ones, and always the `front` one. `widths`: their titles.
pub(crate) fn fitting(widths: &[f32], front: usize, room: f32) -> Vec<(usize, f32)> {
    let total: f32 = widths.iter().sum();
    let n = widths.len() as f32;
    for pad in [22.0, 14.0] {
        if total + pad * n <= room {
            return widths.iter().map(|w| w + pad).enumerate().collect();
        }
    }
    let tabs = || widths.iter().map(|w| w + 14.0).enumerate();
    let mut left = room - MORE - (widths[front] + 14.0);
    let mut full = false;
    tabs()
        .filter(|&(k, w)| {
            if k == front {
                return true;
            }
            full |= w > left;
            left -= w;
            !full
        })
        .collect()
}

/// A window that fills a screen; when it no longer does, most of it.
fn filling(screen: &windows::Screen) -> Spot {
    let [l, t, r, b] = screen.room;
    let (w, h) = ((r - l) * 3 / 4, (b - t) * 3 / 4);
    Spot { at: Some([(l + r - w) / 2, (t + b - h) / 2]), size: Some([w, h]), full: true }
}

/// The tab being dragged and what releasing it does, beside the mouse. Returns the room it takes.
fn carried(painter: &egui::Painter, at: Pos2, tab: Tab, label: &str) -> Rect {
    let galley = painter.layout_no_wrap(format!("{}  —  {label}", tab.title()), theme::font(12.5), theme::BRIGHT);
    let rect = Rect::from_min_size(at, galley.size() + vec2(16.0, 10.0));
    painter.rect(rect, theme::ROUND, theme::POPUP, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    painter.galley(rect.min + vec2(8.0, 5.0), galley, Color32::WHITE);
    rect
}

impl Default for Dock {
    fn default() -> Self {
        Dock::from_preset(Preset::DEFAULT)
    }
}

/// What the group above really gains of `dw` when the bar between two groups is dragged: both keep a
/// little room, or share what there is if there are too many groups for that.
fn shared(above: f32, below: f32, total: f32, dw: f32) -> f32 {
    let least = (total * 0.08).min((above + below) / 2.0);
    dw.max(least - above).min(below - least)
}

impl Dock {
    /// With no tab at all (a base for reading a file back).
    fn empty() -> Dock {
        Dock {
            left: Vec::new(),
            right: Vec::new(),
            windows: Vec::new(),
            made: 0,
            spots: Vec::new(),
            homes: Vec::new(),
            left_width: 250.0,
            right_width: 340.0,
            dragging: None,
            hover: None,
            targets: Vec::new(),
            label: None,
            changed: Default::default(),
            actions: Vec::new(),
            relay: Relay::default(),
            apart: false,
            asked: Vec::new(),
            files: Vec::new(),
            typing: false,
            saved: String::new(),
            persist: false,
            widths: None,
            generation: 0,
            previous: None,
        }
    }

    /// A ready-made layout; the columns take their width on the first frame.
    fn from_preset(preset: Preset) -> Dock {
        let [(l, left), (r, right)] = preset.columns().map(|(fraction, groups)| {
            let groups = groups.iter().map(|&(weight, front, tabs)| Group { active: tabs.iter().position(|t| *t == front).unwrap_or(0), weight, ..Group::new(tabs.to_vec()) }).collect::<Vec<_>>();
            (fraction, groups)
        });
        Dock { left, right, widths: Some((l, r)), ..Dock::empty() }
    }
}

fn layout_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("disposition.txt")
}

impl Dock {
    /// Saved layout (or the default one); `persist`: restore it and save it.
    pub fn load(persist: bool) -> Dock {
        let mut dock = if persist { std::fs::read_to_string(layout_path()).ok().and_then(|t| Dock::parse(&t)).unwrap_or_default() } else { Dock::default() };
        dock.persist = persist;
        dock.saved = dock.serialize();
        dock
    }

    /// Goes back to the original layout.
    pub fn reset(&mut self) {
        self.replace_with(Dock::default());
    }

    /// Arranges all tabs according to a ready-made layout.
    pub fn apply(&mut self, preset: Preset) {
        self.replace_with(Dock::from_preset(preset));
    }

    /// The layout from before the last ready-made layout, if there is one.
    pub fn can_restore(&self) -> bool {
        self.previous.is_some()
    }

    pub fn restore(&mut self) {
        if let Some(dock) = self.previous.take().and_then(|text| Dock::parse(&text)) {
            self.replace_with(dock);
            self.previous = None;
        }
    }

    /// New layout, keeping what is needed to go back to the current one.
    fn replace_with(&mut self, dock: Dock) {
        let previous = Some(self.serialize());
        let (persist, saved, generation) = (self.persist, std::mem::take(&mut self.saved), self.generation + 1);
        // The windows of the new layout are others, even if they are numbered the same.
        let mut dock = dock;
        dock.windows.iter_mut().for_each(|w| w.id += self.made);
        let made = self.made + dock.made;
        for (tab, spot) in std::mem::take(&mut self.spots) {
            if !dock.spots.iter().any(|s| s.0 == tab) {
                dock.spots.push((tab, spot));
            }
        }
        *self = Dock { persist, saved, generation, previous, made, ..dock };
    }

    fn serialize(&self) -> String {
        let mut out = format!("rustyveg-disposition 1\nlargeur-gauche {:.0}\nlargeur-droite {:.0}\n", self.left_width, self.right_width);
        let line = |word: &str, g: &Group| {
            let tabs: String = g.tabs.iter().enumerate().map(|(i, t)| format!(" {}{}", if i == g.active { "*" } else { "" }, t.key())).collect();
            format!("{word} {:.3}{tabs}\n", g.weight)
        };
        for (side, groups) in [(Side::Left, &self.left), (Side::Right, &self.right)] {
            groups.iter().for_each(|g| out += &line(side.key(), g));
        }
        for w in &self.windows {
            out += &format!("fenetre {}\n", w.spot.write());
            w.groups.iter().for_each(|g| out += &line("groupe", g));
        }
        // Always in the same order: the file changes only if something did.
        for tab in Tab::ALL {
            if let Some((_, spot)) = self.spots.iter().find(|s| s.0 == tab) {
                out += &format!("endroit {} {}\n", tab.key(), spot.write());
            }
            if let Some((_, h)) = self.homes.iter().find(|h| h.0 == tab) {
                let with: String = h.with.iter().map(|t| format!(" {}", t.key())).collect();
                out += &format!("chez {} {} {} {}{with}\n", tab.key(), h.side.key(), h.group, h.at);
            }
        }
        // Tabs that exist at save time: a tab that appeared since is placed in its default position,
        // without reopening the ones that were closed on purpose.
        out += "connus";
        for t in Tab::ALL {
            out += &format!(" {}", t.key());
        }
        out.push('\n');
        out
    }

    fn parse(text: &str) -> Option<Dock> {
        let mut lines = text.lines();
        if lines.next()?.trim() != "rustyveg-disposition 1" {
            return None;
        }
        let mut dock = Dock::empty();
        let mut seen: Vec<Tab> = Vec::new();
        // Without a "connus" line: file from before the Color, Scopes, Sound effects, Transcript, Best moments, Templates, Markers and Curves tabs.
        let mut known: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !matches!(t, Tab::Color | Tab::Scopes | Tab::Sounds | Tab::Text | Tab::Highlights | Tab::Templates | Tab::Markers | Tab::Curves)).collect();
        for line in lines {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["largeur-gauche", v] => dock.left_width = v.parse().ok()?,
                ["largeur-droite", v] => dock.right_width = v.parse().ok()?,
                [side @ ("gauche" | "droite" | "groupe"), weight, tabs @ ..] => {
                    let mut g = Group::new(Vec::new());
                    g.weight = weight.parse::<f32>().ok().filter(|w| w.is_finite())?.clamp(0.05, 20.0);
                    for t in tabs {
                        let (active, key) = t.strip_prefix('*').map_or((false, *t), |k| (true, k));
                        if let Some(tab) = Tab::from_key(key).filter(|t| !seen.contains(t)) {
                            seen.push(tab);
                            if active {
                                g.active = g.tabs.len();
                            }
                            g.tabs.push(tab);
                        }
                    }
                    if !g.tabs.is_empty() {
                        match (*side, dock.windows.last_mut()) {
                            ("gauche", _) => dock.left.push(g),
                            ("groupe", Some(w)) => w.groups.push(g),
                            _ => dock.right.push(g),
                        }
                    }
                }
                ["fenetre", spot @ ..] => {
                    let window = dock.window(Spot::read(spot).unwrap_or_default());
                    window.restored = true;
                }
                ["endroit", key, spot @ ..] => dock.spots.extend(Tab::from_key(key).zip(Spot::read(spot))),
                ["chez", key, side, group, at, with @ ..] => {
                    let side = if *side == "gauche" { Side::Left } else { Side::Right };
                    let home = Home { side, group: group.parse().unwrap_or(0), at: at.parse().unwrap_or(0), with: with.iter().filter_map(|k| Tab::from_key(k)).collect() };
                    dock.homes.extend(Tab::from_key(key).map(|t| (t, home)));
                }
                ["connus", keys @ ..] => known = keys.iter().filter_map(|k| Tab::from_key(k)).collect(),
                // From before the windows left the editor: over it.
                ["flottant", _, _, key] => {
                    if let Some(tab) = Tab::from_key(key).filter(|t| !seen.contains(t)) {
                        seen.push(tab);
                        let window = dock.window(Spot::default());
                        (window.groups, window.restored) = (vec![Group::new(vec![tab])], true);
                    }
                }
                _ => {}
            }
        }
        if seen.is_empty() {
            return None;
        }
        dock.windows.retain(|w| !w.groups.is_empty());
        // New tab docked by default: Color, with the mixer and the properties.
        if !known.contains(&Tab::Color) && !seen.contains(&Tab::Color) {
            match dock.right.first_mut() {
                Some(g) => g.tabs.push(Tab::Color),
                None => dock.right.push(Group::new(vec![Tab::Color])),
            }
        }
        // The sound effects, then the templates, the best moments and the transcript: next to the project's media, wherever they are docked.
        // The markers: next to the properties of what is chosen. The curves: next to Pan/Crop.
        for (new, beside) in [(Tab::Sounds, Tab::Media), (Tab::Templates, Tab::Media), (Tab::Highlights, Tab::Media), (Tab::Text, Tab::Media), (Tab::Markers, Tab::Properties), (Tab::Curves, Tab::PanCrop)] {
            if known.contains(&new) || seen.contains(&new) {
                continue;
            }
            let place = |g: &Group| g.tabs.iter().position(|t| *t == beside);
            match dock.left.iter_mut().chain(&mut dock.right).find_map(|g| place(g).map(|i| (g, i))) {
                Some((g, i)) => {
                    g.tabs.insert(i + 1, new);
                    if g.active > i {
                        g.active += 1;
                    }
                }
                None => {
                    let column = if beside != Tab::Media && !dock.right.is_empty() { &mut dock.right } else { &mut dock.left };
                    match column.first_mut() {
                        Some(g) => g.tabs.push(new),
                        None => column.push(Group::new(vec![new])),
                    }
                }
            }
        }
        Some(dock)
    }

    /// Saves the layout once it no longer changes: neither during a gesture (`idle`) nor while a window
    /// is being moved.
    pub fn save_if_changed(&mut self, ctx: &egui::Context, idle: bool) {
        const SETTLED: f64 = 0.5;
        if !self.persist || !idle {
            return;
        }
        let (text, time) = (self.serialize(), ctx.input(|i| i.time));
        if text == self.saved {
            return;
        }
        if text != self.changed.0 {
            self.changed = (text, time);
        }
        let left = self.changed.1 + SETTLED - time;
        if left > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        } else {
            self.save();
        }
    }

    /// Saves the layout as it is, if it changed.
    pub fn save(&mut self) {
        let text = self.serialize();
        if !self.persist || text == self.saved {
            return;
        }
        let path = layout_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        if let Err(e) = std::fs::write(&path, &text) {
            eprintln!("layout not saved ({}): {e}", path.display());
        }
        self.saved = text;
    }

    fn groups(&mut self, side: Side) -> Option<&mut Vec<Group>> {
        match side {
            Side::Left => Some(&mut self.left),
            Side::Right => Some(&mut self.right),
            Side::Window(id) => self.windows.iter_mut().find(|w| w.id == id).map(|w| &mut w.groups),
        }
    }

    /// The columns, then the windows.
    fn sides(&self) -> impl Iterator<Item = (Side, &Vec<Group>)> {
        [(Side::Left, &self.left), (Side::Right, &self.right)].into_iter().chain(self.windows.iter().map(|w| (Side::Window(w.id), &w.groups)))
    }

    /// Where a tab is: its side, its group, its place in it, and whether it is in front.
    fn find(&self, tab: Tab) -> Option<(Side, usize, usize, bool)> {
        self.sides().find_map(|(side, groups)| groups.iter().enumerate().find_map(|(gi, g)| g.tabs.iter().position(|t| *t == tab).map(|k| (side, gi, k, g.active == k))))
    }

    /// Is the tab displayed (in front of its group)?
    pub fn is_visible(&self, tab: Tab) -> bool {
        self.find(tab).is_some_and(|f| f.3)
    }

    pub fn is_open(&self, tab: Tab) -> bool {
        self.find(tab).is_some()
    }

    /// Shows a tab: in front in its group, its window above the others, or a new window where its last
    /// one was if it was closed.
    pub fn show_tab(&mut self, tab: Tab) {
        let Some((side, gi, k, _)) = self.find(tab) else {
            self.out(tab);
            return;
        };
        if let Some(g) = self.groups(side).and_then(|g| g.get_mut(gi)) {
            if g.active != k {
                g.back = Some(g.active_tab());
                g.active = k;
            }
        }
        if let Side::Window(id) = side {
            self.windows.iter_mut().filter(|w| w.id == id).for_each(|w| w.raise = true);
        }
    }

    /// Alt+Enter, Alt+3 and the like: shows the tab; if it is already in front, it gives way to the
    /// previous one (it stays in its group); alone in a window, it closes.
    pub fn toggle_tab(&mut self, tab: Tab) {
        let Some((side, gi, k, true)) = self.find(tab) else {
            self.show_tab(tab);
            return;
        };
        let alone = matches!(side, Side::Window(_));
        let Some(g) = self.groups(side).and_then(|g| g.get_mut(gi)) else { return };
        if alone && g.tabs.len() == 1 {
            self.close(tab);
            return;
        }
        let back = g.back.take().and_then(|b| g.tabs.iter().position(|t| *t == b)).filter(|b| *b != k);
        if let Some(b) = back.or((g.tabs.len() > 1).then(|| (k + 1) % g.tabs.len())) {
            g.active = b;
        }
    }

    /// In a window of its own, where it was the last time.
    fn out(&mut self, tab: Tab) {
        let spot = self.spots.iter().find(|s| s.0 == tab).map_or_else(Spot::default, |s| s.1);
        self.place(tab, Drop::Alone(spot));
    }

    /// Automated checks: `KEY` in a window of its own, `KEY,N` on the N-th of the other screens.
    pub fn auto(&mut self, what: &str, ctx: &egui::Context) {
        let (key, screen) = what.split_once(',').map_or((what, None), |(k, n)| (k, n.parse::<usize>().ok()));
        let Some(tab) = Tab::from_key(key) else { return };
        match screen.and_then(|n| windows::other_screens(ctx).get(n.saturating_sub(1)).copied()) {
            Some((_, screen)) => self.place(tab, Drop::Alone(filling(&screen))),
            None => self.out(tab),
        }
    }

    /// The windows of the panels.
    pub fn viewports(&self) -> Vec<ViewportId> {
        self.windows.iter().map(Window::viewport).collect()
    }

    /// Back where it was docked, or where it is by default.
    fn back(&mut self, tab: Tab) {
        // A panel of its own joins the settings of the effects.
        let usual = || Dock::default().home(if tab.apart() { Tab::Fx } else { tab }).map(|h| if tab.apart() { Home { with: vec![Tab::Fx, Tab::Properties], at: h.at + 1, ..h } } else { h });
        let home = self.homes.iter().find(|h| h.0 == tab).map(|h| h.1.clone()).or_else(usual);
        let Some(home) = home else { return };
        self.detach(tab);
        let Some(groups) = self.groups(home.side) else { return };
        match groups.iter_mut().find(|g| g.tabs.iter().any(|t| home.with.contains(t))) {
            Some(g) => {
                let at = home.at.min(g.tabs.len());
                g.tabs.insert(at, tab);
                g.active = at;
            }
            None => self.place(tab, Drop::Insert(home.side, home.group)),
        }
    }

    /// Where a docked tab is, to go back there.
    fn home(&self, tab: Tab) -> Option<Home> {
        let (side, group, at, _) = self.find(tab).filter(|f| !matches!(f.0, Side::Window(_)))?;
        let groups = if side == Side::Left { &self.left } else { &self.right };
        Some(Home { side, group, at, with: groups[group].tabs.iter().copied().filter(|t| *t != tab).collect() })
    }

    pub fn close(&mut self, tab: Tab) {
        self.detach(tab);
    }

    /// One more window, without a panel yet.
    fn window(&mut self, spot: Spot) -> &mut Window {
        self.made += 1;
        self.windows.push(Window { id: self.made, spot, ..Default::default() });
        self.windows.last_mut().expect("just added")
    }

    /// Removes the tab from where it is (empty groups disappear, and windows with them).
    fn detach(&mut self, tab: Tab) {
        for groups in [&mut self.left, &mut self.right].into_iter().chain(self.windows.iter_mut().map(|w| &mut w.groups)) {
            for g in groups.iter_mut() {
                if let Some(k) = g.tabs.iter().position(|t| *t == tab) {
                    g.tabs.remove(k);
                    if g.active > k || g.active >= g.tabs.len() {
                        g.active = g.active.saturating_sub(1);
                    }
                }
            }
            groups.retain(|g| !g.tabs.is_empty());
        }
        self.windows.retain(|w| !w.groups.is_empty());
    }

    fn place(&mut self, tab: Tab, drop: Drop) {
        let from = self.find(tab);
        if let (Drop::Join(side, gi) | Drop::Insert(side, gi), Some((s, g, k, _))) = (drop, from)
            && s == side
        {
            let groups = self.groups(side).map_or(&[][..], |g| &g[..]);
            // Dropped on its own group: it simply comes to the front. Alone there, it stays.
            let (same, alone) = (matches!(drop, Drop::Join(..)) && g == gi, groups.len() == 1 && groups[0].tabs.len() == 1);
            if same || alone {
                self.groups(side).into_iter().for_each(|groups| groups[g].active = k);
                return;
            }
        }
        if let (Drop::Alone(_), Some(home)) = (drop, self.home(tab)) {
            self.homes.retain(|h| h.0 != tab);
            self.homes.push((tab, home));
        }
        // Alone in its window: that one moves.
        if let (Drop::Alone(spot), Some((Side::Window(id), ..))) = (drop, from)
            && let Some(w) = self.windows.iter_mut().find(|w| w.id == id && w.groups.len() == 1 && w.groups[0].tabs.len() == 1)
        {
            (w.spot, w.moved, w.raise) = (spot, true, true);
            return;
        }
        // The target indices are those from before the removal: the target group is found by its
        // content, which does not change.
        let anchor = match drop {
            Drop::Join(side, gi) | Drop::Insert(side, gi) => self.groups(side).and_then(|g| g.get(gi)).map(|g| g.tabs.clone()),
            Drop::Alone(_) => None,
        };
        self.detach(tab);
        let locate = |groups: &Vec<Group>, anchor: &Option<Vec<Tab>>, fallback: usize| {
            anchor.as_ref().and_then(|a| groups.iter().position(|g| g.tabs.iter().any(|t| a.contains(t)))).unwrap_or(fallback.min(groups.len()))
        };
        match drop {
            Drop::Join(side, gi) => {
                let Some(groups) = self.groups(side) else { return };
                let at = locate(groups, &anchor, gi);
                match groups.get_mut(at) {
                    Some(g) => {
                        g.tabs.push(tab);
                        g.active = g.tabs.len() - 1;
                    }
                    None => groups.push(Group::new(vec![tab])),
                }
            }
            Drop::Insert(side, gi) => {
                let Some(groups) = self.groups(side) else { return };
                // Insertion before the located group, or at the end of the column.
                let at = if anchor.is_none() { gi.min(groups.len()) } else { locate(groups, &anchor, gi) };
                let weight = groups.iter().map(|g| g.weight).sum::<f32>().max(1.0) / (groups.len() + 1) as f32;
                groups.insert(at.min(groups.len()), Group { weight, ..Group::new(vec![tab]) });
            }
            Drop::Alone(spot) => self.window(spot).groups = vec![Group::new(vec![tab])],
        }
    }

    /// The two docked columns (to call in place of the old side panels).
    pub fn side_panels(&mut self, ui: &mut egui::Ui, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        self.targets.clear();
        let frame = |left: f32, right: f32| egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin { left: left as i8, right: right as i8, top: 0, bottom: 0 });
        if let Some((l, r)) = self.widths.take() {
            let w = ui.ctx().content_rect().width();
            self.left_width = (l * w).round().max(220.0);
            self.right_width = (r * w).round().max(260.0);
        }
        if !self.left.is_empty() {
            let r = egui::Panel::left(("dock_gauche", self.generation)).frame(frame(4.0, GAP)).show_separator_line(false).resizable(true).default_size(self.left_width).min_size(150.0).show(ui, |ui| self.column(ui, Side::Left, show));
            self.left_width = r.response.rect.width().round();
        }
        if !self.right.is_empty() {
            let r = egui::Panel::right(("dock_droite", self.generation)).frame(frame(GAP, 4.0)).show_separator_line(false).resizable(true).default_size(self.right_width).min_size(150.0).show(ui, |ui| self.column(ui, Side::Right, show));
            self.right_width = r.response.rect.width().round();
        }
    }

    fn column(&mut self, ui: &mut egui::Ui, side: Side, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let rect = ui.available_rect_before_wrap();
        let Some(mut groups) = self.groups(side).map(std::mem::take) else { return };
        let n = groups.len();
        let total: f32 = groups.iter().map(|g| g.weight).sum::<f32>().max(1e-3);
        let alone = groups.iter().map(|g| g.tabs.len()).sum::<usize>() == 1;
        let room = (rect.height() - GAP * (n.saturating_sub(1)) as f32).max(40.0);
        let mut y = rect.top();
        for i in 0..n {
            let h = room * groups[i].weight / total;
            let grect = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), h));
            self.group_ui(ui, (side, i, alone), &mut groups[i], grect, show);
            y += h;
            if i + 1 < n {
                let split = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), GAP));
                // Easier to take than it is thick.
                let resp = ui.interact(split.expand2(vec2(0.0, 2.0)), egui::Id::unique(("rveg_dock_split", side, i)), Sense::drag()).on_hover_cursor(CursorIcon::ResizeVertical);
                if resp.hovered() || resp.dragged() {
                    ui.painter().rect_filled(split.shrink2(vec2(0.0, 1.0)), 0.0, ACCENT);
                }
                if resp.dragged() {
                    let dw = crate::grip::by(&resp).y / room * total;
                    let dw = shared(groups[i].weight, groups[i + 1].weight, total, dw);
                    groups[i].weight += dw;
                    groups[i + 1].weight -= dw;
                }
                y += GAP;
            }
        }
        if let Some(place) = self.groups(side) {
            *place = groups;
        }
        ui.allocate_rect(rect, Sense::hover());
    }

    #[allow(clippy::too_many_arguments)]
    /// `alone`: it is the only tab there.
    fn group_ui(&mut self, ui: &mut egui::Ui, (side, index, alone): (Side, usize, bool), g: &mut Group, rect: Rect, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, theme::PANEL);
        // ---- Tab bar, on one line: in a narrow column, the tabs without room wait in a menu ----
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), theme::TABS));
        painter.rect_filled(bar, 0.0, theme::TABS_BG);
        let front = g.active.min(g.tabs.len() - 1);
        let widths: Vec<f32> = g.tabs.iter().map(|t| painter.layout_no_wrap(t.title().into(), theme::font(theme::TAB), Color32::WHITE).size().x).collect();
        // At its end, the button that takes the tab in front out in a window, or back.
        let button = Rect::from_min_max(pos2(bar.right() - MORE, bar.top()), bar.max);
        let shown = fitting(&widths, front, bar.width() - MORE);
        let mut x = bar.left();
        for &(k, w) in &shown {
            let tab = g.tabs[k];
            let r = Rect::from_min_size(pos2(x, bar.top()), vec2(w, bar.height()));
            x += w;
            let resp = ui.interact(r, egui::Id::unique(("rveg_tab", tab.key())), Sense::click_and_drag());
            theme::tab(&painter, r, tab.title(), k == front, resp.hovered());
            if resp.clicked() {
                g.active = k;
            }
            if resp.middle_clicked() {
                self.actions.push(Action::Close(tab));
            }
            if resp.drag_started() {
                self.dragging = Some(Dragged { tab, from: ui.ctx().viewport_id() });
            }
            let resp = resp.on_hover_text(tr!("Drag to move elsewhere, even onto another screen · right-click: options"));
            resp.context_menu(|ui| self.tab_menu(ui, tab, side, g.tabs.len() > 1, alone));
        }
        if shown.len() < g.tabs.len() {
            let r = button.translate(vec2(-MORE, 0.0));
            let resp = ui.interact(r, egui::Id::unique(("rveg_more_tabs", side, index)), Sense::click());
            painter.text(r.center(), Align2::CENTER_CENTER, icons::CHEVRON_DOWN, theme::font(13.0), if resp.hovered() { theme::BRIGHT } else { theme::DIM });
            egui::Popup::menu(&resp).show(|ui| {
                for (k, tab) in g.tabs.iter().enumerate().filter(|(k, _)| !shown.iter().any(|s| s.0 == *k)) {
                    if ui.button(tab.title()).clicked() {
                        g.active = k;
                        ui.close();
                    }
                }
            });
            resp.on_hover_text(tr!("Other panels"));
        }
        let resp = ui.interact(button, egui::Id::unique(("rveg_out", side, index)), Sense::click());
        let (icon, tip, action) = match side {
            Side::Window(_) => (icons::ATTACH, tr!("Put this panel back in its place in the main window"), Action::Back(g.tabs[front])),
            _ => (icons::DETACH, tr!("Put this panel in a window of its own, for another screen for example"), Action::Out(g.tabs[front])),
        };
        painter.text(button.center(), Align2::CENTER_CENTER, icon, theme::font(13.0), if resp.hovered() { theme::BRIGHT } else { theme::DIM });
        if resp.on_hover_text(tip).clicked() {
            self.actions.push(action);
        }
        // ---- Content ----
        let content = Rect::from_min_max(pos2(rect.left(), bar.bottom()), rect.max);
        if self.dragging.is_some() {
            let third = content.height() / 3.0;
            let window = ui.ctx().viewport_id();
            self.targets.push((window, Rect::from_min_max(content.min, pos2(content.right(), content.top() + third)), Drop::Insert(side, index)));
            self.targets.push((window, Rect::from_min_max(pos2(content.left(), content.bottom() - third), content.max), Drop::Insert(side, index + 1)));
            self.targets.push((window, bar.union(content.shrink2(vec2(0.0, third))), Drop::Join(side, index)));
        }
        let tab = g.active_tab();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(content.min + vec2(theme::MARGIN, 7.0), content.max - vec2(theme::MARGIN, 4.0))).layout(egui::Layout::top_down(egui::Align::Min)).id_salt(("rveg_dock_content", tab.key())));
        child.set_clip_rect(content.intersect(ui.clip_rect()));
        if tab.fills() {
            show(&mut child, tab);
        } else {
            theme::scroll(&mut child, ("dock", tab.key()), |ui| show(ui, tab));
        }
    }

    /// Menu of a tab (right-click): where to put it, or close it. `grouped`: with others in its group;
    /// `alone`: the only one on its side.
    fn tab_menu(&mut self, ui: &mut egui::Ui, tab: Tab, side: Side, grouped: bool, alone: bool) {
        ui.label(egui::RichText::new(tab.title()).strong());
        ui.separator();
        let mut action = None;
        let mut item = |ui: &mut egui::Ui, text: &str, a: Action| {
            if ui.button(text).clicked() {
                action = Some(a);
                ui.close();
            }
        };
        if matches!(side, Side::Window(_)) {
            item(ui, tr!("Back in its place"), Action::Back(tab));
        }
        if side != Side::Left {
            item(ui, tr!("Dock left"), Action::Move(tab, Drop::Join(Side::Left, usize::MAX)));
        }
        if side != Side::Right {
            item(ui, tr!("Dock right"), Action::Move(tab, Drop::Join(Side::Right, usize::MAX)));
        }
        if grouped {
            item(ui, tr!("In its own group (below)"), Action::Move(tab, Drop::Insert(side, usize::MAX)));
        }
        ui.separator();
        // Alone in a window, it is there already.
        if !(alone && matches!(side, Side::Window(_))) {
            item(ui, tr!("In a window of its own"), Action::Out(tab));
        }
        // A click, and it fills another screen.
        let screens = windows::other_screens(ui.ctx());
        for (k, (beside, screen)) in screens.iter().enumerate() {
            let text = match beside {
                Beside::Left => tr!("Full size on the left screen"),
                Beside::Right => tr!("Full size on the right screen"),
                Beside::Above => tr!("Full size on the screen above"),
                Beside::Below => tr!("Full size on the screen below"),
            };
            let nth = screens[..k].iter().filter(|s| s.0 == *beside).count();
            let text = if nth > 0 { format!("{text} ({})", nth + 1) } else { text.to_owned() };
            item(ui, &text, Action::Move(tab, Drop::Alone(filling(screen))));
        }
        ui.separator();
        if ui.button(crate::theme::entry(tr!("Close\tMiddle-click"))).clicked() {
            action = Some(Action::Close(tab));
            ui.close();
        }
        self.actions.extend(action);
    }

    /// Preview edges: during a drag, a tab can be docked there into the neighboring column.
    pub fn center_targets(&mut self, center: Rect) {
        if self.dragging.is_none() {
            return;
        }
        let w = 90.0f32.min(center.width() / 3.0);
        let left = Rect::from_min_max(center.min, pos2(center.left() + w, center.bottom()));
        let right = Rect::from_min_max(pos2(center.right() - w, center.top()), center.max);
        self.targets.push((ViewportId::ROOT, left, Drop::Insert(Side::Left, if self.left.is_empty() { 0 } else { usize::MAX })));
        self.targets.push((ViewportId::ROOT, right, Drop::Insert(Side::Right, if self.right.is_empty() { 0 } else { usize::MAX })));
    }

    /// egui may draw a frame twice before showing it. The other windows, drawn within the main one,
    /// would then receive the letters added since the first time before the main one gave the graphics
    /// card the picture they go in: the frames are drawn once while there are any. Returns whether
    /// this one is.
    fn one_pass(&self, ctx: &egui::Context) -> bool {
        let wanted = !self.windows.is_empty() || self.dragging.is_some();
        let one = std::num::NonZeroUsize::MIN;
        let once = ctx.current_pass_index() == 0 && ctx.options(|o| o.max_passes) == one;
        ctx.options_mut(|o| o.max_passes = if wanted { one } else { one.saturating_add(1) });
        if wanted && !once {
            ctx.request_repaint();
        }
        once || ctx.embed_viewports()
    }

    /// The windows. `main`: the one of the editor; `blocked`: it is asking something, nothing else
    /// answers.
    pub fn show_windows(&mut self, ctx: &egui::Context, main: Handle, blocked: bool, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        self.typing = false;
        self.apart = self.one_pass(ctx);
        if !self.apart {
            return;
        }
        let mut left = self.relay.left(ctx);
        let ids: Vec<u32> = self.windows.iter().map(|w| w.id).collect();
        for (nth, id) in ids.into_iter().enumerate() {
            let Some(k) = self.windows.iter().position(|w| w.id == id) else { continue };
            let w = &mut self.windows[k];
            let (viewport, title) = (w.viewport(), w.title());
            // Where the system places the windows, it is asked to; otherwise they are put.
            let place = |at: [i32; 2]| pos2(at[0] as f32, at[1] as f32) / ctx.pixels_per_point();
            if std::mem::take(&mut w.moved) {
                if cfg!(windows) {
                    w.handle.put(w.spot, main, nth, true);
                } else {
                    ctx.send_viewport_cmd_to(viewport, ViewportCommand::Maximized(false));
                    w.spot.at.into_iter().for_each(|at| ctx.send_viewport_cmd_to(viewport, ViewportCommand::OuterPosition(place(at))));
                    ctx.send_viewport_cmd_to(viewport, ViewportCommand::Maximized(w.spot.full));
                }
            }
            let mut builder = ViewportBuilder::default().with_title(&title).with_min_inner_size([260.0, 180.0]).with_taskbar(false).with_active(!w.restored);
            if !w.ready {
                builder = builder.with_inner_size(w.size());
                if cfg!(windows) {
                    // Made out of sight, put in its place, then shown.
                    builder = builder.with_visible(false);
                } else {
                    builder = builder.with_maximized(w.spot.full);
                    builder = w.spot.at.map_or(builder.clone(), |at| builder.with_position(place(at)));
                    builder = w.spot.size.map_or(builder.clone(), |size| builder.with_inner_size(place(size).to_vec2()));
                }
            } else if cfg!(windows) {
                builder = builder.with_visible(true).with_maximized(w.spot.full);
            }
            let left = left.take_if(|l| l.0 == viewport).map_or(Vec::new(), |l| l.1);
            let mut left = Some(left);
            let mut closed = false;
            let mut real = false;
            ctx.show_viewport_immediate(viewport, crate::robot::hidden(builder), |ui, class| {
                real = class != ViewportClass::EmbeddedWindow;
                let ctx = ui.ctx().clone();
                if real {
                    if blocked {
                        ui.disable();
                    } else {
                        self.typing |= self.relay.listen(&ctx, left.take().unwrap_or_default(), &mut self.asked);
                        self.files.extend(ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect::<Vec<_>>()));
                    }
                    closed = ctx.input(|i| i.viewport().close_requested());
                    ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BG);
                    self.column(ui, Side::Window(id), show);
                    self.overlay(&ctx);
                    self.relay.carry(&ctx);
                } else {
                    // Within the main window (the bench of the interface).
                    let (rect, _) = ui.allocate_exact_size(ui.available_size().max(vec2(200.0, 160.0)), Sense::hover());
                    self.column(&mut ui.new_child(egui::UiBuilder::new().max_rect(rect)), Side::Window(id), show);
                }
            });
            let known: Vec<Handle> = self.windows.iter().map(|w| w.handle).collect();
            let used = ctx.input_for(viewport, |i| i.focused).then(|| windows::frame(ctx));
            let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else { continue };
            w.used = used.unwrap_or(w.used);
            if !w.ready {
                w.ready = true;
                if let Some(h) = Handle::titled(&title, &known).filter(|_| real && !crate::robot::is_on()) {
                    w.handle = h;
                    h.belongs_to(main);
                    h.put(w.spot, main, nth, false);
                }
                ctx.request_repaint();
            } else if let Some(spot) = if cfg!(windows) { w.handle.spot() } else { windows::told(ctx, viewport, w.spot) } {
                w.spot = spot;
                for tab in w.groups.iter().flat_map(|g| g.tabs.iter().copied()) {
                    self.spots.retain(|s| s.0 != tab);
                    self.spots.push((tab, spot));
                }
            }
            let raise = std::mem::take(&mut w.raise);
            if raise && cfg!(windows) {
                w.handle.raise();
            } else if raise {
                ctx.send_viewport_cmd_to(viewport, ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd_to(viewport, ViewportCommand::Focus);
            }
            if closed {
                self.windows.retain(|w| w.id != id);
                ctx.request_repaint();
            }
        }
    }

    /// The window of the editor under a point of the desktop: the last one used, the main one last.
    fn under(&self, ctx: &egui::Context, p: Pos2) -> Option<ViewportId> {
        let mut windows: Vec<&Window> = self.windows.iter().filter(|w| w.ready && !ctx.input_for(w.viewport(), |i| i.viewport().minimized == Some(true))).collect();
        windows.sort_by_key(|w| std::cmp::Reverse(w.used));
        windows.iter().map(|w| w.viewport()).chain([ViewportId::ROOT]).find(|id| windows::inside(ctx, *id).is_some_and(|(r, _)| r.contains(p)))
    }

    /// What the main window is about to receive: adds what comes from the others.
    pub fn deliver(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let covered = self.relay.brought_at().and_then(|p| self.under(ctx, p)).is_some_and(|w| w != ViewportId::ROOT);
        self.relay.deliver(ctx, raw, covered);
    }

    /// End of frame: drop of the dragged tab, menu actions.
    pub fn finish(&mut self, ctx: &egui::Context) {
        if let Some(Dragged { tab, from }) = self.dragging {
            let (pointer, down) = ctx.input_for(from, |i| (i.pointer.latest_pos(), i.pointer.primary_down()));
            let desktop = pointer.and_then(|p| windows::on_desktop(ctx, from, p));
            let window = match desktop {
                Some(p) => self.under(ctx, p),
                // No place on the desktop: the window it left from is all there is.
                None => Some(from),
            };
            let at = window.zip(desktop).and_then(|(w, p)| windows::in_window(ctx, w, p)).or(pointer.filter(|_| desktop.is_none()));
            self.hover = window.zip(at).map(|(window, at)| {
                let target = self.targets.iter().rev().find(|(w, r, _)| *w == window && r.contains(at)).map(|t| (t.1, t.2));
                Hover { window, at, target }
            });
            self.overlay(ctx);
            let cancelled = ctx.input(|i| i.key_pressed(Key::Escape));
            if self.hover.is_none() && down && !cancelled {
                self.label(ctx, tab, desktop);
            } else {
                self.label = None;
            }
            if cancelled || !down {
                self.dragging = None;
                if !cancelled {
                    let drop = self.hover.and_then(|h| h.target).map(|t| t.1).unwrap_or_else(|| {
                        // Its title under the mouse, as large as it was.
                        let scale = windows::inside(ctx, from).map_or(1.0, |r| r.1);
                        let size = self.spots.iter().find(|s| s.0 == tab).and_then(|s| s.1.size);
                        Drop::Alone(Spot { at: desktop.map(|p| [(p.x - 60.0 * scale) as i32, (p.y - 44.0 * scale) as i32]), size, full: false })
                    });
                    self.actions.push(Action::Move(tab, drop));
                }
                self.hover = None;
            }
            ctx.request_repaint();
        }
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::Close(tab) => self.close(tab),
                Action::Move(tab, drop) => self.place(tab, drop),
                Action::Out(tab) => self.out(tab),
                Action::Back(tab) => self.back(tab),
            }
            ctx.request_repaint();
        }
    }

    /// Over the window being drawn, during the drag of a tab: where it can go, and where it would.
    fn overlay(&self, ctx: &egui::Context) {
        let Some(Dragged { tab, .. }) = self.dragging else { return };
        let here = ctx.viewport_id();
        ctx.set_cursor_icon(CursorIcon::Grabbing);
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("rveg_dock_overlay")));
        // All possible zones, discreet; the targeted one, clearly visible.
        for (_, r, _) in self.targets.iter().filter(|(w, _, d)| *w == here && matches!(d, Drop::Insert(..))) {
            painter.rect_stroke(r.shrink(2.0), 3.0, Stroke::new(1.0, theme::faded(ACCENT, 0.28)), StrokeKind::Inside);
        }
        let Some(Hover { at, target, .. }) = self.hover.filter(|h| h.window == here) else { return };
        let label = match target {
            Some((r, d)) => {
                let shown = match d {
                    Drop::Insert(..) => {
                        let band = if r.height() > 60.0 { r.shrink(4.0) } else { r };
                        painter.rect_filled(band, 3.0, theme::faded(ACCENT, 0.28));
                        band
                    }
                    _ => r,
                };
                painter.rect_stroke(shown, 3.0, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
                if matches!(d, Drop::Insert(..)) { tr!("New group here") } else { tr!("Add to this group") }
            }
            None => tr!("Release: a window of its own"),
        };
        carried(&painter, at + vec2(14.0, 10.0), tab, label);
    }

    /// Out of the windows of the editor, what is dragged still follows the mouse.
    fn label(&mut self, ctx: &egui::Context, tab: Tab, desktop: Option<Pos2>) {
        let Some(p) = desktop.filter(|_| cfg!(windows) && self.apart && !ctx.embed_viewports()) else { return };
        const TITLE: &str = "Rustyveg drag";
        let (x, y) = (p.x as i32 + 18, p.y as i32 + 14);
        // Made out of sight, measured and put there, then shown.
        let size = self.label.map_or(vec2(300.0, 28.0), |l| l.1);
        let builder = ViewportBuilder::default().with_title(TITLE).with_decorations(false).with_taskbar(false).with_active(false).with_resizable(false).with_always_on_top().with_mouse_passthrough(true);
        let mut wanted = size;
        ctx.show_viewport_immediate(ViewportId::from_hash_of("rveg_drag"), builder.with_inner_size(size).with_visible(self.label.is_some()), |ui, _| {
            ui.painter().rect_filled(ui.max_rect(), 0.0, theme::POPUP);
            wanted = carried(ui.painter(), Pos2::ZERO, tab, tr!("Release: a window of its own")).size().ceil();
        });
        let handle = self.label.map_or_else(|| Handle::titled(TITLE, &[]).unwrap_or_default(), |l| l.0);
        handle.slide(x, y);
        self.label = Some((handle, wanted));
    }

    /// "Window" menu of the menu bar.
    pub fn windows_menu(&mut self, ui: &mut egui::Ui) {
        for tab in Tab::ALL {
            let mut open = self.is_open(tab);
            if ui.checkbox(&mut open, tab.title()).clicked() {
                if open {
                    self.show_tab(tab);
                } else {
                    self.close(tab);
                }
            }
        }
        ui.separator();
        ui.menu_button(tr!("Layouts"), |ui| {
            for preset in Preset::ALL {
                let title = if preset == Preset::DEFAULT { tr!("{layout}  (default)", layout = preset.title()) } else { preset.title().to_owned() };
                if ui.button(title).on_hover_text(preset.hint()).clicked() {
                    self.apply(preset);
                    ui.close();
                }
            }
            ui.separator();
            if ui.add_enabled(self.can_restore(), egui::Button::new(tr!("Back to the previous layout"))).clicked() {
                self.restore();
                ui.close();
            }
        });
        if ui.button(crate::theme::entry(&match crate::keys::key_of(Cmd::LayoutChord) {
            key if key.is_empty() => tr!("Default layout").to_owned(),
            key => format!("{}\t{key}, D", tr!("Default layout")),
        })).clicked() {
            self.reset();
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::app::Payload;

    #[test]
    fn two_groups_share_their_room() {
        assert_eq!(shared(1.0, 1.0, 2.0, 0.5), 0.5);
        assert_eq!(shared(1.0, 1.0, 2.0, 9.0), 1.0 - 2.0 * 0.08);
        assert_eq!(shared(1.0, 1.0, 2.0, -9.0), 2.0 * 0.08 - 1.0);
        // Many groups in the column: these two have less than the least room.
        for dw in [-1.0, 0.0, 0.03, 1.0] {
            let gain = shared(0.05, 0.11, 4.0, dw);
            assert!((gain - 0.03).abs() < 1e-6, "{gain}");
        }
    }

    fn tabs(groups: &[Group]) -> Vec<Vec<Tab>> {
        groups.iter().map(|g| g.tabs.clone()).collect()
    }

    /// A fixed layout for the tests (the default one may change).
    fn sample() -> Dock {
        Dock {
            left: vec![Group::new(vec![Tab::Media, Tab::Effects, Tab::Transitions, Tab::AudioFx])],
            right: vec![Group::new(vec![Tab::Mixer, Tab::Properties, Tab::Color])],
            ..Dock::empty()
        }
    }

    #[test]
    fn the_other_windows_are_drawn_only_in_a_frame_drawn_once() {
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let mut dock = sample();
        // What each pass of a frame says; the first one asks for a second.
        let frame = |dock: &Dock| {
            let mut said = Vec::new();
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                said.push(dock.one_pass(ui.ctx()));
                if said.len() == 1 {
                    ui.ctx().request_discard("a panel that has just opened");
                }
            });
            said
        };
        assert_eq!(frame(&dock).len(), 2, "alone, the main window may be drawn twice");
        dock.place(Tab::Color, Drop::Alone(Spot::default()));
        assert!(!dock.windows.is_empty());
        frame(&dock);
        for _ in 0..3 {
            assert_eq!(frame(&dock), [true], "with another window, once and with it");
        }
        dock.windows.clear();
        frame(&dock);
        assert_eq!(frame(&dock).len(), 2, "closed, as before");
    }

    #[test]
    fn tabs_without_room_leave_the_bar_but_not_the_front_one() {
        let shown = |front, room| fitting(&[60.0, 80.0, 50.0, 70.0], front, room).iter().map(|t| t.0).collect::<Vec<_>>();
        assert_eq!(fitting(&[60.0, 80.0], 0, 200.0), [(0, 82.0), (1, 102.0)]);
        assert_eq!(shown(0, 320.0), [0, 1, 2, 3], "closer together");
        assert_eq!(shown(0, 260.0), [0, 1, 2]);
        assert_eq!(shown(3, 260.0), [0, 3], "in order, none skipped");
        assert_eq!(shown(1, 60.0), [1]);
    }

    #[test]
    fn shortcuts_bring_a_docked_tab_forward_and_back() {
        let mut d = Dock::default();
        assert!(d.is_visible(Tab::Properties));
        // Alt+Enter: the Project panel comes to the front, then gives the place back to Properties.
        d.toggle_tab(Tab::Project);
        assert!(d.is_visible(Tab::Project) && !d.is_visible(Tab::Properties));
        d.toggle_tab(Tab::Project);
        assert!(d.is_visible(Tab::Properties));
        assert!(d.is_open(Tab::Project), "it stays in its group");
        assert!(d.windows.is_empty());
    }

    #[test]
    fn default_layout_docks_every_tab() {
        let d = Dock::default();
        assert!(Tab::ALL.iter().all(|t| d.is_open(*t) != t.apart()) && d.windows.is_empty());
        // Media and effects on the left, clip settings then mixer on the right.
        assert_eq!(tabs(&d.left), vec![vec![Tab::Media, Tab::Text, Tab::Highlights, Tab::Templates, Tab::Sounds, Tab::Gallery], vec![Tab::Transitions, Tab::Effects, Tab::AudioFx]]);
        assert_eq!(tabs(&d.right), vec![vec![Tab::Properties, Tab::Fx, Tab::PanCrop, Tab::Curves, Tab::Color, Tab::Markers, Tab::Project], vec![Tab::Mixer, Tab::Scopes]]);
        // A layout read back keeps its widths: nothing to recompute.
        assert!(Dock::parse(&d.serialize()).expect("read back").widths.is_none());
    }

    #[test]
    fn new_tabs_join_the_media_of_an_older_layout() {
        let old = "rustyveg-disposition 1\ngauche 1.0 transitions\ngauche 1.0 medias *galerie\ndroite 1.0 mixeur\nconnus medias transitions mixeur galerie couleur";
        let d = Dock::parse(old).expect("read");
        assert_eq!(tabs(&d.left), vec![vec![Tab::Transitions], vec![Tab::Media, Tab::Text, Tab::Highlights, Tab::Templates, Tab::Sounds, Tab::Gallery]]);
        assert!(d.is_visible(Tab::Gallery), "the tab in front stays there");
        // The markers, beside the properties of what is chosen; there are none in this layout.
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer, Tab::Markers, Tab::Curves]]);
        let d = Dock::parse("rustyveg-disposition 1\ngauche 1.0 medias\ndroite 1.0 mixeur\ndroite 1.0 proprietes *effets pancrop projet\nconnus medias mixeur proprietes effets pancrop projet couleur").expect("read");
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer], vec![Tab::Properties, Tab::Markers, Tab::Fx, Tab::PanCrop, Tab::Curves, Tab::Project]]);
        assert!(d.is_visible(Tab::Fx));
        // Closed since then: it does not come back.
        let closed = format!("{old} bruitages");
        let d = Dock::parse(&closed).expect("read");
        assert!(!d.is_open(Tab::Sounds) && d.is_open(Tab::Text));
    }

    #[test]
    fn presets_dock_every_tab_once() {
        for preset in Preset::ALL {
            let mut d = sample();
            d.apply(preset);
            let mut seen: Vec<Tab> = d.left.iter().chain(&d.right).flat_map(|g| g.tabs.clone()).collect();
            let all: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !t.apart()).collect();
            assert_eq!(seen.len(), all.len(), "{preset:?}");
            seen.sort_by_key(|t| Tab::ALL.iter().position(|a| a == t));
            assert_eq!(seen, all, "{preset:?}");
            assert!(d.windows.is_empty());
            // Read back from its file, it is identical.
            let back = Dock::parse(&d.serialize()).expect("read back");
            assert_eq!((back.left, back.right), (d.left.clone(), d.right.clone()), "{preset:?}");
            // And we go back to the previous one.
            d.restore();
            assert_eq!(tabs(&d.left), tabs(&sample().left));
            assert!(!d.can_restore());
        }
    }

    #[test]
    fn moving_tabs_between_groups_columns_and_windows() {
        let mut d = sample();
        // Transitions joins the right-hand group.
        d.place(Tab::Transitions, Drop::Join(Side::Right, 0));
        assert_eq!(tabs(&d.left), vec![vec![Tab::Media, Tab::Effects, Tab::AudioFx]]);
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer, Tab::Properties, Tab::Color, Tab::Transitions]]);
        assert!(d.is_visible(Tab::Transitions), "the dropped tab comes to the front");
        // Properties: new group below the mixer.
        d.place(Tab::Properties, Drop::Insert(Side::Right, 1));
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer, Tab::Color, Tab::Transitions], vec![Tab::Properties]]);
        // A window of its own, then back to the left (new group at the top).
        d.place(Tab::Properties, Drop::Alone(Spot::default()));
        assert_eq!(d.right.len(), 1, "the empty group disappears");
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::Properties]]]);
        d.place(Tab::Properties, Drop::Insert(Side::Left, 0));
        assert_eq!(tabs(&d.left), vec![vec![Tab::Properties], vec![Tab::Media, Tab::Effects, Tab::AudioFx]]);
        assert!(d.windows.is_empty());
        // Emptied column: it disappears; a tab re-docks into it through the preview edge.
        for t in [Tab::Mixer, Tab::Color, Tab::Transitions] {
            d.close(t);
        }
        assert!(d.right.is_empty());
        d.place(Tab::Mixer, Drop::Insert(Side::Right, 0));
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer]]);
        // Showing a closed tab: a window; Ctrl+K closes it again.
        d.toggle_tab(Tab::Project);
        assert!(d.is_visible(Tab::Project));
        d.toggle_tab(Tab::Project);
        assert!(!d.is_open(Tab::Project));
    }

    #[test]
    fn layout_round_trips_through_its_file() {
        let mut d = sample();
        d.place(Tab::Properties, Drop::Insert(Side::Right, 1));
        d.place(Tab::Color, Drop::Alone(Spot::default()));
        let spot = Spot { at: Some([-1900, 200]), size: Some([1200, 800]), full: true };
        d.place(Tab::PanCrop, Drop::Alone(spot));
        let window = Side::Window(d.windows[1].id);
        d.place(Tab::Scopes, Drop::Insert(window, 1));
        d.place(Tab::Gallery, Drop::Join(window, 1));
        d.windows[1].groups[0].weight = 2.0;
        d.spots.push((Tab::Mixer, spot));
        d.right[0].weight = 2.5;
        d.left[0].active = 2;
        d.left_width = 280.0;
        let text = d.serialize();
        let back = Dock::parse(&text).expect("read back");
        assert_eq!(back.left, d.left);
        assert_eq!(back.right, d.right);
        assert_eq!(in_windows(&back), vec![vec![vec![Tab::Color]], vec![vec![Tab::PanCrop], vec![Tab::Scopes, Tab::Gallery]]]);
        assert_eq!(back.windows.iter().map(|w| w.groups.clone()).collect::<Vec<_>>(), d.windows.iter().map(|w| w.groups.clone()).collect::<Vec<_>>());
        assert_eq!((back.windows[1].spot, back.windows[1].restored), (spot, true));
        assert_eq!((&back.spots, &back.homes), (&d.spots, &d.homes));
        assert_eq!(back.serialize(), text);
        assert_eq!(back.left_width, 280.0);
        assert!(Dock::parse("something else").is_none());
        // A duplicate or unknown tab is ignored, not fatal.
        let odd = Dock::parse("rustyveg-disposition 1\ngauche 1 *medias inconnu medias\n").expect("read back");
        assert_eq!(tabs(&odd.left), vec![vec![Tab::Media, Tab::Text, Tab::Highlights, Tab::Templates, Tab::Sounds]]);
        assert_eq!(tabs(&odd.right), vec![vec![Tab::Color, Tab::Markers, Tab::Curves]]);
        // Layout from before the Color tab: it joins the first right-hand group.
        let old = Dock::parse("rustyveg-disposition 1\ndroite 1.000 *mixeur proprietes\n").expect("read back");
        assert_eq!(tabs(&old.right), vec![vec![Tab::Mixer, Tab::Properties, Tab::Markers, Tab::Color, Tab::Curves]]);
        assert_eq!(old.right[0].active, 0, "the active tab does not change");
        // Closed on purpose since: it stays closed.
        let mut closed = sample();
        closed.close(Tab::Color);
        let back = Dock::parse(&closed.serialize()).expect("read back");
        assert!(!back.is_open(Tab::Color));
        // Windows that were over the editor, from before they could leave it.
        let old = Dock::parse("rustyveg-disposition 1\ngauche 1 *medias\nflottant 300 120 pancrop\nflottant 5 5 pancrop\nflottant 5 5 mixeur\n").expect("read back");
        assert_eq!(in_windows(&old), vec![vec![vec![Tab::PanCrop]], vec![vec![Tab::Mixer]]]);
        assert_eq!(old.windows[0].spot, Spot::default(), "over the middle of the editor");
        // A window without a known panel is none.
        assert!(Dock::parse("rustyveg-disposition 1\ngauche 1 *medias\nfenetre 1 2 300 400 0\ngroupe 1 *inconnu\n").expect("read back").windows.is_empty());
    }

    #[test]
    fn a_panel_of_its_own_opens_in_a_window_and_can_be_docked() {
        let mut d = Dock::default();
        assert!(!d.is_open(Tab::Flare));
        d.show_tab(Tab::Flare);
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::Flare]]]);
        // Beside the effects, then in its window again.
        d.back(Tab::Flare);
        assert!(d.windows.is_empty() && d.is_visible(Tab::Flare));
        assert!(d.right.iter().any(|g| g.tabs.windows(2).any(|t| t == [Tab::Fx, Tab::Flare])));
        d.out(Tab::Flare);
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::Flare]]]);
    }

    #[test]
    fn a_panel_leaves_for_a_window_and_comes_back_to_its_place() {
        let mut d = Dock::default();
        let docked = (d.left.clone(), d.right.clone());
        // Out, and back between the same tabs.
        d.show_tab(Tab::PanCrop);
        d.out(Tab::PanCrop);
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::PanCrop]]]);
        assert!(d.is_visible(Tab::PanCrop) && !d.right.iter().any(|g| g.tabs.contains(&Tab::PanCrop)));
        d.back(Tab::PanCrop);
        assert_eq!((tabs(&d.left), tabs(&d.right)), (tabs(&docked.0), tabs(&docked.1)));
        assert!(d.windows.is_empty() && d.is_visible(Tab::PanCrop));
        // Moved to another screen, closed, then asked for again: it is there again.
        let spot = Spot { at: Some([-1900, 200]), size: Some([1200, 800]), full: true };
        d.place(Tab::PanCrop, Drop::Alone(spot));
        d.spots.push((Tab::PanCrop, spot));
        d.close(Tab::PanCrop);
        assert!(!d.is_open(Tab::PanCrop) && d.windows.is_empty());
        d.show_tab(Tab::PanCrop);
        assert_eq!(d.windows[0].spot, spot);
        // Its neighbors are gone too: a group of its own, where theirs was.
        for tab in [Tab::Properties, Tab::Fx, Tab::Curves, Tab::Color, Tab::Markers, Tab::Project] {
            d.close(tab);
        }
        d.back(Tab::PanCrop);
        assert_eq!(tabs(&d.right), vec![vec![Tab::PanCrop], vec![Tab::Mixer, Tab::Scopes]]);
        // Another layout, then this one again: the windows come back, as others.
        d.out(Tab::Mixer);
        let id = d.windows[0].id;
        d.apply(Preset::Vegas);
        assert!(d.windows.is_empty() && d.spots.iter().any(|s| s.0 == Tab::PanCrop), "what is known of the windows stays");
        d.restore();
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::Mixer]]]);
        assert_ne!(d.windows[0].id, id);
    }

    #[test]
    fn a_window_holds_several_panels_and_moves_as_a_whole() {
        let mut d = Dock::default();
        d.out(Tab::PanCrop);
        let (id, side) = (d.windows[0].id, Side::Window(d.windows[0].id));
        d.place(Tab::Scopes, Drop::Insert(side, 1));
        d.place(Tab::Fx, Drop::Join(side, 0));
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::PanCrop, Tab::Fx], vec![Tab::Scopes]]]);
        assert_eq!(d.windows[0].title(), format!("{} · {}", Tab::Fx.title(), Tab::Scopes.title()));
        // The shortcut of a tab in front goes back to the one before, as in the editor.
        d.toggle_tab(Tab::PanCrop);
        assert!(d.is_visible(Tab::PanCrop) && d.windows[0].raise);
        d.toggle_tab(Tab::PanCrop);
        assert!(d.is_visible(Tab::Fx) && d.is_open(Tab::PanCrop));
        // One of them leaves for another screen: a second window.
        let spot = Spot { at: Some([2600, 600]), size: None, full: true };
        d.place(Tab::Scopes, Drop::Alone(spot));
        assert_eq!(in_windows(&d), vec![vec![vec![Tab::PanCrop, Tab::Fx]], vec![vec![Tab::Scopes]]]);
        // Alone in its window, it is that window that goes elsewhere.
        let alone = d.windows[1].id;
        d.place(Tab::Scopes, Drop::Alone(Spot { full: false, ..spot }));
        assert_eq!((d.windows[1].id, d.windows[1].moved, d.windows[1].spot.full), (alone, true, false));
        // Its last panel gone, the window is too.
        d.close(Tab::Scopes);
        assert_eq!(d.windows.iter().map(|w| w.id).collect::<Vec<_>>(), [id]);
    }

    /// The editor in small, without a screen: its main window, at the corner of the desktop, and the
    /// windows of its panels, beside it.
    struct Bench {
        ctx: egui::Context,
        dock: Dock,
        others: Rc<RefCell<Others>>,
        /// The commands of the keyboard, and what each window saw of it.
        run: Vec<Cmd>,
        seen: Vec<Key>,
        text: String,
        /// Where the media dragged were dropped in the main window.
        dropped: Vec<Pos2>,
    }

    /// The other windows, and what happens in them.
    #[derive(Default)]
    struct Others {
        ids: Vec<ViewportId>,
        events: Vec<egui::Event>,
    }

    /// The inside of a window of its own on the desktop.
    const BESIDE: Rect = Rect { min: pos2(2000.0, 100.0), max: pos2(2600.0, 700.0) };

    impl Bench {
        fn new(dock: Dock) -> Bench {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            ctx.set_embed_viewports(false);
            let others: Rc<RefCell<Others>> = Default::default();
            let shared = others.clone();
            egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
                let id = viewport.ids.this;
                let raw = {
                    let others = &mut *shared.borrow_mut();
                    others.ids.retain(|i| *i != id);
                    others.ids.push(id);
                    egui::RawInput { events: std::mem::take(&mut others.events), ..Bench::input(&others.ids, id, BESIDE) }
                };
                let _ = ctx.run_ui(raw, |ui| (viewport.viewport_ui_cb)(ui));
            });
            Bench { ctx, dock, others, run: Vec::new(), seen: Vec::new(), text: String::new(), dropped: Vec::new() }
        }

        fn input(others: &[ViewportId], id: ViewportId, inside: Rect) -> egui::RawInput {
            let info = |r: Rect| egui::ViewportInfo { inner_rect: Some(r), ..Default::default() };
            let mut raw = egui::RawInput { viewport_id: id, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, inside.size())), ..Default::default() };
            raw.viewports = others.iter().map(|o| (*o, info(BESIDE))).chain([(ViewportId::ROOT, info(Bench::MAIN))]).collect();
            raw
        }

        const MAIN: Rect = Rect { min: Pos2::ZERO, max: pos2(1600.0, 900.0) };

        /// A frame: what happens in the main window, and in the others.
        fn frame(&mut self, main: Vec<egui::Event>, others: Vec<egui::Event>) {
            self.others.borrow_mut().events.extend(others);
            let ctx = self.ctx.clone();
            let mut raw = Bench::input(&self.others.borrow().ids, ViewportId::ROOT, Bench::MAIN);
            raw.events = main;
            self.dock.deliver(&ctx, &mut raw);
            let Bench { dock, run, seen, text, dropped, .. } = self;
            let _ = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx().clone();
                dock.relay.begin(&ctx);
                for &(chord, cmd) in crate::keys::bindings().iter().filter(|b| !ctx.egui_wants_keyboard_input() || b.1.global()) {
                    run.extend(vec![cmd; crate::keys::pressed(&ctx, chord, !cmd.keep_event(), cmd.repeats())]);
                }
                let mut show = |ui: &mut egui::Ui, tab: Tab| {
                    if tab == Tab::PanCrop {
                        // At the top a field, then something to drag.
                        ui.add(egui::TextEdit::singleline(text).desired_width(200.0));
                        let r = ui.add(egui::Label::new("drag me").sense(Sense::drag()));
                        r.dnd_set_drag_payload(Payload::Media(Vec::new()));
                        seen.extend(ui.input(|i| i.events.iter().filter_map(|e| if let egui::Event::Key { key, pressed: true, .. } = e { Some(*key) } else { None }).collect::<Vec<_>>()));
                    }
                };
                dock.side_panels(ui, &mut show);
                let center = egui::CentralPanel::default().show(ui, |ui| ui.allocate_response(ui.available_size(), Sense::hover())).inner;
                dock.center_targets(center.rect);
                if center.dnd_release_payload::<Payload>().is_some() {
                    dropped.extend(ctx.pointer_interact_pos());
                }
                dock.show_windows(&ctx, Handle::default(), false, &mut show);
                run.append(&mut dock.asked);
                dock.finish(&ctx);
            });
        }

        fn frames(&mut self, n: usize) {
            (0..n).for_each(|_| self.frame(Vec::new(), Vec::new()));
        }
    }

    fn key(key: Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
        [true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }).to_vec()
    }

    fn button(pos: Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]
    }

    fn moved(pos: Pos2) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos)]
    }

    /// In the window of the Pan/Crop panel: its field, and what can be dragged below.
    const FIELD: Pos2 = pos2(60.0, 43.0);
    const THING: Pos2 = pos2(30.0, 66.0);

    #[test]
    fn the_shortcuts_work_from_every_window() {
        let mut b = Bench::new(Dock::default());
        b.dock.out(Tab::PanCrop);
        b.frames(3);
        b.frame(vec![], key(Key::Space, Default::default()));
        b.frames(2);
        assert_eq!(b.run, [Cmd::PlayStop], "once");
        assert!(b.seen.is_empty(), "and the panel does not have it as well");
        // A key that is no shortcut is for the panel.
        let free = Key::F35;
        b.frame(vec![], key(free, Default::default()));
        b.frames(2);
        assert_eq!((b.run.len(), std::mem::take(&mut b.seen)), (1, vec![free]));
        // Typing: the keys are for the text, but those that work everywhere.
        b.frame(vec![], button(FIELD, true));
        b.frame(vec![], button(FIELD, false));
        b.frames(1);
        assert!(b.dock.typing);
        let space = key(Key::Space, Default::default()).into_iter().chain([egui::Event::Text("a b".into())]).collect();
        b.frame(vec![], space);
        b.frame(vec![], key(Key::S, egui::Modifiers::CTRL));
        b.frames(2);
        assert_eq!(b.text, "a b");
        assert_eq!(b.run, [Cmd::PlayStop, Cmd::Save]);
        // The main window is taken again: nothing is being typed in the other.
        b.frame(vec![], vec![egui::Event::WindowFocused(false)]);
        b.frames(2);
    }

    #[test]
    fn what_is_dragged_from_a_window_is_dropped_on_the_main_one() {
        let mut b = Bench::new(Dock::default());
        b.dock.out(Tab::PanCrop);
        b.frames(3);
        // From the window beside, to the middle of the main one. The one it left from keeps the mouse.
        let to = |p: Pos2| p - BESIDE.min.to_vec2();
        b.frame(vec![], moved(THING));
        b.frame(vec![], button(THING, true));
        assert!(windows::any_down(&b.ctx));
        b.frame(vec![], moved(THING + vec2(20.0, 20.0)));
        b.frame(vec![], moved(to(pos2(800.0, 400.0))));
        b.frames(1);
        assert_eq!(b.ctx.pointer_latest_pos(), Some(pos2(800.0, 400.0)), "the main window sees it pass");
        assert!(b.dropped.is_empty());
        b.frame(vec![], button(to(pos2(820.0, 410.0)), false));
        b.frames(3);
        assert_eq!(b.dropped, [pos2(820.0, 410.0)]);
        assert!(!windows::any_down(&b.ctx) && !egui::DragAndDrop::has_any_payload(&b.ctx));
        // Released out of it: nowhere.
        b.frame(vec![], button(THING, true));
        b.frame(vec![], moved(to(pos2(800.0, 400.0))));
        b.frame(vec![], button(to(pos2(1800.0, 400.0)), false));
        b.frames(3);
        assert_eq!(b.dropped.len(), 1);
        assert!(!egui::DragAndDrop::has_any_payload(&b.ctx));
    }

    #[test]
    fn a_tab_is_dragged_out_of_the_editor_and_back() {
        let mut b = Bench::new(sample());
        b.frames(3);
        // The first tab on the left, dropped on another screen.
        let tab = pos2(20.0, 12.0);
        b.frame(button(tab, true), vec![]);
        b.frame(moved(tab + vec2(30.0, 30.0)), vec![]);
        b.frame(moved(pos2(-900.0, 300.0)), vec![]);
        b.frame(button(pos2(-900.0, 300.0), false), vec![]);
        b.frames(3);
        assert_eq!(in_windows(&b.dock), vec![vec![vec![Tab::Media]]]);
        assert_eq!(b.dock.windows[0].spot.at, Some([-960, 256]), "its title under the mouse");
        // Another one joins it, on its tabs.
        b.frame(button(tab, true), vec![]);
        b.frame(moved(tab + vec2(30.0, 30.0)), vec![]);
        b.frame(moved(BESIDE.min + vec2(100.0, 12.0)), vec![]);
        b.frames(1);
        assert!(b.dock.hover.is_some_and(|h| h.target.is_some()));
        b.frame(button(BESIDE.min + vec2(100.0, 12.0), false), vec![]);
        b.frames(3);
        assert_eq!(in_windows(&b.dock), vec![vec![vec![Tab::Media, Tab::Effects]]]);
        // From the window to the left edge of the preview.
        let to = |p: Pos2| p - BESIDE.min.to_vec2();
        b.frame(vec![], button(tab, true));
        b.frame(vec![], moved(tab + vec2(30.0, 30.0)));
        b.frames(1);
        let edge = b.dock.targets.iter().rev().find(|t| t.0 == ViewportId::ROOT && matches!(t.2, Drop::Insert(Side::Left, _))).expect("an edge").1.center();
        b.frame(vec![], moved(to(edge)));
        b.frame(vec![], button(to(edge), false));
        b.frames(3);
        assert_eq!(in_windows(&b.dock), vec![vec![vec![Tab::Effects]]]);
        assert_eq!(tabs(&b.dock.left), vec![vec![Tab::Transitions, Tab::AudioFx], vec![Tab::Media]]);
        // Escape gives up.
        b.frame(vec![], button(tab, true));
        b.frame(vec![], moved(tab + vec2(30.0, 30.0)));
        b.frame(vec![], key(Key::Escape, Default::default()));
        b.frame(vec![], button(to(edge), false));
        b.frames(3);
        assert_eq!(in_windows(&b.dock), vec![vec![vec![Tab::Effects]]]);
        // The button at the end of its tabs: back in its place.
        let end = pos2(BESIDE.width() - 10.0, 12.0);
        b.frame(vec![], button(end, true));
        b.frame(vec![], button(end, false));
        b.frames(3);
        assert!(b.dock.windows.is_empty() && b.dock.left[0].tabs.contains(&Tab::Effects));
    }

    fn in_windows(d: &Dock) -> Vec<Vec<Vec<Tab>>> {
        d.windows.iter().map(|w| tabs(&w.groups)).collect()
    }
}
