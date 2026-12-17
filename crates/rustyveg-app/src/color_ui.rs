//! Panneau « Couleur » (Alt+G) : l'étalonnage d'un clip, d'une piste ou de la sortie.
//!
//! Roues lift / gamma / gain / offset et roues log (ombres, tons moyens, hautes lumières),
//! réglages animables à l'instant du curseur, pipette de balance des blancs, courbes (RVB,
//! teinte et saturation) dont les points se posent aussi d'un clic dans l'aperçu, LUT `.cube`,
//! comparaison avant / après ; couches de correction (secondaires, fenêtres : `layers_ui`).
//! Le calcul lui-même est dans `rveg_video::color`.

use std::ops::RangeInclusive;
use std::path::PathBuf;

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, pos2, vec2};
use rveg_core::{Envelope, FrameRate, Lerp, Time};
use rveg_engine::edit::{self, Kind};
use rveg_engine::{MediaSource, Project};
use rveg_video::color::{self, ColorSpace, CurveKind, Grade, LutRef, LutStage, Rendering, Wheel};

use crate::app::{FxTarget, State};
use crate::inspector::{half_frame, set_at};
use crate::layers_ui;

/// Ce que le prochain clic dans l'aperçu doit mesurer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Un gris ou un blanc : la balance des blancs le rend neutre.
    WhiteBalance,
    /// Une couleur : un point est posé sur la courbe, à sa teinte (ou luminance, saturation).
    Curve(CurveKind),
    /// La couleur à isoler par le qualificateur de la couche (`extend` : l'ajouter à la
    /// sélection).
    Qualifier { extend: bool },
}

/// Réglages d'affichage du panneau (pas dans le projet).
pub struct ColorPanel {
    pub curve: CurveKind,
    pub log_wheels: bool,
    /// Cible affichée à l'image précédente : en changer revient à la correction primaire.
    last_target: Option<FxTarget>,
    pub looks: crate::looks_ui::LookBrowser,
}

impl ColorPanel {
    pub fn new() -> ColorPanel {
        ColorPanel { curve: CurveKind::Master, log_wheels: false, last_target: None, looks: crate::looks_ui::LookBrowser::new() }
    }
}

/// Cible du panneau : celle choisie (piste, sortie), sinon le clip sélectionné, sinon la piste
/// vidéo sélectionnée, sinon le clip vu à l'image sous le curseur (le plus haut, titres sautés).
pub fn color_target(st: &State) -> Option<FxTarget> {
    let p = &st.doc.project;
    let exists = |t: &FxTarget| match *t {
        FxTarget::Event(id) => edit::video_event(p, id).is_some(),
        FxTarget::VideoTrack(id) => p.video_tracks.iter().any(|t| t.id == id),
        FxTarget::VideoOutput => true,
        _ => false,
    };
    if let Some(t) = st.color_target.filter(exists) {
        return Some(t);
    }
    if let [id] = st.selection.as_slice() {
        if edit::video_event(p, *id).is_some() {
            return Some(FxTarget::Event(*id));
        }
    }
    if let (true, Some((Kind::Video, i))) = (st.selection.is_empty(), st.selected_track) {
        if let Some(t) = p.video_tracks.get(i) {
            return Some(FxTarget::VideoTrack(t.id));
        }
    }
    let t = st.cursor;
    let under: Vec<_> = p.video_tracks.iter().filter(|tr| !tr.muted).filter_map(|tr| tr.events.iter().rev().find(|e| e.start <= t && t < e.end())).collect();
    let is_title = |e: &&rveg_engine::VideoEvent| matches!(p.media_item(e.media).map(|m| &m.source), Some(MediaSource::VideoGenerator { generator, .. }) if generator.plugin == "rveg.gen.text");
    under.iter().find(|e| !is_title(e)).or(under.first()).map(|e| FxTarget::Event(e.id))
}

/// Emplacement de l'étalonnage d'une cible.
pub(crate) fn slot(p: &mut Project, target: FxTarget) -> Option<&mut Option<Grade>> {
    match target {
        FxTarget::Event(id) => edit::video_event_mut(p, id).map(|e| &mut e.grade),
        FxTarget::VideoTrack(id) => p.video_tracks.iter_mut().find(|t| t.id == id).map(|t| &mut t.grade),
        FxTarget::VideoOutput => Some(&mut p.video_output_grade),
        _ => None,
    }
}

pub(crate) fn grade_of(p: &Project, target: FxTarget) -> Option<&Grade> {
    match target {
        FxTarget::Event(id) => edit::video_event(p, id).and_then(|e| e.grade.as_ref()),
        FxTarget::VideoTrack(id) => p.video_tracks.iter().find(|t| t.id == id).and_then(|t| t.grade.as_ref()),
        FxTarget::VideoOutput => p.video_output_grade.as_ref(),
        _ => None,
    }
}

/// Instant de l'étalonnage au curseur (local pour un clip).
pub(crate) fn local_time(st: &State, target: FxTarget) -> Time {
    match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).map_or(Time::ZERO, |e| (st.cursor - e.start).max(Time::ZERO).min(e.length)),
        _ => st.cursor,
    }
}

/// Espace de couleur repéré dans le fichier du clip.
fn detected(st: &State, target: FxTarget) -> ColorSpace {
    match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).map_or(ColorSpace::Rec709, |e| st.rt.video(e.media).color_space()),
        _ => ColorSpace::Rec709,
    }
}

fn title(st: &State, target: FxTarget) -> String {
    let p = &st.doc.project;
    match target {
        FxTarget::Event(id) => {
            let name = edit::video_event(p, id).and_then(|e| p.media_item(e.media)).map_or("?".to_owned(), |m| m.name.clone());
            format!("🎞 {name}")
        }
        FxTarget::VideoTrack(id) => p.video_tracks.iter().enumerate().find(|(_, t)| t.id == id).map_or("Piste".into(), |(i, t)| format!("Piste vidéo {} · {}", i + 1, t.name)),
        _ => "Sortie vidéo (toute l'image)".into(),
    }
}

