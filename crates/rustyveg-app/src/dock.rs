//! Disposition des panneaux : des onglets que l'on range où l'on veut.
//!
//! Deux colonnes, à gauche et à droite de l'aperçu, faites de groupes d'onglets empilés (la
//! limite entre deux groupes se glisse), et des fenêtres flottantes. Un onglet se **glisse par
//! son titre** :
//! - sur la barre ou le milieu d'un groupe : il rejoint ce groupe ;
//! - sur le haut ou le bas d'un groupe : nouveau groupe au-dessus ou en dessous ;
//! - sur le bord gauche ou droit de l'aperçu : il s'ancre dans cette colonne ;
//! - ailleurs : il devient une fenêtre flottante (qui se ré-ancre de la même façon, par sa
//!   poignée).
//!
//! Clic droit sur un onglet : les mêmes choix en menu, et « Fermer » ; le menu « Fenêtres »
//! rouvre ce qui a été fermé et propose des dispositions toutes prêtes ([`Preset`]). L'aperçu et
//! la timeline restent au centre. La disposition est enregistrée et retrouvée au lancement
//! suivant.

use std::path::PathBuf;

use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

/// Un panneau de l'interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Tab {
    Media,
    Effects,
    Transitions,
    AudioFx,
    Properties,
    Mixer,
    PanCrop,
    Fx,
    Project,
    Color,
    Scopes,
    Gallery,
}

impl Tab {
    pub const ALL: [Tab; 12] = [Tab::Media, Tab::Effects, Tab::Transitions, Tab::AudioFx, Tab::Mixer, Tab::Properties, Tab::Fx, Tab::PanCrop, Tab::Color, Tab::Scopes, Tab::Gallery, Tab::Project];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Media => "Médias",
            Tab::Effects => "Effets vidéo",
            Tab::Transitions => "Transitions",
            Tab::AudioFx => "Effets audio",
            Tab::Properties => "Propriétés",
            Tab::Mixer => "Mixeur",
            Tab::PanCrop => "Pan/Crop",
            Tab::Fx => "Effets",
            Tab::Project => "Projet",
            Tab::Color => "Couleur",
            Tab::Scopes => "Oscilloscopes",
            Tab::Gallery => "Galerie",
        }
    }

    /// Nom dans le fichier de disposition.
    fn key(self) -> &'static str {
        match self {
            Tab::Media => "medias",
            Tab::Effects => "effets-video",
            Tab::Transitions => "transitions",
            Tab::AudioFx => "effets-audio",
            Tab::Properties => "proprietes",
            Tab::Mixer => "mixeur",
            Tab::PanCrop => "pancrop",
            Tab::Fx => "effets",
            Tab::Project => "projet",
            Tab::Color => "couleur",
            Tab::Scopes => "oscilloscopes",
            Tab::Gallery => "galerie",
        }
    }

    fn from_key(key: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.key() == key)
    }

    /// Taille d'une fenêtre flottante neuve.
    fn float_size(self) -> Vec2 {
        match self {
            Tab::PanCrop => vec2(660.0, 600.0),
            Tab::Project => vec2(470.0, 620.0),
            Tab::Fx => vec2(380.0, 520.0),
            Tab::Mixer => vec2(460.0, 420.0),
            Tab::Color => vec2(440.0, 820.0),
            Tab::Scopes => vec2(520.0, 360.0),
            Tab::Gallery => vec2(440.0, 520.0),
            _ => vec2(300.0, 460.0),
        }
    }

    /// Le panneau gère lui-même sa place (sinon : défilement vertical automatique).
    fn fills(self) -> bool {
        matches!(self, Tab::PanCrop | Tab::Mixer | Tab::Scopes)
    }
}

/// Dispositions toutes prêtes : tous les onglets ancrés, rangés par usage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    /// Monter à gauche, finir à droite (couleur et son), oscilloscopes toujours visibles.
    Finishing,
    /// Ce qu'on glisse à gauche (médias et effets visibles ensemble), le clip à droite.
    Sources,
    /// Comme Vegas Pro : zone d'ancrage à gauche, mixeur étroit à droite.
    Vegas,
    /// Tout dans une colonne à droite, l'aperçu le plus grand possible.
    OneSide,
}

