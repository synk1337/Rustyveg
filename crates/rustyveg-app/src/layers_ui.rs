//! Correction layers of the Color panel: the stack (primary on top), a layer's panel
//! (opacity, serial / parallel, mask view), the HSL qualifier and the windows, which
//! can also be placed with the mouse in the preview. The computation is in `rveg_video::secondary`.

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{FrameRate, Time, tr, trn};
use rveg_engine::{GradeSlot, Id, edit};
use rveg_video::CropRect;
use rveg_video::color::{ColorSpace, Grade};
use rveg_video::secondary::{Layer, MaskStyle, MaskView, Qualifier, Window, WindowKind, WindowShape};

use crate::app::{FxTarget, State};
use crate::color_ui::{LABEL_W, Pick, color_target, float_row, grade_of, key_buttons, local_time, slider, slot};
use crate::inspector::{half_frame, set_at};
use crate::tracker::{TrackRequest, TrackTarget, WindowHost};

const HEAD: Color32 = Color32::from_rgb(150, 170, 220);
const WINDOW_LINE: Color32 = Color32::from_rgb(235, 235, 240);
const WINDOW_SELECTED: Color32 = Color32::from_rgb(255, 205, 90);

/// Displayed name of a layer.
pub fn layer_name(l: &Layer, i: usize) -> String {
    // A look keeps its English name in the project: shown in the current language.
    if let Some(name) = rveg_video::looks::display_name(l) {
        return name;
    }
    if !l.name.trim().is_empty() {
        return l.name.clone();
    }
    if l.qualifier.is_some() {
        tr!("Secondary {number}", number = i + 1)
    } else if !l.windows.is_empty() {
        tr!("Area {number}", number = i + 1)
    } else {
        tr!("Layer {number}", number = i + 1)
    }
}

/// Stack of layers, the primary on top; `st.color_layer` is the one being adjusted (0 = primary).
/// Returns the label of a modification.
pub fn stack(ui: &mut egui::Ui, st: &mut State, g: &mut Grade, t: Time, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    st.color_layer = st.color_layer.min(g.layers.len());
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(tr!("Layers")).strong().color(HEAD));
        ui.label(RichText::new(tr!("top to bottom")).color(Color32::GRAY).size(11.0));
    });
    let sel = st.color_layer;
    if ui.selectable_label(sel == 0, tr!("Primary")).on_hover_text(tr!("The base correction: source, wheels, settings, curves, LUT")).clicked() {
        st.color_layer = 0;
        st.color_window = None;
    }
    let n = g.layers.len();
    // (layer, move): −1 up, +1 down, 0 delete.
    let mut action: Option<(usize, i32)> = None;
    for (i, l) in g.layers.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if ui.checkbox(&mut l.enabled, "").on_hover_text(tr!("Enable layer")).changed() {
                changed = Some(n_("Enable layer"));
            }
            let mut marks = String::new();
            if l.qualifier.is_some() {
                marks.push_str(" 🎨");
            }
            if !l.windows.is_empty() {
                marks.push_str(" ⭕");
            }
            let mode = if l.parallel && i > 0 { "‖ " } else { "" };
            let text = RichText::new(format!("{mode}{}{marks}", layer_name(l, i)));
            let text = if l.enabled { text } else { text.color(Color32::GRAY) };
            if ui.selectable_label(sel == i + 1, text).on_hover_text(tr!("Adjust this layer")).clicked() {
                st.color_layer = i + 1;
                st.color_window = None;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("✕").on_hover_text(tr!("Delete layer")).clicked() {
                    action = Some((i, 0));
                }
                if ui.add_enabled(i + 1 < n, egui::Button::new("↓").small()).on_hover_text(tr!("Move down (applied later)")).clicked() {
                    action = Some((i, 1));
                }
                if ui.add_enabled(i > 0, egui::Button::new("↑").small()).on_hover_text(tr!("Move up (applied earlier)")).clicked() {
                    action = Some((i, -1));
                }
                let mut v = l.opacity.value_at(t);
                ui.spacing_mut().slider_width = 46.0;
                let r = ui.add(egui::Slider::new(&mut v, 0.0..=1.0).show_value(false)).on_hover_text(tr!("Opacity: {value}%", value = format!("{:.0}", v * 100.0)));
                if r.changed() {
                    set_at(&mut l.opacity, t, half_frame(rate), v);
                    changed = Some(n_("Layer opacity"));
                }
            });
        });
    }
    if let Some((i, d)) = action {
        match d {
            0 => {
                g.layers.remove(i);
                st.color_layer = st.color_layer.min(g.layers.len());
                if st.color_layer > i {
                    st.color_layer -= 1;
                }
                changed = Some(n_("Delete layer"));
            }
            d => {
                let j = (i as i32 + d) as usize;
                g.layers.swap(i, j);
                if st.color_layer == i + 1 {
                    st.color_layer = j + 1;
                } else if st.color_layer == j + 1 {
                    st.color_layer = i + 1;
                }
                changed = Some(n_("Move layer"));
            }
        }
        st.color_window = None;
    }
    ui.horizontal_wrapped(|ui| {
        let mut add = |st: &mut State, layer: Layer| {
            g.layers.push(layer);
            st.color_layer = g.layers.len();
            st.color_window = None;
            changed = Some(n_("Add layer"));
        };
        if ui.button(tr!("+ Layer")).on_hover_text(tr!("One more correction over the whole frame")).clicked() {
            add(st, Layer::default());
        }
        if ui.button(tr!("+ Secondary")).on_hover_text(tr!("Correct a single color (skin, sky): then click it in the preview")).clicked() {
            add(st, Layer { qualifier: Some(Qualifier::default()), ..Layer::default() });
            st.pick = Some(Pick::Qualifier { extend: false });
            st.status = tr!("Click the color to isolate in the preview (the preview shows the image entering the layer).").into();
        }
        if ui.button(tr!("+ Area")).on_hover_text(tr!("Correct an area of the frame: a soft ellipse to place in the preview")).clicked() {
            add(st, Layer { windows: vec![Window::new(WindowKind::Ellipse)], ..Layer::default() });
            st.color_window = Some(0);
        }
    });
    changed
}

