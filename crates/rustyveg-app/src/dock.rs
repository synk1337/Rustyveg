//! Panel layout: tabs that you arrange wherever you want.
//!
//! Two columns, left and right of the preview, made of stacked tab groups (the boundary between
//! two groups can be dragged), plus floating windows. A tab is **dragged by its
//! title**:
//! - onto the bar or the middle of a group: it joins that group;
//! - onto the top or bottom of a group: new group above or below;
//! - onto the left or right edge of the preview: it docks into that column;
//! - anywhere else: it becomes a floating window (which re-docks the same way, by its
//!   handle).
//!
//! Right-click on a tab: the same choices as a menu, and "Close"; the "Window" menu
//! reopens what was closed and offers ready-made layouts ([`Preset`]). The preview and
//! the timeline stay in the center. The layout is saved and restored at the next
//! launch.

use std::path::PathBuf;

use eframe::egui::{self, Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::tr;

use crate::icons;
use crate::theme::{self, ACCENT};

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
}

impl Tab {
    pub const ALL: [Tab; 14] = [Tab::Media, Tab::Text, Tab::Sounds, Tab::Effects, Tab::Transitions, Tab::AudioFx, Tab::Mixer, Tab::Properties, Tab::Fx, Tab::PanCrop, Tab::Color, Tab::Scopes, Tab::Gallery, Tab::Project];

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
        })
    }

    /// Its icon, in the header of a window.
    fn icon(self) -> &'static str {
        match self {
            Tab::Media => icons::FILM,
            Tab::Effects | Tab::Fx => icons::WAND,
            Tab::Transitions => icons::TRANSITION,
            Tab::AudioFx | Tab::Mixer => icons::SPEAKER,
            Tab::Sounds => icons::MUSIC,
            Tab::Properties => icons::OPTIONS,
            Tab::PanCrop => icons::ZONE,
            Tab::Project => icons::PROJECT,
            Tab::Color => icons::PALETTE,
            Tab::Scopes => icons::BEAT,
            Tab::Gallery => icons::CAMERA,
            Tab::Text => icons::CAPTIONS,
        }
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
        }
    }

    fn from_key(key: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.key() == key)
    }

    /// Size of a new floating window.
    fn float_size(self) -> Vec2 {
        match self {
            Tab::PanCrop => vec2(660.0, 600.0),
            Tab::Project => vec2(470.0, 620.0),
            Tab::Fx => vec2(380.0, 520.0),
            Tab::Mixer => vec2(460.0, 420.0),
            Tab::Color => vec2(440.0, 820.0),
            Tab::Scopes => vec2(520.0, 360.0),
            Tab::Gallery => vec2(440.0, 520.0),
            Tab::Sounds => vec2(360.0, 600.0),
            Tab::Text => vec2(420.0, 620.0),
            _ => vec2(300.0, 460.0),
        }
    }

    /// The panel manages its own space (otherwise: automatic vertical scrolling).
    fn fills(self) -> bool {
        matches!(self, Tab::Media | Tab::Effects | Tab::Transitions | Tab::AudioFx | Tab::Sounds | Tab::Fx | Tab::PanCrop | Tab::Mixer | Tab::Scopes | Tab::Text)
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
                (0.21, &[(0.58, Media, &[Media, Text, Sounds, Transitions, Effects, AudioFx]), (0.42, Properties, &[Properties, Fx, PanCrop, Project])]),
                (0.30, &[(0.64, Color, &[Color, Mixer, Gallery]), (0.36, Scopes, &[Scopes])]),
            ],
            Preset::Sources => [
                (0.21, &[(0.45, Media, &[Media, Text, Sounds, Gallery]), (0.55, Transitions, &[Transitions, Effects, AudioFx])]),
                (0.30, &[(0.62, Properties, &[Properties, Fx, PanCrop, Color, Project]), (0.38, Mixer, &[Mixer, Scopes])]),
            ],
            Preset::Vegas => [
                (0.30, &[(0.5, Media, &[Media, Text, Sounds, Transitions, Effects, AudioFx, Gallery]), (0.5, Properties, &[Properties, Fx, PanCrop, Color, Scopes, Project])]),
                (0.11, &[(1.0, Mixer, &[Mixer])]),
            ],
            Preset::Text => [
                (0.30, &[(1.0, Text, &[Text, Media, Sounds, Transitions, Effects, AudioFx, Gallery])]),
                (0.22, &[(0.62, Properties, &[Properties, Fx, PanCrop, Color, Project]), (0.38, Mixer, &[Mixer, Scopes])]),
            ],
            Preset::OneSide => [
                (0.0, &[]),
                (0.34, &[(0.36, Media, &[Media, Text, Sounds, Transitions, Effects, AudioFx, Gallery]), (0.40, Properties, &[Properties, Fx, PanCrop, Color, Project]), (0.24, Mixer, &[Mixer, Scopes])]),
            ],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    fn key(self) -> &'static str {
        match self {
            Side::Left => "gauche",
            Side::Right => "droite",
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

#[derive(Clone, Debug, PartialEq)]
struct Floating {
    tab: Tab,
    pos: Pos2,
    /// Position forced on the next frame (new window or moved by the program).
    place: bool,
    /// To bring to the front on the next frame.
    raise: bool,
}

/// Where a dragged tab (or one moved through the menu) lands.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Drop {
    /// In an existing group.
    Join(Side, usize),
    /// New group at position `n` of the column (0: at the very top).
    Insert(Side, usize),
    /// Floating window, top-left corner at this point.
    Float(Pos2),
}

