//! La timeline : tout le montage se fait ici, à la souris, sans changer d'outil.
//!
//! - glisser un événement : déplacer (et changer de piste) ; Maj désactive le magnétisme ;
//! - glisser un bord : rogner (dans un chevauchement, la fin du clip recouvert passe devant le
//!   clip suivant, comme son début) ; **Ctrl + glisser** le bord droit : changer le débit ;
//! - tirer un coin supérieur, puis glisser la barre jaune : fondu d'entrée / de sortie ;
//! - icônes en haut à droite d'un clip vidéo : panneaux Pan/Crop et Effets ;
//! - en-têtes de piste : M (muette), S (solo), FX (effets de la piste) ;
//! - enveloppes de piste (`V` / `P` ou menu de l'en-tête) : volume, balance, opacité, par-dessus
//!   les événements ; glisser la ligne ou un point, double-clic = point, clic droit = courbe ;
//! - superposer deux événements : fondu enchaîné automatique ; y déposer une transition : la changer ;
//! - clic droit sur la barre d'un fondu, dedans, ou dans un chevauchement : sa courbe ;
//! - point de vélocité : sa vitesse au survol ; clic droit : la taper (champ déjà sélectionné),
//!   vitesses toutes faites, supprimer, courbe ;
//! - glisser près d'un bord : la timeline défile d'elle-même ;
//! - molette : zoom autour de la souris ; Ctrl + molette : pistes ; Maj + molette : défilement ;
//!   Ctrl + Maj + molette : curseur (ou bord en rognage au clavier) ; avec Alt : image par image ;
//! - Maj + clic : sélection par plage ; Ctrl + Maj + glisser sur un événement : région ;
//!   double-clic sur un événement : région sur toute son étendue ;
//! - clic dans la règle : déplacer le curseur ; clic droit : menu de l'événement ;
//! - glisser-déposer depuis les panneaux : médias, effets, transitions ; depuis l'Explorateur :
//!   des fichiers, posés là où on les lâche. Un média glissé montre son fantôme : la place qu'il
//!   prendra (image, son, durée).

use std::collections::HashMap;
use std::sync::Arc;

use rveg_core::{Curve, Envelope, FrameRate, MAX_VELOCITY, MIN_VELOCITY, PluginRef, Time};
use rveg_engine::edit::{self, Kind};
use rveg_engine::{Fade, Id, Project, VideoEvent};
use rveg_video::VideoSource;
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::app::{FxTarget, Payload, State};
use crate::dock::Tab;
use crate::file_drop::FileDrag;
use crate::thumbs::Thumbs;

const HEADER_W: f32 = 176.0;
const RULER_H: f32 = 28.0;
/// Bande de la région de rendu, au-dessus de la règle.
const REGION_H: f32 = 14.0;
/// Distance (px) à laquelle la souris « attrape » la tête de lecture.
const CURSOR_GRAB: f32 = 5.0;
const VIDEO_H: f32 = 76.0;
const AUDIO_H: f32 = 64.0;
/// Hauteurs possibles d'une piste (glisser le bord inférieur de son en-tête).
const MIN_TRACK_H: f32 = 40.0;
const MAX_TRACK_H: f32 = 360.0;
const STRIP_H: f32 = 16.0;
const EDGE: f32 = 6.0;
const SNAP_PX: f32 = 9.0;
const SCROLLBAR_H: f32 = 12.0;

const BG: Color32 = Color32::from_rgb(30, 32, 38);
const LANE_A: Color32 = Color32::from_rgb(38, 41, 49);
const LANE_B: Color32 = Color32::from_rgb(34, 37, 44);
const HEADER_BG: Color32 = Color32::from_rgb(44, 47, 56);
const HEADER_SEL: Color32 = Color32::from_rgb(62, 68, 84);
const CURSOR: Color32 = Color32::from_rgb(255, 140, 40);
const CURSOR_HOT: Color32 = Color32::from_rgb(255, 196, 110);
const REGION: Color32 = Color32::from_rgb(90, 190, 255);
const MARKER: Color32 = Color32::from_rgb(240, 200, 60);
/// Barre et carré jaunes des fondus.
const HANDLE: Color32 = Color32::from_rgb(255, 204, 36);
const HANDLE_HOT: Color32 = Color32::from_rgb(255, 240, 140);
/// Défilement automatique : marge (px) près des bords des pistes où il démarre pendant un glisser.
const AUTOSCROLL_ZONE: f32 = 36.0;
const TEXT: Color32 = Color32::from_rgb(215, 220, 230);
const DIM: Color32 = Color32::from_rgb(130, 136, 150);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Zone {
    Body,
    Left,
    Right,
    FadeIn,
    FadeOut,
    /// Point `n` de l'enveloppe de vélocité.
    VelKey(usize),
    /// Ligne de l'enveloppe de vélocité (double-clic : nouveau point).
    VelLine,
    /// Icône Pan/Crop de l'événement (clic : ouvre le panneau Pan/Crop).
    PanCropIcon,
    /// Icône des effets de l'événement (clic : ouvre le panneau des effets).
    FxIcon,
    /// Icône d'étalonnage de l'événement (clic : ouvre le panneau Couleur).
    ColorIcon,
    /// Point d'une enveloppe de piste (le `Hit` désigne alors la piste, pas un événement).
    EnvKey(TrackEnv, usize),
    /// Ligne d'une enveloppe de piste : glisser = monter ou descendre ce segment ; double-clic
    /// = nouveau point.
    EnvLine(TrackEnv),
}

/// Largeur d'une icône d'événement.
const ICON_W: f32 = 18.0;

/// Icônes couleur, Pan/Crop et effets, en haut à droite de la partie visible d'un événement
/// vidéo assez large (`x0`, `x1` : bords visibles ; `top` : haut de l'événement).
fn event_icons(x0: f32, x1: f32, top: f32) -> Option<[Rect; 3]> {
    if x1 - x0 < 110.0 {
        return None;
    }
    let fx = Rect::from_min_size(pos2(x1 - 13.0 - ICON_W, top + 2.0), vec2(ICON_W, STRIP_H - 4.0));
    let step = vec2(-(ICON_W + 3.0), 0.0);
    Some([fx.translate(step * 2.0), fx.translate(step), fx])
}

/// Bande verticale où se dessine l'enveloppe de vélocité d'une piste.
fn vel_band(row: &Row) -> (f32, f32) {
    (row.top + STRIP_H + 6.0, row.top + row.height - 8.0)
}

/// Position verticale d'une vélocité : −100 % en bas, 100 % à mi-hauteur, 1000 % en haut.
fn vel_y(v: f64, top: f32, bottom: f32) -> f32 {
    let frac = if v <= 1.0 { (v + 1.0) / 2.0 * 0.5 } else { 0.5 + (v - 1.0) / 9.0 * 0.5 };
    bottom - frac.clamp(0.0, 1.0) as f32 * (bottom - top)
}

fn vel_from_y(y: f32, top: f32, bottom: f32) -> f64 {
    let frac = ((bottom - y) / (bottom - top)).clamp(0.0, 1.0) as f64;
    let v = if frac <= 0.5 { frac / 0.5 * 2.0 - 1.0 } else { 1.0 + (frac - 0.5) / 0.5 * 9.0 };
    // Accroche douce sur 0 % et 100 %.
    for target in [0.0, 1.0] {
        if (v - target).abs() < 0.04 {
            return target;
        }
    }
    (v * 100.0).round() / 100.0
}

#[derive(Clone, Copy, Debug)]
struct Row {
    kind: Kind,
    track: usize,
    /// Identifiant de la piste (stable, contrairement au numéro).
    id: Id,
    top: f32,
    height: f32,
}

/// Ajout ou suppression de piste demandé depuis le menu d'un en-tête.
#[derive(Clone, Copy, Debug)]
enum TrackChange {
    Add(Kind),
    Delete(Kind, usize),
}

fn apply_track_change(st: &mut State, change: TrackChange) {
    match change {
        TrackChange::Add(Kind::Video) => {
            st.doc.edit("Ajouter une piste", |p| {
                let n = p.video_tracks.len() + 1;
                p.add_video_track(&format!("Vidéo {n}"));
            });
        }
        TrackChange::Add(Kind::Audio) => {
            st.doc.edit("Ajouter une piste", |p| {
                let n = p.audio_tracks.len() + 1;
                p.add_audio_track(&format!("Audio {n}"));
            });
        }
        TrackChange::Delete(kind, track) => {
            st.doc.edit("Supprimer la piste", |p| match kind {
                Kind::Video => drop(p.video_tracks.remove(track)),
                Kind::Audio => drop(p.audio_tracks.remove(track)),
            });
            st.selected_track = None;
            st.selection.clear();
        }
    }
}

/// Transition sous la souris : un clic droit dedans propose sa courbe.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FadeSpot {
    /// Fondu d'entrée (`fade_in`) ou de sortie d'un événement.
    Edge { id: Id, kind: Kind, fade_in: bool, length: Time },
    /// Chevauchement de deux événements : l'entrant porte la transition et sa courbe.
    Cross { incoming: Id, kind: Kind, length: Time },
}

#[derive(Clone, Copy, Debug)]
struct Hit {
    id: Id,
    kind: Kind,
    zone: Zone,
}

enum Drag {
    None,
    Scrub,
    Pan { scroll0: f64, x0: f32 },
    Move { ids: Vec<Id>, anchor: Id, t0: f64, row0: Option<usize> },
    Trim { id: Id, left: bool, stretch: bool },
    VelKey { id: Id, index: usize },
    /// Point d'une enveloppe de piste.
    EnvKey { kind: Kind, track: Id, env: TrackEnv, index: usize },
    /// Segment d'une enveloppe de piste, saisi à l'instant `t0` (s) et à la hauteur `y0`.
    EnvLine { kind: Kind, track: Id, env: TrackEnv, t0: f64, y0: f32 },
    Fade { id: Id, fade_in: bool },
    ScrollBar { scroll0: f64, x0: f32, secs_per_px: f64 },
    /// Tracé de la région de rendu (ou déplacement d'un de ses bouts) : l'autre bout reste fixe.
    Region { anchor: Time },
    /// Déplacement de toute la région.
    RegionMove { a0: Time, b0: Time, t0: f64 },
}

/// Où se trouve la souris dans la bande de la région.
enum RegionZone {
    /// Sur une poignée : l'autre bout de la région, qui ne bouge pas.
    Edge(Time),
    Inside,
    Outside,
}

pub struct Timeline {
    pub px_per_sec: f32,
    /// Temps (s) au bord gauche des pistes.
    pub scroll: f64,
    pub scroll_y: f32,
    drag: Drag,
    context: Option<Id>,
    context_key: Option<(Id, usize)>,
    /// Champ « Vitesse » du menu d'un point de vélocité : texte tapé, et déjà mis au clavier ?
    vel_entry: (String, bool),
    /// Clic droit dans la bande de la région.
    context_region: bool,
    /// Clic droit dans un fondu ou un chevauchement.
    context_fade: Option<FadeSpot>,
    /// Clic droit sur une enveloppe de piste (point ou ligne).
    context_env: Option<EnvContext>,
    thumbs: Thumbs,
    peaks: HashMap<usize, Arc<Vec<[f32; 2]>>>,
    lanes_width: f32,
    /// Hauteur des pistes agrandies ou réduites (les autres gardent la hauteur normale).
    heights: HashMap<Id, f32>,
    /// Piste en cours de redimensionnement : (piste, hauteur de départ, y de départ).
    resizing: Option<(Id, f32, f32)>,
    /// Hauteurs d'avant la réduction de toutes les pistes (touche ²), pour les rétablir.
    saved_heights: Option<HashMap<Id, f32>>,
    /// Hauteur visible des pistes (image précédente).
    view_h: f32,
    /// Boutons des événements (couleur, Pan/Crop, effets) affichés (Ctrl+Maj+C).
    pub show_buttons: bool,
    /// Formes d'onde affichées (Ctrl+Maj+W).
    pub show_waves: bool,
    /// Enveloppes de piste affichées (Ctrl+Maj+E).
    pub show_envs: bool,
    /// Agrandissement vertical des formes d'onde (Maj+↑ / Maj+↓).
    pub wave_zoom: f32,
    /// Fichiers glissés depuis l'Explorateur au-dessus de la fenêtre (leur fantôme).
    pub file_drag: Option<FileDrag>,
    /// Pistes à l'image précédente : où tomberait un fichier lâché.
    geom: Option<Geom>,
}

/// Disposition des pistes à la dernière image.
struct Geom {
    lanes: Rect,
    lane_left: f32,
    rows: Vec<Row>,
}

/// Où se pose un média lâché sur la timeline : l'instant et les pistes (une piste qui n'existe
/// pas encore sera créée).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DropSpot {
    pub at: Time,
    pub video_track: usize,
    pub audio_track: usize,
}

/// Échantillons par case de forme d'onde.
const PEAK_BIN: usize = 256;

impl Default for Timeline {
    fn default() -> Self {
        Timeline {
            px_per_sec: 90.0,
            scroll: 0.0,
            scroll_y: 0.0,
            drag: Drag::None,
            context: None,
            context_key: None,
            vel_entry: (String::new(), false),
            context_region: false,
            context_fade: None,
            context_env: None,
            thumbs: Thumbs::default(),
            peaks: HashMap::new(),
            lanes_width: 800.0,
            heights: HashMap::new(),
            resizing: None,
            saved_heights: None,
            view_h: 300.0,
            show_buttons: true,
            show_waves: true,
            show_envs: true,
            wave_zoom: 1.0,
            file_drag: None,
            geom: None,
        }
    }
}

fn secs(t: Time) -> f64 {
    t.seconds()
}

/// Pas des graduations de la règle : celui des étiquettes (le plus petit qui laisse ~90 px entre
/// deux) et celui des petits traits.
fn ruler_steps(rate: FrameRate, px_per_sec: f32) -> (f64, f64) {
    let fps = rate.fps();
    let steps = [1.0 / fps, 5.0 / fps, 10.0 / fps, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0];
    let label = steps.iter().copied().find(|s| s * px_per_sec as f64 >= 90.0).unwrap_or(3600.0);
    let minor = steps.iter().copied().rev().find(|s| *s < label && s * px_per_sec as f64 >= 8.0).unwrap_or(label);
    (label, minor)
}

/// Arrondi à l'image la plus proche.
pub fn snap_to_frame(t: Time, rate: FrameRate) -> Time {
    let half = rate.frame_duration().scale(0.5);
    rate.time_of_frame(rate.frame_at(t + half))
}

impl Timeline {
    fn x_of(&self, lane_left: f32, t: f64) -> f32 {
        lane_left + ((t - self.scroll) * self.px_per_sec as f64) as f32
    }

    fn t_of(&self, lane_left: f32, x: f32) -> f64 {
        self.scroll + (x - lane_left) as f64 / self.px_per_sec as f64
    }

