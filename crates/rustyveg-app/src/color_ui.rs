//! "Color" panel (Alt+G): the color grade of a clip, a track or the output.
//!
//! Lift / gamma / gain / offset wheels and log wheels (shadows, midtones, highlights),
//! settings that can be animated at the cursor instant, white-balance eyedropper, curves (RGB,
//! hue and saturation) whose points can also be placed with a click in the preview, `.cube` LUTs,
//! before / after comparison; correction layers (secondaries, windows: `layers_ui`).
//! The computation itself is in `rveg_video::color`.

use std::ops::RangeInclusive;
use std::path::PathBuf;

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};
use rveg_core::i18n::{decimal, n_};
use rveg_core::{Envelope, FrameRate, Lerp, Time, tr, trn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::{MediaSource, Project};
use rveg_video::color::{self, ColorSpace, CurveKind, Grade, LutRef, LutStage, Rendering, Wheel};

use crate::keys::{self, Cmd};
use crate::app::{FxTarget, State};
use crate::hand::Grip;
use crate::inspector::{half_frame, set_at};
use crate::layers_ui;
use crate::{icons, theme};

/// What the next click in the preview must measure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// A gray or a white: white balance makes it neutral.
    WhiteBalance,
    /// A color: a point is placed on the curve, at its hue (or luminance, saturation).
    Curve(CurveKind),
    /// The color to isolate with the layer's qualifier (`extend`: add it to the
    /// selection).
    Qualifier { extend: bool },
    /// The color setting `param` of effect `index` in the chain of `target` (a chroma key's key):
    /// meanwhile the preview shows the picture entering that effect.
    FxColor { target: crate::app::FxTarget, index: usize, param: &'static str },
}

/// Display settings of the panel (not in the project).
pub struct ColorPanel {
    pub curve: CurveKind,
    pub log_wheels: bool,
    /// Target displayed in the previous frame: changing it goes back to the primary correction.
    last_target: Option<FxTarget>,
    pub looks: crate::looks_ui::LookBrowser,
}

impl ColorPanel {
    pub fn new() -> ColorPanel {
        ColorPanel { curve: CurveKind::Master, log_wheels: false, last_target: None, looks: crate::looks_ui::LookBrowser::new() }
    }
}

/// Target of the panel: the chosen one (track, output), otherwise the selected clip, otherwise the
/// selected video track, otherwise the clip seen at the frame under the cursor (the topmost, titles skipped).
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
    let under: Vec<_> = p.video_tracks.iter().filter(|tr| !tr.muted).filter_map(|tr| tr.events.iter().rev().find(|e| !e.off && e.start <= t && t < e.end())).collect();
    let is_title = |e: &&rveg_engine::VideoEvent| matches!(p.media_item(e.media).map(|m| &m.source), Some(MediaSource::VideoGenerator { generator, .. }) if generator.plugin == "rveg.gen.text");
    under.iter().find(|e| !is_title(e)).or(under.first()).map(|e| FxTarget::Event(e.id))
}

/// Location of a target's grade.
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

/// Instant of the grade, or of the effects, at the cursor (local for a clip).
pub(crate) fn local_time(st: &State, target: FxTarget) -> Time {
    // Between two pictures while the project plays: what is done then belongs to the one that is shown.
    let cursor = if st.playing && !target.is_sound() { crate::timeline::snap_to_frame(st.cursor, st.doc.project.settings.frame_rate) } else { st.cursor };
    match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).map_or(Time::ZERO, |e| (cursor - e.start).max(Time::ZERO).min(e.length)),
        FxTarget::AudioEvent(id) => edit::audio_event(&st.doc.project, id).map_or(Time::ZERO, |e| (st.cursor - e.start).max(Time::ZERO).min(e.length)),
        _ => cursor,
    }
}

/// Color space detected in the clip's file.
fn detected(st: &State, target: FxTarget) -> ColorSpace {
    match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).map_or(ColorSpace::Rec709, |e| st.rt.shown(e).color_space()),
        _ => ColorSpace::Rec709,
    }
}

fn title(st: &State, target: FxTarget) -> String {
    let p = &st.doc.project;
    match target {
        FxTarget::Event(id) => {
            edit::video_event(p, id).and_then(|e| p.media_item(e.media)).map_or("?".to_owned(), |m| m.name.clone())
        }
        FxTarget::VideoTrack(id) => p.video_tracks.iter().enumerate().find(|(_, t)| t.id == id).map_or(tr!("Track").into(), |(i, t)| tr!("Video track {number} · {name}", number = i + 1, name = t.name)),
        _ => tr!("Video output (whole image)").into(),
    }
}