/// Piste vidéo de la cible (celle du clip, ou la piste elle-même).
fn track_of(p: &Project, target: Option<FxTarget>) -> Option<rveg_engine::Id> {
    match target? {
        FxTarget::Event(id) => p.video_tracks.iter().find(|t| t.events.iter().any(|e| e.id == id)).map(|t| t.id),
        FxTarget::VideoTrack(id) => Some(id),
        _ => None,
    }
}

/// Boutons d'image clé d'un réglage : ◇/◆ ajoute une clé au curseur, ✕n retire l'animation.
pub(crate) fn key_buttons<T: Lerp>(ui: &mut egui::Ui, env: &mut Envelope<T>, t: Time, rate: FrameRate) -> bool {
    let tol = half_frame(rate);
    let n = env.keys().len();
    let has_key = env.keys().iter().any(|k| (k.time - t).0.abs() <= tol.0);
    let mut changed = false;
    if ui.small_button(if n > 1 && has_key { "◆" } else { "◇" }).on_hover_text("Image clé au curseur (animer ce réglage)").clicked() {
        edit::add_key_keeping_value(env, t);
        changed = true;
    }
    if n > 1 && ui.small_button(format!("✕{n}")).on_hover_text(format!("{n} images clés — supprimer l'animation (garder la valeur actuelle)")).clicked() {
        *env = Envelope::constant(env.value_at(t));
        changed = true;
    }
    changed
}

/// Réglage : nom, bulle, enveloppe, plage, valeur neutre, décimales.
type Row<'a> = (&'a str, &'a str, &'a mut Envelope<f32>, RangeInclusive<f32>, f32, usize);

/// Curseur affichant `digits` décimales sans arrondir la valeur elle-même (`fixed_decimals`
/// la réécrirait arrondie à chaque affichage : fausse modification, précision perdue).
pub(crate) fn slider(v: &mut f32, range: RangeInclusive<f32>, digits: usize) -> egui::Slider<'_> {
    egui::Slider::new(v, range).custom_formatter(move |x, _| format!("{x:.digits$}"))
}

/// Largeur des noms devant les curseurs.
pub(crate) const LABEL_W: f32 = 82.0;

/// Ligne de réglage : nom, curseur (double-clic = valeur neutre), images clés.
#[allow(clippy::too_many_arguments)]
pub(crate) fn float_row(ui: &mut egui::Ui, label: &str, tip: &str, env: &mut Envelope<f32>, range: RangeInclusive<f32>, neutral: f32, t: Time, rate: FrameRate, digits: usize) -> bool {
    let mut changed = false;
    let mut v = env.value_at(t);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(label).on_hover_text(format!("{tip}\nDouble-clic : valeur neutre"));
        });
        // Place pour la valeur et les boutons d'images clés (◇, ✕n).
        ui.spacing_mut().slider_width = (ui.available_width() - 118.0).max(50.0);
        let resp = ui.add(slider(&mut v, range, digits));
        if resp.double_clicked() {
            set_at(env, t, half_frame(rate), neutral);
            changed = true;
        } else if resp.changed() {
            set_at(env, t, half_frame(rate), v);
            changed = true;
        }
        changed |= key_buttons(ui, env, t, rate);
    });
    changed
}

/// Couleur affichée sur l'anneau d'une roue pour une direction (Cb, Cr).
fn ring_color(cb: f32, cr: f32) -> Color32 {
    let c = Wheel { x: cb, y: cr, master: 0.0 }.chroma();
    let m = c.iter().fold(1e-6f32, |a, v| a.max(v.abs()));
    let v = c.map(|x| ((0.55 + 0.42 * x / m).clamp(0.0, 1.0) * 255.0) as u8);
    Color32::from_rgb(v[0], v[1], v[2])
}

/// Une roue : disque coloré (glisser le point ; Ctrl ou Maj = fin ; double-clic = centre) et niveau.
#[allow(clippy::too_many_arguments)]
fn wheel_ui(ui: &mut egui::Ui, label: &str, tip: &str, env: &mut Envelope<Wheel>, t: Time, rate: FrameRate, size: f32) -> bool {
    let mut changed = false;
    let mut w = env.value_at(t);
    ui.vertical(|ui| {
        ui.set_width(size);
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).strong()).on_hover_text(tip);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("⟲").on_hover_text("Remettre à zéro").clicked() {
                    w = Wheel::ZERO;
                    changed = true;
                }
                changed |= key_buttons(ui, env, t, rate);
            });
        });
        let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
        let c = rect.center();
        let r = size * 0.5 - 2.0;
        paint_wheel(ui.painter(), c, r);
        if resp.dragged() {
            // Réglage fin : Ctrl (comme Vegas) ou Maj.
            let k = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.12 } else { 0.5 };
            let d = resp.drag_delta() * k / r;
            w.x += d.x;
            w.y -= d.y;
            let len = (w.x * w.x + w.y * w.y).sqrt();
            if len > 1.0 {
                w.x /= len;
                w.y /= len;
            }
            changed = true;
        }
        if resp.double_clicked() {
            w.x = 0.0;
            w.y = 0.0;
            changed = true;
        }
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let puck = c + vec2(w.x, -w.y) * r;
        ui.painter().line_segment([c, puck], Stroke::new(1.0, Color32::from_white_alpha(120)));
        ui.painter().circle(puck, 5.0, ring_color(w.x, w.y), Stroke::new(1.5, Color32::WHITE));
        resp.on_hover_text("Glisser : décaler la couleur (Ctrl : réglage fin) · double-clic : centre");
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = size - 64.0;
            let r = ui.add(slider(&mut w.master, -1.0..=1.0, 2)).on_hover_text("Niveau (double-clic : 0)");
            if r.double_clicked() {
                w.master = 0.0;
                changed = true;
            } else if r.changed() {
                changed = true;
            }
        });
        if changed {
            set_at(env, t, half_frame(rate), w);
        }
    });
    changed
}