    /// Instant (calé sur une image) et pistes où tomberait un média lâché en `p` : sur une piste
    /// vidéo, elle (et la première piste audio pour le son) ; sur une piste audio, elle (et la
    /// première piste vidéo pour l'image) ; sous les pistes, de nouvelles pistes.
    fn spot_at(&self, project: &Project, rows: &[Row], lane_left: f32, p: Pos2) -> DropSpot {
        let at = snap_to_frame(Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)), project.settings.frame_rate);
        let (video_track, audio_track) = match rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height) {
            Some(Row { kind: Kind::Video, track, .. }) => (*track, 0),
            Some(Row { kind: Kind::Audio, track, .. }) => (0, *track),
            None => (project.video_tracks.len(), project.audio_tracks.len()),
        };
        DropSpot { at, video_track, audio_track }
    }

    /// Où se poseraient des fichiers lâchés en `p` (`None` : hors des pistes), d'après la
    /// disposition des pistes à la dernière image.
    pub fn drop_spot(&self, project: &Project, p: Pos2) -> Option<DropSpot> {
        let g = self.geom.as_ref()?;
        g.lanes.contains(p).then(|| self.spot_at(project, &g.rows, g.lane_left, p))
    }

    /// Fantôme des médias glissés en `p` : la place que chacun prendra, à la suite les uns des
    /// autres (encore en lecture : la durée d'une image fixe, en plus pâle).
    #[allow(clippy::too_many_arguments)]
    fn paint_ghost(&self, painter: &egui::Painter, project: &Project, rows: &[Row], lanes: Rect, rows_bottom: f32, p: Pos2, items: &[(String, Option<edit::Footprint>)]) {
        let spot = self.spot_at(project, rows, lanes.left(), p);
        let lane = |kind: Kind, track: usize| rows.iter().find(|r| r.kind == kind && r.track == track).map(|r| ((r.top, r.height), false));
        // Pistes à créer : dessinées sous les autres.
        let any_video = items.iter().any(|(_, f)| f.is_none_or(|f| f.video));
        let video_lane = lane(Kind::Video, spot.video_track).unwrap_or(((rows_bottom, VIDEO_H), true));
        let below = if video_lane.1 && any_video { rows_bottom + VIDEO_H } else { rows_bottom };
        let audio_lane = lane(Kind::Audio, spot.audio_track).unwrap_or(((below, AUDIO_H), true));
        let color = Color32::from_rgb(120, 200, 255);
        let mut start = spot.at;
        for (name, footprint) in items {
            let f = footprint.unwrap_or(edit::Footprint { video: true, audio: false, length: edit::DEFAULT_STILL_LENGTH });
            let strength = if footprint.is_some() { 1.0 } else { 0.45 };
            let (x0, x1) = (self.x_of(lanes.left(), secs(start)), self.x_of(lanes.left(), secs(start + f.length)));
            for (on, ((top, height), new)) in [(f.video, video_lane), (f.audio, audio_lane)] {
                if !on {
                    continue;
                }
                let r = Rect::from_min_max(pos2(x0, top + 3.0), pos2(x1.max(x0 + 3.0), top + height - 3.0));
                painter.rect(r, 4.0, color.gamma_multiply(0.18 * strength), Stroke::new(1.5, color.gamma_multiply(strength)), StrokeKind::Inside);
                let label = if new { format!("{name} — nouvelle piste") } else { name.clone() };
                painter.with_clip_rect(r.intersect(painter.clip_rect())).text(r.left_top() + vec2(6.0, 4.0), Align2::LEFT_TOP, label, FontId::proportional(12.0), TEXT.gamma_multiply(strength));
            }
            start += f.length;
        }
        painter.vline(self.x_of(lanes.left(), secs(spot.at)), lanes.y_range(), Stroke::new(2.0, color));
    }

    /// Ajuste le zoom pour voir tout le projet.
    pub fn zoom_to_fit(&mut self, project: &Project) {
        let d = secs(project.duration()).max(5.0);
        self.px_per_sec = ((self.lanes_width - 40.0) / d as f32).clamp(2.0, 4000.0);
        self.scroll = 0.0;
    }

    pub fn zoom(&mut self, factor: f32, around: Option<f64>) {
        let center = around.unwrap_or(self.scroll + self.lanes_width as f64 / 2.0 / self.px_per_sec as f64);
        let new = (self.px_per_sec * factor).clamp(2.0, 6000.0);
        self.scroll = (center - (center - self.scroll) * self.px_per_sec as f64 / new as f64).max(0.0);
        self.px_per_sec = new;
    }

    /// Fait défiler pour garder le curseur visible pendant la lecture (par pages, comme Vegas).
    /// Garde le curseur visible pendant la lecture, en tournant la page dans le sens de lecture.
    pub fn follow(&mut self, t: Time, backward: bool) {
        let visible = self.lanes_width as f64 / self.px_per_sec as f64;
        let t = secs(t);
        if t > self.scroll + visible * 0.95 || t < self.scroll {
            self.scroll = (t - visible * if backward { 0.95 } else { 0.05 }).max(0.0);
        }
    }

    /// Temps (s) visible : début et fin.
    pub fn visible_span(&self) -> (f64, f64) {
        (self.scroll, self.scroll + self.lanes_width as f64 / self.px_per_sec as f64)
    }

    /// Montre l'intervalle `[a, b]` (s) sur toute la largeur, avec un peu de marge.
    pub fn zoom_to(&mut self, a: f64, b: f64) {
        let d = (b - a).max(1e-3);
        self.px_per_sec = ((self.lanes_width - 40.0) / d as f32).clamp(2.0, 6000.0);
        self.scroll = (a - 20.0 / self.px_per_sec as f64).max(0.0);
    }

    /// Centre la vue sur l'instant `t` (s).
    pub fn center_on(&mut self, t: f64) {
        self.scroll = (t - self.lanes_width as f64 / 2.0 / self.px_per_sec as f64).max(0.0);
    }

    /// Durée d'un pixel (s).
    pub fn pixel(&self) -> f64 {
        1.0 / self.px_per_sec as f64
    }

    /// Écart (s) entre deux graduations étiquetées de la règle (Pg préc. / Pg suiv.).
    pub fn grid_step(&self, rate: FrameRate) -> f64 {
        let (label, _) = ruler_steps(rate, self.px_per_sec);
        label
    }

    /// Hauteur d'une piste (normale si elle n'a pas été changée).
    fn height_of(&self, kind: Kind, id: Id) -> f32 {
        self.heights.get(&id).copied().unwrap_or(match kind {
            Kind::Video => VIDEO_H,
            Kind::Audio => AUDIO_H,
        })
    }

    /// Toutes les pistes plus hautes (`factor` > 1) ou plus basses.
    pub fn scale_heights(&mut self, project: &Project, factor: f32) {
        self.saved_heights = None;
        for r in self.rows(project, 0.0) {
            self.heights.insert(r.id, (r.height * factor).clamp(MIN_TRACK_H, MAX_TRACK_H).round());
        }
    }

    /// Touche ² : toutes les pistes au minimum, ou rétablies comme avant.
    pub fn toggle_minimized(&mut self, project: &Project) -> bool {
        if let Some(saved) = self.saved_heights.take() {
            self.heights = saved;
            return false;
        }
        self.saved_heights = Some(self.heights.clone());
        for r in self.rows(project, 0.0) {
            self.heights.insert(r.id, MIN_TRACK_H);
        }
        true
    }

    /// Ctrl+² : hauteur normale partout.
    pub fn default_heights(&mut self) {
        self.heights.clear();
        self.saved_heights = None;
    }

    /// Formes d'onde recalculées à la prochaine image (Maj+F5).
    pub fn clear_peaks(&mut self) {
        self.peaks.clear();
    }

    /// Fait défiler verticalement pour que la piste soit visible.
    pub fn reveal_track(&mut self, project: &Project, kind: Kind, track: usize) {
        let Some(r) = self.rows(project, 0.0).into_iter().find(|r| r.kind == kind && r.track == track) else { return };
        if r.top < self.scroll_y {
            self.scroll_y = r.top;
        } else if r.top + r.height > self.scroll_y + self.view_h {
            self.scroll_y = r.top + r.height - self.view_h;
        }
    }

    fn rows(&self, project: &Project, top: f32) -> Vec<Row> {
        let mut y = top - self.scroll_y;
        let mut rows = Vec::new();
        for (track, t) in project.video_tracks.iter().enumerate() {
            let height = self.height_of(Kind::Video, t.id);
            rows.push(Row { kind: Kind::Video, track, id: t.id, top: y, height });
            y += height;
        }
        for (track, t) in project.audio_tracks.iter().enumerate() {
            let height = self.height_of(Kind::Audio, t.id);
            rows.push(Row { kind: Kind::Audio, track, id: t.id, top: y, height });
            y += height;
        }
        rows
    }

    fn hit(&self, project: &Project, rows: &[Row], lane_left: f32, p: Pos2) -> Option<Hit> {
        let row = rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height)?;
        // Enveloppes de piste affichées : par-dessus les événements.
        if let Some(zone) = self.env_zone(project, row, lane_left, p) {
            return Some(Hit { id: row.id, kind: row.kind, zone });
        }
        let spans: Vec<(Id, Time, Time, Time, Time)> = match row.kind {
            Kind::Video => project.video_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
            Kind::Audio => project.audio_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
        };
        // Le plus récent d'abord : c'est lui qui est dessiné au-dessus.
        for (i, &(id, start, end, fi, fo)) in spans.iter().enumerate().rev() {
            let (x0, x1) = (self.x_of(lane_left, secs(start)), self.x_of(lane_left, secs(end)));
            // Partie non recouverte par l'événement suivant (là où sont ses icônes).
            let open_right = spans.get(i + 1).map_or(x1, |n| x1.min(self.x_of(lane_left, secs(n.1))));
            if p.x < x0 - 2.0 || p.x > x1 + 2.0 {
                continue;
            }
            let near_top = p.y < row.top + STRIP_H + 2.0;
            if row.kind == Kind::Video && near_top && self.show_buttons {
                if let Some([color, pan_crop, fx]) = event_icons(x0.max(lane_left), open_right.min(lane_left + self.lanes_width), row.top + 2.0) {
                    if color.expand(1.0).contains(p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::ColorIcon });
                    }
                    if pan_crop.expand(1.0).contains(p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::PanCropIcon });
                    }
                    if fx.expand(2.0).contains(p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::FxIcon });
                    }
                }
            }
            // Fin d'un événement précédent, recouverte par celui-ci (chevauchement) : elle passe
            // au premier plan, pour la rogner comme on rogne le début du suivant. Le début de
            // celui-ci garde la main s'il est plus près.
            let buried = spans[..i]
                .iter()
                .map(|s| (s.0, self.x_of(lane_left, secs(s.1)), self.x_of(lane_left, secs(s.2))))
                .filter(|&(_, bs, be)| be > x0 + 1.0 && be - bs > 3.0 * EDGE && (p.x - be).abs() <= EDGE)
                .min_by(|a, b| (p.x - a.2).abs().total_cmp(&(p.x - b.2).abs()));
            if let Some((earlier, _, be)) = buried {
                let own_left = x1 - x0 > 3.0 * EDGE && p.x - x0 <= EDGE && (p.x - x0).abs() < (p.x - be).abs();
                if !own_left {
                    return Some(Hit { id: earlier, kind: row.kind, zone: Zone::Right });
                }
            }
            // Enveloppe de vélocité : ses points passent avant le reste.
            if let Some(env) = edit::video_event(project, id).and_then(|e| e.velocity.as_ref()) {
                let (top, bottom) = vel_band(row);
                if p.y > top - 4.0 {
                    for (i, k) in env.keys().iter().enumerate() {
                        let kp = pos2(x0 + secs(k.time) as f32 * self.px_per_sec, vel_y(k.value, top, bottom));
                        if kp.distance(p) <= 6.0 {
                            return Some(Hit { id, kind: row.kind, zone: Zone::VelKey(i) });
                        }
                    }
                    let local = Time::from_seconds(((p.x - x0) / self.px_per_sec) as f64);
                    if (vel_y(env.value_at(local), top, bottom) - p.y).abs() <= 4.0 && p.x > x0 + EDGE && p.x < x1 - EDGE {
                        return Some(Hit { id, kind: row.kind, zone: Zone::VelLine });
                    }
                }
            }
            // Fondus : le coin supérieur (pour en créer un), puis la barre verticale jaune qui
            // marque la fin d'un fondu existant, sur toute sa hauteur.
            let (fx_in, fx_out) = (self.x_of(lane_left, secs(start + fi)), self.x_of(lane_left, secs(end - fo)));
            let bar_in = fi > Time::ZERO && (p.x - fx_in).abs() <= 4.0 && fx_in - x0 > EDGE && fx_in < x1;
            let bar_out = fo > Time::ZERO && (p.x - fx_out).abs() <= 4.0 && x1 - fx_out > EDGE && fx_out > x0;
            let zone = if near_top && (p.x - fx_in).abs() <= 7.0 && fx_in < x1 - 8.0 {
                Zone::FadeIn
            } else if near_top && (p.x - fx_out).abs() <= 7.0 && fx_out > x0 + 8.0 {
                Zone::FadeOut
            } else if bar_in {
                Zone::FadeIn
            } else if bar_out {
                Zone::FadeOut
            } else if x1 - x0 > 3.0 * EDGE && p.x - x0 <= EDGE {
                Zone::Left
            } else if x1 - x0 > 3.0 * EDGE && x1 - p.x <= EDGE {
                Zone::Right
            } else {
                Zone::Body
            };
            return Some(Hit { id, kind: row.kind, zone });
        }
        None
    }

    /// Transition sous le point `p` : chevauchement de deux événements d'abord, puis fondu
    /// d'entrée ou de sortie de l'événement survolé.
    fn fade_spot(&self, project: &Project, rows: &[Row], lane_left: f32, p: Pos2) -> Option<FadeSpot> {
        let row = rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height)?;
        let spans: Vec<(Id, Time, Time, Time, Time)> = match row.kind {
            Kind::Video => project.video_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
            Kind::Audio => project.audio_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
        };
        let t = self.t_of(lane_left, p.x);
        let inside = |a: Time, b: Time| t >= secs(a) && t < secs(b);
        for (e, n) in spans.iter().zip(spans.iter().skip(1)) {
            let end = e.2.min(n.2);
            if n.1 < e.2 && inside(n.1, end) {
                return Some(FadeSpot::Cross { incoming: n.0, kind: row.kind, length: end - n.1 });
            }
        }
        // Le plus récent d'abord : c'est lui qui est dessiné au-dessus. La barre jaune qui
        // termine un fondu (quelques pixels de part et d'autre) en fait partie.
        let &(id, start, end, fi, fo) = spans.iter().rev().find(|s| inside(s.1, s.2))?;
        let bar = Time::from_seconds(5.0 / self.px_per_sec as f64);
        if fi > Time::ZERO && inside(start, start + fi + bar) {
            Some(FadeSpot::Edge { id, kind: row.kind, fade_in: true, length: fi })
        } else if fo > Time::ZERO && inside(end - fo - bar, end) {
            Some(FadeSpot::Edge { id, kind: row.kind, fade_in: false, length: fo })
        } else {
            None
        }
    }

    /// Points d'accroche : curseur, repères, 0 et bords des événements non déplacés.
    fn snap_points(project: &Project, cursor: Time, exclude: &[Id]) -> Vec<f64> {
        let mut pts = vec![0.0, secs(cursor)];
        pts.extend(project.markers.iter().map(|m| secs(m.time)));
        for t in &project.video_tracks {
            for e in t.events.iter().filter(|e| !exclude.contains(&e.id)) {
                pts.push(secs(e.start));
                pts.push(secs(e.end()));
            }
        }
        for t in &project.audio_tracks {
            for e in t.events.iter().filter(|e| !exclude.contains(&e.id)) {
                pts.push(secs(e.start));
                pts.push(secs(e.end()));
            }
        }
        pts
    }

    fn snap(&self, value: f64, points: &[f64]) -> Option<f64> {
        let tol = SNAP_PX as f64 / self.px_per_sec as f64;
        points.iter().copied().filter(|p| (p - value).abs() <= tol).min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()))
    }

    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let full = ui.available_rect_before_wrap();
        let (rect, resp) = ui.allocate_exact_size(full.size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, BG);
        let lane_left = rect.left() + HEADER_W;
        self.lanes_width = (rect.right() - lane_left).max(50.0);
        let region_bar = Rect::from_min_max(pos2(lane_left, rect.top()), pos2(rect.right(), rect.top() + REGION_H));
        let ruler = Rect::from_min_max(pos2(lane_left, region_bar.bottom()), pos2(rect.right(), region_bar.bottom() + RULER_H));
        let tracks_area = Rect::from_min_max(pos2(rect.left(), ruler.bottom()), pos2(rect.right(), rect.bottom() - SCROLLBAR_H));
        let lanes = Rect::from_min_max(pos2(lane_left, tracks_area.top()), tracks_area.max);
        let rate = st.doc.project.settings.frame_rate;

        // ---- Molette ----------------------------------------------------------------------
        if let Some(hover) = resp.hover_pos() {
            let events = ui.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = ev {
                    let d = match unit {
                        egui::MouseWheelUnit::Point => delta.y / 60.0,
                        egui::MouseWheelUnit::Line => delta.y,
                        egui::MouseWheelUnit::Page => delta.y * 8.0,
                    } + match unit {
                        egui::MouseWheelUnit::Point => delta.x / 60.0,
                        _ => delta.x,
                    };
                    // Comme Vegas : Ctrl = pistes, Maj = défilement, Ctrl + Maj = curseur (ou bord
                    // en rognage au clavier) par petits pas, avec Alt image par image.
                    let ctrl = modifiers.ctrl || modifiers.command;
                    if ctrl && modifiers.shift {
                        let notches = if d.abs() < 1.0 { d.signum() } else { d.round() } as f64;
                        let frame = rate.frame_duration().seconds();
                        if st.trim_edge.is_some() {
                            let step = if modifiers.alt { frame } else { self.pixel().max(frame) };
                            st.nudge_edge(step * notches);
                        } else if notches != 0.0 {
                            let step = if modifiers.alt { frame } else { (5.0 * self.pixel()).max(frame) };
                            st.set_cursor(snap_to_frame(Time::from_seconds((secs(st.cursor) + step * notches).max(0.0)), rate));
                        }
                    } else if ctrl || hover.x < lane_left {
                        self.scroll_y -= d * 30.0;
                    } else if modifiers.shift {
                        self.scroll -= d as f64 * 80.0 / self.px_per_sec as f64;
                    } else {
                        let around = self.t_of(lane_left, hover.x);
                        self.zoom(1.2f32.powf(d), Some(around));
                    }
                }
            }
        }
        // On ne remonte pas avant 0 (ni à la molette, ni en glissant, ni au zoom).
        self.scroll = self.scroll.max(0.0);
        self.view_h = tracks_area.height();
        let rows_height: f32 = self.rows(&st.doc.project, 0.0).iter().map(|r| r.height).sum();
        self.scroll_y = self.scroll_y.clamp(0.0, (rows_height - tracks_area.height() + 40.0).max(0.0));
        let rows = self.rows(&st.doc.project, tracks_area.top());

        // ---- Fond des pistes et en-têtes ----------------------------------------------------
        let lane_painter = painter.with_clip_rect(lanes);
        let head_painter = painter.with_clip_rect(Rect::from_min_max(tracks_area.min, pos2(lane_left, tracks_area.bottom())));
        for (i, row) in rows.iter().enumerate() {
            let r = Rect::from_min_max(pos2(lane_left, row.top), pos2(rect.right(), row.top + row.height));
            lane_painter.rect_filled(r, 0.0, if i % 2 == 0 { LANE_A } else { LANE_B });
            lane_painter.hline(lanes.x_range(), row.top + row.height - 0.5, Stroke::new(1.0, Color32::from_rgb(24, 26, 31)));
        }
        let rows = if self.headers(ui, st, &rows, &head_painter, rect.left(), tracks_area) {
            // Piste ajoutée ou supprimée : les lignes ne correspondent plus aux pistes.
            ui.ctx().request_repaint();
            self.rows(&st.doc.project, tracks_area.top())
        } else {
            rows
        };
        // Colonne des en-têtes : fond propre et séparateur jusqu'en bas, même sous la dernière piste.
        let rows_bottom = rows.last().map_or(tracks_area.top(), |r| r.top + r.height).max(tracks_area.top());
        self.geom = Some(Geom { lanes, lane_left, rows: rows.clone() });
        if rows_bottom < tracks_area.bottom() {
            head_painter.rect_filled(Rect::from_min_max(pos2(rect.left(), rows_bottom), pos2(lane_left - 1.0, tracks_area.bottom())), 0.0, Color32::from_rgb(37, 39, 47));
        }
        painter.vline(lane_left - 1.5, tracks_area.top()..=rect.bottom(), Stroke::new(1.0, Color32::from_rgb(96, 103, 122)));
        painter.vline(lane_left - 0.5, tracks_area.top()..=rect.bottom(), Stroke::new(1.0, Color32::from_rgb(18, 19, 24)));

        // ---- Événements ---------------------------------------------------------------------
        let hover_hit = resp.hover_pos().filter(|p| lanes.contains(*p)).and_then(|p| self.hit(&st.doc.project, &rows, lane_left, p));
        // Transition survolée (hors poignées) : elle s'éclaire, le clic droit y choisit la courbe.
        let on_handle = matches!(hover_hit.map(|h| h.zone), Some(Zone::FadeIn | Zone::FadeOut | Zone::VelKey(_) | Zone::EnvKey(..) | Zone::EnvLine(_)));
        let spot = resp
            .hover_pos()
            .filter(|p| lanes.contains(*p) && matches!(self.drag, Drag::None) && !on_handle)
            .and_then(|p| self.fade_spot(&st.doc.project, &rows, lane_left, p));
        // Transition glissée depuis le panneau : le chevauchement où elle tomberait s'allume.
        let dragging_transition = resp.dnd_hover_payload::<Payload>().is_some_and(|p| matches!(*p, Payload::Transition(_)));
        let drop_target = ui
            .ctx()
            .pointer_hover_pos()
            .filter(|p| dragging_transition && lanes.contains(*p))
            .and_then(|p| self.fade_spot(&st.doc.project, &rows, lane_left, p))
            .and_then(|s| if let FadeSpot::Cross { incoming, kind: Kind::Video, .. } = s { Some(incoming) } else { None });
        self.paint_events(ui.ctx(), st, &rows, &lane_painter, lane_left, hover_hit, spot, drop_target);

        // ---- Région de rendu, règle, repères, curseur ----------------------------------------
        let pointer = resp.hover_pos();
        self.paint_ruler(&painter, ruler, rate, &st.doc.project);
        self.paint_region(&painter, st, lane_left, region_bar, Rect::from_min_max(ruler.min, lanes.max), pointer);
        let cx = self.x_of(lane_left, secs(st.cursor));
        // Tête de lecture en surbrillance quand la souris peut l'attraper (règle, ou vide des
        // pistes : sur un événement, c'est l'événement qui passe d'abord).
        let grab = matches!(self.drag, Drag::None)
            && pointer.is_some_and(|p| (p.x - cx).abs() <= CURSOR_GRAB && (ruler.contains(p) || (lanes.contains(p) && hover_hit.is_none())));
        let hot = grab || matches!(self.drag, Drag::Scrub);
        if cx >= lane_left && cx <= rect.right() {
            if hot {
                painter.vline(cx, ruler.top()..=tracks_area.bottom(), Stroke::new(8.0, Color32::from_rgba_unmultiplied(255, 140, 40, 50)));
                painter.vline(cx, ruler.top()..=tracks_area.bottom(), Stroke::new(2.5, CURSOR_HOT));
                painter.add(egui::Shape::convex_polygon(
                    vec![pos2(cx - 8.0, ruler.top()), pos2(cx + 8.0, ruler.top()), pos2(cx, ruler.top() + 12.0)],
                    CURSOR_HOT,
                    Stroke::new(1.0, Color32::from_rgb(120, 60, 10)),
                ));
            } else {
                painter.vline(cx, ruler.top()..=tracks_area.bottom(), Stroke::new(1.5, CURSOR));
                painter.add(egui::Shape::convex_polygon(
                    vec![pos2(cx - 6.0, ruler.top()), pos2(cx + 6.0, ruler.top()), pos2(cx, ruler.top() + 9.0)],
                    CURSOR,
                    Stroke::NONE,
                ));
            }
        }
        if grab {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        // Coin haut gauche : code temporel du curseur (et durée de la région).
        painter.rect_filled(Rect::from_min_max(rect.min, pos2(lane_left, ruler.bottom())), 0.0, HEADER_BG);
        painter.text(pos2(rect.left() + 10.0, ruler.center().y), Align2::LEFT_CENTER, rate.timecode(st.cursor), FontId::monospace(15.0), if hot { CURSOR_HOT } else { CURSOR });
        if let Some((a, b)) = st.region {
            painter.text(pos2(rect.left() + 10.0, region_bar.center().y + 1.0), Align2::LEFT_CENTER, format!("Région  {}", rate.timecode(b - a)), FontId::proportional(10.5), REGION);
        }

        // Fichiers glissés depuis l'Explorateur : leur fantôme, là où ils tomberaient.
        let file_ghost = self.file_drag.as_ref().and_then(|d| d.pos.filter(|p| lanes.contains(*p)).map(|p| (p, &d.items)));
        if let Some((p, items)) = file_ghost {
            self.paint_ghost(&lane_painter, &st.doc.project, &rows, lanes, rows_bottom, p, items);
        } else if st.doc.project.video_tracks.is_empty() && st.doc.project.audio_tracks.is_empty() && !egui::DragAndDrop::has_any_payload(ui.ctx()) {
            painter.text(lanes.center(), Align2::CENTER_CENTER, "Glissez un média ici, depuis « Médias du projet » ou l'Explorateur", FontId::proportional(16.0), DIM);
        }

        // ---- Barre de défilement -------------------------------------------------------------
        self.scrollbar(ui, st, &painter, Rect::from_min_max(pos2(lane_left, rect.bottom() - SCROLLBAR_H), rect.max));

        // ---- Glisser-déposer depuis les panneaux ---------------------------------------------
        if let Some(payload) = resp.dnd_hover_payload::<Payload>() {
            if let Some(p) = ui.ctx().pointer_hover_pos() {
                if let Payload::Media(media) = *payload
                    && lanes.contains(p)
                {
                    let name = st.doc.project.media_item(media).map_or_else(String::new, |m| m.name.clone());
                    let items = [(name, Some(edit::footprint(&st.rt, media)))];
                    self.paint_ghost(&lane_painter, &st.doc.project, &rows, lanes, rows_bottom, p, &items);
                }
                if matches!(*payload, Payload::Transition(_)) && drop_target.is_none() && lanes.contains(p) {
                    let hint = "Déposez la transition sur le chevauchement de deux clips vidéo";
                    let galley = painter.layout_no_wrap(hint.into(), FontId::proportional(12.0), TEXT);
                    let pos = p + vec2(16.0, 12.0);
                    painter.rect_filled(Rect::from_min_size(pos - vec2(5.0, 3.0), galley.size() + vec2(10.0, 6.0)), 4.0, Color32::from_black_alpha(200));
                    painter.galley(pos, galley, TEXT);
                }
            }
        }
        if let Some(payload) = resp.dnd_release_payload::<Payload>() {
            if let Some(p) = ui.ctx().pointer_interact_pos() {
                self.drop_payload(st, &rows, lane_left, p, &payload);
            }
        }

        // ---- Souris : clics, glisser ---------------------------------------------------------
        self.interact(ui, st, &resp, &rows, lane_left, region_bar, ruler, lanes, hover_hit);
        self.scroll = self.scroll.max(0.0);
    }

    /// En-têtes de piste. Renvoie `true` si une piste a été ajoutée ou supprimée.
    fn headers(&mut self, ui: &mut egui::Ui, st: &mut State, rows: &[Row], painter: &egui::Painter, left: f32, area: Rect) -> bool {
        // Ajout et suppression attendent la fin de la boucle : chaque ligne désigne sa piste
        // par son numéro, qu'une suppression décalerait pour les lignes suivantes.
        let mut change: Option<TrackChange> = None;
        for row in rows {
            let r = Rect::from_min_max(pos2(left, row.top), pos2(left + HEADER_W - 1.0, row.top + row.height - 1.0));
            if r.bottom() < area.top() || r.top() > area.bottom() {
                continue;
            }
            let selected = st.selected_track == Some((row.kind, row.track));
            painter.rect_filled(r, 0.0, if selected { HEADER_SEL } else { HEADER_BG });
            // Rien ne déborde sur la piste suivante quand la piste est basse.
            let painter = &painter.with_clip_rect(r.intersect(painter.clip_rect()));
            let (name, muted, solo, fx, accent) = match row.kind {
                Kind::Video => {
                    let t = &st.doc.project.video_tracks[row.track];
                    (t.name.clone(), t.muted, t.solo, t.fx.len(), Color32::from_rgb(110, 130, 220))
                }
                Kind::Audio => {
                    let t = &st.doc.project.audio_tracks[row.track];
                    (t.name.clone(), t.muted, t.solo, t.fx.len(), Color32::from_rgb(80, 190, 150))
                }
            };
            painter.rect_filled(Rect::from_min_size(r.min, vec2(4.0, r.height())), 0.0, accent);
            let number = match row.kind {
                Kind::Video => row.track + 1,
                Kind::Audio => st.doc.project.video_tracks.len() + row.track + 1,
            };
            let name_clip = Rect::from_min_max(r.min, pos2(r.right() - 90.0, r.bottom()));
            painter.with_clip_rect(name_clip.intersect(painter.clip_rect())).text(pos2(r.left() + 12.0, r.top() + 14.0), Align2::LEFT_CENTER, format!("{number}  {name}"), FontId::proportional(13.0), TEXT);
            let detail = match row.kind {
                Kind::Video => {
                    let t = &st.doc.project.video_tracks[row.track];
                    format!("Niveau {:.0} %", t.opacity.value_at(st.cursor) * 100.0)
                }
                Kind::Audio => {
                    let t = &st.doc.project.audio_tracks[row.track];
                    {
                        let b = crate::mixer::balance_text(t.pan.value_at(st.cursor));
                        format!("{:+.1} dB   balance {}", t.volume_db.value_at(st.cursor), if b == "Centre" { "centre".to_owned() } else { b })
                    }
                }
            };
            if r.height() >= 44.0 {
                painter.text(pos2(r.left() + 12.0, r.top() + 34.0), Align2::LEFT_CENTER, detail, FontId::proportional(11.5), DIM);
            }

            // Boutons : FX (effets de piste), M (muette), S (solo).
            let solo_btn = Rect::from_min_size(pos2(r.right() - 30.0, r.top() + 6.0), vec2(24.0, 18.0));
            let mute = solo_btn.translate(vec2(-28.0, 0.0));
            let fx_btn = mute.translate(vec2(-28.0, 0.0));
            let id = ui.scope_id().with(("entete", row.kind as u8, row.track));
            // L'en-tête entier d'abord : les boutons, enregistrés après, passent devant lui.
            let hresp = ui.interact(r, id, Sense::click());
            let what = if row.kind == Kind::Video { "les autres pistes vidéo sont masquées" } else { "les autres pistes audio se taisent" };
            let sresp = ui.interact(solo_btn, id.with("s"), Sense::click()).on_hover_text(format!("Solo : seule cette piste joue ({what}) ; plusieurs pistes peuvent être en solo"));
            painter.rect_filled(solo_btn, 3.0, if solo { Color32::from_rgb(230, 190, 40) } else { Color32::from_rgb(60, 64, 76) });
            painter.text(solo_btn.center(), Align2::CENTER_CENTER, "S", FontId::proportional(12.0), if solo { Color32::BLACK } else { TEXT });
            let mresp = ui.interact(mute, id.with("m"), Sense::click()).on_hover_text("Muette : la piste ne joue plus");
            painter.rect_filled(mute, 3.0, if muted { Color32::from_rgb(200, 70, 60) } else { Color32::from_rgb(60, 64, 76) });
            painter.text(mute.center(), Align2::CENTER_CENTER, "M", FontId::proportional(12.0), TEXT);
            let fresp = ui.interact(fx_btn, id.with("fx"), Sense::click()).on_hover_text("Effets de la piste (ouvre le panneau des effets)");
            painter.rect_filled(fx_btn, 3.0, if fx > 0 { Color32::from_rgb(70, 110, 70) } else { Color32::from_rgb(60, 64, 76) });
            painter.text(fx_btn.center(), Align2::CENTER_CENTER, "FX", FontId::proportional(11.0), TEXT);
            // Bord inférieur de l'en-tête : glisser pour changer la hauteur de la piste,
            // double-clic pour revenir à la hauteur normale.
            let grip = Rect::from_min_max(pos2(r.left(), r.bottom() - 3.0), pos2(r.right(), r.bottom() + 4.0));
            let gresp = ui.interact(grip, id.with("hauteur"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeVertical);
            if gresp.hovered() || gresp.dragged() {
                painter.hline(r.x_range(), r.bottom() - 1.0, Stroke::new(2.0, Color32::from_rgb(120, 140, 200)));
            }
            if gresp.drag_started() {
                let y0 = ui.input(|i| i.pointer.press_origin()).map_or(r.bottom(), |p| p.y);
                self.resizing = Some((row.id, row.height, y0));
            }
            if gresp.dragged() {
                if let (Some((track, h0, y0)), Some(p)) = (self.resizing, gresp.interact_pointer_pos()) {
                    if track == row.id {
                        self.heights.insert(row.id, (h0 + p.y - y0).clamp(MIN_TRACK_H, MAX_TRACK_H).round());
                    }
                }
            }
            if gresp.drag_stopped() {
                self.resizing = None;
            }
            if gresp.double_clicked() {
                self.heights.remove(&row.id);
            }
            if mresp.clicked() {
                let (kind, track) = (row.kind, row.track);
                st.doc.edit("Rendre muette", |p| match kind {
                    Kind::Video => p.video_tracks[track].muted ^= true,
                    Kind::Audio => p.audio_tracks[track].muted ^= true,
                });
            } else if sresp.clicked() {
                let (kind, track) = (row.kind, row.track);
                st.doc.edit("Solo", |p| match kind {
                    Kind::Video => p.video_tracks[track].solo ^= true,
                    Kind::Audio => p.audio_tracks[track].solo ^= true,
                });
            } else if fresp.clicked() {
                st.selected_track = Some((row.kind, row.track));
                st.selection.clear();
                st.selected_media = None;
                st.fx_target = Some(match row.kind {
                    Kind::Video => FxTarget::VideoTrack(row.id),
                    Kind::Audio => FxTarget::AudioTrack(row.id),
                });
                st.show_tab(Tab::Fx);
            } else if hresp.clicked() {
                st.selected_track = Some((row.kind, row.track));
                st.selection.clear();
                st.selected_media = None;
            }
            let shown = env_shown(&st.doc.project, row.kind, row.id);
            let mut env_toggle: Option<(TrackEnv, bool)> = None;
            // Piste vidéo : la balance de son son se règle sur ses pistes audio liées.
            let linked = if row.kind == Kind::Video { linked_audio_tracks(&st.doc.project, &video_track_groups(&st.doc.project, row.track)) } else { Vec::new() };
            let linked_on = !linked.is_empty() && linked.iter().all(|t| env_shown(&st.doc.project, Kind::Audio, *t).contains(&TrackEnv::Pan));
            let mut linked_toggle = false;
            hresp.context_menu(|ui| {
                // Enveloppes de la piste (dessinées sur la timeline).
                for &env in TrackEnv::of(row.kind) {
                    let mut on = shown.contains(&env);
                    if ui.checkbox(&mut on, env.menu_label()).clicked() {
                        env_toggle = Some((env, on));
                        ui.close();
                    }
                }
                if !linked.is_empty() {
                    let mut on = linked_on;
                    if ui.checkbox(&mut on, "Balance du son de la vidéo\tP").on_hover_text("Affichée sur la piste audio qui porte le son de cette vidéo").clicked() {
                        linked_toggle = true;
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Ajouter une piste vidéo").clicked() {
                    change = Some(TrackChange::Add(Kind::Video));
                }
                if ui.button("Ajouter une piste audio").clicked() {
                    change = Some(TrackChange::Add(Kind::Audio));
                }
                ui.separator();
                if ui.button("Supprimer cette piste").clicked() {
                    change = Some(TrackChange::Delete(row.kind, row.track));
                }
            });
            if let Some((env, on)) = env_toggle {
                set_env_shown(st, row.kind, row.id, env, on);
            }
            if linked_toggle {
                toggle_linked_balance(st, &linked);
            }
        }
        let Some(change) = change else { return false };
        apply_track_change(st, change);
        true
    }

    /// Temps d'un bout de région : accroché (curseur, repères, bords des événements), puis à l'image.
    fn region_time(&self, st: &State, t: f64, snapping: bool) -> Time {
        let mut t = t.max(0.0);
        if snapping {
            if let Some(sn) = self.snap(t, &Self::snap_points(&st.doc.project, st.cursor, &[])) {
                t = sn;
            }
        }
        snap_to_frame(Time::from_seconds(t), st.doc.project.settings.frame_rate)
    }

    fn region_zone(&self, lane_left: f32, region: Option<(Time, Time)>, x: f32) -> RegionZone {
        let Some((a, b)) = region else { return RegionZone::Outside };
        let (xa, xb) = (self.x_of(lane_left, secs(a)), self.x_of(lane_left, secs(b)));
        let (da, db) = ((x - xa).abs(), (x - xb).abs());
        if da.min(db) <= 7.0 {
            RegionZone::Edge(if da < db { b } else { a })
        } else if x > xa && x < xb {
            RegionZone::Inside
        } else {
            RegionZone::Outside
        }
    }

    /// Région de rendu : bande du haut avec une poignée ronde à chaque bout, voile sur les pistes.
    fn paint_region(&self, painter: &egui::Painter, st: &State, lane_left: f32, bar: Rect, below: Rect, pointer: Option<Pos2>) {
        painter.rect_filled(bar, 0.0, Color32::from_rgb(33, 35, 42));
        painter.hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, Color32::from_rgb(22, 24, 29)));
        let p = painter.with_clip_rect(bar);
        let Some((a, b)) = st.region else {
            p.text(pos2(bar.left() + 8.0, bar.center().y), Align2::LEFT_CENTER, "Région de rendu : glissez ici, ou dans le vide des pistes", FontId::proportional(10.0), Color32::from_rgb(100, 106, 120));
            return;
        };
        let (xa, xb) = (self.x_of(lane_left, secs(a)), self.x_of(lane_left, secs(b)));
        let v = painter.with_clip_rect(below.intersect(painter.clip_rect()));
        v.rect_filled(Rect::from_x_y_ranges(xa..=xb, below.y_range()), 0.0, Color32::from_rgba_unmultiplied(90, 190, 255, 22));
        for x in [xa, xb] {
            v.vline(x, below.y_range(), Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 190, 255, 150)));
        }
        let band = Rect::from_x_y_ranges(xa..=xb, (bar.top() + 2.0)..=(bar.bottom() - 2.0));
        let inside = pointer.is_some_and(|q| bar.contains(q) && matches!(self.region_zone(lane_left, st.region, q.x), RegionZone::Inside));
        p.rect_filled(band, 3.0, Color32::from_rgba_unmultiplied(90, 190, 255, if inside { 170 } else { 125 }));
        let rate = st.doc.project.settings.frame_rate;
        // Région active (tête de lecture posée à son début par la région) : la lecture s'arrête à
        // sa fin.
        let text = if st.region_play { format!("▶ {}", rate.timecode(b - a)) } else { rate.timecode(b - a) };
        let galley = painter.layout_no_wrap(text, FontId::monospace(10.0), Color32::from_rgb(10, 30, 50));
        if galley.size().x + 24.0 < xb - xa {
            p.galley(pos2((xa + xb - galley.size().x) / 2.0, bar.center().y - galley.size().y / 2.0), galley, Color32::from_rgb(10, 30, 50));
        }
        for x in [xa, xb] {
            let hot = pointer.is_some_and(|q| bar.expand(2.0).contains(q) && (q.x - x).abs() <= 7.0);
            let c = pos2(x, bar.center().y);
            p.circle_filled(c, if hot { 6.0 } else { 4.5 }, if hot { Color32::WHITE } else { Color32::from_rgb(214, 238, 255) });
            p.circle_stroke(c, if hot { 6.0 } else { 4.5 }, Stroke::new(1.5, REGION));
        }
    }

    fn paint_ruler(&self, painter: &egui::Painter, ruler: Rect, rate: FrameRate, project: &Project) {
        painter.rect_filled(ruler, 0.0, Color32::from_rgb(40, 43, 51));
        let p = painter.with_clip_rect(ruler);
        let (label_step, minor) = ruler_steps(rate, self.px_per_sec);
        let t_start = (self.scroll / minor).floor() * minor;
        let t_end = self.scroll + ruler.width() as f64 / self.px_per_sec as f64;
        let mut k = 0;
        let mut t = t_start;
        while t <= t_end && k < 5000 {
            let x = self.x_of(ruler.left(), t);
            let is_label = ((t / label_step).round() * label_step - t).abs() < minor * 0.01;
            let h = if is_label { 12.0 } else { 5.0 };
            p.vline(x, (ruler.bottom() - h)..=ruler.bottom(), Stroke::new(1.0, DIM));
            if is_label && t >= -1e-9 {
                p.text(pos2(x + 3.0, ruler.top() + 2.0), Align2::LEFT_TOP, rate.timecode(Time::from_seconds(t)), FontId::monospace(11.0), DIM);
            }
            t = t_start + minor * k as f64;
            k += 1;
        }
        for m in &project.markers {
            let x = self.x_of(ruler.left(), secs(m.time));
            p.add(egui::Shape::convex_polygon(vec![pos2(x, ruler.bottom() - 12.0), pos2(x + 9.0, ruler.bottom() - 12.0), pos2(x + 9.0, ruler.bottom() - 4.0), pos2(x, ruler.bottom())], MARKER, Stroke::NONE));
            if !m.label.is_empty() {
                p.text(pos2(x + 11.0, ruler.bottom() - 8.0), Align2::LEFT_CENTER, &m.label, FontId::proportional(11.0), MARKER);
            }
        }
    }

    /// `hover` : événement survolé (et zone) ; `spot` : transition survolée ; `drop_target` :
    /// chevauchement (événement entrant) où une transition glissée depuis le panneau tomberait.
    #[allow(clippy::too_many_arguments)]
    fn paint_events(&mut self, ctx: &egui::Context, st: &State, rows: &[Row], painter: &egui::Painter, lane_left: f32, hover: Option<Hit>, spot: Option<FadeSpot>, drop_target: Option<Id>) {
        let project = &st.doc.project;
        let clip = painter.clip_rect();
        self.thumbs.receive(ctx);
        let zone_of = |id: Id| hover.filter(|h| h.id == id).map(|h| h.zone);
        let video_solo = project.video_tracks.iter().any(|t| t.solo);
        let audio_solo = project.audio_tracks.iter().any(|t| t.solo);
        for row in rows {
            if row.top > clip.bottom() || row.top + row.height < clip.top() {
                continue;
            }
            let y0 = row.top + 2.0;
            let y1 = row.top + row.height - 3.0;
            // Piste muette ou écartée par un solo : voilée après ses événements.
            let silenced = match row.kind {
                Kind::Video => {
                    let t = &project.video_tracks[row.track];
                    (!t.plays(video_solo)).then_some(if t.muted { "Muette" } else { "Hors solo" })
                }
                Kind::Audio => {
                    let t = &project.audio_tracks[row.track];
                    (!t.plays(audio_solo)).then_some(if t.muted { "Muette" } else { "Hors solo" })
                }
            };
            match row.kind {
                Kind::Video => {
                    let events = &project.video_tracks[row.track].events;
                    for (i, e) in events.iter().enumerate() {
                        let (x0, x1) = (self.x_of(lane_left, secs(e.start)), self.x_of(lane_left, secs(e.end())));
                        let open_right = events.get(i + 1).map_or(x1, |n| x1.min(self.x_of(lane_left, secs(n.start))));
                        if x1 < clip.left() || x0 > clip.right() {
                            continue;
                        }
                        let r = Rect::from_min_max(pos2(x0, y0), pos2(x1.max(x0 + 1.0), y1));
                        let sel = st.selection.contains(&e.id);
                        let (body, strip) = if sel {
                            (Color32::from_rgb(86, 104, 176), Color32::from_rgb(122, 146, 228))
                        } else {
                            (Color32::from_rgb(56, 68, 116), Color32::from_rgb(78, 96, 158))
                        };
                        painter.rect_filled(r, 3.0, body);
                        // Pellicule de vignettes.
                        let src = st.rt.video(e.media);
                        let thumb_h = r.height() - STRIP_H - 2.0;
                        let (sw, sh) = src.size();
                        let thumb_w = (thumb_h * sw as f32 / sh.max(1) as f32).clamp(8.0, 400.0);
                        // Taille en pixels réels de l'écran (net en haute densité).
                        let ppp = ctx.pixels_per_point();
                        let px_h = ((thumb_h * ppp) as u32).clamp(4, 256);
                        let px_w = (px_h * sw / sh.max(1)).clamp(4, 512);
                        let mut x = r.left().max(clip.left() - thumb_w);
                        // Aligner les vignettes sur l'événement (pas sur l'écran).
                        x = r.left() + ((x - r.left()) / thumb_w).floor() * thumb_w;
                        while x < r.right().min(clip.right()) && thumb_h > 10.0 {
                            let local = Time::from_seconds(((x - r.left()) / self.px_per_sec) as f64);
                            let index = source_frame(e, src.as_ref(), local);
                            if let Some(tex) = self.thumbs.get(ctx, &src, index, (px_w, px_h)) {
                                let tr = Rect::from_min_size(pos2(x, r.top() + STRIP_H), vec2(thumb_w, thumb_h));
                                let shown = tr.intersect(r);
                                if shown.width() > 0.0 {
                                    let uv = Rect::from_min_max(
                                        pos2((shown.left() - tr.left()) / tr.width(), 0.0),
                                        pos2((shown.right() - tr.left()) / tr.width(), 1.0),
                                    );
                                    painter.image(tex.id(), shown, uv, Color32::from_white_alpha(if sel { 255 } else { 220 }));
                                }
                            }
                            x += thumb_w;
                        }
                        painter.rect_filled(Rect::from_min_max(r.min, pos2(r.right(), r.top() + STRIP_H)), egui::CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, strip);
                        let mut label = project.media_item(e.media).map_or("?".to_owned(), |m| m.name.clone());
                        if (e.playback_rate - 1.0).abs() > 1e-6 {
                            label += &format!("  ×{:.2}", e.playback_rate);
                        }
                        if e.velocity.is_some() {
                            label += "  ⏱ vélocité";
                        }
                        if !e.fx.is_empty() {
                            label += &format!("  FX {}", e.fx.len());
                        }
                        if e.pan_crop.is_some() {
                            label += "  pan/crop";
                        }
                        // Icônes Pan/Crop et effets en haut à droite ; le nom s'arrête avant.
                        let icons = event_icons(x0.max(clip.left()), open_right.min(clip.right()), r.top()).filter(|_| self.show_buttons);
                        let label_right = icons.map_or(r.right(), |[c, _, _]| c.left() - 4.0);
                        let text_clip = painter.with_clip_rect(Rect::from_min_max(r.min, pos2(label_right, r.bottom())).intersect(clip));
                        text_clip.text(pos2(r.left() + 5.0, r.top() + STRIP_H / 2.0), Align2::LEFT_CENTER, label, FontId::proportional(11.5), Color32::WHITE);
                        self.paint_fades(painter, r, e.fade_in, e.fade_out, zone_of(e.id), edge_spot(spot, e.id));
                        if let Some(env) = &e.velocity {
                            self.paint_velocity(painter, row, x0, x1, env);
                        }
                        if let Some([color, pan_crop, fx]) = icons {
                            let zone = zone_of(e.id);
                            icon_color(painter, color, e.grade.as_ref().is_some_and(|g| g.enabled && !g.is_neutral()), zone == Some(Zone::ColorIcon));
                            icon_pan_crop(painter, pan_crop, e.pan_crop.is_some(), zone == Some(Zone::PanCropIcon));
                            icon_fx(painter, fx, !e.fx.is_empty(), zone == Some(Zone::FxIcon));
                        }
                        painter.rect_stroke(r, 3.0, Stroke::new(if sel { 1.5 } else { 1.0 }, if sel { Color32::WHITE } else { Color32::from_rgb(20, 22, 30) }), StrokeKind::Inside);
                    }
                    // Transitions, par-dessus les deux événements qui se chevauchent.
                    for (e, n) in events.iter().zip(events.iter().skip(1)).filter(|(e, n)| n.start < e.end()) {
                        let name = n.transition.as_ref().and_then(|t| st.rt.registry.transition(&t.plugin)).map_or("Fondu enchaîné", |t| t.info().name);
                        let end = e.end().min(n.end());
                        self.paint_crossfade(painter, lane_left, (n.start, end), y0, y1, (n.transition_curve, false), name, cross_hot(spot, n.id), drop_target == Some(n.id));
                    }
                }
                Kind::Audio => {
                    let events = &project.audio_tracks[row.track].events;
                    for e in events {
                        let (x0, x1) = (self.x_of(lane_left, secs(e.start)), self.x_of(lane_left, secs(e.end())));
                        if x1 < clip.left() || x0 > clip.right() {
                            continue;
                        }
                        let r = Rect::from_min_max(pos2(x0, y0), pos2(x1.max(x0 + 1.0), y1));
                        let sel = st.selection.contains(&e.id);
                        let (body, strip, wave) = if sel {
                            (Color32::from_rgb(52, 112, 94), Color32::from_rgb(84, 170, 140), Color32::from_rgb(200, 255, 225))
                        } else {
                            (Color32::from_rgb(38, 82, 70), Color32::from_rgb(58, 124, 104), Color32::from_rgb(140, 220, 180))
                        };
                        painter.rect_filled(r, 3.0, body);
                        // Forme d'onde (agrandie par Maj+↑, masquée par Ctrl+Maj+W).
                        if let Some(src) = st.rt.audio(e.media).filter(|_| self.show_waves) {
                            let peaks = self.peaks_for(&src);
                            if let Some(peaks) = peaks {
                                let sr = project.settings.sample_rate as f64;
                                let mid = (r.top() + STRIP_H + r.bottom()) / 2.0;
                                let half = (r.bottom() - r.top() - STRIP_H) / 2.0 - 1.0;
                                let gain = rveg_audio::db_to_gain(e.gain_db) * self.wave_zoom;
                                let px0 = r.left().max(clip.left()).floor() as i32;
                                let px1 = r.right().min(clip.right()).ceil() as i32;
                                for px in px0..px1 {
                                    let la = ((px as f32 - r.left()) / self.px_per_sec) as f64;
                                    let lb = ((px as f32 + 1.0 - r.left()) / self.px_per_sec) as f64;
                                    let a = ((secs(e.take_offset) + la) * sr / PEAK_BIN as f64).floor().max(0.0) as usize;
                                    let b = (((secs(e.take_offset) + lb) * sr / PEAK_BIN as f64).ceil() as usize).max(a + 1);
                                    if a >= peaks.len() {
                                        continue;
                                    }
                                    let (lo, hi) = peaks[a..b.min(peaks.len())].iter().fold((0.0f32, 0.0f32), |(lo, hi), p| (lo.min(p[0]), hi.max(p[1])));
                                    let g = gain * e.fade_in.gain_in(Time::from_seconds(la)) * e.fade_out.gain_out(e.length - Time::from_seconds(la));
                                    let (top, bot) = (mid - (hi * g).min(1.0) * half, mid - (lo * g).max(-1.0) * half);
                                    painter.vline(px as f32 + 0.5, top..=bot.max(top + 1.0), Stroke::new(1.0, wave));
                                }
                            }
                        }
                        painter.rect_filled(Rect::from_min_max(r.min, pos2(r.right(), r.top() + STRIP_H)), egui::CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, strip);
                        let mut label = project.media_item(e.media).map_or("?".to_owned(), |m| m.name.clone());
                        if e.gain_db.abs() > 0.05 {
                            label += &format!("  {:+.1} dB", e.gain_db);
                        }
                        let text_clip = painter.with_clip_rect(r.intersect(clip));
                        text_clip.text(pos2(r.left() + 5.0, r.top() + STRIP_H / 2.0), Align2::LEFT_CENTER, label, FontId::proportional(11.5), Color32::WHITE);
                        painter.rect_stroke(r, 3.0, Stroke::new(if sel { 1.5 } else { 1.0 }, if sel { Color32::WHITE } else { Color32::from_rgb(16, 30, 26) }), StrokeKind::Inside);
                        self.paint_fades(painter, r, e.fade_in, e.fade_out, zone_of(e.id), edge_spot(spot, e.id));
                    }
                    for (e, n) in events.iter().zip(events.iter().skip(1)).filter(|(e, n)| n.start < e.end()) {
                        let end = e.end().min(n.end());
                        self.paint_crossfade(painter, lane_left, (n.start, end), y0, y1, (n.transition_curve, true), "Fondu enchaîné", cross_hot(spot, n.id), false);
                    }
                }
            }
            self.paint_track_envs(painter, project, row, lane_left, hover);
            // Bord survolé ou en cours de rognage : par-dessus tout, même la fin d'un événement
            // recouverte par le suivant. Petits crochets tournés vers l'événement concerné.
            // Rognage au clavier (pavé 7 / 9, [ / ]) : le bord choisi reste marqué.
            let edge = match &self.drag {
                Drag::Trim { id, left, .. } => Some((*id, *left)),
                Drag::None => hover.filter(|h| matches!(h.zone, Zone::Left | Zone::Right)).map(|h| (h.id, h.zone == Zone::Left)).or(st.trim_edge),
                _ => None,
            };
            if let Some((id, left)) = edge {
                let here = edit::locate(project, id).is_some_and(|l| l.kind == row.kind && l.track == row.track);
                if let Some((s, e, _)) = edit::span(project, id).filter(|_| here) {
                    let x = self.x_of(lane_left, secs(if left { s } else { e }));
                    let inward = if left { 6.0 } else { -6.0 };
                    painter.vline(x, y0..=y1, Stroke::new(5.0, Color32::from_black_alpha(120)));
                    painter.vline(x, y0..=y1, Stroke::new(2.0, Color32::WHITE));
                    for y in [y0 + 1.0, y1 - 1.0] {
                        painter.line_segment([pos2(x, y), pos2(x + inward, y)], Stroke::new(2.0, Color32::WHITE));
                    }
                }
            }
            if let Some(why) = silenced {
                let lane = Rect::from_min_max(pos2(lane_left, row.top), pos2(clip.right(), row.top + row.height - 1.0));
                painter.rect_filled(lane, 0.0, Color32::from_black_alpha(120));
                painter.text(pos2(lane_left + 8.0, row.top + row.height - 8.0), Align2::LEFT_BOTTOM, why, FontId::proportional(11.0), Color32::from_rgb(230, 180, 90));
            }
        }
    }

    /// Pics (min, max) d'un média audio, calculés une fois (médias ≤ 10 min).
    fn peaks_for(&mut self, src: &Arc<dyn rveg_audio::AudioSource>) -> Option<Arc<Vec<[f32; 2]>>> {
        let key = Arc::as_ptr(src) as *const () as usize;
        if let Some(p) = self.peaks.get(&key) {
            return Some(p.clone());
        }
        let total = (src.duration()?.seconds() * src.sample_rate() as f64) as usize;
        if total > src.sample_rate() as usize * 600 {
            return None;
        }
        let mut peaks = Vec::with_capacity(total / PEAK_BIN + 1);
        let mut buf = rveg_audio::AudioBuffer::new(src.channels(), PEAK_BIN * 256);
        let mut pos = 0;
        while pos < total {
            src.read(pos as i64, &mut buf);
            for bin in 0..256 {
                if pos + bin * PEAK_BIN >= total {
                    break;
                }
                let (mut lo, mut hi) = (0.0f32, 0.0f32);
                for ch in 0..buf.channels() {
                    for s in &buf.channel(ch)[bin * PEAK_BIN..(bin + 1) * PEAK_BIN] {
                        lo = lo.min(*s);
                        hi = hi.max(*s);
                    }
                }
                peaks.push([lo, hi]);
            }
            pos += PEAK_BIN * 256;
        }
        let peaks = Arc::new(peaks);
        self.peaks.insert(key, peaks.clone());
        Some(peaks)
    }

    /// Fondus d'entrée et de sortie : ombre au-dessus de la courbe de gain et **barre verticale
    /// jaune** à la limite du fondu (à glisser ; clic droit : sa courbe). Sans fondu, la barre
    /// n'apparaît qu'au survol du coin supérieur, d'où on la tire.
    ///
    /// `hover` : zone survolée de cet événement ; `spot` : `Some(true)` si la souris est dans son
    /// fondu d'entrée, `Some(false)` dans son fondu de sortie (clic droit : courbe).
    fn paint_fades(&self, painter: &egui::Painter, r: Rect, fin: Fade, fout: Fade, hover: Option<Zone>, spot: Option<bool>) {
        let top = r.top() + STRIP_H;
        let shade = Color32::from_black_alpha(110);
        let line = Color32::from_rgb(255, 220, 140);
        let (x0, x1) = (r.left(), r.right());
        let xin = x0 + secs(fin.length) as f32 * self.px_per_sec;
        let xout = x1 - secs(fout.length) as f32 * self.px_per_sec;
        if fin.length > Time::ZERO {
            curve_shade(painter, x0, xin, top, r.bottom(), |u| fin.curve.shape_f32(u), shade, line);
        }
        if fout.length > Time::ZERO {
            curve_shade(painter, xout, x1, top, r.bottom(), |u| 1.0 - fout.curve.shape_f32(u), shade, line);
        }
        for (fade_in, x, length) in [(true, xin, fin.length), (false, xout, fout.length)] {
            let grabbed = hover == Some(if fade_in { Zone::FadeIn } else { Zone::FadeOut });
            let hot = grabbed || spot == Some(fade_in);
            if length > Time::ZERO {
                // Halo pour qu'on la voie (et l'attrape) sur toutes les images.
                painter.vline(x, r.y_range(), Stroke::new(if hot { 7.0 } else { 4.0 }, Color32::from_black_alpha(if hot { 110 } else { 70 })));
                painter.vline(x, r.y_range(), Stroke::new(if hot { 3.0 } else { 2.0 }, if hot { HANDLE_HOT } else { HANDLE }));
            } else if grabbed {
                // Coin survolé : la barre qu'on va tirer.
                painter.vline(x.clamp(x0 + 1.5, x1 - 1.5), r.y_range(), Stroke::new(3.0, HANDLE_HOT));
            }
        }
    }

    /// Chevauchement de deux événements : les deux plans « fusionnent ». Voile ambré et courbes
    /// en X (le plan sortant s'efface, l'entrant apparaît). Plus vif au survol (clic droit :
    /// courbe) et quand une transition glissée depuis le panneau y tomberait (`drop`). Pour le
    /// son (`audio`), la sortie est la courbe d'entrée retournée dans le temps (réciproque) ;
    /// pour l'image, le complément de la progression.
    #[allow(clippy::too_many_arguments)]
    fn paint_crossfade(&self, painter: &egui::Painter, lane_left: f32, (start, end): (Time, Time), y0: f32, y1: f32, (curve, audio): (Curve, bool), name: &str, hot: bool, drop: bool) {
        let (x0, x1) = (self.x_of(lane_left, secs(start)), self.x_of(lane_left, secs(end)));
        let clip = painter.clip_rect();
        if x1 < clip.left() - 8.0 || x0 > clip.right() + 8.0 {
            return;
        }
        let area = Rect::from_min_max(pos2(x0, y0), pos2(x1.max(x0 + 1.0), y1));
        let p = painter.with_clip_rect(area.intersect(clip));
        let top = y0 + STRIP_H;
        p.rect_filled(area, 0.0, Color32::from_rgba_unmultiplied(255, 186, 50, if drop { 120 } else if hot { 72 } else { 46 }));
        let line = if hot || drop { HANDLE_HOT } else { Color32::from_rgb(255, 214, 96) };
        let outgoing = |u: f32| if audio { curve.shape_f32(1.0 - u) } else { 1.0 - curve.shape_f32(u) };
        curve_shade(&p, x0, x1, top, y1, outgoing, Color32::from_black_alpha(70), line);
        curve_shade(&p, x0, x1, top, y1, |u| curve.shape_f32(u), Color32::TRANSPARENT, line);
        for x in [x0, x1] {
            p.vline(x, y0..=y1, Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 214, 96, 170)));
        }
        let label = format!("{name} · {}", curve.label());
        let galley = painter.layout_no_wrap(label, FontId::proportional(10.5), Color32::from_rgb(255, 232, 160));
        if galley.size().x + 10.0 < x1 - x0 && y1 - top > 34.0 {
            let pos = pos2((x0 + x1 - galley.size().x) / 2.0, y1 - galley.size().y - 3.0);
            p.rect_filled(Rect::from_min_size(pos - vec2(4.0, 1.0), galley.size() + vec2(8.0, 2.0)), 3.0, Color32::from_black_alpha(170));
            p.galley(pos, galley, Color32::WHITE);
        }
        if drop {
            painter.rect_stroke(area, 2.0, Stroke::new(2.0, HANDLE_HOT), StrokeKind::Inside);
        }
    }

    fn paint_velocity(&self, painter: &egui::Painter, row: &Row, x0: f32, x1: f32, env: &Envelope<f64>) {
        let (top, bottom) = vel_band(row);
        let clip = painter.clip_rect();
        let (a, b) = (x0.max(clip.left()), x1.min(clip.right()));
        if b <= a {
            return;
        }
        let green = Color32::from_rgb(90, 235, 120);
        for (v, alpha) in [(1.0, 40), (0.0, 22)] {
            painter.hline(a..=b, vel_y(v, top, bottom), Stroke::new(1.0, Color32::from_white_alpha(alpha)));
        }
        let mut pts = Vec::new();
        let mut x = a;
        loop {
            let t = Time::from_seconds(((x - x0) / self.px_per_sec) as f64);
            pts.push(pos2(x, vel_y(env.value_at(t), top, bottom)));
            if x >= b {
                break;
            }
            x = (x + 2.0).min(b);
        }
        painter.add(egui::Shape::line(pts, Stroke::new(1.5, green)));
        for k in env.keys() {
            let kx = x0 + secs(k.time) as f32 * self.px_per_sec;
            if kx >= x0 - 1.0 && kx <= x1 + 1.0 {
                let r = Rect::from_center_size(pos2(kx, vel_y(k.value, top, bottom)), vec2(7.0, 7.0));
                painter.rect_filled(r, 1.0, green);
                painter.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
            }
        }
    }

    fn scrollbar(&mut self, ui: &mut egui::Ui, st: &State, painter: &egui::Painter, bar: Rect) {
        let id = ui.scope_id().with("defilement");
        painter.rect_filled(bar, 0.0, Color32::from_rgb(26, 28, 33));
        let visible = bar.width() as f64 / self.px_per_sec as f64;
        let total = (secs(st.doc.project.duration()) + visible * 0.5).max(self.scroll + visible).max(visible);
        let x0 = bar.left() + (self.scroll.max(0.0) / total) as f32 * bar.width();
        let w = ((visible / total) as f32 * bar.width()).clamp(20.0, bar.width());
        let thumb = Rect::from_min_size(pos2(x0.min(bar.right() - w), bar.top() + 2.0), vec2(w, bar.height() - 4.0));
        let resp = ui.interact(bar, id, Sense::click_and_drag()).on_hover_text("Glisser : défiler · double-clic : tout le projet");
        if resp.double_clicked() {
            self.zoom_to_fit(&st.doc.project);
        }
        painter.rect_filled(thumb, 4.0, if resp.hovered() || resp.dragged() { Color32::from_rgb(110, 116, 132) } else { Color32::from_rgb(78, 84, 98) });
        if resp.drag_started() {
            self.drag = Drag::ScrollBar { scroll0: self.scroll, x0: resp.interact_pointer_pos().map_or(0.0, |p| p.x), secs_per_px: total / bar.width() as f64 };
        }
        if let (Drag::ScrollBar { scroll0, x0, secs_per_px }, Some(p)) = (&self.drag, resp.interact_pointer_pos()) {
            if resp.dragged() {
                self.scroll = scroll0 + (p.x - x0) as f64 * secs_per_px;
            }
        }
        if resp.drag_stopped() {
            self.drag = Drag::None;
        }
    }

    fn drop_payload(&mut self, st: &mut State, rows: &[Row], lane_left: f32, p: Pos2, payload: &Payload) {
        let spot = self.spot_at(&st.doc.project, rows, lane_left, p);
        let t = spot.at;
        let row = rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height).copied();
        let hit = self.hit(&st.doc.project, rows, lane_left, p);
        match payload {
            Payload::Media(media) => {
                let rt = st.rt.clone();
                let mut created = Vec::new();
                let ripple = st.ripple;
                st.doc.edit(if ripple.is_on() { "Insérer un média" } else { "Ajouter un média" }, |p| {
                    created = edit::place_media(p, &rt, *media, t, spot.video_track, spot.audio_track);
                    edit::insert_ripple(p, &created, t, ripple);
                });
                st.selection = created;
                st.status = if ripple.is_on() { "Média inséré : la suite a reculé d'autant (édition ondulante)".into() } else { "Média ajouté à la timeline".into() };
            }
            Payload::VideoFx(id) => {
                let Some(info) = st.rt.registry.video_fx(id).map(|f| f.info()) else { return };
                match (hit, row) {
                    (Some(Hit { id: ev, kind: Kind::Video, .. }), _) => {
                        st.doc.edit("Ajouter un effet", |p| {
                            if let Some(e) = edit::video_event_mut(p, ev) {
                                e.fx.push(PluginRef::with_defaults(info));
                            }
                        });
                        st.selection = vec![ev];
                        st.status = format!("« {} » ajouté à l'événement", info.name);
                    }
                    (_, Some(Row { kind: Kind::Video, track, .. })) => {
                        st.doc.edit("Ajouter un effet de piste", |p| p.video_tracks[track].fx.push(PluginRef::with_defaults(info)));
                        st.selected_track = Some((Kind::Video, track));
                        st.selection.clear();
                        st.status = format!("« {} » ajouté à la piste", info.name);
                    }
                    _ => {
                        st.doc.edit("Ajouter un effet de sortie", |p| p.video_output_fx.push(PluginRef::with_defaults(info)));
                        st.status = format!("« {} » ajouté à la sortie vidéo", info.name);
                    }
                }
            }
            Payload::AudioFx(id) => {
                let Some(info) = st.rt.registry.audio_fx(id).map(|f| f.info()) else { return };
                match row {
                    Some(Row { kind: Kind::Audio, track, .. }) => {
                        st.doc.edit("Ajouter un effet de piste", |p| p.audio_tracks[track].fx.push(PluginRef::with_defaults(info)));
                        st.selected_track = Some((Kind::Audio, track));
                        st.selection.clear();
                        st.status = format!("« {} » ajouté à la piste audio", info.name);
                    }
                    _ => {
                        st.doc.edit("Ajouter un effet maître", |p| p.master_fx.push(PluginRef::with_defaults(info)));
                        st.status = format!("« {} » ajouté au bus maître", info.name);
                    }
                }
            }
            Payload::Transition(id) => {
                // Une transition se dépose sur un chevauchement : c'est l'événement entrant qui la
                // porte. Le fondu enchaîné est la transition par défaut (rien à enregistrer).
                let Some(info) = st.rt.registry.transition(id).map(|f| f.info()) else { return };
                match self.fade_spot(&st.doc.project, rows, lane_left, p) {
                    Some(FadeSpot::Cross { incoming, kind: Kind::Video, .. }) => {
                        let chosen = (info.id != rveg_video::transition::CROSSFADE_ID).then(|| PluginRef::with_defaults(info));
                        st.doc.edit("Choisir la transition", |p| {
                            if let Some(e) = edit::video_event_mut(p, incoming) {
                                e.transition = chosen;
                            }
                        });
                        st.selection = vec![incoming];
                        st.status = format!("Transition « {} » appliquée  ·  clic droit dedans pour sa courbe", info.name);
                    }
                    Some(FadeSpot::Cross { kind: Kind::Audio, .. }) => st.status = "Les transitions d'image vont sur les pistes vidéo ; le son garde son fondu enchaîné".into(),
                    _ => st.status = "Déposez la transition sur le chevauchement de deux clips vidéo (faites glisser un clip sur l'autre pour en créer un)".into(),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn interact(&mut self, ui: &mut egui::Ui, st: &mut State, resp: &egui::Response, rows: &[Row], lane_left: f32, region_bar: Rect, ruler: Rect, lanes: Rect, hover: Option<Hit>) {
        let rate = st.doc.project.settings.frame_rate;
        let modifiers = ui.input(|i| i.modifiers);
        let min_len = rate.frame_duration();
        let snapping = st.snapping != modifiers.shift;

        // Bande de la région : poignées, intérieur.
        if let Some(p) = resp.hover_pos().filter(|p| region_bar.contains(*p)) {
            match (self.region_zone(lane_left, st.region, p.x), &self.drag) {
                (RegionZone::Edge(_), _) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                (RegionZone::Inside, Drag::None) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                _ => {}
            }
        }
        if matches!(self.drag, Drag::RegionMove { .. }) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }

        // Curseur de souris selon la zone survolée.
        if let Some(h) = hover {
            match (h.zone, &self.drag) {
                (Zone::Left | Zone::Right, _) => ui.ctx().set_cursor_icon(if modifiers.ctrl && h.zone == Zone::Right && h.kind == Kind::Video { CursorIcon::ResizeColumn } else { CursorIcon::ResizeHorizontal }),
                (Zone::FadeIn | Zone::FadeOut, _) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                (Zone::Body, Drag::None) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                (Zone::VelKey(i), drag) => {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    // Au survol, la vitesse du point, rien d'autre, et tout de suite : dessinée
                    // comme pendant un glisser, sans le délai d'une infobulle.
                    let key = edit::video_event(&st.doc.project, h.id).and_then(|e| e.velocity.as_ref()).and_then(|env| env.keys().get(i));
                    if let (Some(k), Drag::None, Some(p)) = (key, drag, resp.hover_pos()) {
                        drag_tip(ui, p, velocity_text(k.value), Color32::from_rgb(120, 255, 150));
                    }
                }
                (Zone::VelLine, Drag::None) => ui.ctx().set_cursor_icon(CursorIcon::PointingHand),
                (Zone::EnvKey(env, i), Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    if let Some(k) = track_env(&st.doc.project, h.kind, h.id, env).and_then(|e| e.keys().get(i)) {
                        resp.clone().on_hover_text_at_pointer(format!("{} {} · {}\nGlisser : déplacer · clic droit : courbe, supprimer", env.name(), env.text(k.value), rate.timecode(k.time)));
                    }
                }
                (Zone::EnvLine(env), Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                    if let (Some(e), Some(p)) = (track_env(&st.doc.project, h.kind, h.id, env), resp.hover_pos()) {
                        let v = e.value_at(Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)));
                        resp.clone().on_hover_text_at_pointer(format!("{} {}\nGlisser : monter / descendre · double-clic : ajouter un point", env.name(), env.text(v)));
                    }
                }
                (Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon, Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    let tip = match h.zone {
                        Zone::PanCropIcon => "Pan/Crop de l'événement",
                        Zone::ColorIcon => "Étalonnage de l'événement (panneau Couleur)",
                        _ => "Effets de l'événement",
                    };
                    resp.clone().on_hover_text_at_pointer(tip);
                }
                _ => {}
            }
        }
        if matches!(self.drag, Drag::Move { .. }) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }

        // Clic simple.
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                if ruler.contains(p) || region_bar.contains(p) {
                    st.set_cursor(snap_to_frame(Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)), rate));
                } else if lanes.contains(p) {
                    let mut icon = false;
                    match self.hit(&st.doc.project, rows, lane_left, p) {
                        // Icônes d'un événement : ouvrent son panneau, sans bouger le curseur.
                        Some(h) if matches!(h.zone, Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon) => {
                            st.selection = vec![h.id];
                            st.selected_track = None;
                            st.selected_media = None;
                            if h.zone == Zone::PanCropIcon {
                                st.pancrop = Some(h.id);
                                st.show_tab(Tab::PanCrop);
                            } else if h.zone == Zone::ColorIcon {
                                st.color_target = None;
                                st.show_tab(Tab::Color);
                            } else {
                                st.fx_target = Some(FxTarget::Event(h.id));
                                st.show_tab(Tab::Fx);
                            }
                            icon = true;
                        }
                        // Enveloppe de piste : on la règle, la tête de lecture ne bouge pas.
                        Some(h) if matches!(h.zone, Zone::EnvKey(..) | Zone::EnvLine(_)) => icon = true,
                        Some(h) => {
                            if modifiers.ctrl {
                                if let Some(i) = st.selection.iter().position(|s| *s == h.id) {
                                    st.selection.remove(i);
                                } else {
                                    st.selection.push(h.id);
                                }
                            } else if modifiers.shift && !st.selection.is_empty() {
                                // Maj + clic : tout ce qui commence entre l'événement de départ et
                                // celui-ci, sur les pistes qui les séparent.
                                let anchor = *st.selection.last().expect("sélection");
                                st.selection = range_selection(&st.doc.project, anchor, h.id);
                            } else {
                                st.selection = vec![h.id];
                            }
                            st.selected_track = None;
                            st.selected_media = None;
                        }
                        None => {
                            st.selection.clear();
                            st.selected_track = None;
                        }
                    }
                    // Comme dans Vegas, un clic dans la timeline place aussi le curseur.
                    if !icon {
                        st.set_cursor(snap_to_frame(Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)), rate));
                    }
                }
            }
        }
        if resp.double_clicked() && resp.interact_pointer_pos().is_some_and(|p| region_bar.contains(p)) {
            if st.region.take().is_some() {
                st.status = "Région de rendu supprimée".into();
            }
        } else if resp.double_clicked() {
            let pointer = resp.interact_pointer_pos();
            match pointer.and_then(|p| self.hit(&st.doc.project, rows, lane_left, p)) {
                Some(Hit { id, zone: Zone::VelLine, .. }) => {
                    let t = st.cursor;
                    st.doc.edit("Point de vélocité", |p| {
                        if let Some(e) = edit::video_event_mut(p, id) {
                            let local = (t - e.start).max(Time::ZERO).min(e.length);
                            if let Some(env) = &mut e.velocity {
                                edit::add_key_keeping_value(env, local);
                            }
                        }
                    });
                }
                // Nouveau point sur une enveloppe de piste, à l'image près, sans changer le son.
                Some(Hit { id, kind, zone: Zone::EnvLine(env) }) => {
                    let t = snap_to_frame(Time::from_seconds(pointer.map_or(0.0, |p| self.t_of(lane_left, p.x)).max(0.0)), rate);
                    st.doc.edit("Point d'enveloppe", |p| {
                        if let Some(e) = track_env_mut(p, kind, id, env) {
                            edit::add_key_keeping_value(e, t);
                        }
                    });
                }
                // Comme Vegas : la région de rendu prend l'étendue du clip, la tête de lecture
                // va à son début (Espace le lit jusqu'à sa fin).
                Some(Hit { id, zone: Zone::Body | Zone::Left | Zone::Right, .. }) => {
                    if let Some((a, b, _)) = edit::span(&st.doc.project, id).filter(|(a, b, _)| a < b) {
                        st.region = Some((a, b));
                        st.use_region();
                        st.status = format!("Région de rendu sur le clip : {} → {} ({})  ·  Espace : le lire  ·  Maj+B : aperçu RAM", rate.timecode(a), rate.timecode(b), rate.timecode(b - a));
                    }
                }
                _ => {}
            }
        }
        if resp.secondary_clicked() {
            self.context_region = resp.interact_pointer_pos().is_some_and(|p| region_bar.contains(p));
            let hit = resp.interact_pointer_pos().filter(|_| !self.context_region).and_then(|p| self.hit(&st.doc.project, rows, lane_left, p));
            self.context_key = hit.and_then(|h| if let Zone::VelKey(i) = h.zone { Some((h.id, i)) } else { None });
            if let Some((id, i)) = self.context_key {
                // Champ « Vitesse » du menu : la valeur du point, toute sélectionnée.
                let v = edit::video_event(&st.doc.project, id).and_then(|e| e.velocity.as_ref()).and_then(|env| env.keys().get(i)).map_or(1.0, |k| k.value);
                self.vel_entry = (velocity_number(v), false);
            }
            let t = Time::from_seconds(resp.interact_pointer_pos().map_or(0.0, |p| self.t_of(lane_left, p.x)).max(0.0));
            self.context_env = hit.and_then(|h| match h.zone {
                Zone::EnvKey(env, i) => Some(EnvContext { kind: h.kind, track: h.id, env, key: Some(i), t }),
                Zone::EnvLine(env) => Some(EnvContext { kind: h.kind, track: h.id, env, key: None, t }),
                _ => None,
            });
            let hit = hit.filter(|_| self.context_env.is_none());
            // Souris dans un fondu ou un chevauchement : menu de la transition (sa courbe).
            self.context_fade = resp
                .interact_pointer_pos()
                .filter(|p| self.context_key.is_none() && self.context_env.is_none() && !self.context_region && lanes.contains(*p))
                .and_then(|p| self.fade_spot(&st.doc.project, rows, lane_left, p));
            self.context = hit.map(|h| h.id);
            if let Some(id) = self.context {
                if !st.selection.contains(&id) {
                    st.selection = vec![id];
                }
            }
        }
        let (context, context_key) = (self.context, self.context_key);
        let (context_region, context_fade, context_env) = (self.context_region, self.context_fade, self.context_env);
        resp.context_menu(|ui| match (context, context_key, context_fade) {
            _ if context_region => region_menu(ui, st),
            _ if context_env.is_some() => env_menu(ui, st, context_env.expect("enveloppe")),
            (_, Some((id, index)), _) => velocity_key_menu(ui, st, id, index, &mut self.vel_entry),
            (_, None, Some(spot)) => fade_menu(ui, st, spot),
            (Some(id), None, None) => event_menu(ui, st, id),
            (None, None, None) => {
                if ui.button("Ajouter une piste vidéo").clicked() {
                    st.doc.edit("Ajouter une piste", |p| {
                        let n = p.video_tracks.len() + 1;
                        p.add_video_track(&format!("Vidéo {n}"));
                    });
                    ui.close();
                }
                if ui.button("Ajouter une piste audio").clicked() {
                    st.doc.edit("Ajouter une piste", |p| {
                        let n = p.audio_tracks.len() + 1;
                        p.add_audio_track(&format!("Audio {n}"));
                    });
                    ui.close();
                }
            }
        });

        // Début d'un glisser.
        if resp.drag_started_by(egui::PointerButton::Middle) {
            self.drag = Drag::Pan { scroll0: self.scroll, x0: resp.interact_pointer_pos().map_or(0.0, |p| p.x) };
        } else if resp.drag_started_by(egui::PointerButton::Primary) {
            let origin = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
            if let Some(p) = origin {
                st.doc.checkpoint("Modification");
                let t = self.t_of(lane_left, p.x);
                if region_bar.contains(p) {
                    self.drag = match (self.region_zone(lane_left, st.region, p.x), st.region) {
                        (RegionZone::Edge(fixed), _) => Drag::Region { anchor: fixed },
                        (RegionZone::Inside, Some((a, b))) => Drag::RegionMove { a0: a, b0: b, t0: t },
                        _ => Drag::Region { anchor: self.region_time(st, t, snapping) },
                    };
                } else if ruler.contains(p) {
                    self.drag = Drag::Scrub;
                } else if let Some(h) = self.hit(&st.doc.project, rows, lane_left, p).filter(|h| matches!(h.zone, Zone::EnvKey(..) | Zone::EnvLine(_))) {
                    // Enveloppe de piste : la sélection des événements ne change pas.
                    self.drag = match h.zone {
                        Zone::EnvKey(env, index) => Drag::EnvKey { kind: h.kind, track: h.id, env, index },
                        Zone::EnvLine(env) => Drag::EnvLine { kind: h.kind, track: h.id, env, t0: t, y0: p.y },
                        _ => Drag::None,
                    };
                } else if lanes.contains(p) && modifiers.shift && (modifiers.ctrl || modifiers.command) {
                    // Ctrl + Maj + glisser, même sur un événement : région (sélection temporelle).
                    self.drag = Drag::Region { anchor: self.region_time(st, t, st.snapping) };
                } else if let Some(h) = self.hit(&st.doc.project, rows, lane_left, p) {
                    if !st.selection.contains(&h.id) {
                        if !modifiers.ctrl {
                            st.selection.clear();
                        }
                        st.selection.push(h.id);
                    }
                    st.selected_track = None;
                    self.drag = match h.zone {
                        Zone::VelKey(index) => Drag::VelKey { id: h.id, index },
                        Zone::Body | Zone::VelLine | Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon => Drag::Move {
                            ids: st.selection.clone(),
                            anchor: h.id,
                            t0: self.t_of(lane_left, p.x),
                            row0: rows.iter().position(|r| p.y >= r.top && p.y < r.top + r.height),
                        },
                        Zone::Left => Drag::Trim { id: h.id, left: true, stretch: false },
                        Zone::Right => Drag::Trim { id: h.id, left: false, stretch: modifiers.ctrl && h.kind == Kind::Video },
                        Zone::FadeIn => Drag::Fade { id: h.id, fade_in: true },
                        Zone::FadeOut => Drag::Fade { id: h.id, fade_in: false },
                        Zone::EnvKey(..) | Zone::EnvLine(_) => Drag::None,
                    };
                } else if lanes.contains(p) {
                    // Dans le vide des pistes : on attrape la tête de lecture si on est dessus,
                    // sinon on trace la région de rendu (comme la sélection temporelle de Vegas).
                    let cx = self.x_of(lane_left, secs(st.cursor));
                    self.drag = if (p.x - cx).abs() <= CURSOR_GRAB { Drag::Scrub } else { Drag::Region { anchor: self.region_time(st, t, snapping) } };
                }
            }
        }

        // Défilement automatique : en glissant (tête de lecture, région, événement, bord, fondu)
        // près d'un bord des pistes ou au-delà, la timeline défile, d'autant plus vite que la
        // souris s'éloigne. Ce qu'on tient suit, puisque tout est recalculé depuis la souris.
        let follows = matches!(self.drag, Drag::Scrub | Drag::Region { .. } | Drag::RegionMove { .. } | Drag::Move { .. } | Drag::Trim { .. } | Drag::Fade { .. } | Drag::VelKey { .. } | Drag::EnvKey { .. });
        if let Some(p) = resp.interact_pointer_pos().filter(|_| follows && resp.dragged()) {
            let (left, right) = (lanes.left() + AUTOSCROLL_ZONE, lanes.right() - AUTOSCROLL_ZONE);
            let d = if p.x < left { p.x - left } else if p.x > right { p.x - right } else { 0.0 };
            if d < 0.0 && self.scroll > 0.0 || d > 0.0 {
                let speed = (d * 12.0 + d * d.abs() * 0.1).clamp(-12000.0, 12000.0);
                let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.05);
                self.scroll = (self.scroll + (speed * dt / self.px_per_sec) as f64).max(0.0);
                ui.ctx().request_repaint();
            }
        }

        // Pendant le glisser : on repart de l'état de départ à chaque image (pas de dérive).
        if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
            let t_ptr = self.t_of(lane_left, p.x);
            match &self.drag {
                Drag::Region { anchor } => {
                    let (anchor, t) = (*anchor, self.region_time(st, t_ptr, snapping));
                    st.region = Some((anchor.min(t), anchor.max(t))).filter(|(a, b)| b > a);
                }
                Drag::RegionMove { a0, b0, t0 } => {
                    let len = *b0 - *a0;
                    let mut a = secs(*a0) + (t_ptr - t0);
                    if snapping {
                        let pts = Self::snap_points(&st.doc.project, st.cursor, &[]);
                        if let Some(sn) = self.snap(a, &pts) {
                            a = sn;
                        } else if let Some(sn) = self.snap(a + secs(len), &pts) {
                            a = sn - secs(len);
                        }
                    }
                    let a = snap_to_frame(Time::from_seconds(a.max(0.0)), rate);
                    st.region = Some((a, a + len));
                }
                Drag::Scrub => st.set_cursor(snap_to_frame(Time::from_seconds(t_ptr.max(0.0)), rate)),
                Drag::Pan { scroll0, x0 } => self.scroll = scroll0 - (p.x - x0) as f64 / self.px_per_sec as f64,
                Drag::Move { ids, anchor, t0, row0 } => {
                    let base = st.doc.baseline().clone();
                    let moving: Vec<Id> = ids.iter().flat_map(|id| edit::with_group(&base, *id)).collect();
                    let Some((s0, e0, _)) = edit::span(&base, *anchor) else { return };
                    let mut start = secs(s0) + (t_ptr - t0);
                    if snapping {
                        let pts = Self::snap_points(&base, st.cursor, &moving);
                        let len = secs(e0) - secs(s0);
                        if let Some(sn) = self.snap(start, &pts) {
                            start = sn;
                        } else if let Some(sn) = self.snap(start + len, &pts) {
                            start = sn - len;
                        }
                    }
                    let start = snap_to_frame(Time::from_seconds(start.max(0.0)), rate);
                    let mut project = base;
                    // Changement de piste (même type), si un seul type est sélectionné.
                    let rows_now = (*row0).zip(rows.iter().position(|r| p.y >= r.top && p.y < r.top + r.height));
                    let changes_track = rows_now.is_some_and(|(r0, r1)| rows[r0].kind == rows[r1].kind && rows[r0].track != rows[r1].track);
                    // En ondulation, la suite accompagne le déplacement (pas lors d'un changement de piste).
                    edit::move_ripple(&mut project, ids, start - s0, if changes_track { edit::Ripple::Off } else { st.ripple });
                    if let Some((r0, r1)) = rows_now {
                        let (a, b) = (rows[r0], rows[r1]);
                        if a.kind == b.kind && a.track != b.track {
                            let delta = b.track as i64 - a.track as i64;
                            for id in ids {
                                if let Some(loc) = edit::locate(&project, *id) {
                                    if loc.kind == a.kind {
                                        let n = match a.kind {
                                            Kind::Video => project.video_tracks.len(),
                                            Kind::Audio => project.audio_tracks.len(),
                                        } as i64;
                                        edit::move_to_track(&mut project, *id, (loc.track as i64 + delta).clamp(0, n - 1) as usize);
                                    }
                                }
                            }
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::Trim { id, left, stretch } => {
                    let base = st.doc.baseline().clone();
                    let mut t = t_ptr.max(0.0);
                    if snapping {
                        if let Some(sn) = self.snap(t, &Self::snap_points(&base, st.cursor, &edit::with_group(&base, *id))) {
                            t = sn;
                        }
                    }
                    let t = snap_to_frame(Time::from_seconds(t), rate);
                    let mut project = base;
                    if *left {
                        edit::trim_start_ripple(&mut project, *id, t, min_len, st.ripple);
                    } else {
                        edit::trim_end_ripple(&mut project, *id, t, min_len, *stretch, st.ripple);
                    }
                    st.set_live_project(project);
                }
                Drag::Fade { id, fade_in } => {
                    let mut project = st.doc.baseline().clone();
                    let t = Time::from_seconds(t_ptr);
                    let (id, fade_in) = (*id, *fade_in);
                    if let Some((start, end, _)) = edit::span(&project, id) {
                        let audio = edit::audio_event(&project, id).is_some();
                        if let Some(fade) = fade_mut(&mut project, id, fade_in) {
                            // Un fondu tiré d'un bord nu prend la courbe par défaut, comme Vegas.
                            fade.curve = fade.curve_or_default(audio, fade_in);
                            let l = if fade_in { t - start } else { end - t };
                            fade.length = snap_to_frame(l.max(Time::ZERO).min(end - start), rate);
                            let tip = format!("{} {}", if fade_in { "Fondu d'entrée" } else { "Fondu de sortie" }, rate.timecode(fade.length));
                            drag_tip(ui, p, tip, HANDLE_HOT);
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::VelKey { id, index } => {
                    let (id, index) = (*id, *index);
                    let mut project = st.doc.baseline().clone();
                    let row = edit::locate(&project, id).and_then(|l| rows.iter().find(|r| r.kind == Kind::Video && r.track == l.track).copied());
                    if let (Some(row), Some(e)) = (row, edit::video_event_mut(&mut project, id)) {
                        let (top, bottom) = vel_band(&row);
                        let local = snap_to_frame(Time::from_seconds(t_ptr - secs(e.start)), rate).max(Time::ZERO).min(e.length);
                        let v = vel_from_y(p.y, top, bottom);
                        if let Some(env) = &mut e.velocity {
                            if index < env.keys().len() {
                                env.move_key(index, local, v);
                            }
                        }
                        let tip = format!("Vélocité {:.0} %  ·  {}", v * 100.0, rate.timecode(local));
                        drag_tip(ui, p, tip, Color32::from_rgb(120, 255, 150));
                    }
                    st.set_live_project(project);
                }
                Drag::EnvKey { kind, track, env, index } => {
                    let (kind, track, env, index) = (*kind, *track, *env, *index);
                    let base = st.doc.baseline().clone();
                    let mut project = base.clone();
                    let row = rows.iter().find(|r| r.id == track).copied();
                    if let (Some(row), Some(e)) = (row, track_env_mut(&mut project, kind, track, env)) {
                        let (top, bottom) = env_band(&row);
                        let keys = e.keys();
                        if index < keys.len() {
                            // Le point reste entre ses voisins ; le premier reste au début s'il y est.
                            let frame = rate.frame_duration();
                            let lo = if index == 0 { Time::ZERO } else { keys[index - 1].time + frame };
                            let hi = keys.get(index + 1).map(|k| k.time - frame);
                            let mut ts = t_ptr.max(0.0);
                            if snapping {
                                if let Some(sn) = self.snap(ts, &Self::snap_points(&base, st.cursor, &[])) {
                                    ts = sn;
                                }
                            }
                            let mut t = snap_to_frame(Time::from_seconds(ts), rate).max(lo);
                            if let Some(hi) = hi {
                                t = t.min(hi.max(lo));
                            }
                            if index == 0 && keys[0].time == Time::ZERO {
                                t = Time::ZERO;
                            }
                            let v = env.value_of_frac((bottom - p.y) / (bottom - top));
                            e.move_key(index, t, v);
                            drag_tip(ui, p, format!("{} {}  ·  {}", env.name(), env.text(v), rate.timecode(t)), env.color());
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::EnvLine { kind, track, env, t0, y0 } => {
                    let (kind, track, env, t0, y0) = (*kind, *track, *env, *t0, *y0);
                    let mut project = st.doc.baseline().clone();
                    let row = rows.iter().find(|r| r.id == track).copied();
                    if let (Some(row), Some(e)) = (row, track_env_mut(&mut project, kind, track, env)) {
                        let (top, bottom) = env_band(&row);
                        // Les deux points qui encadrent le segment saisi montent ou descendent
                        // ensemble (avant le premier ou après le dernier : ce point seul).
                        let t0 = Time::from_seconds(t0.max(0.0));
                        let keys = e.keys();
                        let i = keys.partition_point(|k| k.time <= t0).saturating_sub(1);
                        let moved: Vec<usize> = if keys[i].time > t0 || i + 1 >= keys.len() { vec![i] } else { vec![i, i + 1] };
                        let dy = (p.y - y0) / (bottom - top);
                        let mut shown = None;
                        for j in moved {
                            let (kt, kv) = (e.keys()[j].time, e.keys()[j].value);
                            let v = env.value_of_frac(env.frac(kv) - dy);
                            e.move_key(j, kt, v);
                            shown.get_or_insert(v);
                        }
                        if let Some(v) = shown {
                            drag_tip(ui, p, format!("{} {}", env.name(), env.text(v)), env.color());
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::None | Drag::ScrollBar { .. } => {}
            }
        }
        if resp.drag_stopped() {
            if let (Drag::Region { .. } | Drag::RegionMove { .. }, Some((a, b))) = (&self.drag, st.region) {
                // La tête de lecture va au début de la région : Espace la lit jusqu'à sa fin.
                st.use_region();
                st.status = format!("Région de rendu : {} → {} ({})  ·  Espace : la lire  ·  double-clic dans la bande du haut pour l'enlever", rate.timecode(a), rate.timecode(b), rate.timecode(b - a));
            }
            let label = match &self.drag {
                Drag::Move { .. } if st.ripple.is_on() => "Déplacer en ondulant",
                Drag::Move { .. } => "Déplacer",
                Drag::Trim { stretch: true, .. } => "Modifier le débit",
                Drag::Trim { .. } if st.ripple.is_on() => "Rogner en ondulant",
                Drag::Trim { .. } => "Rogner",
                Drag::Fade { .. } => "Fondu",
                Drag::VelKey { .. } => "Vélocité",
                Drag::EnvKey { env, .. } | Drag::EnvLine { env, .. } => env.undo_label(),
                _ => "",
            };
            if !label.is_empty() {
                st.doc.checkpoint(label);
            }
            self.drag = Drag::None;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && !matches!(self.drag, Drag::None) {
            st.doc.revert_live();
            self.drag = Drag::None;
        }
    }
}

/// Étendue des événements sélectionnés (début du premier, fin du dernier).
/// Maj + clic : les événements qui commencent entre le début de `anchor` et celui de `to`, sur
/// les pistes de l'une à l'autre (vidéo puis audio, dans l'ordre de l'écran).
pub fn range_selection(p: &Project, anchor: Id, to: Id) -> Vec<Id> {
    let row_of = |id: Id| {
        edit::locate(p, id).map(|l| match l.kind {
            Kind::Video => l.track,
            Kind::Audio => p.video_tracks.len() + l.track,
        })
    };
    let (Some(ra), Some(rb), Some((sa, ..)), Some((sb, ..))) = (row_of(anchor), row_of(to), edit::span(p, anchor), edit::span(p, to)) else { return vec![to] };
    let (r0, r1, t0, t1) = (ra.min(rb), ra.max(rb), sa.min(sb), sa.max(sb));
    let video = p.video_tracks.iter().enumerate().flat_map(|(i, t)| t.events.iter().map(move |e| (i, e.id, e.start)));
    let audio = p.audio_tracks.iter().enumerate().flat_map(|(i, t)| t.events.iter().map(move |e| (p.video_tracks.len() + i, e.id, e.start)));
    let mut ids: Vec<Id> = video.chain(audio).filter(|&(r, _, s)| r >= r0 && r <= r1 && s >= t0 && s <= t1).map(|(_, id, _)| id).collect();
    // L'événement de départ reste le dernier : un autre Maj + clic repart de lui.
    ids.retain(|id| *id != anchor);
    ids.push(anchor);
    ids
}

fn selection_span(st: &State) -> Option<(Time, Time)> {
    st.selection.iter().filter_map(|id| edit::span(&st.doc.project, *id)).fold(None, |acc, (s, e, _)| Some(acc.map_or((s, e), |(a, b): (Time, Time)| (a.min(s), b.max(e)))))
}

/// Clic droit dans la bande de la région de rendu.
fn region_menu(ui: &mut egui::Ui, st: &mut State) {
    let rate = st.doc.project.settings.frame_rate;
    if let Some((a, b)) = st.region {
        ui.label(format!("Région : {} → {}", rate.timecode(a), rate.timecode(b)));
        ui.separator();
    }
    let span = selection_span(st);
    if ui.add_enabled(span.is_some(), egui::Button::new("Région = événements sélectionnés")).clicked() {
        st.region = span;
        st.use_region();
        ui.close();
    }
    let d = st.doc.project.duration();
    if ui.add_enabled(d > Time::ZERO, egui::Button::new("Région = tout le projet")).clicked() {
        st.region = Some((Time::ZERO, d));
        st.use_region();
        ui.close();
    }
    if ui.add_enabled(st.region.is_some(), egui::Button::new("Enlever la région\tdouble-clic")).clicked() {
        st.region = None;
        ui.close();
    }
}

/// Courbes proposées pour un fondu ou une transition (le maintien n'a pas de sens ici), avec leur
/// effet pour un fondu d'entrée, un fondu de sortie, un fondu enchaîné vidéo et un fondu enchaîné
/// audio (où le son qui sort suit la courbe réciproque).
const FADE_CURVES: [(Curve, [&str; 4]); 5] = [
    (Curve::Linear, ["Apparition régulière", "Disparition régulière", "Mélange régulier du début à la fin", "Niveau constant pour un même son ; creux de 3 dB entre deux sons différents"]),
    (
        Curve::Fast,
        ["Apparaît vite, puis s'adoucit (par défaut pour le son)", "Disparaît vite, puis s'adoucit", "Le nouveau plan arrive vite, puis le mélange ralentit", "Puissance constante : idéal entre deux sons différents (par défaut)"],
    ),
    (Curve::Slow, ["Apparaît doucement, puis accélère", "S'efface doucement, puis accélère (par défaut pour le son)", "Le nouveau plan arrive doucement, puis accélère", "Creux au milieu : les deux sons s'effacent ensemble"]),
    (
        Curve::Smooth,
        ["Départ et arrivée en douceur (par défaut pour l'image)", "Départ et arrivée en douceur (par défaut pour l'image)", "Départ et arrivée en douceur (par défaut)", "Niveau constant : idéal pour raccorder un même son"],
    ),
    (Curve::Sharp, ["Vive aux deux bouts, stable au milieu", "Vive aux deux bouts, stable au milieu", "Bascule vive aux deux bouts, mélange stable au milieu", "Bascule vive aux deux bouts, niveau constant"]),
];

/// `Some(true)` si `spot` est le fondu d'entrée de `id`, `Some(false)` son fondu de sortie.
fn edge_spot(spot: Option<FadeSpot>, id: Id) -> Option<bool> {
    match spot {
        Some(FadeSpot::Edge { id: i, fade_in, .. }) if i == id => Some(fade_in),
        _ => None,
    }
}

/// `spot` est-il le chevauchement dont `incoming` est l'événement entrant ?
fn cross_hot(spot: Option<FadeSpot>, incoming: Id) -> bool {
    matches!(spot, Some(FadeSpot::Cross { incoming: i, .. }) if i == incoming)
}

/// Fondu d'entrée ou de sortie d'un événement vidéo ou audio.
fn fade_mut(p: &mut Project, id: Id, fade_in: bool) -> Option<&mut Fade> {
    if edit::video_event(p, id).is_some() {
        let e = edit::video_event_mut(p, id)?;
        return Some(if fade_in { &mut e.fade_in } else { &mut e.fade_out });
    }
    let e = edit::audio_event_mut(p, id)?;
    Some(if fade_in { &mut e.fade_in } else { &mut e.fade_out })
}

/// Courbe actuelle d'un fondu ou d'une transition.
fn spot_curve(p: &Project, spot: FadeSpot) -> Option<Curve> {
    match spot {
        FadeSpot::Edge { id, fade_in, .. } => {
            let pick = |fi: Fade, fo: Fade| if fade_in { fi.curve } else { fo.curve };
            edit::video_event(p, id).map(|e| pick(e.fade_in, e.fade_out)).or_else(|| edit::audio_event(p, id).map(|e| pick(e.fade_in, e.fade_out)))
        }
        FadeSpot::Cross { incoming, .. } => edit::video_event(p, incoming).map(|e| e.transition_curve).or_else(|| edit::audio_event(p, incoming).map(|e| e.transition_curve)),
    }
}

/// Petit dessin de la courbe de gain (descendante pour un fondu de sortie), à gauche des choix.
fn curve_icon(ui: &mut egui::Ui, curve: Curve, selected: bool, falling: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(26.0, 16.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 2.0, Color32::from_rgb(28, 30, 36));
    let color = if selected { HANDLE } else { Color32::from_rgb(190, 196, 210) };
    let inner = r.shrink(3.0);
    let pts: Vec<Pos2> = (0..=16)
        .map(|k| {
            let u = k as f32 / 16.0;
            let g = if falling { 1.0 - curve.shape_f32(u) } else { curve.shape_f32(u) };
            pos2(inner.left() + u * inner.width(), inner.bottom() - g * inner.height())
        })
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
}

/// Menu du clic droit dans une transition (fondu d'entrée, de sortie ou chevauchement) : sa
/// courbe, et de quoi l'enlever ou revenir au fondu enchaîné. Changer de transition se fait en
/// glissant une autre depuis le panneau « Transitions ».
fn fade_menu(ui: &mut egui::Ui, st: &mut State, spot: FadeSpot) {
    let Some(curve) = spot_curve(&st.doc.project, spot) else { return ui.close() };
    let rate = st.doc.project.settings.frame_rate;
    // 0 : entrée, 1 : sortie, 2 : fondu enchaîné vidéo, 3 : fondu enchaîné audio.
    let (title, length, which) = match spot {
        FadeSpot::Edge { fade_in: true, length, .. } => ("Fondu d'entrée", length, 0),
        FadeSpot::Edge { fade_in: false, length, .. } => ("Fondu de sortie", length, 1),
        FadeSpot::Cross { incoming, length, .. } => {
            let registry = &st.rt.registry;
            let audio = edit::audio_event(&st.doc.project, incoming).is_some();
            let name = edit::video_event(&st.doc.project, incoming).and_then(|e| e.transition.as_ref()).and_then(|t| registry.transition(&t.plugin)).map_or("Fondu enchaîné", |t| t.info().name);
            (name, length, if audio { 3 } else { 2 })
        }
    };
    ui.set_min_width(230.0);
    ui.label(egui::RichText::new(format!("{title} · {}", rate.timecode(length))).strong());
    ui.weak("Courbe");
    for (c, hints) in FADE_CURVES {
        let clicked = ui
            .horizontal(|ui| {
                curve_icon(ui, c, c == curve, which == 1);
                ui.selectable_label(c == curve, c.label())
            })
            .inner
            .on_hover_text(hints[which])
            .clicked();
        if clicked {
            st.doc.edit(if which >= 2 { "Courbe de transition" } else { "Courbe de fondu" }, |p| match spot {
                FadeSpot::Edge { id, fade_in, .. } => {
                    if let Some(f) = fade_mut(p, id, fade_in) {
                        f.curve = c;
                    }
                }
                FadeSpot::Cross { incoming, .. } => {
                    if let Some(e) = edit::video_event_mut(p, incoming) {
                        e.transition_curve = c;
                    } else if let Some(e) = edit::audio_event_mut(p, incoming) {
                        e.transition_curve = c;
                    }
                }
            });
            st.status = format!("{title} : courbe {}", c.label().to_lowercase());
            ui.close();
        }
    }
    match spot {
        FadeSpot::Edge { id, fade_in, .. } => {
            ui.separator();
            if ui.button(if fade_in { "Supprimer le fondu d'entrée" } else { "Supprimer le fondu de sortie" }).clicked() {
                st.doc.edit("Supprimer le fondu", |p| {
                    if let Some(f) = fade_mut(p, id, fade_in) {
                        f.length = Time::ZERO;
                    }
                });
                ui.close();
            }
        }
        FadeSpot::Cross { incoming, kind: Kind::Video, .. } => {
            ui.separator();
            let custom = edit::video_event(&st.doc.project, incoming).is_some_and(|e| e.transition.is_some());
            if custom && ui.button("Revenir au fondu enchaîné").clicked() {
                st.doc.edit("Fondu enchaîné", |p| {
                    if let Some(e) = edit::video_event_mut(p, incoming) {
                        e.transition = None;
                    }
                });
                ui.close();
            }
            ui.weak("Autre transition : glissez-la ici depuis le panneau « Transitions »");
        }
        FadeSpot::Cross { kind: Kind::Audio, .. } => {}
    }
}

/// Nombre d'un pourcentage de vitesse, à la française : « 250 », « 37,5 », « −100 ».
fn velocity_number(v: f64) -> String {
    let p = (v * 1000.0).round() / 10.0;
    let digits = if p.fract() == 0.0 { format!("{:.0}", p.abs()) } else { format!("{:.1}", p.abs()).replace('.', ",") };
    if p < 0.0 { format!("−{digits}") } else { digits }
}

/// Vitesse d'un point de vélocité : « 250 % ».
fn velocity_text(v: f64) -> String {
    format!("{} %", velocity_number(v))
}

/// Pourcentage tapé (« 250 », « 37,5 % », « -100 ») ; `None` si ce n'est pas un nombre.
fn parse_percent(text: &str) -> Option<f64> {
    let t = text.trim().trim_end_matches('%').trim().replace(',', ".").replace('−', "-");
    t.parse::<f64>().ok().filter(|p| p.is_finite())
}

/// Menu d'un point de l'enveloppe de vélocité. En haut, ce qui sert le plus : la vitesse à taper
/// (champ déjà sélectionné : on tape, Entrée), des vitesses toutes faites et la suppression ; en
/// dessous, la courbe vers le point suivant.
fn velocity_key_menu(ui: &mut egui::Ui, st: &mut State, id: Id, index: usize, (text, focused): &mut (String, bool)) {
    let Some(key) = edit::video_event(&st.doc.project, id).and_then(|e| e.velocity.as_ref()).and_then(|env| env.keys().get(index).cloned()) else {
        ui.close();
        return;
    };
    ui.set_min_width(250.0);
    type Change = Box<dyn FnOnce(&mut Envelope<f64>)>;
    let mut change: Option<Change> = None;
    let t = key.time;
    let set = move |v: f64| -> Change {
        Box::new(move |env: &mut Envelope<f64>| {
            env.move_key(index, t, v);
        })
    };
    let typed = parse_percent(text);
    ui.horizontal(|ui| {
        ui.label("Vitesse");
        let mut out = egui::TextEdit::singleline(text).desired_width(70.0).align(Align2::RIGHT_CENTER).show(ui);
        let r = out.response.response.clone();
        if !*focused {
            // Comme Ctrl+G : la valeur est toute sélectionnée, ce qu'on tape la remplace.
            r.request_focus();
            let n = text.chars().count();
            out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
            out.state.store(ui.ctx(), r.id);
            *focused = true;
        }
        ui.label("%");
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (enter || ui.add_enabled(typed.is_some(), egui::Button::new("OK")).clicked())
            && let Some(p) = typed
        {
            change = Some(set((p / 100.0).clamp(MIN_VELOCITY, MAX_VELOCITY)));
        }
    });
    match typed {
        None if !text.trim().is_empty() => {
            ui.colored_label(Color32::from_rgb(255, 140, 120), "Tapez un pourcentage, par exemple 250");
        }
        Some(p) if !(MIN_VELOCITY * 100.0..=MAX_VELOCITY * 100.0).contains(&p) => {
            ui.colored_label(Color32::from_rgb(255, 200, 110), "De −100 % (marche arrière) à 1000 % : ramené à la limite");
        }
        _ => {}
    }
    let current = |v: f64| (key.value - v).abs() < 1e-9;
    ui.horizontal(|ui| {
        for v in [0.25, 0.5, 1.0, 2.0, 4.0] {
            if ui.selectable_label(current(v), velocity_text(v)).clicked() {
                change = Some(set(v));
            }
        }
    });
    ui.horizontal(|ui| {
        if ui.selectable_label(current(0.0), "Arrêt sur image (0 %)").clicked() {
            change = Some(set(0.0));
        }
        if ui.selectable_label(current(-1.0), "Arrière (−100 %)").clicked() {
            change = Some(set(-1.0));
        }
    });
    if ui.button("Supprimer le point").clicked() {
        change = Some(Box::new(move |env| {
            env.remove(index);
        }));
    }
    ui.separator();
    ui.weak("Courbe jusqu'au point suivant");
    for c in Curve::ALL {
        if ui.selectable_label(key.curve == c, c.label()).clicked() {
            change = Some(Box::new(move |env| env.set_curve(index, c)));
        }
    }
    if let Some(f) = change {
        st.doc.edit("Vélocité", |p| {
            if let Some(env) = edit::video_event_mut(p, id).and_then(|e| e.velocity.as_mut()) {
                f(env);
            }
        });
        ui.close();
    }
}

/// Menu contextuel d'un événement.
fn event_menu(ui: &mut egui::Ui, st: &mut State, id: Id) {
    if ui.button("Fractionner au curseur\tS").clicked() {
        st.split_selection();
        ui.close();
    }
    if ui.button("Supprimer\tSuppr").clicked() {
        st.delete_selection();
        ui.close();
    }
    ui.separator();
    if let Some(e) = edit::video_event(&st.doc.project, id).cloned() {
        if (e.playback_rate - 1.0).abs() > 1e-9 && ui.button("Rétablir le débit normal (×1)").clicked() {
            st.doc.edit("Débit normal", |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.length = Time::from_seconds(e.length.seconds() * e.playback_rate);
                    e.playback_rate = 1.0;
                }
            });
            ui.close();
        }
        if e.velocity.is_none() {
            if ui.button("Insérer une enveloppe de vélocité").clicked() {
                st.doc.edit("Enveloppe de vélocité", |p| {
                    if let Some(e) = edit::video_event_mut(p, id) {
                        e.velocity = Some(Envelope::constant(1.0));
                    }
                });
                st.selection = vec![id];
                ui.close();
            }
        } else if ui.button("Retirer l'enveloppe de vélocité").clicked() {
            st.doc.edit("Retirer la vélocité", |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.velocity = None;
                }
            });
            ui.close();
        }
        if e.transition.is_some() && ui.button("Transition : revenir au fondu enchaîné").clicked() {
            st.doc.edit("Fondu enchaîné", |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.transition = None;
                }
            });
            ui.close();
        }
        ui.menu_button("Ajouter un effet", |ui| {
            let fx: Vec<_> = st.rt.registry.video_fx.iter().map(|f| f.info()).collect();
            for info in fx {
                if ui.button(info.name).clicked() {
                    st.doc.edit("Ajouter un effet", |p| {
                        if let Some(e) = edit::video_event_mut(p, id) {
                            e.fx.push(PluginRef::with_defaults(info));
                        }
                    });
                    ui.close();
                }
            }
        });
    }
    if edit::span(&st.doc.project, id).is_some_and(|s| s.2.is_some()) && ui.button("Dégrouper\tU").clicked() {
        st.ungroup_selection();
        ui.close();
    }
    if st.selection.len() > 1 && ui.button("Grouper la sélection\tG").clicked() {
        st.group_selection();
        ui.close();
    }
    if ui.button("Région de rendu sur la sélection").clicked() {
        st.region = selection_span(st);
        st.use_region();
        ui.close();
    }
    if let Some(e) = edit::video_event(&st.doc.project, id) {
        let grade = e.grade.clone();
        ui.separator();
        if ui.button("Étalonner…\tAlt+G").clicked() {
            st.selection = vec![id];
            st.color_target = None;
            st.show_tab(Tab::Color);
            ui.close();
        }
        if grade.is_some() && ui.button("Copier l'étalonnage").clicked() {
            st.grade_clipboard = grade.clone();
            st.status = "Étalonnage copié".into();
            ui.close();
        }
        if let Some(clip) = st.grade_clipboard.clone() {
            let targets: Vec<Id> = if st.selection.contains(&id) { st.selection.clone() } else { vec![id] };
            let label = if targets.len() > 1 { format!("Coller l'étalonnage sur les {} clips", targets.len()) } else { "Coller l'étalonnage".to_owned() };
            if ui.button(label).clicked() {
                st.doc.edit("Coller l'étalonnage", |p| {
                    for t in &targets {
                        if let Some(e) = edit::video_event_mut(p, *t) {
                            e.grade = Some(clip.clone());
                        }
                    }
                });
                ui.close();
            }
        }
        // Les autres clips sélectionnés prennent les couleurs de celui-ci.
        let others: Vec<Id> = st.selection.iter().copied().filter(|s| *s != id && edit::video_event(&st.doc.project, *s).is_some()).collect();
        let what = match others.len() {
            0 | 1 => "Égaliser la sélection sur ce plan".to_owned(),
            n => format!("Égaliser les {n} autres clips sur ce plan"),
        };
        if ui
            .add_enabled(!others.is_empty(), egui::Button::new(what))
            .on_hover_text("Rapproche les couleurs des autres clips sélectionnés de celles de ce plan (roues et saturation du panneau Couleur)")
            .on_disabled_hover_text("Sélectionnez aussi les clips à égaliser (Ctrl+clic), puis faites un clic droit sur ce plan")
            .clicked()
        {
            st.gallery_requests.push(crate::gallery::GalleryRequest::MatchToEvent { reference: id, targets: others });
            ui.close();
        }
        if grade.is_some() && ui.button("Retirer l'étalonnage").clicked() {
            st.doc.edit("Retirer l'étalonnage", |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.grade = None;
                }
            });
            ui.close();
        }
    }
}

/// Ombre au-dessus d'une courbe de gain `g(u)` (u ∈ [0, 1]) et tracé de la courbe.
#[allow(clippy::too_many_arguments)]
fn curve_shade(painter: &egui::Painter, x0: f32, x1: f32, top: f32, bottom: f32, g: impl Fn(f32) -> f32, shade: Color32, line: Color32) {
    if x1 - x0 < 1.0 {
        return;
    }
    let n = ((x1 - x0) / 3.0).clamp(4.0, 64.0) as usize;
    let mut mesh = egui::Mesh::default();
    let mut pts = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let u = k as f32 / n as f32;
        let x = x0 + (x1 - x0) * u;
        let y = bottom - g(u).clamp(0.0, 1.0) * (bottom - top);
        pts.push(pos2(x, y));
        if shade != Color32::TRANSPARENT {
            mesh.colored_vertex(pos2(x, top), shade);
            mesh.colored_vertex(pos2(x, y), shade);
            if k > 0 {
                let i = (2 * k) as u32;
                mesh.add_triangle(i - 2, i - 1, i);
                mesh.add_triangle(i - 1, i, i + 1);
            }
        }
    }
    if shade != Color32::TRANSPARENT {
        painter.add(egui::Shape::mesh(mesh));
    }
    painter.add(egui::Shape::line(pts, Stroke::new(1.5, line)));
}

/// Image source montrée par un événement vidéo à l'instant local `local` (pour les vignettes).
fn source_frame(e: &VideoEvent, src: &dyn VideoSource, local: Time) -> i64 {
    let fps = src.frame_rate().fps();
    let mut s = e.source_seconds(local);
    if let Some(d) = src.duration() {
        let d = d.seconds();
        s = if e.loop_media { s.rem_euclid(d) } else { s.clamp(0.0, d) };
    }
    // Vignettes quantifiées au dixième de seconde : le cache reste petit.
    ((s * 10.0).floor() / 10.0 * fps).floor() as i64
}

/// Petite étiquette près de la souris pendant un glisser (durée du fondu, valeur de vélocité) ou
/// au survol d'un point de vélocité, sur fond sombre pour rester lisible au-dessus de la règle et
/// des vignettes. Dessinée à l'image près, sans délai d'infobulle.
fn drag_tip(ui: &egui::Ui, p: Pos2, text: String, color: Color32) {
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("rveg_drag_tip")));
    let galley = painter.layout_no_wrap(text, FontId::proportional(12.5), color);
    let pos = p + vec2(14.0, -14.0 - galley.size().y);
    painter.rect_filled(Rect::from_min_size(pos - vec2(5.0, 3.0), galley.size() + vec2(10.0, 6.0)), 4.0, Color32::from_black_alpha(210));
    painter.galley(pos, galley, color);
}