enum Action {
    Close(Tab),
    Move(Tab, Drop),
}

pub struct Dock {
    left: Vec<Group>,
    right: Vec<Group>,
    floating: Vec<Floating>,
    left_width: f32,
    right_width: f32,
    /// Tab being dragged.
    dragging: Option<Tab>,
    /// Drop zones of the current frame (computed while drawing).
    targets: Vec<(Rect, Drop)>,
    actions: Vec<Action>,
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
fn fitting(widths: &[f32], front: usize, room: f32) -> Vec<(usize, f32)> {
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
            floating: Vec::new(),
            left_width: 250.0,
            right_width: 340.0,
            dragging: None,
            targets: Vec::new(),
            actions: Vec::new(),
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
        *self = Dock { persist, saved, generation, previous, ..dock };
    }

    fn serialize(&self) -> String {
        let mut out = format!("rustyveg-disposition 1\nlargeur-gauche {:.0}\nlargeur-droite {:.0}\n", self.left_width, self.right_width);
        for (side, groups) in [(Side::Left, &self.left), (Side::Right, &self.right)] {
            for g in groups {
                out += &format!("{} {:.3}", side.key(), g.weight);
                for (i, t) in g.tabs.iter().enumerate() {
                    out += &format!(" {}{}", if i == g.active { "*" } else { "" }, t.key());
                }
                out.push('\n');
            }
        }
        for f in &self.floating {
            out += &format!("flottant {:.0} {:.0} {}\n", f.pos.x, f.pos.y, f.tab.key());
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
        // Without a "connus" line: file from before the Color, Scopes, Sound effects and Transcript tabs.
        let mut known: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !matches!(t, Tab::Color | Tab::Scopes | Tab::Sounds | Tab::Text)).collect();
        for line in lines {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["largeur-gauche", v] => dock.left_width = v.parse().ok()?,
                ["largeur-droite", v] => dock.right_width = v.parse().ok()?,
                [side @ ("gauche" | "droite"), weight, tabs @ ..] => {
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
                        if *side == "gauche" { dock.left.push(g) } else { dock.right.push(g) }
                    }
                }
                ["connus", keys @ ..] => known = keys.iter().filter_map(|k| Tab::from_key(k)).collect(),
                ["flottant", x, y, key] => {
                    if let Some(tab) = Tab::from_key(key).filter(|t| !seen.contains(t)) {
                        seen.push(tab);
                        dock.floating.push(Floating { tab, pos: pos2(x.parse().ok()?, y.parse().ok()?), place: true, raise: false });
                    }
                }
                _ => {}
            }
        }
        if seen.is_empty() {
            return None;
        }
        // New tab docked by default: Color, with the mixer and the properties.
        if !known.contains(&Tab::Color) && !seen.contains(&Tab::Color) {
            match dock.right.first_mut() {
                Some(g) => g.tabs.push(Tab::Color),
                None => dock.right.push(Group::new(vec![Tab::Color])),
            }
        }
        // The sound effects, then the transcript: next to the project's media, wherever they are docked.
        for new in [Tab::Sounds, Tab::Text] {
            if known.contains(&new) || seen.contains(&new) {
                continue;
            }
            let place = |g: &Group| g.tabs.iter().position(|t| *t == Tab::Media);
            match dock.left.iter_mut().chain(&mut dock.right).find_map(|g| place(g).map(|i| (g, i))) {
                Some((g, i)) => {
                    g.tabs.insert(i + 1, new);
                    if g.active > i {
                        g.active += 1;
                    }
                }
                None => match dock.left.first_mut() {
                    Some(g) => g.tabs.push(new),
                    None => dock.left.push(Group::new(vec![new])),
                },
            }
        }
        Some(dock)
    }

    /// Saves the layout if it changed (mouse released: not during a gesture).
    pub fn save_if_changed(&mut self, idle: bool) {
        if !self.persist || !idle {
            return;
        }
        let text = self.serialize();
        if text != self.saved {
            let path = layout_path();
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).ok();
            }
            if let Err(e) = std::fs::write(&path, &text) {
                eprintln!("layout not saved ({}): {e}", path.display());
            }
            self.saved = text;
        }
    }

    fn groups(&mut self, side: Side) -> &mut Vec<Group> {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    fn find(&self, tab: Tab) -> Option<(Side, usize, usize)> {
        for (side, groups) in [(Side::Left, &self.left), (Side::Right, &self.right)] {
            for (gi, g) in groups.iter().enumerate() {
                if let Some(k) = g.tabs.iter().position(|t| *t == tab) {
                    return Some((side, gi, k));
                }
            }
        }
        None
    }

    /// Is the tab displayed (in front of its group, or as a window)?
    pub fn is_visible(&self, tab: Tab) -> bool {
        match self.find(tab) {
            Some((side, gi, k)) => {
                let groups = if side == Side::Left { &self.left } else { &self.right };
                groups[gi].active == k
            }
            None => self.floating.iter().any(|f| f.tab == tab),
        }
    }

    pub fn is_open(&self, tab: Tab) -> bool {
        self.find(tab).is_some() || self.floating.iter().any(|f| f.tab == tab)
    }

    /// Shows a tab: in front in its group, window to the front, or a new floating window
    /// in the middle of the screen if it was closed.
    pub fn show_tab(&mut self, tab: Tab, screen: Rect) {
        if let Some((side, gi, k)) = self.find(tab) {
            let g = &mut self.groups(side)[gi];
            if g.active != k {
                g.back = Some(g.active_tab());
                g.active = k;
            }
        } else if let Some(f) = self.floating.iter_mut().find(|f| f.tab == tab) {
            f.raise = true;
        } else {
            let size = tab.float_size();
            let pos = screen.center() - size / 2.0;
            self.floating.push(Floating { tab, pos: pos2(pos.x.max(screen.left() + 20.0), pos.y.max(screen.top() + 40.0)), place: true, raise: true });
        }
    }

    /// Alt+Enter, Alt+3 and the like: shows the tab; if it is already in front, a docked tab
    /// gives way to the previous one (it stays in its group), a window closes.
    pub fn toggle_tab(&mut self, tab: Tab, screen: Rect) {
        if !self.is_visible(tab) {
            self.show_tab(tab, screen);
        } else if let Some((side, gi, k)) = self.find(tab) {
            let g = &mut self.groups(side)[gi];
            let back = g.back.take().and_then(|b| g.tabs.iter().position(|t| *t == b)).filter(|b| *b != k);
            if let Some(b) = back.or((g.tabs.len() > 1).then(|| (k + 1) % g.tabs.len())) {
                g.active = b;
            }
        } else {
            self.close(tab);
        }
    }

    pub fn close(&mut self, tab: Tab) {
        self.detach(tab);
    }

    /// Removes the tab from where it is (empty groups disappear).
    fn detach(&mut self, tab: Tab) {
        for side in [Side::Left, Side::Right] {
            let groups = self.groups(side);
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
        self.floating.retain(|f| f.tab != tab);
    }

    fn place(&mut self, tab: Tab, drop: Drop) {
        // Dropped on its own group: it simply comes to the front.
        if let (Drop::Join(side, gi), Some((s, g, k))) = (drop, self.find(tab)) {
            if s == side && g == gi {
                self.groups(side)[gi].active = k;
                return;
            }
        }
        // The target indices are those from before the removal: the target group is found by its
        // content, which does not change.
        let anchor = match drop {
            Drop::Join(side, gi) | Drop::Insert(side, gi) => self.groups(side).get(gi).map(|g| g.tabs.clone()),
            Drop::Float(_) => None,
        };
        self.detach(tab);
        let locate = |groups: &Vec<Group>, anchor: &Option<Vec<Tab>>, fallback: usize| {
            anchor.as_ref().and_then(|a| groups.iter().position(|g| g.tabs.iter().any(|t| a.contains(t)))).unwrap_or(fallback.min(groups.len()))
        };
        match drop {
            Drop::Join(side, gi) => {
                let groups = self.groups(side);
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
                let groups = self.groups(side);
                // Insertion before the located group, or at the end of the column.
                let at = if anchor.is_none() { gi.min(groups.len()) } else { locate(groups, &anchor, gi) };
                let weight = groups.iter().map(|g| g.weight).sum::<f32>().max(1.0) / (groups.len() + 1) as f32;
                groups.insert(at.min(groups.len()), Group { weight, ..Group::new(vec![tab]) });
            }
            Drop::Float(pos) => self.floating.push(Floating { tab, pos, place: true, raise: true }),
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
        let mut groups = std::mem::take(self.groups(side));
        let n = groups.len();
        let total: f32 = groups.iter().map(|g| g.weight).sum::<f32>().max(1e-3);
        let room = (rect.height() - GAP * (n.saturating_sub(1)) as f32).max(40.0);
        let mut y = rect.top();
        for i in 0..n {
            let h = room * groups[i].weight / total;
            let grect = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), h));
            self.group_ui(ui, side, i, &mut groups[i], grect, show);
            y += h;
            if i + 1 < n {
                let split = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), GAP));
                // Easier to take than it is thick.
                let resp = ui.interact(split.expand2(vec2(0.0, 2.0)), egui::Id::unique(("rveg_dock_split", side.key(), i)), Sense::drag()).on_hover_cursor(CursorIcon::ResizeVertical);
                if resp.hovered() || resp.dragged() {
                    ui.painter().rect_filled(split.shrink2(vec2(0.0, 1.0)), 0.0, ACCENT);
                }
                if resp.dragged() {
                    let dw = resp.drag_delta().y / room * total;
                    let dw = shared(groups[i].weight, groups[i + 1].weight, total, dw);
                    groups[i].weight += dw;
                    groups[i + 1].weight -= dw;
                }
                y += GAP;
            }
        }
        *self.groups(side) = groups;
        ui.allocate_rect(rect, Sense::hover());
    }

    #[allow(clippy::too_many_arguments)]
    fn group_ui(&mut self, ui: &mut egui::Ui, side: Side, index: usize, g: &mut Group, rect: Rect, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, theme::PANEL);
        // ---- Tab bar, on one line: in a narrow column, the tabs without room wait in a menu ----
        let bar = Rect::from_min_size(rect.min, vec2(rect.width(), theme::TABS));
        painter.rect_filled(bar, 0.0, theme::TABS_BG);
        let front = g.active.min(g.tabs.len() - 1);
        let widths: Vec<f32> = g.tabs.iter().map(|t| painter.layout_no_wrap(t.title().into(), theme::font(theme::TAB), Color32::WHITE).size().x).collect();
        let shown = fitting(&widths, front, bar.width());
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
                self.dragging = Some(tab);
            }
            let resp = resp.on_hover_text(tr!("Drag to move elsewhere · right-click: options"));
            resp.context_menu(|ui| self.tab_menu(ui, tab, Some(side)));
        }
        if shown.len() < g.tabs.len() {
            let r = Rect::from_min_max(pos2(bar.right() - MORE, bar.top()), bar.max);
            let resp = ui.interact(r, egui::Id::unique(("rveg_more_tabs", side.key(), index)), Sense::click());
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
        // ---- Content ----
        let content = Rect::from_min_max(pos2(rect.left(), bar.bottom()), rect.max);
        if self.dragging.is_some() {
            let third = content.height() / 3.0;
            self.targets.push((Rect::from_min_max(content.min, pos2(content.right(), content.top() + third)), Drop::Insert(side, index)));
            self.targets.push((Rect::from_min_max(pos2(content.left(), content.bottom() - third), content.max), Drop::Insert(side, index + 1)));
            self.targets.push((bar.union(content.shrink2(vec2(0.0, third))), Drop::Join(side, index)));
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

    /// Menu of a tab (right-click): where to put it, or close it.
    fn tab_menu(&mut self, ui: &mut egui::Ui, tab: Tab, docked: Option<Side>) {
        ui.label(egui::RichText::new(tab.title()).strong());
        ui.separator();
        let float_at = ui.ctx().pointer_latest_pos().unwrap_or(pos2(200.0, 150.0));
        if docked != Some(Side::Left) && ui.button(tr!("Dock left")).clicked() {
            self.actions.push(Action::Move(tab, Drop::Join(Side::Left, usize::MAX)));
            ui.close();
        }
        if docked != Some(Side::Right) && ui.button(tr!("Dock right")).clicked() {
            self.actions.push(Action::Move(tab, Drop::Join(Side::Right, usize::MAX)));
            ui.close();
        }
        if let Some(side) = docked {
            if ui.button(tr!("In its own group (below)")).clicked() {
                self.actions.push(Action::Move(tab, Drop::Insert(side, usize::MAX)));
                ui.close();
            }
        }
        if docked.is_some() && ui.button(tr!("Floating window")).clicked() {
            self.actions.push(Action::Move(tab, Drop::Float(float_at - vec2(40.0, 10.0))));
            ui.close();
        }
        ui.separator();
        if ui.button(crate::theme::entry(tr!("Close\tMiddle-click"))).clicked() {
            self.actions.push(Action::Close(tab));
            ui.close();
        }
    }

    /// Preview edges: during a drag, a tab can be docked there into the neighboring column.
    pub fn center_targets(&mut self, center: Rect) {
        if self.dragging.is_none() {
            return;
        }
        let w = 90.0f32.min(center.width() / 3.0);
        let left = Rect::from_min_max(center.min, pos2(center.left() + w, center.bottom()));
        let right = Rect::from_min_max(pos2(center.right() - w, center.top()), center.max);
        self.targets.push((left, Drop::Insert(Side::Left, if self.left.is_empty() { 0 } else { usize::MAX })));
        self.targets.push((right, Drop::Insert(Side::Right, if self.right.is_empty() { 0 } else { usize::MAX })));
    }

    /// Floating windows.
    pub fn floating_windows(&mut self, ctx: &egui::Context, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let mut floating = std::mem::take(&mut self.floating);
        let mut closed = Vec::new();
        for f in &mut floating {
            let tab = f.tab;
            let mut open = true;
            let mut win = egui::Window::new(tab.title())
                .id(egui::Id::unique(("rveg_float", tab.key())))
                .default_size(tab.float_size())
                .title_bar(false)
                .resizable(true);
            win = if f.place { win.current_pos(f.pos) } else { win.default_pos(f.pos) };
            f.place = false;
            let resp = win.show(ctx, |ui| {
                let dock = icons::with(icons::GRIP, tr!("Dock"));
                let width = theme::button_width(ui, &dock) + 2.0;
                open = !theme::window_head_with(ui, tab.icon(), tab.title(), true, width, |ui| {
                    let grip = ui
                        .add(egui::Button::new(dock).sense(Sense::click_and_drag()))
                        .on_hover_text(tr!("Drag onto a column (or an edge of the preview) to dock this panel; click: options"));
                    if grip.drag_started() {
                        self.dragging = Some(tab);
                    }
                    egui::Popup::menu(&grip).show(|ui| self.tab_menu(ui, tab, None));
                    grip.context_menu(|ui| self.tab_menu(ui, tab, None));
                });
                if tab.fills() {
                    show(ui, tab);
                } else {
                    egui::ScrollArea::vertical().id_salt(("rveg_float_scroll", tab.key())).auto_shrink(false).show(ui, |ui| show(ui, tab));
                }
            });
            if let Some(resp) = resp {
                f.pos = resp.response.rect.min;
                if f.raise {
                    ctx.move_to_top(resp.response.layer_id);
                }
            }
            f.raise = false;
            if !open {
                closed.push(tab);
            }
        }
        // Windows created during this frame (menus) stay in self.floating.
        floating.append(&mut self.floating);
        self.floating = floating;
        for tab in closed {
            self.close(tab);
        }
    }

    /// End of frame: drop of the dragged tab, menu actions.
    pub fn finish(&mut self, ctx: &egui::Context) {
        if let Some(tab) = self.dragging {
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            let pointer = ctx.pointer_latest_pos();
            let target = pointer.and_then(|p| self.targets.iter().rev().find(|(r, _)| r.contains(p)).copied());
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("rveg_dock_overlay")));
            // All possible zones, discreet; the targeted one, clearly visible.
            for (r, d) in &self.targets {
                if matches!(d, Drop::Insert(..)) {
                    painter.rect_stroke(r.shrink(2.0), 3.0, Stroke::new(1.0, theme::faded(ACCENT, 0.28)), StrokeKind::Inside);
                }
            }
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
                    match d {
                        Drop::Join(..) => tr!("Add to this group"),
                        Drop::Insert(..) => tr!("New group here"),
                        Drop::Float(_) => tr!("Floating window"),
                    }
                }
                None => tr!("Release: floating window"),
            };
            if let Some(p) = pointer {
                let text = format!("{}  —  {label}", tab.title());
                let galley = painter.layout_no_wrap(text, theme::font(12.5), theme::BRIGHT);
                let pos = p + vec2(14.0, 10.0);
                painter.rect(Rect::from_min_size(pos - vec2(8.0, 5.0), galley.size() + vec2(16.0, 10.0)), theme::ROUND, theme::POPUP, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
                painter.galley(pos, galley, Color32::WHITE);
            }
            if !ctx.input(|i| i.pointer.primary_down()) {
                self.dragging = None;
                let drop = target.map(|(_, d)| d).unwrap_or(Drop::Float(pointer.unwrap_or(pos2(200.0, 150.0)) - vec2(60.0, 12.0)));
                self.actions.push(Action::Move(tab, drop));
            }
            ctx.request_repaint();
        }
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::Close(tab) => self.close(tab),
                Action::Move(tab, drop) => self.place(tab, drop),
            }
        }
    }

    /// "Window" menu of the menu bar.
    pub fn windows_menu(&mut self, ui: &mut egui::Ui, screen: Rect) {
        for tab in Tab::ALL {
            let mut open = self.is_open(tab);
            if ui.checkbox(&mut open, tab.title()).clicked() {
                if open {
                    self.show_tab(tab, screen);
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
        if ui.button(crate::theme::entry(tr!("Default layout\tAlt+D, D"))).clicked() {
            self.reset();
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(2560.0, 1360.0));
        assert!(d.is_visible(Tab::Properties));
        // Alt+Enter: the Project panel comes to the front, then gives the place back to Properties.
        d.toggle_tab(Tab::Project, screen);
        assert!(d.is_visible(Tab::Project) && !d.is_visible(Tab::Properties));
        d.toggle_tab(Tab::Project, screen);
        assert!(d.is_visible(Tab::Properties));
        assert!(d.is_open(Tab::Project), "it stays in its group");
        assert!(d.floating.is_empty());
    }

    #[test]
    fn default_layout_docks_every_tab() {
        let d = Dock::default();
        assert!(Tab::ALL.iter().all(|t| d.is_open(*t)) && d.floating.is_empty());
        // Media and effects on the left, clip settings then mixer on the right.
        assert_eq!(tabs(&d.left), vec![vec![Tab::Media, Tab::Text, Tab::Sounds, Tab::Gallery], vec![Tab::Transitions, Tab::Effects, Tab::AudioFx]]);
        assert_eq!(tabs(&d.right), vec![vec![Tab::Properties, Tab::Fx, Tab::PanCrop, Tab::Color, Tab::Project], vec![Tab::Mixer, Tab::Scopes]]);
        // A layout read back keeps its widths: nothing to recompute.
        assert!(Dock::parse(&d.serialize()).expect("read back").widths.is_none());
    }

    #[test]
    fn new_tabs_join_the_media_of_an_older_layout() {
        let old = "rustyveg-disposition 1\ngauche 1.0 transitions\ngauche 1.0 medias *galerie\ndroite 1.0 mixeur\nconnus medias transitions mixeur galerie couleur";
        let d = Dock::parse(old).expect("read");
        assert_eq!(tabs(&d.left), vec![vec![Tab::Transitions], vec![Tab::Media, Tab::Text, Tab::Sounds, Tab::Gallery]]);
        assert!(d.is_visible(Tab::Gallery), "the tab in front stays there");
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
            assert_eq!(seen.len(), Tab::ALL.len(), "{preset:?}");
            seen.sort_by_key(|t| Tab::ALL.iter().position(|a| a == t));
            assert_eq!(seen, Tab::ALL.to_vec(), "{preset:?}");
            assert!(d.floating.is_empty());
            assert!(Tab::ALL.iter().all(|t| d.is_open(*t)));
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
        // Floating window, then back to the left (new group at the top).
        d.place(Tab::Properties, Drop::Float(pos2(10.0, 20.0)));
        assert_eq!(d.right.len(), 1, "the empty group disappears");
        assert!(d.floating.iter().any(|f| f.tab == Tab::Properties));
        d.place(Tab::Properties, Drop::Insert(Side::Left, 0));
        assert_eq!(tabs(&d.left), vec![vec![Tab::Properties], vec![Tab::Media, Tab::Effects, Tab::AudioFx]]);
        assert!(d.floating.is_empty());
        // Emptied column: it disappears; a tab re-docks into it through the preview edge.
        for t in [Tab::Mixer, Tab::Color, Tab::Transitions] {
            d.close(t);
        }
        assert!(d.right.is_empty());
        d.place(Tab::Mixer, Drop::Insert(Side::Right, 0));
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer]]);
        // Showing a closed tab: floating window; Ctrl+K closes it again.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 900.0));
        d.toggle_tab(Tab::Project, screen);
        assert!(d.is_visible(Tab::Project));
        d.toggle_tab(Tab::Project, screen);
        assert!(!d.is_open(Tab::Project));
    }

    #[test]
    fn layout_round_trips_through_its_file() {
        let mut d = sample();
        d.place(Tab::Properties, Drop::Insert(Side::Right, 1));
        d.place(Tab::PanCrop, Drop::Float(pos2(300.0, 120.0)));
        d.right[0].weight = 2.5;
        d.left[0].active = 2;
        d.left_width = 280.0;
        let text = d.serialize();
        let back = Dock::parse(&text).expect("read back");
        assert_eq!(back.left, d.left);
        assert_eq!(back.right, d.right);
        assert_eq!(back.floating.len(), 1);
        assert_eq!(back.floating[0].tab, Tab::PanCrop);
        assert_eq!(back.left_width, 280.0);
        assert!(Dock::parse("something else").is_none());
        // A duplicate or unknown tab is ignored, not fatal.
        let odd = Dock::parse("rustyveg-disposition 1\ngauche 1 *medias inconnu medias\n").expect("read back");
        assert_eq!(tabs(&odd.left), vec![vec![Tab::Media, Tab::Text, Tab::Sounds]]);
        // Layout from before the Color tab: it joins the first right-hand group.
        let old = Dock::parse("rustyveg-disposition 1\ndroite 1.000 *mixeur proprietes\n").expect("read back");
        assert_eq!(tabs(&old.right), vec![vec![Tab::Mixer, Tab::Properties, Tab::Color]]);
        assert_eq!(old.right[0].active, 0, "the active tab does not change");
        // Closed on purpose since: it stays closed.
        let mut closed = sample();
        closed.close(Tab::Color);
        let back = Dock::parse(&closed.serialize()).expect("read back");
        assert!(!back.is_open(Tab::Color));
    }
}