/// Settings of a layer (name, mode, opacity, mask, qualifier, windows).
pub fn layer_panel(ui: &mut egui::Ui, st: &mut State, l: &mut Layer, index: usize, t: Time, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    ui.add_space(6.0);
    ui.label(RichText::new(tr!("Layer: {name}", name = layer_name(l, index))).strong().color(HEAD));
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(tr!("Name"));
        });
        let hint = layer_name(&Layer { name: String::new(), ..l.clone() }, index);
        if ui.add(egui::TextEdit::singleline(&mut l.name).hint_text(hint).desired_width(ui.available_width() - 8.0)).changed() {
            changed = Some(n_("Rename layer"));
        }
    });
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(tr!("Mode")).on_hover_text(tr!("What the layer reads"));
        });
        ui.add_enabled_ui(index > 0, |ui| {
            if ui.selectable_value(&mut l.parallel, false, tr!("Serial")).on_hover_text(tr!("The layer corrects the image already corrected by the layer above")).changed() {
                changed = Some(n_("Layer mode"));
            }
            if ui.selectable_value(&mut l.parallel, true, tr!("‖ Parallel")).on_hover_text(tr!("The layer reads the same image as the layer above and their corrections add up: two isolated colors don't get in each other's way")).changed() {
                changed = Some(n_("Layer mode"));
            }
        });
    });
    if float_row(ui, tr!("Opacity"), tr!("Layer strength"), &mut l.opacity, 0.0..=1.0, 1.0, t, rate, 2) {
        changed = Some(n_("Layer opacity"));
    }
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(tr!("Mask")).on_hover_text(tr!("Show in the preview what the layer affects"));
        });
        for (style, text, tip) in [
            (None, tr!("Hidden"), tr!("The corrected image")),
            (Some(MaskStyle::Highlight), tr!("Highlight"), tr!("The selected area in color, the rest in gray")),
            (Some(MaskStyle::Matte), tr!("B&W"), tr!("The mask itself, in black and white: white = corrected")),
        ] {
            if ui.selectable_label(st.mask_style == style, text).on_hover_text(tip).clicked() {
                st.mask_style = style;
            }
        }
    });

    // Qualifier.
    ui.add_space(6.0);
    match &mut l.qualifier {
        None => {
            if ui.button(tr!("+ Qualifier: isolate a color")).clicked() {
                l.qualifier = Some(Qualifier::default());
                st.pick = Some(Pick::Qualifier { extend: false });
                changed = Some(n_("Add qualifier"));
            }
        }
        Some(q) => {
            let mut remove = false;
            if let Some(c) = qualifier_ui(ui, st, q, &mut remove) {
                changed = Some(c);
            }
            if remove {
                l.qualifier = None;
                changed = Some(n_("Remove qualifier"));
            }
        }
    }

    // Windows.
    ui.add_space(6.0);
    if let Some(c) = windows_ui(ui, st, &mut l.windows, index, t, rate) {
        changed = Some(c);
    }
    ui.add_space(4.0);
    ui.label(RichText::new(tr!("The layer's correction is set below (wheels, settings, curves).")).color(Color32::GRAY).size(11.0));
    changed
}

/// Row of a simple (non-animated) setting: name, slider; double-click = `neutral`.
fn plain_row(ui: &mut egui::Ui, label: &str, tip: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, neutral: f32, digits: usize) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(label).on_hover_text(format!("{tip}\n{}", tr!("Double-click: neutral value")));
        });
        ui.spacing_mut().slider_width = (ui.available_width() - 70.0).max(50.0);
        let r = ui.add(slider(v, range, digits));
        if r.double_clicked() {
            *v = neutral;
            changed = true;
        } else if r.changed() {
            changed = true;
        }
    });
    changed
}

#[derive(Clone, Copy, PartialEq)]
enum Band {
    Hue,
    Sat,
    Lum,
}

#[derive(Clone, Copy, PartialEq)]
enum BandGrab {
    Low,
    High,
    Middle,
}

fn hue_color(h: f32) -> Color32 {
    let h = h.rem_euclid(1.0) * 6.0;
    let f = |n: f32| {
        let k = (n + h) % 6.0;
        1.0 - k.min(4.0 - k).clamp(0.0, 1.0)
    };
    Color32::from_rgb((f(5.0) * 235.0) as u8, (f(3.0) * 235.0) as u8, (f(1.0) * 235.0) as u8)
}

/// Range bar: the background shows what is being chosen (spectrum, saturation, luminance),
/// what is outside the range is darkened. Dragging an edge moves it; dragging the inside moves
/// the whole range. `lo` and `hi` may go outside 0..1 for hue (it wraps around).
fn range_bar(ui: &mut egui::Ui, band: Band, lo: &mut f32, hi: &mut f32, soft: f32, active: bool) -> bool {
    let width = (ui.available_width() - 64.0).max(60.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 16.0), Sense::click_and_drag());
    let painter = ui.painter_at(rect.expand(2.0));
    let strips = 72;
    let weight = |x: f32| -> f32 {
        let soft = soft.max(1e-3);
        if band == Band::Hue {
            let c = (*lo + *hi) * 0.5;
            let half = (*hi - *lo) * 0.5;
            if half >= 0.5 {
                return 1.0;
            }
            let d = (x - c).rem_euclid(1.0);
            let d = d.min(1.0 - d);
            1.0 - ((d - half) / soft).clamp(0.0, 1.0)
        } else {
            let low = if *lo <= 0.0 { 1.0 } else { ((x - (*lo - soft)) / soft).clamp(0.0, 1.0) };
            let high = if *hi >= 1.0 { 1.0 } else { 1.0 - ((x - *hi) / soft).clamp(0.0, 1.0) };
            low * high
        }
    };
    for k in 0..strips {
        let x = (k as f32 + 0.5) / strips as f32;
        let col = match band {
            Band::Hue => hue_color(x),
            Band::Sat => {
                let v = |c: f32| ((0.5 + (c - 0.5) * x) * 235.0) as u8;
                Color32::from_rgb(v(0.95), v(0.35), v(0.3))
            }
            Band::Lum => Color32::from_gray((x * 240.0) as u8 + 8),
        };
        let x0 = rect.left() + rect.width() * k as f32 / strips as f32;
        let x1 = rect.left() + rect.width() * (k + 1) as f32 / strips as f32;
        let r = Rect::from_min_max(pos2(x0, rect.top()), pos2(x1 + 0.5, rect.bottom()));
        painter.rect_filled(r, 0.0, col);
        let dim = if active { (1.0 - weight(x)) * 0.78 } else { 0.6 };
        painter.rect_filled(r, 0.0, Color32::from_black_alpha((dim * 255.0) as u8));
    }
    let at = |v: f32| rect.left() + rect.width() * if band == Band::Hue { v.rem_euclid(1.0) } else { v.clamp(0.0, 1.0) };
    if active {
        for v in [*lo, *hi] {
            let x = at(v);
            painter.line_segment([pos2(x, rect.top() - 1.0), pos2(x, rect.bottom() + 1.0)], Stroke::new(2.0, Color32::WHITE));
        }
    }
    painter.rect_stroke(rect, 2.0, Stroke::new(1.0, Color32::from_gray(70)), egui::StrokeKind::Outside);
    if !active {
        return false;
    }
    let id = resp.id.with("prise");
    let mut grab: Option<BandGrab> = ui.data(|d| d.get_temp::<Option<BandGrab>>(id)).flatten();
    if resp.drag_started() {
        if let Some(q) = ui.input(|i| i.pointer.press_origin()) {
            let near = |v: f32| (at(v) - q.x).abs() < 7.0;
            grab = Some(if near(*lo) && !near(*hi) {
                BandGrab::Low
            } else if near(*hi) && !near(*lo) {
                BandGrab::High
            } else if near(*lo) {
                // The two edges touch: spread them on the side we are pulling toward.
                if q.x < at(*lo) { BandGrab::Low } else { BandGrab::High }
            } else {
                BandGrab::Middle
            });
        }
    }
    let mut changed = false;
    if resp.dragged() {
        if let Some(g) = grab {
            let d = resp.drag_delta().x / rect.width();
            if d != 0.0 {
                match g {
                    BandGrab::Low => *lo = (*lo + d).min(*hi - 0.01),
                    BandGrab::High => *hi = (*hi + d).max(*lo + 0.01),
                    BandGrab::Middle => {
                        *lo += d;
                        *hi += d;
                    }
                }
                if band != Band::Hue {
                    let w = *hi - *lo;
                    if g == BandGrab::Middle {
                        let shift = (-*lo).max(0.0) - (*hi - 1.0).max(0.0);
                        *lo += shift;
                        *hi += shift;
                    }
                    *lo = lo.clamp(0.0, 1.0);
                    *hi = hi.clamp(0.0, 1.0);
                    if *hi - *lo < 0.01 {
                        *hi = (*lo + w.max(0.01)).min(1.0);
                    }
                } else {
                    *hi = hi.min(*lo + 1.0);
                }
                changed = true;
            }
        }
    }
    if resp.drag_stopped() {
        grab = None;
    }
    ui.data_mut(|d| d.insert_temp(id, grab));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    changed
}