/// Fond d'une icône d'événement : sombre au repos, clair quand l'élément est actif ou survolé.
fn icon_back(painter: &egui::Painter, r: Rect, active: Color32, on: bool, hot: bool) -> Color32 {
    let bg = if hot { Color32::from_rgb(250, 250, 255) } else if on { active } else { Color32::from_black_alpha(110) };
    painter.rect_filled(r, 3.0, bg);
    painter.rect_stroke(r, 3.0, Stroke::new(1.0, Color32::from_black_alpha(140)), StrokeKind::Inside);
    if hot || on { Color32::from_rgb(20, 26, 44) } else { Color32::from_rgb(225, 230, 245) }
}

/// Icône Pan/Crop : un cadre et son centre (allumée quand l'événement a un Pan/Crop réglé).
fn icon_pan_crop(painter: &egui::Painter, r: Rect, on: bool, hot: bool) {
    let fg = icon_back(painter, r, Color32::from_rgb(170, 200, 255), on, hot);
    let f = r.shrink2(vec2(4.5, 3.0));
    let s = Stroke::new(1.2, fg);
    for (a, b, c) in [(f.left_top(), vec2(3.0, 0.0), vec2(0.0, 3.0)), (f.right_top(), vec2(-3.0, 0.0), vec2(0.0, 3.0)), (f.left_bottom(), vec2(3.0, 0.0), vec2(0.0, -3.0)), (f.right_bottom(), vec2(-3.0, 0.0), vec2(0.0, -3.0))] {
        painter.line_segment([a, a + b], s);
        painter.line_segment([a, a + c], s);
    }
    painter.circle_filled(f.center(), 1.3, fg);
}