fn paint_wheel(painter: &egui::Painter, c: Pos2, r: f32) {
    let mut mesh = egui::Mesh::default();
    let n = 96;
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let (s, co) = a.sin_cos();
        let col = ring_color(co, s);
        let dir = vec2(co, -s);
        mesh.colored_vertex(c + dir * (r * 0.84), col);
        mesh.colored_vertex(c + dir * r, col);
    }
    for i in 0..n as u32 {
        let k = 2 * i;
        mesh.add_triangle(k, k + 1, k + 2);
        mesh.add_triangle(k + 1, k + 3, k + 2);
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.circle_filled(c, r * 0.84, Color32::from_rgb(30, 31, 36));
    let faint = Stroke::new(1.0, Color32::from_white_alpha(24));
    painter.circle_stroke(c, r * 0.42, faint);
    painter.line_segment([c - vec2(r * 0.84, 0.0), c + vec2(r * 0.84, 0.0)], faint);
    painter.line_segment([c - vec2(0.0, r * 0.84), c + vec2(0.0, r * 0.84)], faint);
}

/// Valeur d'une courbe sans point (neutre).
fn neutral_value(kind: CurveKind, x: f32) -> f32 {
    if kind.is_tone() { x } else { 0.5 }
}

/// Bande de couleur sous l'axe horizontal d'une courbe.
fn axis_color(kind: CurveKind, x: f32) -> Color32 {
    match kind {
        CurveKind::HueHue | CurveKind::HueSat | CurveKind::HueLum => {
            let h = x * 6.0;
            let f = |n: f32| {
                let k = (n + h) % 6.0;
                (1.0 - (k.min(4.0 - k).clamp(0.0, 1.0))) * 0.85 + 0.1
            };
            Color32::from_rgb((f(5.0) * 255.0) as u8, (f(3.0) * 255.0) as u8, (f(1.0) * 255.0) as u8)
        }
        CurveKind::SatSat => {
            let g = (0.5 * 255.0) as u8;
            let r = (0.5 + 0.45 * x) * 255.0;
            Color32::from_rgb(r as u8, g - (x * 60.0) as u8, g - (x * 60.0) as u8)
        }
        _ => Color32::from_gray((x * 230.0 + 15.0) as u8),
    }
}

fn curve_color(kind: CurveKind) -> Color32 {
    match kind {
        CurveKind::Red => Color32::from_rgb(255, 90, 90),
        CurveKind::Green => Color32::from_rgb(90, 230, 110),
        CurveKind::Blue => Color32::from_rgb(110, 150, 255),
        CurveKind::Master => Color32::from_gray(235),
        _ => Color32::from_rgb(255, 215, 120),
    }
}

/// Éditeur de courbe : clic = point sur la courbe, glisser = déplacer (ou créer et déplacer),
/// double-clic ou clic droit sur un point = le supprimer.
fn curve_ui(ui: &mut egui::Ui, kind: CurveKind, points: &mut Vec<[f32; 2]>) -> bool {
    let width = (ui.available_width() - 10.0).clamp(160.0, 440.0);
    let height = (width * 0.7).min(300.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let painter = ui.painter_at(rect.expand(6.0));
    painter.rect_filled(rect, 3.0, Color32::from_rgb(22, 23, 28));
    // Bande de l'axe et grille.
    let band = 10.0;
    let strips = 64;
    for k in 0..strips {
        let x0 = rect.left() + rect.width() * k as f32 / strips as f32;
        let x1 = rect.left() + rect.width() * (k + 1) as f32 / strips as f32;
        painter.rect_filled(Rect::from_min_max(pos2(x0, rect.bottom() - band), pos2(x1 + 0.5, rect.bottom())), 0.0, axis_color(kind, (k as f32 + 0.5) / strips as f32));
    }
    let grid = Stroke::new(1.0, Color32::from_white_alpha(18));
    for k in 1..4 {
        let f = k as f32 / 4.0;
        painter.line_segment([pos2(rect.left() + rect.width() * f, rect.top()), pos2(rect.left() + rect.width() * f, rect.bottom())], grid);
        painter.line_segment([pos2(rect.left(), rect.top() + rect.height() * f), pos2(rect.right(), rect.top() + rect.height() * f)], grid);
    }
    let to_screen = |p: [f32; 2]| pos2(rect.left() + p[0] * rect.width(), rect.bottom() - p[1] * rect.height());
    let from_screen = |q: Pos2| [((q.x - rect.left()) / rect.width()).clamp(0.0, 1.0), ((rect.bottom() - q.y) / rect.height()).clamp(0.0, 1.0)];
    // Référence neutre.
    let neutral: Vec<Pos2> = [0.0, 1.0].iter().map(|x| to_screen([*x, neutral_value(kind, *x)])).collect();
    painter.line_segment([neutral[0], neutral[1]], Stroke::new(1.0, Color32::from_white_alpha(45)));

    let mut work: Vec<[f32; 2]> = if points.is_empty() && kind.is_tone() { vec![[0.0, 0.0], [1.0, 1.0]] } else { points.clone() };
    let before = work.clone();
    let drag_id = ui.scope_id().with(("point de courbe", kind as u8));
    let mut dragging: Option<usize> = ui.data(|d| d.get_temp::<Option<usize>>(drag_id)).flatten();
    let near = |work: &[[f32; 2]], q: Pos2| work.iter().enumerate().map(|(i, p)| (i, to_screen(*p).distance(q))).filter(|(_, d)| *d < 9.0).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i);
    let value_at = |work: &[[f32; 2]], x: f32| kind.spline(work).map_or(neutral_value(kind, x), |s| s.eval(x).clamp(0.0, 1.0));
    let is_end = |work: &[[f32; 2]], i: usize| kind.is_tone() && (i == 0 || i + 1 == work.len());

    if resp.drag_started() {
        if let Some(q) = ui.input(|i| i.pointer.press_origin()) {
            dragging = near(&work, q).or_else(|| {
                let x = from_screen(q)[0];
                let i = work.partition_point(|p| p[0] < x);
                work.insert(i, [x, value_at(&work, x)]);
                Some(i)
            });
        }
    }
    if resp.dragged() {
        if let (Some(i), Some(q)) = (dragging, resp.interact_pointer_pos()) {
            if i < work.len() {
                let [mut x, y] = from_screen(q);
                if is_end(&work, i) {
                    x = work[i][0];
                } else {
                    let lo = if i > 0 { work[i - 1][0] + 0.01 } else { 0.0 };
                    let hi = if i + 1 < work.len() { work[i + 1][0] - 0.01 } else { 1.0 };
                    x = x.clamp(lo, hi.max(lo));
                }
                work[i] = [x, y];
            }
        }
    }
    if resp.drag_stopped() {
        dragging = None;
    }
    ui.data_mut(|d| d.insert_temp(drag_id, dragging));
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
    if resp.double_clicked() || resp.secondary_clicked() {
        if let Some(i) = pointer.and_then(|q| near(&work, q)) {
            if !is_end(&work, i) {
                work.remove(i);
            }
        }
    } else if resp.clicked() {
        if let Some(q) = pointer {
            if near(&work, q).is_none() {
                let x = from_screen(q)[0];
                let i = work.partition_point(|p| p[0] < x);
                work.insert(i, [x, value_at(&work, x)]);
            }
        }
    }

    // Courbe et points.
    let line: Vec<Pos2> = (0..=160).map(|k| k as f32 / 160.0).map(|x| to_screen([x, value_at(&work, x)])).collect();
    painter.add(egui::Shape::line(line, Stroke::new(2.0, curve_color(kind))));
    let hovered = resp.hover_pos().and_then(|q| near(&work, q));
    for (i, p) in work.iter().enumerate() {
        let hot = hovered == Some(i) || dragging == Some(i);
        painter.circle(to_screen(*p), if hot { 5.5 } else { 4.0 }, Color32::from_rgb(30, 31, 36), Stroke::new(1.5, curve_color(kind)));
    }
    if let Some(q) = resp.hover_pos() {
        let [x, _] = from_screen(q);
        let v = value_at(&work, x);
        let text = match kind {
            CurveKind::HueHue => format!("teinte {:.0}° → {:+.0}°", x * 360.0, (v - 0.5) * 360.0),
            k if k.is_hue() => format!("teinte {:.0}° → ×{:.2}", x * 360.0, v * 2.0),
            k if k.is_tone() => format!("{:.0} % → {:.0} %", x * 100.0, v * 100.0),
            _ => format!("{:.0} % → ×{:.2}", x * 100.0, v * 2.0),
        };
        painter.text(rect.left_top() + vec2(6.0, 4.0), egui::Align2::LEFT_TOP, text, egui::FontId::proportional(11.0), Color32::from_gray(170));
    }

    if work == before {
        return false;
    }
    let default = kind.is_tone() && work == [[0.0, 0.0], [1.0, 1.0]];
    *points = if default { Vec::new() } else { work };
    true
}