/// A qualifier row: checkbox, name, range bar, softness.
#[allow(clippy::too_many_arguments)]
fn band_row(ui: &mut egui::Ui, band: Band, label: &str, tip: &str, used: &mut bool, lo: &mut f32, hi: &mut f32, soft: &mut f32) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            changed |= ui.checkbox(used, label).on_hover_text(tip).changed();
        });
        changed |= range_bar(ui, band, lo, hi, *soft, *used);
        ui.spacing_mut().slider_width = 40.0;
        let max = if band == Band::Hue { 0.25 } else { 0.4 };
        let r = ui.add_enabled(*used, egui::Slider::new(soft, 0.0..=max).show_value(false)).on_hover_text(format!("{}\n{}", tr!("Edge softness: {value}", value = format!("{:.2}", soft)), tr!("Double-click: default value")));
        if r.double_clicked() {
            *soft = if band == Band::Hue { 0.06 } else { 0.08 };
            changed = true;
        } else if r.changed() {
            changed = true;
        }
    });
    changed
}

fn qualifier_ui(ui: &mut egui::Ui, st: &mut State, q: &mut Qualifier, remove: &mut bool) -> Option<&'static str> {
    let mut changed = None;
    ui.horizontal(|ui| {
        if ui.checkbox(&mut q.enabled, RichText::new(tr!("Qualifier")).strong().color(HEAD)).on_hover_text(tr!("Isolate a color: hue, saturation, luminance")).changed() {
            changed = Some(n_("Enable qualifier"));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("✕").on_hover_text(tr!("Remove qualifier")).clicked() {
                *remove = true;
            }
        });
    });
    ui.horizontal_wrapped(|ui| {
        for (extend, text, tip) in [(false, tr!("Eyedropper"), tr!("Click the color to isolate in the preview")), (true, tr!("+ Extend"), tr!("Click another shade to add to the selection"))] {
            let on = st.pick == Some(Pick::Qualifier { extend });
            if ui.selectable_label(on, text).on_hover_text(tip).clicked() {
                st.pick = if on { None } else { Some(Pick::Qualifier { extend }) };
            }
        }
        if ui.checkbox(&mut q.invert, tr!("Invert")).on_hover_text(tr!("Everything but the chosen color")).changed() {
            changed = Some(n_("Invert qualifier"));
        }
    });
    let (mut lo, mut hi) = (q.hue_center - q.hue_width * 0.5, q.hue_center + q.hue_width * 0.5);
    if band_row(ui, Band::Hue, tr!("Hue"), tr!("Hue range (it wraps around the circle)"), &mut q.use_hue, &mut lo, &mut hi, &mut q.hue_soft) {
        q.hue_width = (hi - lo).clamp(0.01, 1.0);
        q.hue_center = ((lo + hi) * 0.5).rem_euclid(1.0);
        changed = Some(n_("Qualifier"));
    }
    if band_row(ui, Band::Sat, tr!("Saturation"), tr!("Saturation range (left: grays)"), &mut q.use_sat, &mut q.sat_low, &mut q.sat_high, &mut q.sat_soft) {
        changed = Some(n_("Qualifier"));
    }
    if band_row(ui, Band::Lum, tr!("Luminance"), tr!("Luminance range (left: blacks)"), &mut q.use_lum, &mut q.lum_low, &mut q.lum_high, &mut q.lum_soft) {
        changed = Some(n_("Qualifier"));
    }
    egui::CollapsingHeader::new(tr!("Mask refinement")).id_salt("affinage_masque").default_open(false).show(ui, |ui| {
        let rows: [(&str, &str, &mut f32, std::ops::RangeInclusive<f32>, usize); 3] = [
            (tr!("Blur"), tr!("Softens the mask (radius in % of the frame height)"), &mut q.blur, 0.0..=10.0, 1),
            (tr!("Clean blacks"), tr!("Removes isolated specks picked by mistake"), &mut q.clean_black, 0.0..=0.5, 2),
            (tr!("Clean whites"), tr!("Fills small holes in the selected area"), &mut q.clean_white, 0.0..=0.5, 2),
        ];
        for (label, tip, v, range, digits) in rows {
            if plain_row(ui, label, tip, v, range, 0.0, digits) {
                changed = Some(n_("Mask refinement"));
            }
        }
    });
    changed
}