/// Icône d'étalonnage : trois disques rouge, vert, bleu (allumée quand le clip est étalonné).
fn icon_color(painter: &egui::Painter, r: Rect, on: bool, hot: bool) {
    icon_back(painter, r, Color32::from_rgb(255, 196, 120), on, hot);
    let c = r.center();
    let alpha = if on || hot { 255 } else { 210 };
    for (k, rgb) in [(0.0f32, (235, 70, 70)), (1.0, (70, 200, 90)), (2.0, (80, 120, 240))] {
        let a = (k * 120.0 - 90.0).to_radians();
        let p = c + vec2(a.cos(), a.sin()) * 2.6;
        painter.circle_filled(p, 2.9, Color32::from_rgba_unmultiplied(rgb.0, rgb.1, rgb.2, alpha));
    }
}

/// Icône des effets : « fx » (allumée quand l'événement a des effets).
fn icon_fx(painter: &egui::Painter, r: Rect, on: bool, hot: bool) {
    let fg = icon_back(painter, r, Color32::from_rgb(120, 220, 140), on, hot);
    painter.text(r.center() - vec2(0.0, 0.5), Align2::CENTER_CENTER, "fx", FontId::proportional(10.5), fg);
}

// ---- Enveloppes de piste ---------------------------------------------------------------------