/// Video track of the target (the clip's, or the track itself).
fn track_of(p: &Project, target: Option<FxTarget>) -> Option<rveg_engine::Id> {
    match target? {
        FxTarget::Event(id) => p.video_tracks.iter().find(|t| t.events.iter().any(|e| e.id == id)).map(|t| t.id),
        FxTarget::VideoTrack(id) => Some(id),
        _ => None,
    }
}

/// Keyframe buttons of a setting: the first adds a key at the cursor, the other one removes the
/// animation.
pub(crate) fn key_buttons<T: Lerp>(ui: &mut egui::Ui, env: &mut Envelope<T>, t: Time, rate: FrameRate) -> bool {
    let tol = half_frame(rate);
    let n = env.keys().len();
    let has_key = env.keys().iter().any(|k| (k.time - t).0.abs() <= tol.0);
    let mut changed = false;
    if theme::key(ui, env.is_animated() && has_key, tr!("Keyframe at the cursor (animate this setting)")).clicked() {
        edit::animate(env, t);
        changed = true;
    }
    if env.is_animated() && theme::tool(ui, icons::CLOSE, trn!("{n} keyframe — remove the animation (keep the current value)", "{n} keyframes — remove the animation (keep the current value)", n)).clicked() {
        *env = Envelope::constant(env.value_at(t));
        changed = true;
    }
    changed
}

/// Setting: name, tooltip, envelope, range, neutral value, decimals.
type Row<'a> = (&'a str, &'a str, &'a mut Envelope<f32>, RangeInclusive<f32>, f32, usize);

/// Slider showing `digits` decimals without rounding the value itself (`fixed_decimals`
/// would rewrite it rounded at every display: false edit, precision lost).
pub(crate) fn slider(ui: &mut egui::Ui, v: &mut f32, range: RangeInclusive<f32>, digits: usize) -> egui::Response {
    crate::grip::slider(ui, v, range, |s| s.custom_formatter(move |x, _| format!("{x:.digits$}")))
}

/// Setting row: name, slider (double-click = neutral value), keyframes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn float_row(ui: &mut egui::Ui, label: &str, tip: &str, env: &mut Envelope<f32>, range: RangeInclusive<f32>, neutral: f32, t: Time, rate: FrameRate, digits: usize) -> bool {
    let mut changed = false;
    theme::row(ui, label, &format!("{tip}\n{}", tr!("Double-click: neutral value")), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let id = ui.next_auto_id();
        let mut v = crate::hand::value(ui, id).unwrap_or_else(|| env.value_at(t));
        let at = crate::hand::along(*range.start(), *range.end());
        let resp = slider(ui, &mut v, range, digits);
        if resp.double_clicked() {
            set_at(env, t, half_frame(rate), neutral);
            changed = true;
        } else {
            changed |= crate::hand::set(ui, env, resp.changed().then_some(v), Grip { id, t, near: half_frame(rate), held: resp.dragged(), at: &at });
        }
        changed |= key_buttons(ui, env, t, rate);
    });
    changed
}

/// Color shown on a wheel's ring for a direction (Cb, Cr).
fn ring_color(cb: f32, cr: f32) -> Color32 {
    let c = Wheel { x: cb, y: cr, master: 0.0 }.chroma();
    let m = c.iter().fold(1e-6f32, |a, v| a.max(v.abs()));
    let v = c.map(|x| ((0.55 + 0.42 * x / m).clamp(0.0, 1.0) * 255.0) as u8);
    Color32::from_rgb(v[0], v[1], v[2])
}