/// What a list of windows needs beyond the windows: the chosen one, the tracking, and the clip
/// and place of the windows to track them (otherwise why they can't be).
pub(crate) struct WindowsCx<'a> {
    pub selected: &'a mut Option<usize>,
    /// Without a choice, the first window counts as chosen (a layer's windows); otherwise none is
    /// (an effect's mask, until it is clicked).
    pub first_by_default: bool,
    pub tracking: &'a mut crate::tracker::Tracking,
    pub track: Result<(Id, WindowHost, Time), String>,
    /// The windows of an effect's mask (texts).
    pub effect: bool,
}

/// Adjusted window: the chosen one, otherwise the first (if `first_by_default`).
fn chosen(cx: &WindowsCx, n: usize) -> Option<usize> {
    cx.selected.filter(|i| *i < n).or((cx.first_by_default && n > 0).then_some(0))
}

fn windows_ui(ui: &mut egui::Ui, st: &mut State, windows: &mut Vec<Window>, layer: usize, t: Time, rate: FrameRate) -> Option<&'static str> {
    let track = match color_target(st) {
        Some(FxTarget::Event(event)) => Ok((event, WindowHost::Layer(layer), edit::video_event(&st.doc.project, event).map_or(Time::ZERO, |e| e.start))),
        _ => Err(tr!("Motion tracking: on the color grade of a clip.").to_owned()),
    };
    let mut cx = WindowsCx { selected: &mut st.color_window, first_by_default: true, tracking: &mut st.tracking, track, effect: false };
    windows_list(ui, &mut cx, windows, t, rate)
}

/// The windows: add, enable, choose, invert, animate, delete; the chosen one's settings and
/// tracking.
pub(crate) fn windows_list(ui: &mut egui::Ui, cx: &mut WindowsCx, windows: &mut Vec<Window>, t: Time, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    // An effect's mask has its own folding header.
    if !cx.effect {
        ui.label(RichText::new(tr!("Windows")).strong().color(HEAD)).on_hover_text(tr!("Limit the correction to an area; several windows add up"));
    }
    ui.horizontal_wrapped(|ui| {
        for kind in WindowKind::ALL {
            let tip = match (kind, cx.effect) {
                (WindowKind::Ellipse, false) => tr!("A face, an object: the inside is corrected"),
                (WindowKind::Ellipse, true) => tr!("A face, a license plate: the effect inside only (blur, pixelate…)"),
                (WindowKind::Rectangle, _) => tr!("A strip, a frame"),
                (WindowKind::Polygon, _) => tr!("A free shape: drag its vertices in the preview"),
                (WindowKind::Gradient, false) => tr!("A sky, the ground: corrected on the arrow side, with a soft transition"),
                (WindowKind::Gradient, true) => tr!("One side of the frame, with a soft transition: the effect on the arrow side"),
            };
            if ui.button(format!("+ {}", kind.label())).on_hover_text(tip).clicked() {
                windows.push(Window::new(kind));
                *cx.selected = Some(windows.len() - 1);
                changed = Some(n_("Add window"));
            }
        }
    });
    let sel = chosen(cx, windows.len());
    let mut remove = None;
    let tol = half_frame(rate);
    for (i, w) in windows.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if ui.checkbox(&mut w.enabled, "").on_hover_text(tr!("Enable window")).changed() {
                changed = Some(n_("Enable window"));
            }
            if ui.selectable_label(sel == Some(i), format!("{} {}", w.kind.label(), i + 1)).on_hover_text(tr!("Adjust it (handles in the preview)")).clicked() {
                *cx.selected = Some(i);
            }
            if ui.checkbox(&mut w.invert, tr!("Invert")).on_hover_text(tr!("The outside of the window")).changed() {
                changed = Some(n_("Invert window"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("✕").on_hover_text(tr!("Delete window")).clicked() {
                    remove = Some(i);
                }
                if key_buttons(ui, &mut w.shape, t, rate) {
                    changed = Some(n_("Animate window"));
                }
            });
        });
        if sel == Some(i) {
            let mut s = w.shape.value_at(t);
            let before = s;
            let soft_max = if w.kind == WindowKind::Gradient { 2.0 } else { 0.6 };
            plain_row(ui, tr!("Softness"), tr!("Width of the soft edge (fraction of the frame height)"), &mut s.soft, 0.0..=soft_max, if w.kind == WindowKind::Gradient { 0.5 } else { 0.08 }, 2);
            egui::CollapsingHeader::new(tr!("Exact position")).id_salt(("fenetre_position", i)).default_open(false).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let field = |ui: &mut egui::Ui, label: &str, v: &mut f32, speed: f64, suffix: &str| {
                        ui.label(label);
                        ui.add(egui::DragValue::new(v).speed(speed).max_decimals(3).suffix(suffix));
                    };
                    field(ui, "X", &mut s.x, 0.005, "");
                    field(ui, "Y", &mut s.y, 0.005, "");
                    if w.kind != WindowKind::Gradient {
                        field(ui, tr!("W"), &mut s.width, 0.005, "");
                        field(ui, tr!("H"), &mut s.height, 0.005, "");
                    }
                    field(ui, tr!("Angle"), &mut s.angle, 0.5, "°");
                });
                ui.label(RichText::new(tr!("Unit: the frame height, from its center.")).color(Color32::GRAY).size(11.0));
            });
            s.width = s.width.max(0.01);
            s.height = s.height.max(0.01);
            s.soft = s.soft.max(0.0);
            if s != before {
                set_at(&mut w.shape, t, tol, s);
                changed = Some(n_("Adjust window"));
            }
            if let Some(c) = tracking_ui(ui, cx, w, i, rate) {
                changed = Some(c);
            }
        }
    }
    if let Some(i) = remove {
        windows.remove(i);
        *cx.selected = None;
        changed = Some(n_("Delete window"));
    }
    if !windows.is_empty() {
        ui.label(RichText::new(tr!("In the preview: drag the window or its handles (size, rotation); polygon: drag a vertex, double-click an edge = new vertex, right-click = remove it.")).color(Color32::GRAY).size(11.0));
    }
    changed
}