/// Enveloppe de piste dessinée sur la timeline : volume et balance (audio), opacité (vidéo).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TrackEnv {
    Volume,
    Pan,
    Opacity,
}

/// Silence au bas de l'enveloppe de volume (−96 dB : gain nul pour le moteur).
const SILENCE_DB: f32 = -96.0;

impl TrackEnv {
    fn of(kind: Kind) -> &'static [TrackEnv] {
        match kind {
            Kind::Video => &[TrackEnv::Opacity],
            Kind::Audio => &[TrackEnv::Volume, TrackEnv::Pan],
        }
    }

    fn name(self) -> &'static str {
        match self {
            TrackEnv::Volume => "Volume",
            TrackEnv::Pan => "Balance",
            TrackEnv::Opacity => "Opacité",
        }
    }

    fn undo_label(self) -> &'static str {
        match self {
            TrackEnv::Volume => "Enveloppe de volume",
            TrackEnv::Pan => "Enveloppe de balance",
            TrackEnv::Opacity => "Enveloppe d'opacité",
        }
    }

    fn menu_label(self) -> &'static str {
        match self {
            TrackEnv::Volume => "Enveloppe de volume\tV",
            TrackEnv::Pan => "Enveloppe de balance\tP",
            TrackEnv::Opacity => "Enveloppe d'opacité\tV",
        }
    }

    fn color(self) -> Color32 {
        match self {
            TrackEnv::Volume | TrackEnv::Opacity => Color32::from_rgb(90, 170, 255),
            TrackEnv::Pan => Color32::from_rgb(255, 130, 90),
        }
    }

    fn default_value(self) -> f32 {
        match self {
            TrackEnv::Volume | TrackEnv::Pan => 0.0,
            TrackEnv::Opacity => 1.0,
        }
    }

    /// Hauteur relative d'une valeur (0 en bas, 1 en haut). Volume : même graduation que les
    /// faders du mixeur ; balance : gauche en haut, comme Vegas.
    fn frac(self, v: f32) -> f32 {
        match self {
            TrackEnv::Volume => crate::mixer::pos_of(v),
            TrackEnv::Pan => 1.0 - (v.clamp(-1.0, 1.0) + 1.0) / 2.0,
            TrackEnv::Opacity => v.clamp(0.0, 1.0),
        }
    }

    /// Valeur d'une hauteur relative, accrochée aux valeurs rondes (0 dB, centre, 0 et 100 %).
    fn value_of_frac(self, f: f32) -> f32 {
        let f = f.clamp(0.0, 1.0);
        match self {
            TrackEnv::Volume => {
                if f <= 0.005 {
                    return SILENCE_DB;
                }
                let db = crate::mixer::db_of(f);
                if db.abs() < 0.5 { 0.0 } else { (db * 10.0).round() / 10.0 }
            }
            TrackEnv::Pan => {
                let v = (1.0 - f) * 2.0 - 1.0;
                if v.abs() < 0.04 { 0.0 } else { (v * 100.0).round() / 100.0 }
            }
            TrackEnv::Opacity => {
                if f > 0.985 {
                    1.0
                } else if f < 0.015 {
                    0.0
                } else {
                    (f * 100.0).round() / 100.0
                }
            }
        }
    }

    fn text(self, v: f32) -> String {
        match self {
            TrackEnv::Volume if v <= -60.0 => "−∞ dB".to_owned(),
            TrackEnv::Volume => format!("{v:+.1} dB").replace('-', "−"),
            TrackEnv::Pan if v.abs() < 0.005 => "centre".to_owned(),
            TrackEnv::Pan if v < 0.0 => format!("{:.0} % gauche", -v * 100.0),
            TrackEnv::Pan => format!("{:.0} % droite", v * 100.0),
            TrackEnv::Opacity => format!("{:.0} %", v * 100.0),
        }
    }
}