/// A wheel: colored disc (drag the point; Ctrl or Shift = fine; double-click = center) and level.
#[allow(clippy::too_many_arguments)]
fn wheel_ui(ui: &mut egui::Ui, label: &str, tip: &str, env: &mut Envelope<Wheel>, t: Time, rate: FrameRate, size: f32) -> bool {
    let mut changed = false;
    let mut w = env.value_at(t);
    ui.vertical(|ui| {
        ui.set_width(size);
        ui.spacing_mut().item_spacing.y = 3.0;
        let (name, resp) = ui.allocate_exact_size(vec2(size, 18.0), Sense::hover());
        let text = theme::cut(ui.painter(), label, theme::bold(12.5), theme::TEXT, size);
        let hint = if text.elided { format!("{label}\n{tip}") } else { tip.to_owned() };
        ui.painter().galley(name.center() - text.size() / 2.0, text, theme::TEXT);
        resp.on_hover_text(hint);
        let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
        let c = rect.center();
        let r = size * 0.5 - 2.0;
        paint_wheel(ui.painter(), c, r);
        crate::grip::point(&resp);
        if resp.dragged() {
            // Fine adjustment: Ctrl (as in Vegas) or Shift.
            let k = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.12 } else { 0.5 };
            let d = crate::grip::by(&resp) * k / r;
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
        resp.on_hover_text(tr!("Drag: shift the color (Ctrl: fine adjustment) · double-click: center"));
        // In the corners the disc leaves free: the keyframes above, back to the center below.
        let corner = |x: f32, y: f32, icon: &str, color: Color32, tip: &str| {
            let place = Rect::from_center_size(pos2(x, y), vec2(18.0, 18.0));
            let r = ui.interact(place, ui.scope_id().with(("wheel corner", label, icon)), Sense::click());
            ui.painter().text(place.center(), egui::Align2::CENTER_CENTER, icon, theme::font(12.0), if r.hovered() { theme::BRIGHT } else { color });
            r.on_hover_text(tip).clicked()
        };
        let edges = rect.shrink(7.0);
        let (n, tol) = (env.keys().len(), half_frame(rate));
        let on = env.is_animated() && env.keys().iter().any(|k| (k.time - t).0.abs() <= tol.0);
        let mut animated = false;
        if corner(edges.right(), edges.top(), if on { icons::KEY } else { icons::KEY_OUTLINE }, if on { theme::MARK } else { theme::DIM }, tr!("Keyframe at the cursor (animate this setting)")) {
            edit::animate(env, t);
            animated = true;
        }
        if env.is_animated() && corner(edges.left(), edges.top(), icons::CLOSE, theme::DIM, &trn!("{n} keyframe — remove the animation (keep the current value)", "{n} keyframes — remove the animation (keep the current value)", n)) {
            *env = Envelope::constant(env.value_at(t));
            animated = true;
        }
        if corner(edges.right(), edges.bottom(), icons::RESET, if w == Wheel::ZERO { theme::FAINT } else { theme::DIM }, tr!("Reset wheel")) {
            w = Wheel::ZERO;
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.x = 46.0;
            ui.spacing_mut().slider_width = size - 46.0 - ui.spacing().item_spacing.x;
            let r = slider(ui, &mut w.master, -1.0..=1.0, 2).on_hover_text(tr!("Level (double-click: 0)"));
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
        changed |= animated;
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
    painter.circle_filled(c, r * 0.84, theme::FIELD);
    let faint = Stroke::new(1.0, Color32::from_white_alpha(24));
    painter.circle_stroke(c, r * 0.42, faint);
    painter.line_segment([c - vec2(r * 0.84, 0.0), c + vec2(r * 0.84, 0.0)], faint);
    painter.line_segment([c - vec2(0.0, r * 0.84), c + vec2(0.0, r * 0.84)], faint);
}

/// Value of a curve with no point (neutral).
fn neutral_value(kind: CurveKind, x: f32) -> f32 {
    if kind.is_tone() { x } else { 0.5 }
}

/// Color band under a curve's horizontal axis.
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
        _ => theme::MARK,
    }
}

/// Curve editor: click = point on the curve, drag = move (or create and move),
/// double-click or right-click on a point = delete it.
fn curve_ui(ui: &mut egui::Ui, kind: CurveKind, points: &mut Vec<[f32; 2]>) -> bool {
    let width = ui.available_width().clamp(160.0, 440.0);
    let height = (width * 0.7).min(300.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let painter = ui.painter_at(rect.expand(6.0));
    painter.rect_filled(rect, theme::ROUND, theme::FIELD);
    // Axis band and grid.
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
    // Neutral reference.
    let neutral: Vec<Pos2> = [0.0, 1.0].iter().map(|x| to_screen([*x, neutral_value(kind, *x)])).collect();
    painter.line_segment([neutral[0], neutral[1]], Stroke::new(1.0, Color32::from_white_alpha(45)));

    let mut work: Vec<[f32; 2]> = if points.is_empty() && kind.is_tone() { vec![[0.0, 0.0], [1.0, 1.0]] } else { points.clone() };
    let before = work.clone();
    let drag_id = ui.scope_id().with(("point de courbe", kind as u8));
    // The point held, and how far beside the mouse.
    let mut dragging: Option<(usize, Vec2)> = ui.data(|d| d.get_temp::<Option<(usize, Vec2)>>(drag_id)).flatten();
    let near = |work: &[[f32; 2]], q: Pos2| work.iter().enumerate().map(|(i, p)| (i, to_screen(*p).distance(q))).filter(|(_, d)| *d < 9.0).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i);
    let value_at = |work: &[[f32; 2]], x: f32| kind.spline(work).map_or(neutral_value(kind, x), |s| s.eval(x).clamp(0.0, 1.0));
    let is_end = |work: &[[f32; 2]], i: usize| kind.is_tone() && (i == 0 || i + 1 == work.len());

    crate::grip::point(&resp);
    if resp.drag_started() {
        if let Some(q) = ui.input(|i| i.pointer.press_origin()) {
            dragging = near(&work, q).map(|i| (i, to_screen(work[i]) - q)).or_else(|| {
                let x = from_screen(q)[0];
                let i = work.partition_point(|p| p[0] < x);
                work.insert(i, [x, value_at(&work, x)]);
                Some((i, Vec2::ZERO))
            });
        }
    }
    if resp.dragged() {
        if let (Some((i, beside)), Some(q)) = (dragging, resp.interact_pointer_pos()) {
            if i < work.len() {
                let [mut x, y] = from_screen(q + beside);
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

    // Curve and points.
    let line: Vec<Pos2> = (0..=160).map(|k| k as f32 / 160.0).map(|x| to_screen([x, value_at(&work, x)])).collect();
    painter.add(egui::Shape::line(line, Stroke::new(2.0, curve_color(kind))));
    let hovered = resp.hover_pos().and_then(|q| near(&work, q));
    for (i, p) in work.iter().enumerate() {
        let hot = hovered == Some(i) || dragging.is_some_and(|d| d.0 == i);
        painter.circle(to_screen(*p), if hot { 5.5 } else { 4.0 }, theme::FIELD, Stroke::new(1.5, curve_color(kind)));
    }
    if let Some(q) = resp.hover_pos() {
        let [x, _] = from_screen(q);
        let v = value_at(&work, x);
        let text = match kind {
            CurveKind::HueHue => tr!("hue {hue}° → {shift}°", hue = format!("{:.0}", x * 360.0), shift = format!("{:+.0}", (v - 0.5) * 360.0)),
            k if k.is_hue() => tr!("hue {hue}° → ×{gain}", hue = format!("{:.0}", x * 360.0), gain = decimal(f64::from(v) * 2.0, 2)),
            k if k.is_tone() => tr!("{input}% → {output}%", input = format!("{:.0}", x * 100.0), output = format!("{:.0}", v * 100.0)),
            _ => tr!("{input}% → ×{gain}", input = format!("{:.0}", x * 100.0), gain = decimal(f64::from(v) * 2.0, 2)),
        };
        painter.text(rect.left_top() + vec2(6.0, 4.0), egui::Align2::LEFT_TOP, text, theme::font(theme::SMALL), theme::DIM);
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
        let mut options = vec![(0, tr!("Clip"), tr!("The selected clip, otherwise the one under the cursor"))];
        if track.is_some() {
            options.push((1, tr!("Track"), tr!("The clip's whole video track")));
        }
        options.push((2, tr!("Output"), tr!("The final image, all tracks included")));
        let mut shown = match target {
            Some(FxTarget::VideoTrack(_)) => 1,
            Some(FxTarget::VideoOutput) => 2,
            _ => 0,
        };
        // What is graded, then the choice of what to grade: on one row when the name has room.
        let name = target.map(|t| {
            let about = match grade_of(&st.doc.project, t) {
                Some(g) if !g.enabled => tr!("disabled"),
                Some(g) if !g.is_neutral() => tr!("graded"),
                _ => tr!("neutral"),
            };
            (title(st, t), about)
        });
        let beside = ui.available_width() - theme::choice_width(ui, &options) - ui.spacing().item_spacing.x - 4.0;
        if let Some((name, about)) = name.as_ref().filter(|_| beside < 130.0) {
            theme::title(ui, icons::PALETTE, name, about);
        }
        // Tight rows: the wheels are in sight without scrolling.
        ui.spacing_mut().item_spacing.y = 3.0;
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
        let mut left = row.left();
        if let Some((name, about)) = name.as_ref().filter(|_| beside >= 130.0) {
            theme::title(&mut ui.new_child(egui::UiBuilder::new().max_rect(row.with_max_x(row.left() + beside))), icons::PALETTE, name, about);
            left = row.right() - theme::choice_width(ui, &options);
        }
        let place = Rect::from_min_max(pos2(left, row.center().y - theme::ROW / 2.0), pos2(row.right(), row.center().y + theme::ROW / 2.0));
        if theme::choice(&mut ui.new_child(egui::UiBuilder::new().max_rect(place)), &mut shown, &options) {
            st.color_target = [None, track.map(FxTarget::VideoTrack), Some(FxTarget::VideoOutput)][shown];
            if shown == 0 {
                st.selected_track = None;
            }
        }
        let Some(target) = target else {
            theme::empty(ui, icons::PALETTE, tr!("Put the cursor on a video clip (or select one): its grade shows here."));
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

        theme::flow(ui, |ui| {
            if ui.checkbox(&mut g.enabled, tr!("Enabled")).on_hover_text(tr!("Turn off to see the clip without its grade")).changed() {
                live = Some(n_("Enable grade"));
            }
            // The modes by their names, or by their icons alone where all this would not fit.
            let names = [icons::with(icons::COMPARE, tr!("Before / after")), icons::with(icons::ZEBRA, tr!("Zebras"))];
            let named = names.iter().map(|n| theme::button_width(ui, n) + 6.0).sum::<f32>() + 5.0 * 26.0 + 8.0 <= ui.available_width();
            let mode = |ui: &mut egui::Ui, icon: &str, name: &str, on: bool, tip: &str| if named { theme::switch(ui, icon, name, on).on_hover_text(tip) } else { theme::toggle(ui, icon, on, format!("{name}\n{tip}")) };
            let compare = st.compare.is_some() && st.compare_ref.is_none();
            if mode(ui, icons::COMPARE, tr!("Before / after"), compare, tr!("Splits the preview: left without the grade, right with it. Drag the divider.")).clicked() {
                st.compare_ref = None;
                st.compare = (!compare).then_some(st.compare.unwrap_or(0.5));
            }
            if mode(ui, icons::ZEBRA, tr!("Zebras"), st.zebra, tr!("Stripes over clipped highlights")).clicked() {
                st.zebra ^= true;
            }
            ui.add_space(2.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            if theme::tool_if(ui, existing.is_some(), icons::COPY, false, tr!("Copy this grade")).clicked() {
                st.grade_clipboard = existing.clone();
                st.status = tr!("Grade copied: “Paste” it on another clip, or on the whole selection.").into();
            }
            if theme::tool_if(ui, st.grade_clipboard.is_some(), icons::PASTE, false, tr!("Paste grade")).clicked() {
                step = Some((n_("Paste grade"), st.grade_clipboard.clone()));
            }
            if theme::tool_if(ui, existing.is_some(), icons::RESET, false, tr!("Remove the whole grade")).clicked() {
                step = Some((n_("Reset grade"), None));
            }
            if theme::tool(ui, icons::CAMERA, tr!("Captures the preview into the gallery, with this grade ({key}): to compare other shots with it and match them", key = keys::said(Cmd::GalleryCapture))).clicked() {
                st.gallery_requests.push(crate::gallery::GalleryRequest::Capture);
                st.show_tab(crate::dock::Tab::Gallery);
            }
            if theme::tool(ui, icons::BEAT, keys::with_key(tr!("Waveform, parade, vectorscope, histogram"), Cmd::ShowScopes)).clicked() {
                st.show_tab(crate::dock::Tab::Scopes);
            }
        });
        let selected: Vec<_> = st.selection.iter().copied().filter(|id| edit::video_event(&st.doc.project, *id).is_some()).collect();
        if let Some(clip) = st.grade_clipboard.clone().filter(|_| selected.len() > 1)
            && ui.button(icons::with(icons::PASTE, trn!("Paste on {n} clip", "Paste on the {n} clips", selected.len()))).clicked()
        {
            st.doc.edit(n_("Paste grade"), |p| {
                for id in &selected {
                    if let Some(e) = edit::video_event_mut(p, *id) {
                        e.grade = Some(clip.clone());
                    }
                }
            });
            st.status = trn!("Grade pasted on {n} clip.", "Grade pasted on {n} clips.", selected.len());
        }

        // Layers.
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

        // Input (primary correction only: a layer reads the already interpreted image).
        let space = if g.input == ColorSpace::Auto { tr!("Automatic ({space})", space = g.input.resolve(detected).short()) } else { g.input.label().to_owned() };
        if layer.is_none()
            && theme::fold(ui, "color source", tr!("Source"), Some(&space), false) {
                theme::grid(ui, "couleur_source", |ui| {
                    theme::name(ui, tr!("Color space")).on_hover_text(tr!("How to read the source: standard video, HDR, or your camera's log"));
                    theme::combo("couleur_espace").selected_text(&space).width(200.0).show_ui(ui, |ui| {
                        for cs in ColorSpace::ALL {
                            if ui.selectable_value(&mut g.input, cs, cs.label()).changed() {
                                live = Some(n_("Source color space"));
                            }
                        }
                    });
                    ui.end_row();
                    theme::name(ui, tr!("Rendering")).on_hover_text(tr!("Filmic: highlights of a log or HDR source are rolled off instead of clipped"));
                    theme::combo("couleur_rendu").selected_text(g.rendering.label()).width(200.0).show_ui(ui, |ui| {
                        for r in Rendering::ALL {
                            if ui.selectable_value(&mut g.rendering, r, r.label()).changed() {
                                live = Some(n_("Source rendering"));
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("");
                    if ui.checkbox(&mut g.data_levels, tr!("Raw levels (0-1023)")).on_hover_text(tr!("Check this if the log image looks washed out or too harsh: the file is read with “data” levels")).changed() {
                        live = Some(n_("Source levels"));
                    }
                    ui.end_row();
                });
            }
        // The settings that follow are those of the chosen layer, or of the primary.
        let c: &mut Grade = match layer {
            Some(i) => &mut g.layers[i].correction,
            None => &mut g,
        };

        // Wheels.
        let kinds = [
            (false, rveg_core::i18n::trc("wheels", "Primary"), tr!("Lift (blacks), gamma (midtones), gain (whites), offset (everything)")),
            (true, tr!("Log"), tr!("Shadows, midtones and highlights, over adjustable ranges")),
        ];
        let log = &mut self.log_wheels;
        if theme::fold_with(ui, "wheels", tr!("Wheels"), true, theme::choice_width(ui, &kinds), |ui| _ = theme::choice(ui, log, &kinds)) {
            // All four side by side, or two by two in a narrow panel.
            let across = if ui.available_width() >= 420.0 { 4 } else { 2 };
            let gap = 12.0;
            let size = ((ui.available_width() - gap * (across - 1) as f32) / across as f32).floor().clamp(90.0, 150.0);
            let wheels: [(&str, &str, &str, &mut Envelope<Wheel>); 4] = if self.log_wheels {
                [
                    ("ombres", tr!("Shadows"), tr!("Only the shadows (below the low range)"), &mut c.shadows),
                    ("moyens", tr!("Midtones"), tr!("Between the two ranges"), &mut c.midtones),
                    ("hautes", tr!("Highlights"), tr!("Above the high range"), &mut c.highlights),
                    ("offset", rveg_core::i18n::trc("color wheel", "Offset"), tr!("The whole image, in log (like exposure and tint combined)"), &mut c.offset),
                ]
            } else {
                [
                    ("lift", tr!("Lift"), tr!("The blacks (white doesn't move)"), &mut c.lift),
                    ("gamma", tr!("Gamma"), tr!("The midtones (black and white don't move)"), &mut c.gamma),
                    ("gain", tr!("Gain"), tr!("The whites (black doesn't move)"), &mut c.gain),
                    ("offset", rveg_core::i18n::trc("color wheel", "Offset"), tr!("The whole image, in log (like exposure and tint combined)"), &mut c.offset),
                ]
            };
            let mut wheels = wheels.into_iter();
            for _ in 0..4 / across {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (_, label, tip, env) in wheels.by_ref().take(across) {
                        if wheel_ui(ui, label, tip, env, t, rate, size) {
                            live = Some(n_("Color wheels"));
                        }
                    }
                });
                ui.add_space(2.0);
            }
            if self.log_wheels {
                for (name, value, range) in [(tr!("Low range"), &mut c.low_range, 0.1..=0.5), (tr!("High range"), &mut c.high_range, 0.35..=0.75)] {
                    if theme::row(ui, name, "", |ui| slider(ui, value, range, 2).changed()) {
                        live = Some(n_("Log wheel ranges"));
                    }
                }
            }
        }

        // Settings.
        if theme::fold(ui, "color settings", tr!("Settings"), None, true) {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                let rows: [Row; 4] = [
                    (tr!("Exposure"), tr!("In stops, on real light (before rendering)"), &mut c.exposure, -4.0..=4.0, 0.0, 2),
                    (tr!("Temperature"), tr!("Warm (+) or cool (−). The eyedropper sets it from a gray"), &mut c.temperature, -2.0..=2.0, 0.0, 2),
                    (tr!("Tint"), tr!("Magenta (+) or green (−)"), &mut c.tint, -2.0..=2.0, 0.0, 2),
                    (tr!("Contrast"), tr!("Around the pivot"), &mut c.contrast, 0.0..=2.0, 1.0, 2),
                ];
                for (label, tip, env, range, neutral, digits) in rows {
                    if float_row(ui, label, tip, env, range, neutral, t, rate, digits) {
                        live = Some(n_("Color setting"));
                    }
                }
                let rows: [Row; 4] = [
                    (tr!("Pivot"), tr!("The level contrast doesn't move (0.41 = 18% gray)"), &mut c.pivot, 0.2..=0.65, color::GREY_CCT, 3),
                    (tr!("Saturation"), tr!("0 = black and white; luminance is preserved"), &mut c.saturation, 0.0..=2.0, 1.0, 2),
                    (tr!("Vibrance"), tr!("Saturates mostly the dull colors (skin tones stay natural)"), &mut c.vibrance, -1.0..=1.0, 0.0, 2),
                    (tr!("Intensity"), tr!("Mix with the original image (layers included)"), &mut c.intensity, 0.0..=1.0, 1.0, 2),
                ];
                for (label, tip, env, range, neutral, digits) in rows {
                    // A layer is dosed by its opacity.
                    if layer.is_some() && label == tr!("Intensity") {
                        continue;
                    }
                    if float_row(ui, label, tip, env, range, neutral, t, rate, digits) {
                        live = Some(n_("Color setting"));
                    }
                }
            });
            ui.horizontal(|ui| {
                let on = st.pick == Some(Pick::WhiteBalance);
                if theme::switch(ui, icons::PIPETTE, tr!("Eyedropper: white balance"), on).on_hover_text(tr!("Then click in the preview on something that should be gray or white")).clicked() {
                    st.pick = if on { None } else { Some(Pick::WhiteBalance) };
                }
            });
        }

        // Curves.
        if theme::fold(ui, "color curves", tr!("Curves"), None, true) {
            ui.horizontal(|ui| {
                theme::combo("couleur_courbe").selected_text(self.curve.label()).show_ui(ui, |ui| {
                    for k in CurveKind::ALL {
                        let used = !k.points(&c.curves).is_empty();
                        ui.selectable_value(&mut self.curve, k, if used { format!("{} ●", k.label()) } else { k.label().to_owned() });
                    }
                });
            });
            if curve_ui(ui, self.curve, self.curve.points_mut(&mut c.curves)) {
                live = Some(n_("Curve"));
            }
            theme::flow(ui, |ui| {
                if ui.add_enabled(!self.curve.points(&c.curves).is_empty(), egui::Button::new(tr!("Neutral curve"))).clicked() {
                    self.curve.points_mut(&mut c.curves).clear();
                    live = Some(n_("Neutral curve"));
                }
                if !self.curve.is_tone() {
                    let on = st.pick == Some(Pick::Curve(self.curve));
                    if theme::switch(ui, icons::PIPETTE, tr!("Pick from the preview"), on).on_hover_text(tr!("Click a color in the preview: three points are placed on its hue; drag the middle one")).clicked() {
                        st.pick = if on { None } else { Some(Pick::Curve(self.curve)) };
                    }
                }
            });
        }
        if let Some(pick) = st.pick {
            let text = match pick {
                Pick::WhiteBalance => tr!("Click a gray or a white in the preview."),
                Pick::Curve(_) => tr!("Click the color to change in the preview."),
                Pick::Qualifier { extend: false } => tr!("Click the color to isolate in the preview."),
                Pick::Qualifier { extend: true } => tr!("Click a shade to add in the preview."),
                Pick::FxColor { .. } => tr!("Click the color to take in the preview."),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(icons::with(icons::PIPETTE, text)).color(theme::MARK));
                if ui.button(tr!("Cancel")).clicked() {
                    st.pick = None;
                }
            });
        }

        if layer.is_none() && theme::fold(ui, "LUT", "LUT", None, true) {
            let mut remove = false;
            match &mut g.lut {
                None => {
                    if ui.button(tr!("Load a .cube LUT…")).on_hover_text(tr!("Camera LUT (log → Rec.709) or creative look")).clicked() {
                        if let Some(path) = crate::outside::pick_file(rfd::FileDialog::new().add_filter("LUT", &["cube", "CUBE"])) {
                            match color::load_cube(&path) {
                                Ok(l) => {
                                    let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                                    st.status = if l.three_d { tr!("LUT loaded: {name} ({size}³)", name = name, size = l.size) } else { tr!("LUT loaded: {name} ({size}, 1D)", name = name, size = l.size) };
                                    g.lut = Some(LutRef { path: project_relative(st, path), intensity: Envelope::constant(1.0), stage: LutStage::Output });
                                    live = Some(n_("Load LUT"));
                                }
                                Err(e) => st.status = tr!("Unreadable LUT: {error}", error = e),
                            }
                        }
                    }
                }
                Some(l) => {
                    let file = st.rt.resolve(std::path::Path::new(&l.path));
                    let name = file.file_name().map_or(l.path.clone(), |n| n.to_string_lossy().into_owned());
                    match color::load_cube(&file) {
                        Ok(lut) => ui.label(format!("{name} · {}{}", lut.size, if lut.three_d { "³" } else { " (1D)" })),
                        Err(e) => ui.label(theme::warning(tr!("{name}: {error}", name = name, error = e))),
                    };
                    if theme::choice(ui, &mut l.stage, &[(LutStage::Source, tr!("Before grading"), tr!("Camera LUT: then set the color space to Rec.709")), (LutStage::Output, tr!("After (look)"), "")]) {
                        live = Some(n_("LUT position"));
                    }
                    if float_row(ui, tr!("Intensity"), tr!("LUT amount"), &mut l.intensity, 0.0..=1.0, 1.0, t, rate, 2) {
                        live = Some(n_("LUT intensity"));
                    }
                    remove = ui.button(tr!("Remove LUT")).clicked();
                }
            }
            if remove {
                g.lut = None;
                live = Some(n_("Remove LUT"));
            }
            if ui.button(tr!("Export this grade as a LUT…")).on_hover_text(tr!("33³ 3D LUT (.cube): source → graded image, for other software or the camera")).clicked() {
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

/// Path saved in the project: relative to its folder when the file is in it.
fn project_relative(st: &State, path: PathBuf) -> String {
    match &st.rt.base_dir {
        Some(dir) => path.strip_prefix(dir).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string_lossy().into_owned()),
        None => path.to_string_lossy().into_owned(),
    }
}

fn export_lut(st: &mut State, g: &Grade, t: Time, detected: ColorSpace, name: &str) {
    let Some(path) = crate::outside::save_file(rfd::FileDialog::new().add_filter("LUT", &["cube"]).set_file_name(tr!("grade.cube")), "cube") else { return };
    // The LUT targets other software: in SDR, whatever the project's output.
    let mut lut = rveg_engine::grade_op(&st.rt, g, t, detected, None).bake(33);
    lut.title = format!("Rustyveg — {name}");
    st.status = match std::fs::write(&path, lut.to_cube()) {
        Ok(()) => tr!("LUT exported: {path}", path = path.display()),
        Err(e) => tr!("Couldn't export the LUT: {error}", error = e),
    };
}

/// Click in the preview during an eyedropper: `rgb` is the color seen at that spot.
pub fn picked(st: &mut State, pick: Pick, rgb: [f32; 3]) {
    if let Pick::FxColor { target, index, param } = pick {
        crate::fx_library::picked_color(st, target, index, param, rgb);
        return;
    }
    let Some(target) = color_target(st) else { return };
    let t = local_time(st, target);
    let detected = detected(st, target);
    let mut g = grade_of(&st.doc.project, target).cloned().unwrap_or_default();
    let tol = half_frame(st.doc.project.settings.frame_rate);
    // In a layer: the preview showed the image entering it.
    if let Some(i) = st.color_layer.checked_sub(1).filter(|i| *i < g.layers.len()) {
        let l = &mut g.layers[i];
        if let Pick::Curve(kind) = pick {
            st.status = curve_pick(&mut l.correction, kind, rgb);
            commit(st, target, n_("Curve point (preview)"), g);
            return;
        }
        match layers_ui::picked_in_layer(l, pick, rgb, t, tol) {
            Some(text) => {
                st.status = text;
                let label = if matches!(pick, Pick::Qualifier { .. }) { n_("Qualifier (eyedropper)") } else { n_("White balance (eyedropper)") };
                commit(st, target, label, g);
            }
            None => st.status = tr!("Eyedropper: click a gray or a white, not black.").into(),
        }
        return;
    }
    match pick {
        Pick::Qualifier { extend } => {
            // From the primary: a secondary layer is created.
            let mut l = rveg_video::secondary::Layer::default();
            if let Some(text) = layers_ui::picked_in_layer(&mut l, Pick::Qualifier { extend }, rgb, t, tol) {
                st.status = text;
            }
            g.layers.push(l);
            st.color_layer = g.layers.len();
            commit(st, target, n_("Qualifier (eyedropper)"), g);
        }
        Pick::WhiteBalance => {
            // We recover the source's color under this grade, then the balance that makes it
            // neutral (exact for the clip's grade; approximate if others add up).
            let op = rveg_engine::grade_op(&st.rt, &g, t, detected, st.doc.project.settings.hdr.as_ref());
            let src = op.invert(rgb).unwrap_or(rgb);
            let Some((temp, tint)) = color::neutralize(op.input_linear(src)) else {
                st.status = tr!("Eyedropper: click a gray or a white, not black.").into();
                return;
            };
            let (temp, tint) = (temp.clamp(-2.0, 2.0), tint.clamp(-2.0, 2.0));
            set_at(&mut g.temperature, t, tol, temp);
            set_at(&mut g.tint, t, tol, tint);
            st.status = tr!("White balance: temperature {temperature}, tint {tint}", temperature = format!("{temp:+.2}"), tint = format!("{tint:+.2}"));
            commit(st, target, n_("White balance (eyedropper)"), g);
        }
        Pick::Curve(kind) => {
            st.status = curve_pick(&mut g, kind, rgb);
            commit(st, target, n_("Curve point (preview)"), g);
        }
        Pick::FxColor { .. } => {}
    }
}

/// Points placed on curve `kind` at color `rgb`; returns the status message.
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
    // A point on the color, and two neighbors that hold the rest of the curve.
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
        tr!("Points placed on hue {hue}°: drag the middle one in the “{curve}” curve.", hue = format!("{:.0}", h * 360.0), curve = kind.label())
    } else {
        tr!("Point placed at {value}%: drag it in the “{curve}” curve.", value = format!("{:.0}", x * 100.0), curve = kind.label())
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

/// Grading settings as text (`exposure=1,saturation=1.4,input=slog3`), for automatic captures:
/// applied to the Color panel's target. `layer=sec|zone|…` adds a layer:
/// the following settings are its own (`hue=`, `huew=` in degrees, `blur=`, `parallel=1`,
/// `opacity=`, `win=ellipse|rect|poly|grad` then `wx=`, `wy=`, `ww=`, `wh=`, `wangle=`, `wsoft=`).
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
    commit(st, target, n_("Grade (script)"), g);
}