/// Motion tracking of window `i` (on a clip only).
fn tracking_ui(ui: &mut egui::Ui, cx: &mut WindowsCx, w: &mut Window, i: usize, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    let note = |ui: &mut egui::Ui, text: String| {
        ui.label(RichText::new(text).color(Color32::GRAY).size(11.0));
    };
    let (event, host, start) = match &cx.track {
        Ok(x) => *x,
        Err(why) => {
            note(ui, why.clone());
            return None;
        }
    };
    let target = TrackTarget { event, host, window: i };
    let tracking = &mut *cx.tracking;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(tr!("Tracking")).on_hover_text(tr!("The window follows what it surrounds (a face, an object): place it over it, then track it"));
        });
        if let Some((done, total)) = tracking.progress(target) {
            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            ui.add(egui::ProgressBar::new(frac).desired_width((ui.available_width() - 90.0).max(60.0)).text(trn!("{done} / {n} frame", "{done} / {n} frames", total, done = done)));
            if ui.button(tr!("■ Stop")).on_hover_text(tr!("Stop tracking (Esc): frames already tracked are kept")).clicked() {
                tracking.stop();
            }
            return;
        }
        let idle = !tracking.busy();
        ui.add_enabled_ui(idle, |ui| {
            for (forward, single, tip) in [
                (false, false, tr!("Track backward to the start of the clip (Esc stops)")),
                (false, true, tr!("Track one frame backward")),
                (true, true, tr!("Track one frame forward")),
                (true, false, tr!("Track forward to the end of the clip (Esc stops)")),
            ] {
                if track_button(ui, forward, single, tip) {
                    tracking.requests.push(TrackRequest { target, forward, single });
                }
            }
        });
    });
    ui.horizontal(|ui| {
        ui.add_space(LABEL_W + ui.spacing().item_spacing.x);
        ui.checkbox(&mut tracking.allow.scale, tr!("Size")).on_hover_text(tr!("Also track zoom: the object moves closer or farther away"));
        ui.checkbox(&mut tracking.allow.rotation, tr!("Rotation")).on_hover_text(tr!("Also track the rotation of the object"));
        if w.track.is_some() && ui.small_button(tr!("Clear tracking")).on_hover_text(tr!("The window goes back to its place, without the tracked motion")).clicked() {
            w.track = None;
            changed = Some(n_("Clear tracking"));
        }
    });
    match &w.track {
        Some(m) => {
            let keys = m.keys();
            let (a, b) = (keys[0].time, keys[keys.len() - 1].time);
            note(ui, trn!("Tracked from {from} to {to} ({n} frame). It stays adjustable: moving it shifts it on top of the tracking.", "Tracked from {from} to {to} ({n} frames). It stays adjustable: moving it shifts it on top of the tracking.", keys.len(), from = rate.timecode(start + a), to = rate.timecode(start + b)));
        }
        None => note(ui, tr!("Place the window over the object at the cursor, then track it forward or backward: it follows the object through the shot.").into()),
    }
    changed
}

/// Drawn tracking button (the text arrows come out as emoji): two triangles to go
/// to the clip's edge, a triangle and a bar for a single frame.
fn track_button(ui: &mut egui::Ui, forward: bool, single: bool, tip: &str) -> bool {
    let r = ui.add(egui::Button::new("").min_size(vec2(32.0, 20.0))).on_hover_text(tip);
    let color = if ui.is_enabled() { ui.style().interact(&r).fg_stroke.color } else { Color32::from_gray(90) };
    let (c, dir) = (r.rect.center(), if forward { 1.0 } else { -1.0 });
    let triangle = |x: f32| {
        let (tip, back) = (c.x + x + dir * 3.5, c.x + x - dir * 3.5);
        egui::Shape::convex_polygon(vec![pos2(back, c.y - 5.0), pos2(tip, c.y), pos2(back, c.y + 5.0)], color, Stroke::NONE)
    };
    let painter = ui.painter();
    if single {
        painter.add(triangle(-dir * 2.0));
        painter.line_segment([pos2(c.x + dir * 4.5, c.y - 5.0), pos2(c.x + dir * 4.5, c.y + 5.0)], Stroke::new(1.6, color));
    } else {
        painter.add(triangle(-dir * 3.5));
        painter.add(triangle(dir * 3.5));
    }
    r.clicked()
}

/// Adjusted window: the chosen one, otherwise the first.
fn selected_window(st: &State, n: usize) -> Option<usize> {
    st.color_window.filter(|i| *i < n).or((n > 0).then_some(0))
}

/// What the preview must show for the adjusted layer: its mask (or the image entering it,
/// during an eyedropper). `visible`: the Color panel is on screen.
pub fn mask_view(st: &State, visible: bool) -> Option<(GradeSlot, MaskView)> {
    if !visible || st.color_layer == 0 {
        return None;
    }
    let target = color_target(st)?;
    let g = grade_of(&st.doc.project, target)?;
    let layer = st.color_layer - 1;
    g.layers.get(layer)?;
    let style = if st.pick.is_some_and(|p| !matches!(p, Pick::FxColor { .. })) { MaskStyle::Input } else { st.mask_style? };
    let slot = match target {
        FxTarget::Event(id) => GradeSlot::Event(id),
        FxTarget::VideoTrack(id) => GradeSlot::Track(id),
        _ => GradeSlot::Output,
    };
    Some((slot, MaskView { layer, style }))
}

// ---------------------------------------------------------------------------------------------
// Windows in the preview

/// Mapping from the windows' coordinate frame (frame heights, from the center of the graded frame)
/// to the screen: an affine transform (Pan/Crop included for a clip).
#[derive(Clone, Copy)]
pub(crate) struct Map {
    o: Pos2,
    /// Columns: images of (1, 0) and (0, 1).
    a: Vec2,
    b: Vec2,
}

impl Map {
    pub(crate) fn screen(&self, p: [f32; 2]) -> Pos2 {
        self.o + self.a * p[0] + self.b * p[1]
    }

    /// Movement on screen → movement in the windows' coordinate frame.
    fn delta(&self, d: Vec2) -> [f32; 2] {
        let det = self.a.x * self.b.y - self.b.x * self.a.y;
        if det.abs() < 1e-9 {
            return [0.0, 0.0];
        }
        [(d.x * self.b.y - self.b.x * d.y) / det, (self.a.x * d.y - d.x * self.a.y) / det]
    }

    pub(crate) fn window(&self, p: Pos2) -> [f32; 2] {
        self.delta(p - self.o)
    }
}

/// Windows' coordinate frame of the target, in the preview's rectangle `img`.
pub(crate) fn frame_map(st: &State, target: FxTarget, img: Rect) -> Option<Map> {
    frame_map_in(st, target, img, true)
}