/// Clic droit sur une enveloppe de piste : son point (`key`) ou sa ligne, à l'instant `t`.
#[derive(Clone, Copy, Debug)]
struct EnvContext {
    kind: Kind,
    track: Id,
    env: TrackEnv,
    key: Option<usize>,
    t: Time,
}

/// Bande verticale des enveloppes de piste : sous la barre de titre des événements (qui reste
/// libre pour les déplacer et pour leurs icônes) jusqu'au bas de la piste.
fn env_band(row: &Row) -> (f32, f32) {
    (row.top + STRIP_H + 4.0, row.top + row.height - 6.0)
}

fn env_y(env: TrackEnv, v: f32, top: f32, bottom: f32) -> f32 {
    bottom - env.frac(v) * (bottom - top)
}

fn track_env(p: &Project, kind: Kind, track: Id, env: TrackEnv) -> Option<&Envelope<f32>> {
    match (kind, env) {
        (Kind::Video, TrackEnv::Opacity) => p.video_tracks.iter().find(|t| t.id == track).map(|t| &t.opacity),
        (Kind::Audio, TrackEnv::Volume) => p.audio_tracks.iter().find(|t| t.id == track).map(|t| &t.volume_db),
        (Kind::Audio, TrackEnv::Pan) => p.audio_tracks.iter().find(|t| t.id == track).map(|t| &t.pan),
        _ => None,
    }
}