impl ColorPanel {
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let target = color_target(st);
        let track = track_of(&st.doc.project, target);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Étalonner :").color(Color32::GRAY));
            if ui.selectable_label(matches!(target, Some(FxTarget::Event(_))), "🎞 Clip").on_hover_text("Le clip sélectionné, sinon celui vu sous le curseur").clicked() {
                st.color_target = None;
                st.selected_track = None;
            }
            let on_track = matches!(target, Some(FxTarget::VideoTrack(_)));
            if ui.add_enabled(track.is_some(), egui::Button::selectable(on_track, "Piste")).on_hover_text("Toute la piste vidéo du clip").clicked() {
                st.color_target = track.map(FxTarget::VideoTrack);
            }
            if ui.selectable_label(target == Some(FxTarget::VideoOutput), "Sortie").on_hover_text("L'image finale, toutes pistes comprises").clicked() {
                st.color_target = Some(FxTarget::VideoOutput);
            }
        });
        ui.separator();
        let Some(target) = target else {
            ui.add_space(8.0);
            ui.label(RichText::new("Placez le curseur sur un clip vidéo (ou sélectionnez-en un) : son étalonnage s'affiche ici.").color(Color32::GRAY));
            return;
        };
        if self.last_target.is_some_and(|l| l != target) {
            st.color_layer = 0;
            st.color_window = None;
        }
        self.last_target = Some(target);
        let t = local_time(st, target);
        let rate = st.doc.project.settings.frame_rate;
        let detected = detected(st, target);
        let existing = grade_of(&st.doc.project, target).cloned();
        let mut g = existing.clone().unwrap_or_default();
        let mut live: Option<&'static str> = None;
        let mut step: Option<(&'static str, Option<Grade>)> = None;

        ui.horizontal(|ui| {
            ui.heading(title(st, target));
            let (text, color) = match &existing {
                Some(g) if !g.enabled => ("désactivé", Color32::from_gray(140)),
                Some(g) if !g.is_neutral() => ("étalonné", Color32::from_rgb(255, 190, 110)),
                _ => ("neutre", Color32::from_gray(140)),
            };
            ui.label(RichText::new(text).color(color).size(11.5));
        });
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut g.enabled, "Actif").on_hover_text("Désactiver pour voir le clip sans son étalonnage").changed() {
                live = Some("Activer l'étalonnage");
            }
            let mut compare = st.compare.is_some() && st.compare_ref.is_none();
            if ui.toggle_value(&mut compare, "◧ Avant / après").on_hover_text("Partage l'aperçu : à gauche sans étalonnage, à droite avec. Glissez le rideau.").changed() {
                st.compare_ref = None;
                st.compare = compare.then_some(st.compare.unwrap_or(0.5));
            }
            ui.toggle_value(&mut st.zebra, "Zébras").on_hover_text("Hachures sur les hautes lumières écrêtées");
            if ui.button("Oscilloscopes").on_hover_text("Forme d'onde, parade, vecteurscope, histogramme (Ctrl+Maj+O)").clicked() {
                st.show_tab(crate::dock::Tab::Scopes);
            }
            if ui.button("📷 Galerie").on_hover_text("Capture l'aperçu dans la galerie, avec cet étalonnage (Ctrl+Alt+G) : pour y comparer et égaliser d'autres plans").clicked() {
                st.gallery_requests.push(crate::gallery::GalleryRequest::Capture);
                st.show_tab(crate::dock::Tab::Gallery);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(existing.is_some(), egui::Button::new("Copier")).on_hover_text("Copier cet étalonnage").clicked() {
                st.grade_clipboard = existing.clone();
                st.status = "Étalonnage copié : « Coller » sur un autre clip, ou sur toute la sélection.".into();
            }
            let clip = st.grade_clipboard.clone();
            if ui.add_enabled(clip.is_some(), egui::Button::new("Coller")).clicked() {
                step = Some(("Coller l'étalonnage", clip.clone()));
            }
            let selected: Vec<_> = st.selection.iter().copied().filter(|id| edit::video_event(&st.doc.project, *id).is_some()).collect();
            if selected.len() > 1 && ui.add_enabled(clip.is_some(), egui::Button::new(format!("Coller sur les {} clips", selected.len()))).clicked() {
                st.doc.edit("Coller l'étalonnage", |p| {
                    for id in &selected {
                        if let Some(e) = edit::video_event_mut(p, *id) {
                            e.grade = clip.clone();
                        }
                    }
                });
                st.status = format!("Étalonnage collé sur {} clips.", selected.len());
            }
            if ui.add_enabled(existing.is_some(), egui::Button::new("Réinitialiser")).on_hover_text("Retirer tout l'étalonnage").clicked() {
                step = Some(("Réinitialiser l'étalonnage", None));
            }
        });

        // Couches.
        if let Some(label) = layers_ui::stack(ui, st, &mut g, t, rate) {
            live = Some(label);
        }
        if let Some(label) = self.looks.show(ui, st, target, &mut g, t, rate) {
            live = Some(label);
        }
        let layer = st.color_layer.checked_sub(1).filter(|i| *i < g.layers.len());
        if let Some(i) = layer {
            if let Some(label) = layers_ui::layer_panel(ui, st, &mut g.layers[i], i, t, rate) {
                live = Some(label);
            }
        }
        ui.separator();

        // Entrée (correction primaire seulement : une couche lit l'image déjà interprétée).
        if layer.is_none() {
            egui::CollapsingHeader::new("Source").default_open(matches!(target, FxTarget::Event(_))).show(ui, |ui| {
                egui::Grid::new("couleur_source").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("Espace").on_hover_text("Comment lire la source : vidéo standard, HDR, ou le log de votre caméra");
                    let shown = if g.input == ColorSpace::Auto { format!("Automatique ({})", g.input.resolve(detected).short()) } else { g.input.label().to_owned() };
                    egui::ComboBox::from_id_salt("couleur_espace").selected_text(shown).width(220.0).show_ui(ui, |ui| {
                        for cs in ColorSpace::ALL {
                            if ui.selectable_value(&mut g.input, cs, cs.label()).changed() {
                                live = Some("Espace de la source");
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("Rendu").on_hover_text("Filmique : les hautes lumières d'une source log ou HDR sont adoucies au lieu d'être coupées");
                    egui::ComboBox::from_id_salt("couleur_rendu").selected_text(g.rendering.label()).width(220.0).show_ui(ui, |ui| {
                        for r in Rendering::ALL {
                            if ui.selectable_value(&mut g.rendering, r, r.label()).changed() {
                                live = Some("Rendu de la source");
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("");
                    if ui.checkbox(&mut g.data_levels, "Niveaux bruts (0-1023)").on_hover_text("À cocher si l'image log paraît délavée ou trop dure : le fichier est lu en niveaux « données »").changed() {
                        live = Some("Niveaux de la source");
                    }
                    ui.end_row();
                });
            });
        }
        // Les réglages qui suivent sont ceux de la couche choisie, ou de la primaire.
        let c: &mut Grade = match layer {
            Some(i) => &mut g.layers[i].correction,
            None => &mut g,
        };

        // Roues.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Roues").strong().color(Color32::from_rgb(150, 170, 220)));
            ui.selectable_value(&mut self.log_wheels, false, "Primaires").on_hover_text("Lift (noirs), gamma (tons moyens), gain (blancs), offset (tout)");
            ui.selectable_value(&mut self.log_wheels, true, "Log").on_hover_text("Ombres, tons moyens et hautes lumières, sur des plages réglables");
        });
        let size = ((ui.available_width() - 16.0) / 2.0).clamp(90.0, 170.0);
        let wheels: [(&str, &str, &str, &mut Envelope<Wheel>); 4] = if self.log_wheels {
            [
                ("ombres", "Ombres", "Les ombres seulement (sous la plage basse)", &mut c.shadows),
                ("moyens", "Tons moyens", "Entre les deux plages", &mut c.midtones),
                ("hautes", "Hautes lumières", "Au-dessus de la plage haute", &mut c.highlights),
                ("offset", "Offset", "Toute l'image, en log (comme l'exposition et la teinte réunies)", &mut c.offset),
            ]
        } else {
            [
                ("lift", "Lift", "Les noirs (le blanc ne bouge pas)", &mut c.lift),
                ("gamma", "Gamma", "Les tons moyens (noir et blanc ne bougent pas)", &mut c.gamma),
                ("gain", "Gain", "Les blancs (le noir ne bouge pas)", &mut c.gain),
                ("offset", "Offset", "Toute l'image, en log (comme l'exposition et la teinte réunies)", &mut c.offset),
            ]
        };
        let [w0, w1, w2, w3] = wheels;
        for pair in [[w0, w1], [w2, w3]] {
            ui.horizontal(|ui| {
                for (_, label, tip, env) in pair {
                    if wheel_ui(ui, label, tip, env, t, rate, size) {
                        live = Some("Roues couleur");
                    }
                }
            });
            ui.add_space(4.0);
        }
        if self.log_wheels {
            egui::Grid::new("plages_log").num_columns(2).show(ui, |ui| {
                ui.label("Plage basse");
                if ui.add(slider(&mut c.low_range, 0.1..=0.5, 2)).changed() {
                    live = Some("Plages des roues log");
                }
                ui.end_row();
                ui.label("Plage haute");
                if ui.add(slider(&mut c.high_range, 0.35..=0.75, 2)).changed() {
                    live = Some("Plages des roues log");
                }
                ui.end_row();
            });
        }

        // Réglages.
        ui.add_space(6.0);
        ui.label(RichText::new("Réglages").strong().color(Color32::from_rgb(150, 170, 220)));
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            let rows: [Row; 4] = [
                ("Exposition", "En diaphs, sur la lumière réelle (avant le rendu)", &mut c.exposure, -4.0..=4.0, 0.0, 2),
                ("Température", "Chaud (+) ou froid (−). La pipette la règle sur un gris", &mut c.temperature, -2.0..=2.0, 0.0, 2),
                ("Teinte", "Magenta (+) ou vert (−)", &mut c.tint, -2.0..=2.0, 0.0, 2),
                ("Contraste", "Autour du pivot", &mut c.contrast, 0.0..=2.0, 1.0, 2),
            ];
            for (label, tip, env, range, neutral, digits) in rows {
                if float_row(ui, label, tip, env, range, neutral, t, rate, digits) {
                    live = Some("Réglage couleur");
                }
            }
            let rows: [Row; 4] = [
                ("Pivot", "Le niveau que le contraste ne bouge pas (0,41 = gris 18 %)", &mut c.pivot, 0.2..=0.65, color::GREY_CCT, 3),
                ("Saturation", "0 = noir et blanc ; la luminance est conservée", &mut c.saturation, 0.0..=2.0, 1.0, 2),
                ("Vibrance", "Sature surtout les couleurs ternes (les peaux restent naturelles)", &mut c.vibrance, -1.0..=1.0, 0.0, 2),
                ("Intensité", "Mélange avec l'image d'origine (couches comprises)", &mut c.intensity, 0.0..=1.0, 1.0, 2),
            ];
            for (label, tip, env, range, neutral, digits) in rows {
                // Une couche se dose par son opacité.
                if layer.is_some() && label == "Intensité" {
                    continue;
                }
                if float_row(ui, label, tip, env, range, neutral, t, rate, digits) {
                    live = Some("Réglage couleur");
                }
            }
        });
        ui.horizontal(|ui| {
            let on = st.pick == Some(Pick::WhiteBalance);
            if ui.selectable_label(on, "Pipette : balance des blancs").on_hover_text("Puis cliquez dans l'aperçu sur ce qui devrait être gris ou blanc").clicked() {
                st.pick = if on { None } else { Some(Pick::WhiteBalance) };
            }
        });

        // Courbes.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Courbes").strong().color(Color32::from_rgb(150, 170, 220)));
            egui::ComboBox::from_id_salt("couleur_courbe").selected_text(self.curve.label()).show_ui(ui, |ui| {
                for k in CurveKind::ALL {
                    let used = !k.points(&c.curves).is_empty();
                    ui.selectable_value(&mut self.curve, k, if used { format!("{} ●", k.label()) } else { k.label().to_owned() });
                }
            });
        });
        if curve_ui(ui, self.curve, self.curve.points_mut(&mut c.curves)) {
            live = Some("Courbe");
        }
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!self.curve.points(&c.curves).is_empty(), egui::Button::new("Courbe neutre")).clicked() {
                self.curve.points_mut(&mut c.curves).clear();
                live = Some("Courbe neutre");
            }
            if !self.curve.is_tone() {
                let on = st.pick == Some(Pick::Curve(self.curve));
                if ui.selectable_label(on, "Choisir dans l'aperçu").on_hover_text("Cliquez une couleur dans l'aperçu : trois points sont posés sur sa teinte, glissez celui du milieu").clicked() {
                    st.pick = if on { None } else { Some(Pick::Curve(self.curve)) };
                }
            }
        });
        if let Some(pick) = st.pick {
            let text = match pick {
                Pick::WhiteBalance => "Cliquez dans l'aperçu sur un gris ou un blanc.",
                Pick::Curve(_) => "Cliquez dans l'aperçu sur la couleur à modifier.",
                Pick::Qualifier { extend: false } => "Cliquez dans l'aperçu la couleur à isoler.",
                Pick::Qualifier { extend: true } => "Cliquez dans l'aperçu une nuance à ajouter.",
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(text).color(Color32::from_rgb(255, 200, 120)));
                if ui.small_button("Annuler").clicked() {
                    st.pick = None;
                }
            });
        }

        if layer.is_none() {
            // LUT.
            ui.add_space(6.0);
            ui.label(RichText::new("LUT").strong().color(Color32::from_rgb(150, 170, 220)));
            let mut remove = false;
            match &mut g.lut {
                None => {
                    if ui.button("Charger une LUT .cube…").on_hover_text("LUT de caméra (log → Rec.709) ou look créatif").clicked() {
                        if let Some(path) = rfd::FileDialog::new().add_filter("LUT", &["cube", "CUBE"]).pick_file() {
                            match color::load_cube(&path) {
                                Ok(l) => {
                                    st.status = format!("LUT chargée : {} ({}{})", path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()), l.size, if l.three_d { "³" } else { " en 1D" });
                                    g.lut = Some(LutRef { path: project_relative(st, path), intensity: Envelope::constant(1.0), stage: LutStage::Output });
                                    live = Some("Charger une LUT");
                                }
                                Err(e) => st.status = format!("LUT illisible : {e}"),
                            }
                        }
                    }
                }
                Some(l) => {
                    let file = st.rt.resolve(std::path::Path::new(&l.path));
                    let name = file.file_name().map_or(l.path.clone(), |n| n.to_string_lossy().into_owned());
                    match color::load_cube(&file) {
                        Ok(lut) => ui.label(format!("{name} · {}{}", lut.size, if lut.three_d { "³" } else { " (1D)" })),
                        Err(e) => ui.label(RichText::new(format!("{name} : {e}")).color(Color32::from_rgb(255, 120, 110))),
                    };
                    ui.horizontal(|ui| {
                        if ui.radio_value(&mut l.stage, LutStage::Source, "Avant l'étalonnage").on_hover_text("LUT de caméra : réglez alors l'espace sur Rec.709").changed() {
                            live = Some("Place de la LUT");
                        }
                        if ui.radio_value(&mut l.stage, LutStage::Output, "Après (look)").changed() {
                            live = Some("Place de la LUT");
                        }
                    });
                    if float_row(ui, "Intensité", "Dosage de la LUT", &mut l.intensity, 0.0..=1.0, 1.0, t, rate, 2) {
                        live = Some("Intensité de la LUT");
                    }
                    remove = ui.button("Retirer la LUT").clicked();
                }
            }
            if remove {
                g.lut = None;
                live = Some("Retirer la LUT");
            }
            if ui.button("Exporter cet étalonnage en LUT…").on_hover_text("LUT 3D 33³ (.cube) : source → image étalonnée, pour un autre logiciel ou la caméra").clicked() {
                let name = title(st, target);
                export_lut(st, &g, t, detected, &name);
            }
        }

        if let Some(label) = live {
            if let Some(s) = slot(&mut st.doc.project, target) {
                *s = Some(g);
                st.live(label);
            }
        }
        if let Some((label, value)) = step {
            st.doc.edit(label, |p| {
                if let Some(s) = slot(p, target) {
                    *s = value;
                }
            });
        }
    }
}