/// [`frame_map`]; `source`: for a clip, in its picture (before Pan/Crop), otherwise in the frame
/// (the effects after a framed one).
pub(crate) fn frame_map_in(st: &State, target: FxTarget, img: Rect, source: bool) -> Option<Map> {
    let p = &st.doc.project;
    let (w, h) = (p.settings.width as f64, p.settings.height as f64);
    let normalized: Box<dyn Fn(f64, f64) -> (f64, f64)> = match target {
        FxTarget::Event(id) if source => {
            let e = edit::video_event(p, id)?;
            let (sw, sh) = st.rt.video(e.media).size();
            let (sw, sh) = (sw as f64, sh as f64);
            let local = local_time(st, target);
            let (rect, stretch) = match &e.pan_crop {
                Some(pc) => (pc.frame.value_at(local), pc.stretch_to_fill),
                None => (CropRect::fit(sw as u32, sh as u32, w / h), false),
            };
            let (mut sx, mut sy) = (w / rect.width, h / rect.height);
            if !stretch {
                let k = sx.min(sy);
                (sx, sy) = (k, k);
            }
            let (sin, cos) = rect.rotation.to_radians().sin_cos();
            Box::new(move |u, v| {
                let (x, y) = (sw / 2.0 + u * sh - rect.center_x, sh / 2.0 + v * sh - rect.center_y);
                let (dx, dy) = (x * cos + y * sin, -x * sin + y * cos);
                ((dx * sx + w / 2.0) / w, (dy * sy + h / 2.0) / h)
            })
        }
        _ => Box::new(move |u, v| ((w / 2.0 + u * h) / w, (h / 2.0 + v * h) / h)),
    };
    let screen = |u: f64, v: f64| {
        let (nx, ny) = normalized(u, v);
        pos2(img.left() + nx as f32 * img.width(), img.top() + ny as f32 * img.height())
    };
    let o = screen(0.0, 0.0);
    Some(Map { o, a: screen(1.0, 0.0) - o, b: screen(0.0, 1.0) - o })
}

/// A window's local frame → the windows' coordinate frame.
fn to_world(s: &WindowShape, l: [f32; 2]) -> [f32; 2] {
    let (sin, cos) = s.angle.to_radians().sin_cos();
    [s.x + l[0] * cos - l[1] * sin, s.y + l[0] * sin + l[1] * cos]
}

fn to_local(s: &WindowShape, p: [f32; 2]) -> [f32; 2] {
    let (sin, cos) = s.angle.to_radians().sin_cos();
    let (dx, dy) = (p[0] - s.x, p[1] - s.y);
    [dx * cos + dy * sin, -dx * sin + dy * cos]
}

/// Outline of a window (windows' coordinate frame), enlarged by `grow` (to show the softness).
pub(crate) fn outline(w: &Window, s: &WindowShape, grow: f32) -> Vec<[f32; 2]> {
    let (a, b) = ((s.width * 0.5 + grow).max(0.002), (s.height * 0.5 + grow).max(0.002));
    let local: Vec<[f32; 2]> = match w.kind {
        WindowKind::Ellipse => (0..72).map(|k| k as f32 / 72.0 * std::f32::consts::TAU).map(|t| [t.cos() * a, t.sin() * b]).collect(),
        WindowKind::Rectangle => vec![[-a, -b], [a, -b], [a, b], [-a, b]],
        WindowKind::Polygon => {
            let k = |v: f32, half: f32| if half > 1e-6 { v * (half + grow) / half } else { v };
            w.points.iter().map(|p| [k(p[0] * s.width, s.width * 0.5), k(p[1] * s.height, s.height * 0.5)]).collect()
        }
        WindowKind::Gradient => vec![[grow, -4.0], [grow, 4.0]],
    };
    local.into_iter().map(|l| to_world(s, l)).collect()
}

fn inside(w: &Window, s: &WindowShape, p: [f32; 2]) -> bool {
    let l = to_local(s, p);
    let (a, b) = ((s.width * 0.5).max(1e-4), (s.height * 0.5).max(1e-4));
    match w.kind {
        WindowKind::Ellipse => (l[0] / a).powi(2) + (l[1] / b).powi(2) <= 1.0,
        WindowKind::Rectangle => l[0].abs() <= a && l[1].abs() <= b,
        WindowKind::Polygon => {
            let pts: Vec<[f32; 2]> = w.points.iter().map(|q| [q[0] * s.width, q[1] * s.height]).collect();
            let mut c = false;
            let mut j = pts.len().wrapping_sub(1);
            for i in 0..pts.len() {
                let (pi, pj) = (pts[i], pts[j]);
                if (pi[1] > l[1]) != (pj[1] > l[1]) && l[0] < (pj[0] - pi[0]) * (l[1] - pi[1]) / (pj[1] - pi[1]) + pi[0] {
                    c = !c;
                }
                j = i;
            }
            c
        }
        WindowKind::Gradient => l[0].abs() < 0.03,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    Move,
    Width(f32),
    Height(f32),
    Rotate,
    Vertex(usize),
}

/// Rotation handle and its attachment point: above the window, otherwise (outside the visible
/// area `bounds`) below, to the right or to the left, otherwise near the center.
fn rotate_handle(map: &Map, w: &Window, s: &WindowShape, bounds: Rect) -> (Pos2, Pos2) {
    let at = |l: [f32; 2]| map.screen(to_world(s, l));
    let centre = at([0.0, 0.0]);
    if w.kind == WindowKind::Gradient {
        // The gradient's arrow shows the corrected side.
        return (centre, at([-0.15, 0.0]));
    }
    let (a, b) = (s.width * 0.5, s.height * 0.5);
    let inner = bounds.shrink(8.0);
    for edge in [[0.0, -b], [0.0, b], [a, 0.0], [-a, 0.0]] {
        let anchor = at(edge);
        let p = anchor + (anchor - centre).normalized() * 24.0;
        if inner.contains(p) {
            return (anchor, p);
        }
    }
    (centre, centre + vec2(0.0, -30.0))
}

/// Handles of the chosen window, on screen.
fn handles(map: &Map, w: &Window, s: &WindowShape, bounds: Rect) -> Vec<(Grab, Pos2)> {
    let at = |l: [f32; 2]| map.screen(to_world(s, l));
    let centre = at([0.0, 0.0]);
    let mut out = vec![(Grab::Rotate, rotate_handle(map, w, s, bounds).1)];
    match w.kind {
        WindowKind::Gradient => {}
        _ => {
            let (a, b) = (s.width * 0.5, s.height * 0.5);
            let top = at([0.0, -b]);
            if w.kind == WindowKind::Polygon {
                for (i, p) in w.points.iter().enumerate() {
                    out.push((Grab::Vertex(i), at([p[0] * s.width, p[1] * s.height])));
                }
            } else {
                out.push((Grab::Width(1.0), at([a, 0.0])));
                out.push((Grab::Width(-1.0), at([-a, 0.0])));
                out.push((Grab::Height(1.0), at([0.0, b])));
                out.push((Grab::Height(-1.0), top));
            }
        }
    }
    out.push((Grab::Move, centre));
    out
}

/// Windows of the adjusted layer, drawn on the preview `img` and movable with the mouse in
/// the whole preview area `area` (handles may go outside the image). Returns whether it shows
/// some.
pub fn window_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) -> bool {
    if st.pick.is_some() || st.color_layer == 0 {
        return false;
    }
    let Some(target) = color_target(st) else { return false };
    let Some(map) = frame_map(st, target, img) else { return false };
    let layer = st.color_layer - 1;
    let Some(mut g) = grade_of(&st.doc.project, target).cloned() else { return false };
    let Some(l) = g.layers.get_mut(layer) else { return false };
    if l.windows.is_empty() {
        return false;
    }
    let t = local_time(st, target);
    let tol = half_frame(st.doc.project.settings.frame_rate);
    let mut sel = selected_window(st, l.windows.len());
    let step = windows_overlay(ui, &map, &mut l.windows, &mut sel, t, tol, area, "fenetres de couche");
    st.color_window = sel;
    if let Some(step) = step
        && let Some(s) = slot(&mut st.doc.project, target)
    {
        *s = Some(g);
        st.live(step);
    }
    true
}