fn track_env_mut(p: &mut Project, kind: Kind, track: Id, env: TrackEnv) -> Option<&mut Envelope<f32>> {
    match (kind, env) {
        (Kind::Video, TrackEnv::Opacity) => p.video_tracks.iter_mut().find(|t| t.id == track).map(|t| &mut t.opacity),
        (Kind::Audio, TrackEnv::Volume) => p.audio_tracks.iter_mut().find(|t| t.id == track).map(|t| &mut t.volume_db),
        (Kind::Audio, TrackEnv::Pan) => p.audio_tracks.iter_mut().find(|t| t.id == track).map(|t| &mut t.pan),
        _ => None,
    }
}

/// Enveloppes affichées sur une piste.
fn env_shown(p: &Project, kind: Kind, track: Id) -> Vec<TrackEnv> {
    match kind {
        Kind::Video => p.video_tracks.iter().find(|t| t.id == track).filter(|t| t.show_opacity).map(|_| vec![TrackEnv::Opacity]).unwrap_or_default(),
        Kind::Audio => p.audio_tracks.iter().find(|t| t.id == track).map_or(Vec::new(), |t| {
            let mut v = Vec::new();
            if t.show_volume {
                v.push(TrackEnv::Volume);
            }
            if t.show_pan {
                v.push(TrackEnv::Pan);
            }
            v
        }),
    }
}