/// Chemin enregistré dans le projet : relatif à son dossier quand le fichier y est.
fn project_relative(st: &State, path: PathBuf) -> String {
    match &st.rt.base_dir {
        Some(dir) => path.strip_prefix(dir).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string_lossy().into_owned()),
        None => path.to_string_lossy().into_owned(),
    }
}

fn export_lut(st: &mut State, g: &Grade, t: Time, detected: ColorSpace, name: &str) {
    let Some(path) = rfd::FileDialog::new().add_filter("LUT", &["cube"]).set_file_name("etalonnage.cube").save_file() else { return };
    // La LUT vise un autre logiciel : en SDR, quelle que soit la sortie du projet.
    let mut lut = rveg_engine::grade_op(&st.rt, g, t, detected, None).bake(33);
    lut.title = format!("Rustyveg — {name}");
    st.status = match std::fs::write(&path, lut.to_cube()) {
        Ok(()) => format!("LUT exportée : {}", path.display()),
        Err(e) => format!("Export de la LUT impossible : {e}"),
    };
}

/// Clic dans l'aperçu pendant une pipette : `rgb` est la couleur vue à cet endroit.
pub fn picked(st: &mut State, pick: Pick, rgb: [f32; 3]) {
    let Some(target) = color_target(st) else { return };
    let t = local_time(st, target);
    let detected = detected(st, target);
    let mut g = grade_of(&st.doc.project, target).cloned().unwrap_or_default();
    let tol = half_frame(st.doc.project.settings.frame_rate);
    // Dans une couche : l'aperçu montrait l'image qui y entre.
    if let Some(i) = st.color_layer.checked_sub(1).filter(|i| *i < g.layers.len()) {
        let l = &mut g.layers[i];
        if let Pick::Curve(kind) = pick {
            st.status = curve_pick(&mut l.correction, kind, rgb);
            commit(st, target, "Point de courbe (aperçu)", g);
            return;
        }
        match layers_ui::picked_in_layer(l, pick, rgb, t, tol) {
            Some(text) => {
                st.status = text;
                let label = if matches!(pick, Pick::Qualifier { .. }) { "Qualificateur (pipette)" } else { "Balance des blancs (pipette)" };
                commit(st, target, label, g);
            }
            None => st.status = "Pipette : cliquez sur un gris ou un blanc, pas sur du noir.".into(),
        }
        return;
    }
    match pick {
        Pick::Qualifier { extend } => {
            // Depuis la primaire : une couche secondaire est créée.
            let mut l = rveg_video::secondary::Layer::default();
            if let Some(text) = layers_ui::picked_in_layer(&mut l, Pick::Qualifier { extend }, rgb, t, tol) {
                st.status = text;
            }
            g.layers.push(l);
            st.color_layer = g.layers.len();
            commit(st, target, "Qualificateur (pipette)", g);
        }
        Pick::WhiteBalance => {
            // On retrouve la couleur de la source sous cet étalonnage, puis la balance qui la
            // rend neutre (exacte pour l'étalonnage du clip ; approchée si d'autres s'ajoutent).
            let op = rveg_engine::grade_op(&st.rt, &g, t, detected, st.doc.project.settings.hdr.as_ref());
            let src = op.invert(rgb).unwrap_or(rgb);
            let Some((temp, tint)) = color::neutralize(op.input_linear(src)) else {
                st.status = "Pipette : cliquez sur un gris ou un blanc, pas sur du noir.".into();
                return;
            };
            let (temp, tint) = (temp.clamp(-2.0, 2.0), tint.clamp(-2.0, 2.0));
            set_at(&mut g.temperature, t, tol, temp);
            set_at(&mut g.tint, t, tol, tint);
            st.status = format!("Balance des blancs : température {temp:+.2}, teinte {tint:+.2}");
            commit(st, target, "Balance des blancs (pipette)", g);
        }
        Pick::Curve(kind) => {
            st.status = curve_pick(&mut g, kind, rgb);
            commit(st, target, "Point de courbe (aperçu)", g);
        }
    }
}