/// The mask of the effect adjusted in the Effects panel ([`State::fx_mask`]), drawn on the
/// preview `img` and movable with the mouse, like a layer's windows.
pub fn mask_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) {
    let Some((target, index, window)) = st.fx_mask else { return };
    if st.pick.is_some() || crate::inspector::fx_target(st) != Some(target) {
        return;
    }
    // A clip's mask, while the preview shows that clip.
    if let FxTarget::Event(id) = target
        && !edit::video_event(&st.doc.project, id).is_some_and(|e| st.cursor >= e.start && st.cursor < e.end())
    {
        return;
    }
    let Some(chain) = crate::fx_library::chain_of_mut(&mut st.doc.project, target) else { return };
    let mut chain = chain.clone();
    let framed = matches!(target, FxTarget::Event(_)) && index >= rveg_engine::framed_from(&st.rt, &chain);
    let Some(fx) = chain.get_mut(index) else { return };
    if fx.mask.is_empty() {
        return;
    }
    let Some(map) = frame_map_in(st, target, img, !framed) else { return };
    let t = local_time(st, target);
    let tol = half_frame(st.doc.project.settings.frame_rate);
    let mut sel = Some(window.min(fx.mask.len() - 1));
    let step = windows_overlay(ui, &map, &mut fx.mask, &mut sel, t, tol, area, "masque d'effet");
    st.fx_mask = Some((target, index, sel.unwrap_or(0)));
    if let Some(step) = step
        && let Some(c) = crate::fx_library::chain_of_mut(&mut st.doc.project, target)
    {
        *c = chain;
        st.live(step);
    }
}