/// Affiche ou masque une enveloppe (étape d'historique, comme dans Vegas).
fn set_env_shown(st: &mut State, kind: Kind, track: Id, env: TrackEnv, on: bool) {
    set_envs_shown(st, kind, &[track], env, on);
}

/// Idem pour plusieurs pistes d'un même type, en une seule étape d'historique.
fn set_envs_shown(st: &mut State, kind: Kind, tracks: &[Id], env: TrackEnv, on: bool) {
    st.doc.edit(if on { "Afficher l'enveloppe" } else { "Masquer l'enveloppe" }, |p| match kind {
        Kind::Video => {
            for t in p.video_tracks.iter_mut().filter(|t| tracks.contains(&t.id)) {
                t.show_opacity = on;
            }
        }
        Kind::Audio => {
            for t in p.audio_tracks.iter_mut().filter(|t| tracks.contains(&t.id)) {
                match env {
                    TrackEnv::Pan => t.show_pan = on,
                    _ => t.show_volume = on,
                }
            }
        }
    });
}

/// Pistes audio qui portent le son d'événements vidéo : ceux de `groups` (une vidéo importée avec
/// son est groupée avec son événement audio).
fn linked_audio_tracks(p: &Project, groups: &[Id]) -> Vec<Id> {
    p.audio_tracks.iter().filter(|t| t.events.iter().any(|e| e.group.is_some_and(|g| groups.contains(&g)))).map(|t| t.id).collect()
}

/// Groupes des événements d'une piste vidéo.
fn video_track_groups(p: &Project, track: usize) -> Vec<Id> {
    p.video_tracks.get(track).map_or(Vec::new(), |t| t.events.iter().filter_map(|e| e.group).collect())
}

/// P sur une piste vidéo : la balance du son qui l'accompagne (pistes audio liées).
fn toggle_linked_balance(st: &mut State, tracks: &[Id]) {
    let p = &st.doc.project;
    if tracks.is_empty() {
        st.status = "Cette vidéo n'a pas de son lié : la balance se règle sur une piste audio (sélectionnez-la, puis P)".into();
        return;
    }
    let on = !tracks.iter().all(|t| env_shown(p, Kind::Audio, *t).contains(&TrackEnv::Pan));
    let names: Vec<String> = p.audio_tracks.iter().filter(|t| tracks.contains(&t.id)).map(|t| format!("« {} »", t.name)).collect();
    set_envs_shown(st, Kind::Audio, tracks, TrackEnv::Pan, on);
    st.status = format!("Balance du son de la vidéo {} (piste {})  ·  glisser la ligne orange : gauche en haut, droite en bas", if on { "affichée" } else { "masquée" }, names.join(", "));
}

/// V / P : affiche ou masque l'enveloppe de volume (d'opacité sur une piste vidéo) ou de
/// balance de la piste sélectionnée, ou de celle du premier événement sélectionné. Sur une piste
/// vidéo, P agit sur la balance de son son (pistes audio liées).
pub fn toggle_envelope(st: &mut State, pan: bool) {
    let p = &st.doc.project;
    let target = st.selected_track.or_else(|| st.selection.first().and_then(|id| edit::locate(p, *id)).map(|l| (l.kind, l.track)));
    let Some((kind, index)) = target else {
        st.status = "Sélectionnez une piste (ou un de ses événements) pour afficher son enveloppe".into();
        return;
    };
    let env = match (kind, pan) {
        (Kind::Audio, false) => TrackEnv::Volume,
        (Kind::Audio, true) => TrackEnv::Pan,
        (Kind::Video, false) => TrackEnv::Opacity,
        (Kind::Video, true) => {
            // Événements vidéo sélectionnés : leur son ; sinon, celui de toute la piste.
            let groups = if st.selected_track.is_some() {
                video_track_groups(p, index)
            } else {
                st.selection.iter().filter_map(|id| edit::video_event(p, *id)).filter_map(|e| e.group).collect()
            };
            let tracks = linked_audio_tracks(p, &groups);
            toggle_linked_balance(st, &tracks);
            return;
        }
    };
    let track = match kind {
        Kind::Video => p.video_tracks.get(index).map(|t| t.id),
        Kind::Audio => p.audio_tracks.get(index).map(|t| t.id),
    };
    let Some(track) = track else { return };
    let on = !env_shown(p, kind, track).contains(&env);
    set_env_shown(st, kind, track, env, on);
    st.status = format!("{} {}  ·  glisser la ligne : monter / descendre · double-clic : point · clic droit : options", env.undo_label(), if on { "affichée" } else { "masquée" });
}

/// Pistes visées par un raccourci de piste : la piste choisie, sinon celles des événements
/// sélectionnés. Volume (`pan` = faux) : opacité sur une piste vidéo. Balance : sur une piste
/// vidéo, celle des pistes audio qui portent son son.
fn env_targets(st: &State, pan: bool) -> Vec<(Kind, Id, TrackEnv)> {
    let p = &st.doc.project;
    let mut tracks: Vec<(Kind, usize)> = match st.selected_track {
        Some(t) => vec![t],
        None => st.selection.iter().filter_map(|id| edit::locate(p, *id)).map(|l| (l.kind, l.track)).collect(),
    };
    tracks.sort_by_key(|(k, t)| (*k == Kind::Audio, *t));
    tracks.dedup();
    let mut out: Vec<(Kind, Id, TrackEnv)> = Vec::new();
    for (kind, index) in tracks {
        match (kind, pan) {
            (Kind::Video, false) => out.extend(p.video_tracks.get(index).map(|t| (Kind::Video, t.id, TrackEnv::Opacity))),
            (Kind::Audio, false) => out.extend(p.audio_tracks.get(index).map(|t| (Kind::Audio, t.id, TrackEnv::Volume))),
            (Kind::Audio, true) => out.extend(p.audio_tracks.get(index).map(|t| (Kind::Audio, t.id, TrackEnv::Pan))),
            (Kind::Video, true) => {
                let groups = if st.selected_track.is_some() {
                    video_track_groups(p, index)
                } else {
                    st.selection.iter().filter_map(|id| edit::video_event(p, *id)).filter(|e| p.video_tracks.get(index).is_some_and(|t| t.events.iter().any(|x| x.id == e.id))).filter_map(|e| e.group).collect()
                };
                out.extend(linked_audio_tracks(p, &groups).into_iter().map(|t| (Kind::Audio, t, TrackEnv::Pan)));
            }
        }
    }
    out.dedup();
    out
}

fn track_name(p: &Project, kind: Kind, track: Id) -> String {
    match kind {
        Kind::Video => p.video_tracks.iter().find(|t| t.id == track).map(|t| t.name.clone()),
        Kind::Audio => p.audio_tracks.iter().find(|t| t.id == track).map(|t| t.name.clone()),
    }
    .unwrap_or_default()
}

/// Maj+V / Maj+P : retire l'enveloppe de volume (d'opacité en vidéo) ou de balance : ses points
/// disparaissent (la valeur normale revient) et elle est masquée. Une valeur fixe (réglée au
/// mixeur) est gardée : c'est le fader de la piste.
pub fn remove_envelope(st: &mut State, pan: bool) {
    let targets = env_targets(st, pan);
    if targets.is_empty() {
        st.status = if pan { "Sélectionnez une piste audio, ou une vidéo qui a du son, pour retirer sa balance".into() } else { "Sélectionnez une piste (ou un de ses événements) pour retirer son enveloppe".into() };
        return;
    }
    let env = targets[0].2;
    st.doc.edit(if pan { "Retirer l'enveloppe de balance" } else { "Retirer l'enveloppe" }, |p| {
        for &(kind, track, env) in &targets {
            if let Some(e) = track_env_mut(p, kind, track, env) {
                if !e.is_constant() {
                    *e = Envelope::constant(env.default_value());
                }
            }
            match (kind, env) {
                (Kind::Video, _) => p.video_tracks.iter_mut().filter(|t| t.id == track).for_each(|t| t.show_opacity = false),
                (Kind::Audio, TrackEnv::Pan) => p.audio_tracks.iter_mut().filter(|t| t.id == track).for_each(|t| t.show_pan = false),
                (Kind::Audio, _) => p.audio_tracks.iter_mut().filter(|t| t.id == track).for_each(|t| t.show_volume = false),
            }
        }
    });
    st.status = format!("{} retirée", env.undo_label());
}

/// Ctrl+← / → (volume, ou niveau d'une piste vidéo) et Ctrl+Maj+← / → (balance) sur la piste
/// choisie : un cran de plus ou de moins à l'instant du curseur, comme son fader.
pub fn nudge_track(st: &mut State, pan: bool, dir: f32) {
    let targets = env_targets(st, pan);
    if targets.is_empty() {
        st.status = "Cette vidéo n'a pas de son lié : la balance se règle sur une piste audio".into();
        return;
    }
    let (t, rate) = (st.cursor, st.doc.project.settings.frame_rate);
    let mut shown = Vec::new();
    st.doc.edit(if pan { "Balance" } else { "Niveau de la piste" }, |p| {
        for &(kind, track, env) in &targets {
            let Some(e) = track_env_mut(p, kind, track, env) else { continue };
            let v = e.value_at(t);
            let v = match env {
                TrackEnv::Volume => (if v <= crate::mixer::FLOOR_DB && dir > 0.0 { crate::mixer::FLOOR_DB } else { v } + dir).clamp(SILENCE_DB, crate::mixer::TOP_DB),
                TrackEnv::Opacity => (v + 0.05 * dir).clamp(0.0, 1.0),
                TrackEnv::Pan => (v + 0.05 * dir).clamp(-1.0, 1.0),
            };
            // Arrondi au cran : 1 dB, 5 %.
            let v = match env {
                TrackEnv::Volume if v > crate::mixer::FLOOR_DB => v.round(),
                TrackEnv::Volume => SILENCE_DB,
                _ => (v * 20.0).round() / 20.0,
            };
            crate::inspector::set_at(e, t, crate::inspector::half_frame(rate), v);
            shown.push(format!("« {} » {}", track_name(p, kind, track), env.text(v)));
        }
    });
    st.status = format!("{} : {}", if pan { "Balance" } else { targets[0].2.name() }, shown.join(", "));
}

/// Menu d'une enveloppe de piste : courbe, valeurs rondes, suppression d'un point ; ou, sur la
/// ligne, ajout d'un point, remise à zéro, masquage.
fn env_menu(ui: &mut egui::Ui, st: &mut State, c: EnvContext) {
    let Some(e) = track_env(&st.doc.project, c.kind, c.track, c.env).cloned() else {
        ui.close();
        return;
    };
    let rate = st.doc.project.settings.frame_rate;
    type Change = Box<dyn FnOnce(&mut Envelope<f32>)>;
    let mut change: Option<Change> = None;
    let mut hide = false;
    match c.key.and_then(|i| e.keys().get(i).cloned().map(|k| (i, k))) {
        Some((i, key)) => {
            ui.label(egui::RichText::new(format!("Point · {} {} · {}", c.env.name(), c.env.text(key.value), rate.timecode(key.time))).strong());
            ui.separator();
            ui.label(egui::RichText::new("Courbe jusqu'au point suivant").weak());
            for cv in Curve::ALL {
                if ui.selectable_label(key.curve == cv, cv.label()).clicked() {
                    change = Some(Box::new(move |env| env.set_curve(i, cv)));
                }
            }
            ui.separator();
            let presets: &[(&str, f32)] = match c.env {
                TrackEnv::Volume => &[("0 dB", 0.0), ("−6 dB", -6.0), ("−12 dB", -12.0), ("Silence (−∞)", SILENCE_DB)],
                TrackEnv::Pan => &[("Centre", 0.0), ("Gauche", -1.0), ("Droite", 1.0)],
                TrackEnv::Opacity => &[("100 %", 1.0), ("50 %", 0.5), ("0 % (invisible)", 0.0)],
            };
            for &(label, v) in presets {
                if ui.button(label).clicked() {
                    let t = key.time;
                    change = Some(Box::new(move |env| {
                        env.move_key(i, t, v);
                    }));
                }
            }
            ui.separator();
            if ui.add_enabled(e.keys().len() > 1, egui::Button::new("Supprimer le point")).clicked() {
                change = Some(Box::new(move |env| {
                    env.remove(i);
                }));
            }
        }
        None => {
            ui.label(egui::RichText::new(format!("{} {}", c.env.name(), c.env.text(e.value_at(c.t)))).strong());
            ui.separator();
            let t = snap_to_frame(c.t, rate);
            if ui.button("Ajouter un point ici\tdouble-clic").clicked() {
                change = Some(Box::new(move |env| edit::add_key_keeping_value(env, t)));
            }
            let default = c.env.default_value();
            if ui.add_enabled(!e.is_constant() || e.keys()[0].value != default, egui::Button::new("Réinitialiser (aucun point)")).clicked() {
                change = Some(Box::new(move |env| *env = Envelope::constant(default)));
            }
            ui.separator();
            if ui.button("Masquer l'enveloppe").on_hover_text("Elle continue d'agir ; V ou P (ou le menu de l'en-tête) la réaffiche").clicked() {
                hide = true;
            }
        }
    }
    if let Some(f) = change {
        st.doc.edit(c.env.undo_label(), |p| {
            if let Some(env) = track_env_mut(p, c.kind, c.track, c.env) {
                f(env);
            }
        });
        ui.close();
    }
    if hide {
        set_env_shown(st, c.kind, c.track, c.env, false);
        ui.close();
    }
}

impl Timeline {
    /// Point ou ligne d'une enveloppe de piste affichée sous `p` (le point le plus proche
    /// d'abord).
    fn env_zone(&self, project: &Project, row: &Row, lane_left: f32, p: Pos2) -> Option<Zone> {
        let shown = env_shown(project, row.kind, row.id);
        if shown.is_empty() || p.x < lane_left || !self.show_envs {
            return None;
        }
        let (top, bottom) = env_band(row);
        let mut best: Option<(f32, Zone)> = None;
        for &env in &shown {
            let Some(e) = track_env(project, row.kind, row.id, env) else { continue };
            for (i, k) in e.keys().iter().enumerate() {
                let d = pos2(self.x_of(lane_left, secs(k.time)), env_y(env, k.value, top, bottom)).distance(p);
                if d <= 6.0 && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, Zone::EnvKey(env, i)));
                }
            }
        }
        if best.is_none() {
            let t = Time::from_seconds(self.t_of(lane_left, p.x).max(0.0));
            for &env in &shown {
                let Some(e) = track_env(project, row.kind, row.id, env) else { continue };
                let d = (env_y(env, e.value_at(t), top, bottom) - p.y).abs();
                if d <= 4.0 && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, Zone::EnvLine(env)));
                }
            }
        }
        best.map(|(_, z)| z)
    }

    /// Enveloppes affichées d'une piste, par-dessus ses événements : ligne, points, et la valeur
    /// au bord gauche.
    fn paint_track_envs(&self, painter: &egui::Painter, project: &Project, row: &Row, lane_left: f32, hover: Option<Hit>) {
        let shown = env_shown(project, row.kind, row.id);
        if shown.is_empty() || !self.show_envs {
            return;
        }
        let clip = painter.clip_rect();
        let (a, b) = (lane_left.max(clip.left()), clip.right());
        if b <= a {
            return;
        }
        let (top, bottom) = env_band(row);
        let hover_zone = hover.filter(|h| h.id == row.id).map(|h| h.zone);
        let dragged = match self.drag {
            Drag::EnvKey { track, env, index, .. } if track == row.id => Some((env, index)),
            _ => None,
        };
        let mut label_x = a + 6.0;
        for env in shown {
            let Some(e) = track_env(project, row.kind, row.id, env) else { continue };
            let color = env.color();
            let mut pts = Vec::new();
            let mut x = a;
            loop {
                let t = Time::from_seconds(self.t_of(lane_left, x).max(0.0));
                pts.push(pos2(x, env_y(env, e.value_at(t), top, bottom)));
                if x >= b {
                    break;
                }
                x = (x + 2.0).min(b);
            }
            let hot_line = hover_zone == Some(Zone::EnvLine(env)) || matches!(self.drag, Drag::EnvLine { track, env: de, .. } if track == row.id && de == env);
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(4.0, Color32::from_black_alpha(90))));
            painter.add(egui::Shape::line(pts, Stroke::new(if hot_line { 2.5 } else { 1.5 }, color)));
            for (i, k) in e.keys().iter().enumerate() {
                let kx = self.x_of(lane_left, secs(k.time));
                if kx < a - 6.0 || kx > b + 6.0 {
                    continue;
                }
                let hot = hover_zone == Some(Zone::EnvKey(env, i)) || dragged == Some((env, i));
                let r = Rect::from_center_size(pos2(kx, env_y(env, k.value, top, bottom)), vec2(if hot { 9.0 } else { 7.0 }, if hot { 9.0 } else { 7.0 }));
                painter.rect_filled(r, 1.0, if hot { Color32::WHITE } else { color });
                painter.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
            }
            // Valeur au bord gauche, sur la ligne (au-dessus, ou en dessous près du haut).
            let v = e.value_at(Time::from_seconds(self.t_of(lane_left, a).max(0.0)));
            let y = env_y(env, v, top, bottom);
            let text = format!("{} {}", env.name(), env.text(v));
            let galley = painter.layout_no_wrap(text, FontId::proportional(10.0), color);
            let above = y - galley.size().y - 3.0;
            let pos = pos2(label_x, if above > top - 2.0 { above } else { y + 4.0 });
            label_x += galley.size().x + 14.0;
            painter.rect_filled(Rect::from_min_size(pos - vec2(3.0, 1.0), galley.size() + vec2(6.0, 2.0)), 3.0, Color32::from_black_alpha(150));
            painter.galley(pos, galley, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_envelope_heights_round_trip_and_snap() {
        for (env, values) in [
            (TrackEnv::Volume, &[-40.0, -12.0, -6.0, -3.5, 0.0, 4.0, 12.0][..]),
            (TrackEnv::Pan, &[-1.0, -0.5, 0.0, 0.25, 1.0][..]),
            (TrackEnv::Opacity, &[0.0, 0.3, 0.64, 1.0][..]),
        ] {
            for &v in values {
                let back = env.value_of_frac(env.frac(v));
                assert!((back - v).abs() < 0.11, "{env:?} {v} → {back}");
            }
            // Plus haut = plus fort / plus opaque ; la balance monte vers la gauche.
            let (lo, hi) = (env.frac(values[0]), env.frac(values[values.len() - 1]));
            assert!(if env == TrackEnv::Pan { lo > hi } else { lo < hi });
        }
        // Le bas de l'enveloppe de volume est le silence ; 0 dB, le centre, 100 % accrochent.
        assert_eq!(TrackEnv::Volume.value_of_frac(0.0), SILENCE_DB);
        assert_eq!(TrackEnv::Volume.value_of_frac(crate::mixer::pos_of(0.3)), 0.0);
        assert_eq!(TrackEnv::Pan.value_of_frac(0.51), 0.0);
        assert_eq!(TrackEnv::Opacity.value_of_frac(0.99), 1.0);
        assert_eq!(TrackEnv::Volume.text(SILENCE_DB), "−∞ dB");
        assert_eq!(TrackEnv::Pan.text(-0.74), "74 % gauche");
    }

    /// Vitesse d'un point de vélocité : affichée au survol, tapée dans son menu.
    #[test]
    fn velocity_percent_text_and_typing() {
        assert_eq!(velocity_text(2.5), "250 %");
        assert_eq!(velocity_text(0.375), "37,5 %");
        assert_eq!(velocity_text(-1.0), "−100 %");
        assert_eq!(velocity_text(0.0), "0 %");
        for (typed, percent) in [("250", 250.0), (" 37,5 % ", 37.5), ("-100", -100.0), ("−50%", -50.0), ("12.5", 12.5)] {
            assert_eq!(parse_percent(typed), Some(percent), "« {typed} »");
        }
        assert_eq!(parse_percent("vite"), None);
        assert_eq!(parse_percent(""), None);
        // Ce qui s'affiche se relit tel quel.
        for v in [0.2, 2.5, -1.0, 0.375, 10.0] {
            assert_eq!(parse_percent(&velocity_number(v)).map(|p| p / 100.0), Some(v));
        }
    }
}