/// Points posés sur la courbe `kind` à la couleur `rgb` ; renvoie le message d'état.
fn curve_pick(g: &mut Grade, kind: CurveKind, rgb: [f32; 3]) -> String {
    let (h, s) = color::hue_sat(rgb);
    let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    let x = match kind {
        CurveKind::LumSat => y,
        CurveKind::SatSat => s,
        CurveKind::Red => rgb[0],
        CurveKind::Green => rgb[1],
        CurveKind::Blue => rgb[2],
        CurveKind::Master => y,
        _ => h,
    };
    let pts = kind.points_mut(&mut g.curves);
    let value = |pts: &Vec<[f32; 2]>, x: f32| kind.spline(pts).map_or(neutral_value(kind, x), |sp| sp.eval(x).clamp(0.0, 1.0));
    // Un point sur la couleur, et deux voisins qui tiennent le reste de la courbe.
    let mut add = vec![x];
    if !kind.is_tone() {
        add.push(if kind.is_hue() { (x - 0.08).rem_euclid(1.0) } else { (x - 0.12).max(0.0) });
        add.push(if kind.is_hue() { (x + 0.08).rem_euclid(1.0) } else { (x + 0.12).min(1.0) });
    } else if pts.is_empty() {
        pts.extend([[0.0, 0.0], [1.0, 1.0]]);
    }
    for x in add {
        if pts.iter().all(|p| (p[0] - x).abs() > 0.015) {
            let v = value(pts, x);
            let i = pts.partition_point(|p| p[0] < x);
            pts.insert(i, [x, v]);
        }
    }
    if kind.is_hue() {
        format!("Points posés sur la teinte {:.0}° : glissez celui du milieu dans la courbe « {} ».", h * 360.0, kind.label())
    } else {
        format!("Point posé à {:.0} % : glissez-le dans la courbe « {} ».", x * 100.0, kind.label())
    }
}