/// Draws `windows` with `map` and moves them with the mouse; `sel`: the chosen one. Returns the
/// history step of a change.
#[allow(clippy::too_many_arguments)]
fn windows_overlay(ui: &mut egui::Ui, map: &Map, windows: &mut [Window], sel_io: &mut Option<usize>, t: Time, tol: Time, area: Rect, salt: &str) -> Option<&'static str> {
    let map = *map;
    let sel = *sel_io;
    let painter = ui.painter_at(area);

    // Path of the chosen window, if it is tracked.
    if let Some(w) = sel.and_then(|i| windows.get(i)) {
        if let Some(track) = &w.track {
            let path: Vec<Pos2> = track.keys().iter().map(|k| map.screen(k.value.apply({
                let s = w.shape.value_at(k.time);
                [s.x, s.y]
            }))).collect();
            painter.add(egui::Shape::line(path.clone(), Stroke::new(1.0, Color32::from_rgba_unmultiplied(WINDOW_SELECTED.r(), WINDOW_SELECTED.g(), WINDOW_SELECTED.b(), 110))));
            for p in path.iter().step_by(5) {
                painter.circle_filled(*p, 1.5, Color32::from_rgba_unmultiplied(WINDOW_SELECTED.r(), WINDOW_SELECTED.g(), WINDOW_SELECTED.b(), 150));
            }
        }
    }

    // Outlines.
    for (i, w) in windows.iter().enumerate() {
        let s = w.shape_at(t);
        let color = if sel == Some(i) { WINDOW_SELECTED } else { WINDOW_LINE };
        let alpha = if w.enabled { 255 } else { 90 };
        let color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
        let closed = w.kind != WindowKind::Gradient;
        let line = |pts: Vec<[f32; 2]>, stroke: Stroke| {
            let pts: Vec<Pos2> = pts.into_iter().map(|p| map.screen(p)).collect();
            if closed {
                painter.add(egui::Shape::closed_line(pts, stroke));
            } else {
                painter.add(egui::Shape::line(pts, stroke));
            }
        };
        // Shadow to stay legible on a light image.
        line(outline(w, &s, 0.0), Stroke::new(3.0, Color32::from_black_alpha(110)));
        line(outline(w, &s, 0.0), Stroke::new(1.5, color));
        if s.soft > 0.002 {
            let faint = Stroke::new(1.0, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha / 3));
            line(outline(w, &s, s.soft * 0.5), faint);
            line(outline(w, &s, -s.soft * 0.5), faint);
        }
        if w.kind == WindowKind::Gradient {
            let (c, tip) = (map.screen(to_world(&s, [0.0, 0.0])), map.screen(to_world(&s, [-0.15, 0.0])));
            painter.arrow(c, tip - c, Stroke::new(1.5, color));
        }
    }
    if let Some(i) = sel {
        let w = &windows[i];
        let s = w.shape_at(t);
        for (grab, p) in handles(&map, w, &s, area) {
            match grab {
                Grab::Rotate => {
                    if w.kind != WindowKind::Gradient {
                        painter.line_segment([rotate_handle(&map, w, &s, area).0, p], Stroke::new(1.0, WINDOW_SELECTED));
                    }
                    painter.circle(p, 5.0, Color32::from_rgb(40, 42, 50), Stroke::new(1.5, WINDOW_SELECTED));
                }
                Grab::Move => {
                    painter.rect(Rect::from_center_size(p, vec2(9.0, 9.0)), 1.0, Color32::from_rgb(40, 42, 50), Stroke::new(1.5, WINDOW_SELECTED), egui::StrokeKind::Middle);
                }
                _ => {
                    painter.circle(p, 4.5, WINDOW_SELECTED, Stroke::new(1.0, Color32::from_black_alpha(160)));
                }
            }
        }
    }

    // Mouse.
    let resp = ui.interact(area, ui.scope_id().with(salt), Sense::click_and_drag());
    let id = resp.id.with("prise");
    let mut grab: Option<(usize, Grab)> = ui.data(|d| d.get_temp::<Option<(usize, Grab)>>(id)).flatten();
    let hit = |q: Pos2, windows: &[Window]| -> Option<(usize, Grab)> {
        if let Some(i) = sel {
            let w = &windows[i];
            let s = w.shape_at(t);
            if let Some((g, _)) = handles(&map, w, &s, area).into_iter().find(|(_, p)| p.distance(q) < 9.0) {
                return Some((i, g));
            }
        }
        let p = map.window(q);
        // The chosen window first, then the others (the last one is on top).
        let order = sel.into_iter().chain((0..windows.len()).rev());
        order.into_iter().find(|i| inside(&windows[*i], &windows[*i].shape_at(t), p)).map(|i| (i, Grab::Move))
    };
    if let Some(q) = resp.hover_pos() {
        if grab.is_none() {
            match hit(q, windows) {
                Some((_, Grab::Move)) => ui.ctx().set_cursor_icon(egui::CursorIcon::Move),
                Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
                None => {}
            }
        }
    }
    let mut changed = false;
    if resp.drag_started() {
        grab = ui.input(|i| i.pointer.press_origin()).and_then(|q| hit(q, windows));
        if let Some((i, _)) = grab {
            *sel_io = Some(i);
        }
    }
    if resp.dragged() {
        if let (Some((i, g)), Some(q)) = (grab, resp.interact_pointer_pos()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let w = &mut windows[i];
            // We adjust the seen position (tracking included); the window keeps its place under the tracking.
            let mut s = w.shape_at(t);
            let d = map.delta(resp.drag_delta());
            let p = map.window(q);
            match g {
                Grab::Move => {
                    s.x += d[0];
                    s.y += d[1];
                }
                Grab::Width(sign) => {
                    let ld = to_local(&WindowShape { x: 0.0, y: 0.0, ..s }, d);
                    s.width = (s.width + 2.0 * sign * ld[0]).max(0.01);
                }
                Grab::Height(sign) => {
                    let ld = to_local(&WindowShape { x: 0.0, y: 0.0, ..s }, d);
                    s.height = (s.height + 2.0 * sign * ld[1]).max(0.01);
                }
                Grab::Rotate => {
                    // Relative rotation: the angle swept by the mouse around the center.
                    let before = map.window(q - resp.drag_delta());
                    let turn = |p: [f32; 2]| (p[1] - s.y).atan2(p[0] - s.x).to_degrees();
                    let d = (turn(p) - turn(before) + 540.0).rem_euclid(360.0) - 180.0;
                    s.angle = (s.angle + d + 540.0).rem_euclid(360.0) - 180.0;
                }
                Grab::Vertex(k) => {
                    let lp = to_local(&s, p);
                    if let Some(v) = w.points.get_mut(k) {
                        *v = [lp[0] / s.width.max(1e-4), lp[1] / s.height.max(1e-4)];
                    }
                }
            }
            if s != w.shape_at(t) {
                let base = w.motion_at(t).inverse().shape(&s);
                set_at(&mut w.shape, t, tol, base);
            }
            changed = true;
        }
    }
    if resp.drag_stopped() {
        grab = None;
    }
    ui.data_mut(|d| d.insert_temp(id, grab));
    // Polygon: double-click on a side = new vertex; right-click on a vertex = remove it.
    let mut step: Option<&'static str> = None;
    if let (Some(i), Some(q)) = (sel, resp.interact_pointer_pos().or(resp.hover_pos())) {
        let w = &mut windows[i];
        if w.kind == WindowKind::Polygon {
            let s = w.shape_at(t);
            let screen: Vec<Pos2> = w.points.iter().map(|p| map.screen(to_world(&s, [p[0] * s.width, p[1] * s.height]))).collect();
            if resp.secondary_clicked() && w.points.len() > 3 {
                if let Some(k) = screen.iter().position(|p| p.distance(q) < 9.0) {
                    w.points.remove(k);
                    step = Some(n_("Remove vertex"));
                }
            } else if resp.double_clicked() {
                let n = screen.len();
                let best = (0..n)
                    .map(|k| {
                        let (a, b) = (screen[k], screen[(k + 1) % n]);
                        let ab = b - a;
                        let u = ((q - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
                        (k, (a + ab * u).distance(q))
                    })
                    .min_by(|x, y| x.1.total_cmp(&y.1));
                if let Some((k, dist)) = best.filter(|(_, d)| *d < 10.0) {
                    let lp = to_local(&s, map.window(q));
                    w.points.insert(k + 1, [lp[0] / s.width.max(1e-4), lp[1] / s.height.max(1e-4)]);
                    let _ = dist;
                    step = Some(n_("Add vertex"));
                }
            }
        }
    }
    (changed || step.is_some()).then(|| step.unwrap_or(n_("Place window")))
}

/// Eyedropper in a layer: the preview showed the image entering it, so the clicked color is
/// the one the layer reads.
pub fn picked_in_layer(l: &mut Layer, pick: Pick, rgb: [f32; 3], t: Time, tol: Time) -> Option<String> {
    match pick {
        Pick::Qualifier { extend } => {
            let q = l.qualifier.get_or_insert_with(Qualifier::default);
            q.pick(rgb, extend);
            let (h, s) = rveg_video::color::hue_sat(rgb);
            Some(if extend {
                tr!("Selection extended to this shade.").to_owned()
            } else if q.use_hue {
                tr!("Color isolated: hue {hue}°, saturation {saturation}%. Adjust the ranges if needed; “Mask: Highlight” shows the selection.", hue = format!("{:.0}", h * 360.0), saturation = format!("{:.0}", s * 100.0))
            } else {
                tr!("Gray isolated (by saturation and luminance).").to_owned()
            })
        }
        Pick::WhiteBalance => {
            let lin = rveg_video::color::GradeOp::new(&Grade { input: ColorSpace::Rec709, ..Grade::default() }, t, ColorSpace::Rec709, None).input_linear(rgb);
            let (temp, tint) = rveg_video::color::neutralize(lin)?;
            let (temp, tint) = (temp.clamp(-2.0, 2.0), tint.clamp(-2.0, 2.0));
            set_at(&mut l.correction.temperature, t, tol, temp);
            set_at(&mut l.correction.tint, t, tol, tint);
            Some(tr!("Layer white balance: temperature {temperature}, tint {tint}", temperature = format!("{temp:+.2}"), tint = format!("{tint:+.2}")))
        }
        Pick::Curve(_) | Pick::FxColor { .. } => None,
    }
}