/// Un groupe d'une disposition : part de la hauteur, onglet de devant, onglets.
type PresetGroup = (f32, Tab, &'static [Tab]);

impl Preset {
    pub const ALL: [Preset; 4] = [Preset::Finishing, Preset::Sources, Preset::Vegas, Preset::OneSide];
    /// La disposition d'origine (premier lancement, Alt+D puis D).
    pub const DEFAULT: Preset = Preset::Sources;

    pub fn title(self) -> &'static str {
        match self {
            Preset::Finishing => "Montage | finitions",
            Preset::Sources => "Sources | réglages du clip",
            Preset::Vegas => "Comme Vegas Pro",
            Preset::OneSide => "Tout à droite",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Preset::Finishing => "À gauche, monter : médias, transitions et effets à poser ; propriétés, réglages d'effets et Pan/Crop du clip. À droite, finir : couleur, mixeur et galerie ensemble, oscilloscopes toujours visibles en dessous.",
            Preset::Sources => "À gauche, tout ce qu'on glisse sur la timeline, médias et effets visibles en même temps. À droite, tout ce qui règle le clip sélectionné au même endroit ; mixeur et oscilloscopes en dessous.",
            Preset::Vegas => "Comme Vegas Pro : une large zone d'onglets à gauche de l'aperçu (bibliothèques en haut, réglages en bas), le mixeur en colonne étroite à droite comme le bus maître.",
            Preset::OneSide => "L'aperçu le plus grand possible, à gauche ; tous les panneaux en une colonne à droite, du haut (ce qu'on ajoute) vers le bas (ce qu'on mesure).",
        }
    }

    /// Colonnes gauche et droite : part de la largeur de la fenêtre, groupes de haut en bas.
    fn columns(self) -> [(f32, &'static [PresetGroup]); 2] {
        use Tab::*;
        match self {
            Preset::Finishing => [
                (0.21, &[(0.58, Media, &[Media, Transitions, Effects, AudioFx]), (0.42, Properties, &[Properties, Fx, PanCrop, Project])]),
                (0.30, &[(0.64, Color, &[Color, Mixer, Gallery]), (0.36, Scopes, &[Scopes])]),
            ],
            Preset::Sources => [
                (0.21, &[(0.45, Media, &[Media, Gallery]), (0.55, Transitions, &[Transitions, Effects, AudioFx])]),
                (0.30, &[(0.62, Properties, &[Properties, Fx, PanCrop, Color, Project]), (0.38, Mixer, &[Mixer, Scopes])]),
            ],
            Preset::Vegas => [
                (0.30, &[(0.5, Media, &[Media, Transitions, Effects, AudioFx, Gallery]), (0.5, Properties, &[Properties, Fx, PanCrop, Color, Scopes, Project])]),
                (0.11, &[(1.0, Mixer, &[Mixer])]),
            ],
            Preset::OneSide => [
                (0.0, &[]),
                (0.34, &[(0.36, Media, &[Media, Transitions, Effects, AudioFx, Gallery]), (0.40, Properties, &[Properties, Fx, PanCrop, Color, Project]), (0.24, Mixer, &[Mixer, Scopes])]),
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

/// Onglets empilés au même endroit (un seul visible à la fois).
#[derive(Clone, Debug, PartialEq)]
struct Group {
    tabs: Vec<Tab>,
    active: usize,
    /// Part de la hauteur de la colonne.
    weight: f32,
    /// Onglet qui était devant avant qu'un raccourci en montre un autre (pour y revenir).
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
    /// Position imposée à la prochaine image (fenêtre neuve ou déplacée par le programme).
    place: bool,
    /// À mettre au premier plan à la prochaine image.
    raise: bool,
}

/// Où un onglet glissé (ou déplacé par menu) atterrit.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Drop {
    /// Dans un groupe existant.
    Join(Side, usize),
    /// Nouveau groupe à la place `n` de la colonne (0 : tout en haut).
    Insert(Side, usize),
    /// Fenêtre flottante, coin haut gauche à ce point.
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
    /// Onglet en cours de glisser.
    dragging: Option<Tab>,
    /// Zones de dépôt de l'image en cours (calculées en dessinant).
    targets: Vec<(Rect, Drop)>,
    actions: Vec<Action>,
    /// Dernière disposition écrite (on n'écrit le fichier que s'il y a du nouveau).
    saved: String,
    persist: bool,
    /// Largeurs des colonnes à fixer à la prochaine image, en part de la fenêtre.
    widths: Option<(f32, f32)>,
    /// Change à chaque nouvelle disposition : les colonnes reprennent alors leur largeur prévue.
    generation: u32,
    /// Disposition remplacée par la dernière disposition toute prête (pour y revenir).
    previous: Option<String>,
}

const TAB_H: f32 = 24.0;
const SPLIT_H: f32 = 6.0;
const ACCENT: Color32 = Color32::from_rgb(110, 150, 240);

impl Default for Dock {
    fn default() -> Self {
        Dock::from_preset(Preset::DEFAULT)
    }
}

impl Dock {
    /// Sans aucun onglet (base pour relire un fichier).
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

    /// Une disposition toute prête ; les colonnes prennent leur largeur à la première image.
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
    /// Disposition enregistrée (ou celle par défaut) ; `persist` : la retrouver et l'enregistrer.
    pub fn load(persist: bool) -> Dock {
        let mut dock = if persist { std::fs::read_to_string(layout_path()).ok().and_then(|t| Dock::parse(&t)).unwrap_or_default() } else { Dock::default() };
        dock.persist = persist;
        dock.saved = dock.serialize();
        dock
    }

    /// Revient à la disposition d'origine.
    pub fn reset(&mut self) {
        self.replace_with(Dock::default());
    }

    /// Range tous les onglets selon une disposition toute prête.
    pub fn apply(&mut self, preset: Preset) {
        self.replace_with(Dock::from_preset(preset));
    }

    /// La disposition d'avant la dernière disposition toute prête, s'il y en a une.
    pub fn can_restore(&self) -> bool {
        self.previous.is_some()
    }

    pub fn restore(&mut self) {
        if let Some(dock) = self.previous.take().and_then(|text| Dock::parse(&text)) {
            self.replace_with(dock);
            self.previous = None;
        }
    }

    /// Nouvelle disposition, en gardant de quoi revenir à l'actuelle.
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
        // Onglets existants à l'enregistrement : un onglet apparu depuis sera rangé à sa place
        // par défaut, sans rouvrir ceux qu'on a fermés exprès.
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
        // Sans ligne « connus » : fichier d'avant les onglets Couleur et Oscilloscopes.
        let mut known: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !matches!(t, Tab::Color | Tab::Scopes)).collect();
        for line in lines {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["largeur-gauche", v] => dock.left_width = v.parse().ok()?,
                ["largeur-droite", v] => dock.right_width = v.parse().ok()?,
                [side @ ("gauche" | "droite"), weight, tabs @ ..] => {
                    let mut g = Group::new(Vec::new());
                    g.weight = weight.parse::<f32>().ok()?.clamp(0.05, 20.0);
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
        // Nouvel onglet ancré par défaut : Couleur, avec le mixeur et les propriétés.
        if !known.contains(&Tab::Color) && !seen.contains(&Tab::Color) {
            match dock.right.first_mut() {
                Some(g) => g.tabs.push(Tab::Color),
                None => dock.right.push(Group::new(vec![Tab::Color])),
            }
        }
        Some(dock)
    }

    /// Enregistre la disposition si elle a changé (souris relâchée : pas pendant un geste).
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
                eprintln!("disposition non enregistrée ({}) : {e}", path.display());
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

    /// L'onglet est-il affiché (au premier plan de son groupe, ou en fenêtre) ?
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

    /// Montre un onglet : devant dans son groupe, fenêtre au premier plan, ou nouvelle fenêtre
    /// flottante au milieu de l'écran s'il était fermé.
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

    /// Alt+Entrée, Alt+3 et compagnie : montre l'onglet ; s'il est déjà devant, un onglet ancré
    /// laisse la place à celui d'avant (il reste dans son groupe), une fenêtre se ferme.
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

    /// Retire l'onglet de là où il est (les groupes vides disparaissent).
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
        // Déposé sur son propre groupe : il y passe simplement devant.
        if let (Drop::Join(side, gi), Some((s, g, k))) = (drop, self.find(tab)) {
            if s == side && g == gi {
                self.groups(side)[gi].active = k;
                return;
            }
        }
        // Les indices visés sont ceux d'avant le retrait : on repère le groupe cible par son
        // contenu, qui ne change pas.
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
                // Insertion avant le groupe repéré, ou en fin de colonne.
                let at = if anchor.is_none() { gi.min(groups.len()) } else { locate(groups, &anchor, gi) };
                let weight = groups.iter().map(|g| g.weight).sum::<f32>().max(1.0) / (groups.len() + 1) as f32;
                groups.insert(at.min(groups.len()), Group { weight, ..Group::new(vec![tab]) });
            }
            Drop::Float(pos) => self.floating.push(Floating { tab, pos, place: true, raise: true }),
        }
    }

    /// Les deux colonnes ancrées (à appeler à la place des anciens panneaux latéraux).
    pub fn side_panels(&mut self, ui: &mut egui::Ui, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        self.targets.clear();
        if let Some((l, r)) = self.widths.take() {
            let w = ui.ctx().content_rect().width();
            self.left_width = (l * w).round().max(220.0);
            self.right_width = (r * w).round().max(260.0);
        }
        if !self.left.is_empty() {
            let r = egui::Panel::left(("dock_gauche", self.generation)).resizable(true).default_size(self.left_width).min_size(150.0).show(ui, |ui| self.column(ui, Side::Left, show));
            self.left_width = r.response.rect.width().round();
        }
        if !self.right.is_empty() {
            let r = egui::Panel::right(("dock_droite", self.generation)).resizable(true).default_size(self.right_width).min_size(150.0).show(ui, |ui| self.column(ui, Side::Right, show));
            self.right_width = r.response.rect.width().round();
        }
    }

    fn column(&mut self, ui: &mut egui::Ui, side: Side, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let rect = ui.available_rect_before_wrap();
        let mut groups = std::mem::take(self.groups(side));
        let n = groups.len();
        let total: f32 = groups.iter().map(|g| g.weight).sum::<f32>().max(1e-3);
        let room = (rect.height() - SPLIT_H * (n.saturating_sub(1)) as f32).max(40.0);
        let mut y = rect.top();
        for i in 0..n {
            let h = room * groups[i].weight / total;
            let grect = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), h));
            self.group_ui(ui, side, i, &mut groups[i], grect, show);
            y += h;
            if i + 1 < n {
                let split = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), SPLIT_H));
                let resp = ui.interact(split, egui::Id::unique(("rveg_dock_split", side.key(), i)), Sense::drag()).on_hover_cursor(CursorIcon::ResizeVertical);
                let color = if resp.hovered() || resp.dragged() { ACCENT } else { Color32::from_rgb(52, 56, 66) };
                ui.painter().hline(split.x_range(), split.center().y, Stroke::new(2.0, color));
                if resp.dragged() {
                    let dw = resp.drag_delta().y / room * total;
                    let min = total * 0.08;
                    let dw = dw.clamp(min - groups[i].weight, groups[i + 1].weight - min);
                    groups[i].weight += dw;
                    groups[i + 1].weight -= dw;
                }
                y += SPLIT_H;
            }
        }
        *self.groups(side) = groups;
        ui.allocate_rect(rect, Sense::hover());
    }

    #[allow(clippy::too_many_arguments)]
    fn group_ui(&mut self, ui: &mut egui::Ui, side: Side, index: usize, g: &mut Group, rect: Rect, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let painter = ui.painter().with_clip_rect(rect);
        // ---- Barre d'onglets (sur plusieurs lignes si la colonne est étroite) ----
        let font = FontId::proportional(12.5);
        let mut chips = Vec::new();
        let (mut x, mut y) = (rect.left() + 2.0, rect.top());
        for (k, tab) in g.tabs.iter().enumerate() {
            let w = painter.layout_no_wrap(tab.title().into(), font.clone(), Color32::WHITE).size().x + 18.0;
            if x + w > rect.right() - 2.0 && x > rect.left() + 2.0 {
                x = rect.left() + 2.0;
                y += TAB_H;
            }
            chips.push((k, *tab, Rect::from_min_size(pos2(x, y + 2.0), vec2(w, TAB_H - 2.0))));
            x += w + 2.0;
        }
        let bar = Rect::from_min_max(rect.min, pos2(rect.right(), y + TAB_H));
        painter.rect_filled(bar, 0.0, Color32::from_rgb(34, 36, 43));
        for (k, tab, r) in chips {
            let resp = ui.interact(r, egui::Id::unique(("rveg_tab", tab.key())), Sense::click_and_drag());
            let active = k == g.active.min(g.tabs.len() - 1);
            let bg = if active {
                Color32::from_rgb(58, 63, 78)
            } else if resp.hovered() {
                Color32::from_rgb(48, 52, 63)
            } else {
                Color32::from_rgb(40, 43, 52)
            };
            painter.rect_filled(r, egui::CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, bg);
            if active {
                painter.hline(r.x_range(), r.top() + 1.0, Stroke::new(2.0, ACCENT));
            }
            painter.text(r.center(), Align2::CENTER_CENTER, tab.title(), font.clone(), if active { Color32::WHITE } else { Color32::from_rgb(170, 176, 190) });
            if resp.clicked() {
                g.active = k;
            }
            if resp.middle_clicked() {
                self.actions.push(Action::Close(tab));
            }
            if resp.drag_started() {
                self.dragging = Some(tab);
            }
            let resp = resp.on_hover_text("Glisser pour ranger ailleurs · clic droit : options");
            resp.context_menu(|ui| self.tab_menu(ui, tab, Some(side)));
        }
        // ---- Contenu ----
        let content = Rect::from_min_max(pos2(rect.left(), bar.bottom()), rect.max);
        if self.dragging.is_some() {
            let third = content.height() / 3.0;
            self.targets.push((Rect::from_min_max(content.min, pos2(content.right(), content.top() + third)), Drop::Insert(side, index)));
            self.targets.push((Rect::from_min_max(pos2(content.left(), content.bottom() - third), content.max), Drop::Insert(side, index + 1)));
            self.targets.push((bar.union(content.shrink2(vec2(0.0, third))), Drop::Join(side, index)));
        }
        let tab = g.active_tab();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(content.shrink2(vec2(4.0, 3.0))).layout(egui::Layout::top_down(egui::Align::Min)).id_salt(("rveg_dock_content", tab.key())));
        child.set_clip_rect(content.intersect(ui.clip_rect()));
        if tab.fills() {
            show(&mut child, tab);
        } else {
            egui::ScrollArea::vertical().id_salt(("rveg_dock_scroll", tab.key())).auto_shrink(false).show(&mut child, |ui| show(ui, tab));
        }
    }

    /// Menu d'un onglet (clic droit) : où le ranger, ou le fermer.
    fn tab_menu(&mut self, ui: &mut egui::Ui, tab: Tab, docked: Option<Side>) {
        ui.label(egui::RichText::new(tab.title()).strong());
        ui.separator();
        let float_at = ui.ctx().pointer_latest_pos().unwrap_or(pos2(200.0, 150.0));
        if docked != Some(Side::Left) && ui.button("Ancrer à gauche").clicked() {
            self.actions.push(Action::Move(tab, Drop::Join(Side::Left, usize::MAX)));
            ui.close();
        }
        if docked != Some(Side::Right) && ui.button("Ancrer à droite").clicked() {
            self.actions.push(Action::Move(tab, Drop::Join(Side::Right, usize::MAX)));
            ui.close();
        }
        if let Some(side) = docked {
            if ui.button("Dans son propre groupe (en dessous)").clicked() {
                self.actions.push(Action::Move(tab, Drop::Insert(side, usize::MAX)));
                ui.close();
            }
        }
        if docked.is_some() && ui.button("Fenêtre flottante").clicked() {
            self.actions.push(Action::Move(tab, Drop::Float(float_at - vec2(40.0, 10.0))));
            ui.close();
        }
        ui.separator();
        if ui.button("Fermer\tclic molette").clicked() {
            self.actions.push(Action::Close(tab));
            ui.close();
        }
    }

    /// Bords de l'aperçu : pendant un glisser, on peut y ancrer un onglet dans la colonne voisine.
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

    /// Fenêtres flottantes.
    pub fn floating_windows(&mut self, ctx: &egui::Context, show: &mut dyn FnMut(&mut egui::Ui, Tab)) {
        let mut floating = std::mem::take(&mut self.floating);
        let mut closed = Vec::new();
        for f in &mut floating {
            let tab = f.tab;
            let mut open = true;
            let mut win = egui::Window::new(tab.title())
                .id(egui::Id::unique(("rveg_float", tab.key())))
                .default_size(tab.float_size())
                .collapsible(false)
                .resizable(true)
                .open(&mut open);
            win = if f.place { win.current_pos(f.pos) } else { win.default_pos(f.pos) };
            f.place = false;
            let resp = win.show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let grip = ui
                        .add(egui::Button::new(egui::RichText::new("⠿ Ancrer").size(12.0)).sense(Sense::click_and_drag()))
                        .on_hover_text("Glissez sur une colonne (ou un bord de l'aperçu) pour ancrer ce panneau ; clic : options");
                    if grip.drag_started() {
                        self.dragging = Some(tab);
                    }
                    egui::Popup::menu(&grip).show(|ui| self.tab_menu(ui, tab, None));
                    grip.context_menu(|ui| self.tab_menu(ui, tab, None));
                });
                ui.separator();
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
        // Les fenêtres créées pendant cette image (menus) restent dans self.floating.
        floating.append(&mut self.floating);
        self.floating = floating;
        for tab in closed {
            self.close(tab);
        }
    }

    /// Fin d'image : dépôt de l'onglet glissé, actions des menus.
    pub fn finish(&mut self, ctx: &egui::Context) {
        if let Some(tab) = self.dragging {
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            let pointer = ctx.pointer_latest_pos();
            let target = pointer.and_then(|p| self.targets.iter().rev().find(|(r, _)| r.contains(p)).copied());
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("rveg_dock_overlay")));
            // Toutes les zones possibles, discrètes ; celle visée, bien visible.
            for (r, d) in &self.targets {
                if matches!(d, Drop::Insert(..)) {
                    painter.rect_stroke(r.shrink(2.0), 4.0, Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 150, 240, 70)), StrokeKind::Inside);
                }
            }
            let label = match target {
                Some((r, d)) => {
                    let shown = match d {
                        Drop::Insert(..) => {
                            let band = if r.height() > 60.0 { r.shrink(4.0) } else { r };
                            painter.rect_filled(band, 4.0, Color32::from_rgba_unmultiplied(110, 150, 240, 70));
                            band
                        }
                        _ => r,
                    };
                    painter.rect_stroke(shown, 4.0, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
                    match d {
                        Drop::Join(..) => "Ajouter à ce groupe",
                        Drop::Insert(..) => "Nouveau groupe ici",
                        Drop::Float(_) => "Fenêtre flottante",
                    }
                }
                None => "Lâcher : fenêtre flottante",
            };
            if let Some(p) = pointer {
                let text = format!("{}  —  {label}", tab.title());
                let galley = painter.layout_no_wrap(text, FontId::proportional(12.5), Color32::WHITE);
                let pos = p + vec2(14.0, 10.0);
                painter.rect_filled(Rect::from_min_size(pos - vec2(6.0, 4.0), galley.size() + vec2(12.0, 8.0)), 5.0, Color32::from_rgba_unmultiplied(30, 40, 70, 235));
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

    /// Menu « Fenêtres » de la barre de menus.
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
        ui.menu_button("Dispositions", |ui| {
            for preset in Preset::ALL {
                let title = if preset == Preset::DEFAULT { format!("{}  (par défaut)", preset.title()) } else { preset.title().to_owned() };
                if ui.button(title).on_hover_text(preset.hint()).clicked() {
                    self.apply(preset);
                    ui.close();
                }
            }
            ui.separator();
            if ui.add_enabled(self.can_restore(), egui::Button::new("Revenir à la disposition d'avant")).clicked() {
                self.restore();
                ui.close();
            }
        });
        if ui.button("Disposition par défaut\tAlt+D, D").clicked() {
            self.reset();
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(groups: &[Group]) -> Vec<Vec<Tab>> {
        groups.iter().map(|g| g.tabs.clone()).collect()
    }

    /// Une disposition fixe pour les tests (celle par défaut peut changer).
    fn sample() -> Dock {
        Dock {
            left: vec![Group::new(vec![Tab::Media, Tab::Effects, Tab::Transitions, Tab::AudioFx])],
            right: vec![Group::new(vec![Tab::Mixer, Tab::Properties, Tab::Color])],
            ..Dock::empty()
        }
    }

    #[test]
    fn shortcuts_bring_a_docked_tab_forward_and_back() {
        let mut d = Dock::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(2560.0, 1360.0));
        assert!(d.is_visible(Tab::Properties));
        // Alt+Entrée : le panneau Projet passe devant, puis rend la place aux Propriétés.
        d.toggle_tab(Tab::Project, screen);
        assert!(d.is_visible(Tab::Project) && !d.is_visible(Tab::Properties));
        d.toggle_tab(Tab::Project, screen);
        assert!(d.is_visible(Tab::Properties));
        assert!(d.is_open(Tab::Project), "il reste rangé dans son groupe");
        assert!(d.floating.is_empty());
    }

    #[test]
    fn default_layout_docks_every_tab() {
        let d = Dock::default();
        assert!(Tab::ALL.iter().all(|t| d.is_open(*t)) && d.floating.is_empty());
        // Médias et effets à gauche, réglages du clip puis mixeur à droite.
        assert_eq!(tabs(&d.left), vec![vec![Tab::Media, Tab::Gallery], vec![Tab::Transitions, Tab::Effects, Tab::AudioFx]]);
        assert_eq!(tabs(&d.right), vec![vec![Tab::Properties, Tab::Fx, Tab::PanCrop, Tab::Color, Tab::Project], vec![Tab::Mixer, Tab::Scopes]]);
        // Une disposition relue garde ses largeurs : rien à recalculer.
        assert!(Dock::parse(&d.serialize()).expect("relu").widths.is_none());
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
            // Relue depuis son fichier, elle est identique.
            let back = Dock::parse(&d.serialize()).expect("relu");
            assert_eq!((back.left, back.right), (d.left.clone(), d.right.clone()), "{preset:?}");
            // Et l'on revient à celle d'avant.
            d.restore();
            assert_eq!(tabs(&d.left), tabs(&sample().left));
            assert!(!d.can_restore());
        }
    }

    #[test]
    fn moving_tabs_between_groups_columns_and_windows() {
        let mut d = sample();
        // Transitions rejoint le groupe de droite.
        d.place(Tab::Transitions, Drop::Join(Side::Right, 0));
        assert_eq!(tabs(&d.left), vec![vec![Tab::Media, Tab::Effects, Tab::AudioFx]]);
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer, Tab::Properties, Tab::Color, Tab::Transitions]]);
        assert!(d.is_visible(Tab::Transitions), "l'onglet déposé passe devant");
        // Propriétés : nouveau groupe sous le mixeur.
        d.place(Tab::Properties, Drop::Insert(Side::Right, 1));
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer, Tab::Color, Tab::Transitions], vec![Tab::Properties]]);
        // Fenêtre flottante, puis retour à gauche (nouveau groupe en haut).
        d.place(Tab::Properties, Drop::Float(pos2(10.0, 20.0)));
        assert_eq!(d.right.len(), 1, "le groupe vide disparaît");
        assert!(d.floating.iter().any(|f| f.tab == Tab::Properties));
        d.place(Tab::Properties, Drop::Insert(Side::Left, 0));
        assert_eq!(tabs(&d.left), vec![vec![Tab::Properties], vec![Tab::Media, Tab::Effects, Tab::AudioFx]]);
        assert!(d.floating.is_empty());
        // Colonne vidée : elle disparaît ; un onglet s'y ré-ancre par le bord de l'aperçu.
        for t in [Tab::Mixer, Tab::Color, Tab::Transitions] {
            d.close(t);
        }
        assert!(d.right.is_empty());
        d.place(Tab::Mixer, Drop::Insert(Side::Right, 0));
        assert_eq!(tabs(&d.right), vec![vec![Tab::Mixer]]);
        // Montrer un onglet fermé : fenêtre flottante ; Ctrl+K le referme.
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
        let back = Dock::parse(&text).expect("relu");
        assert_eq!(back.left, d.left);
        assert_eq!(back.right, d.right);
        assert_eq!(back.floating.len(), 1);
        assert_eq!(back.floating[0].tab, Tab::PanCrop);
        assert_eq!(back.left_width, 280.0);
        assert!(Dock::parse("autre chose").is_none());
        // Un onglet en double ou inconnu est ignoré, pas fatal.
        let odd = Dock::parse("rustyveg-disposition 1\ngauche 1 *medias inconnu medias\n").expect("relu");
        assert_eq!(tabs(&odd.left), vec![vec![Tab::Media]]);
        // Disposition d'avant l'onglet Couleur : il rejoint le premier groupe de droite.
        let old = Dock::parse("rustyveg-disposition 1\ndroite 1.000 *mixeur proprietes\n").expect("relu");
        assert_eq!(tabs(&old.right), vec![vec![Tab::Mixer, Tab::Properties, Tab::Color]]);
        assert_eq!(old.right[0].active, 0, "l'onglet actif ne change pas");
        // Fermé exprès depuis : il reste fermé.
        let mut closed = sample();
        closed.close(Tab::Color);
        let back = Dock::parse(&closed.serialize()).expect("relu");
        assert!(!back.is_open(Tab::Color));
    }
}