fn qualifier(l: &mut rveg_video::secondary::Layer) -> &mut rveg_video::secondary::Qualifier {
    l.qualifier.get_or_insert_with(Default::default)
}

fn last_window(l: &mut rveg_video::secondary::Layer, f: impl FnOnce(&mut rveg_video::secondary::WindowShape)) {
    if let Some(w) = l.windows.last_mut() {
        let mut s = w.shape.value_at(Time::ZERO);
        f(&mut s);
        w.shape = Envelope::constant(s);
    }
}

fn commit(st: &mut State, target: FxTarget, label: &str, g: Grade) {
    st.doc.edit(label, |p| {
        if let Some(s) = slot(p, target) {
            *s = Some(g);
        }
    });
}

/// Réglages d'étalonnage en texte (`exposure=1,saturation=1.4,input=slog3`), pour les captures
/// automatiques : appliqués à la cible du panneau Couleur. `layer=sec|zone|…` ajoute une couche :
/// les réglages suivants sont les siens (`hue=`, `huew=` en degrés, `blur=`, `parallel=1`,
/// `opacity=`, `win=ellipse|rect|poly|grad` puis `wx=`, `wy=`, `ww=`, `wh=`, `wangle=`, `wsoft=`).
pub fn apply_text(st: &mut State, text: &str) {
    use rveg_video::secondary::{Layer, Qualifier, Window, WindowKind};
    let Some(target) = color_target(st) else { return };
    let mut g = grade_of(&st.doc.project, target).cloned().unwrap_or_default();
    let mut cur: Option<usize> = None;
    for pair in text.split(',') {
        let Some((k, v)) = pair.split_once('=') else { continue };
        let num = v.parse::<f32>().unwrap_or(0.0);
        let kind = |v: &str| match v {
            "rect" => WindowKind::Rectangle,
            "poly" => WindowKind::Polygon,
            "grad" => WindowKind::Gradient,
            _ => WindowKind::Ellipse,
        };
        if k == "layer" {
            let mut l = Layer::default();
            match v {
                "sec" => l.qualifier = Some(Qualifier::default()),
                "plain" => {}
                w => l.windows.push(Window::new(kind(w))),
            }
            g.layers.push(l);
            cur = Some(g.layers.len() - 1);
            st.color_layer = g.layers.len();
            continue;
        }
        if let Some(i) = cur {
            let l = &mut g.layers[i];
            let mut used = true;
            match k {
                "hue" => {
                    let q = qualifier(l);
                    (q.use_hue, q.hue_center) = (true, num / 360.0);
                }
                "huew" => qualifier(l).hue_width = num / 360.0,
                "blur" => qualifier(l).blur = num,
                "satlo" => qualifier(l).sat_low = num,
                "parallel" => l.parallel = num != 0.0,
                "opacity" => l.opacity = Envelope::constant(num),
                "win" => l.windows.push(Window::new(kind(v))),
                "wx" => last_window(l, |s| s.x = num),
                "wy" => last_window(l, |s| s.y = num),
                "ww" => last_window(l, |s| s.width = num),
                "wh" => last_window(l, |s| s.height = num),
                "wangle" => last_window(l, |s| s.angle = num),
                "wsoft" => last_window(l, |s| s.soft = num),
                _ => used = false,
            }
            if used {
                continue;
            }
        }
        let g = match cur {
            Some(i) => &mut g.layers[i].correction,
            None => &mut g,
        };
        let master = |w: &mut Envelope<Wheel>| *w = Envelope::constant(Wheel { master: num, ..Wheel::ZERO });
        match k {
            "exposure" => g.exposure = Envelope::constant(num),
            "temperature" => g.temperature = Envelope::constant(num),
            "tint" => g.tint = Envelope::constant(num),
            "contrast" => g.contrast = Envelope::constant(num),
            "saturation" => g.saturation = Envelope::constant(num),
            "vibrance" => g.vibrance = Envelope::constant(num),
            "lift" => master(&mut g.lift),
            "gamma" => master(&mut g.gamma),
            "gain" => master(&mut g.gain),
            "warm" => g.gain = Envelope::constant(Wheel { x: -0.1 * num, y: 0.6 * num, master: 0.0 }),
            "hue_sat" => g.curves.hue_sat = vec![[0.0, num], [0.1, 0.5], [0.9, 0.5]],
            "lut" => g.lut = Some(LutRef { path: v.to_owned(), intensity: Envelope::constant(1.0), stage: LutStage::Output }),
            "input" => {
                if let Some(cs) = ColorSpace::ALL.into_iter().find(|c| c.short().to_lowercase().replace(['-', '.', ' '], "") == v) {
                    g.input = cs;
                }
            }
            _ => {}
        }
    }
    commit(st, target, "Étalonnage (script)", g);
}
