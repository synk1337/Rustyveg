//! Correction layers of the Color panel: the stack (primary on top), a layer's panel
//! (opacity, serial / parallel, mask view), the HSL qualifier and the windows, which
//! can also be placed with the mouse in the preview. The computation is in `rveg_video::secondary`.

use eframe::egui::{self, Color32, Rect, RichText, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::window::Join;
use rveg_core::{Envelope, FrameRate, Time, tr, trn};
use rveg_engine::{GradeSlot, Id, edit};
use rveg_video::color::{ColorSpace, Grade};
use rveg_video::secondary::{Layer, MaskStyle, MaskView, Qualifier, Window, WindowKind};

use crate::app::{FxTarget, State};
use crate::color_ui::{Pick, color_target, float_row, grade_of, key_buttons, slider};
use crate::inspector::{half_frame, set_at};
use crate::masks::{Drawing, Goal, Tool, shape_name, shape_tiles};
use crate::tracker::{TrackRequest, TrackTarget, WindowHost};
use crate::window_overlay::Seen;
use crate::{icons, theme};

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
    // The kinds of layers to add, in the heading; only their icons in a narrow panel.
    let kinds = [
        (icons::PLUS, tr!("Layer"), tr!("One more correction over the whole frame")),
        (icons::PIPETTE, tr!("Secondary"), tr!("Correct a single color (skin, sky): then click it in the preview")),
        (icons::ZONE, tr!("Area"), tr!("Correct an area of the frame: a soft ellipse to place in the preview")),
    ];
    let whole: f32 = kinds.iter().map(|(icon, text, _)| theme::button_width(ui, &icons::with(icon, *text)) + 4.0).sum();
    let named = whole + 110.0 <= ui.available_width();
    let mut asked = None;
    let open = theme::fold_with(ui, "color layers", tr!("Layers"), true, if named { whole } else { 81.0 }, |ui| {
        for (i, (icon, text, tip)) in kinds.into_iter().enumerate() {
            let clicked = if named { ui.button(icons::with(icon, text)).on_hover_text(tip).clicked() } else { theme::tool(ui, icon, format!("{text}\n{tip}")).clicked() };
            if clicked {
                asked = Some(i);
            }
        }
    });
    if let Some(i) = asked {
        g.layers.push(match i {
            0 => Layer::default(),
            1 => Layer { qualifier: Some(Qualifier::default()), ..Layer::default() },
            _ => {
                let seen = color_target(st).map_or(Seen::ALL, |target| Seen::of(st, target));
                Layer { windows: vec![seen.place(Window::new(WindowKind::Ellipse))], ..Layer::default() }
            }
        });
        st.color_layer = g.layers.len();
        st.color_window = (i == 2).then_some(0);
        if i == 1 {
            st.pick = Some(Pick::Qualifier { extend: false });
            st.status = tr!("Click the color to isolate in the preview (the preview shows the image entering the layer).").into();
        }
        theme::set_fold(ui, "color layers", true);
        return Some(n_("Add layer"));
    }
    // Alone, the primary has nothing to be told from.
    if !open || g.layers.is_empty() {
        return None;
    }
    let gap = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 0.0);
    let sel = st.color_layer;
    let primary = theme::heading(ui, sel == 0, |ui| {
        ui.add_space(5.0);
        theme::heading_name(ui, RichText::new(tr!("Primary")).color(if sel == 0 { theme::BRIGHT } else { theme::TEXT }), 0)
    });
    if primary.on_hover_text(tr!("The base correction: source, wheels, settings, curves, LUT")).clicked() {
        st.color_layer = 0;
        st.color_window = None;
    }
    let n = g.layers.len();
    // (layer, move): −1 up, +1 down, 0 delete.
    let mut action: Option<(usize, i32)> = None;
    for (i, l) in g.layers.iter_mut().enumerate() {
        let chosen = sel == i + 1;
        theme::heading(ui, chosen, |ui| {
            ui.add_space(3.0);
            if ui.checkbox(&mut l.enabled, "").on_hover_text(tr!("Enable layer")).changed() {
                changed = Some(n_("Enable layer"));
            }
            let mut text = layer_name(l, i);
            for (on, icon) in [(!l.windows.is_empty(), icons::ZONE), (l.qualifier.is_some(), icons::PIPETTE), (l.parallel && i > 0, icons::TRACKS)] {
                if on {
                    text = icons::with(icon, text);
                }
            }
            let color = if !l.enabled { theme::FAINT } else if chosen { theme::BRIGHT } else { theme::TEXT };
            // Three buttons and the opacity after it.
            if theme::heading_name(ui, RichText::new(text).color(color), 5).on_hover_text(tr!("Adjust this layer")).clicked() {
                st.color_layer = i + 1;
                st.color_window = None;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::tool(ui, icons::CLOSE, tr!("Delete layer")).clicked() {
                    action = Some((i, 0));
                }
                if theme::tool_if(ui, i + 1 < n, icons::ARROW_DOWN, false, tr!("Move down (applied later)")).clicked() {
                    action = Some((i, 1));
                }
                if theme::tool_if(ui, i > 0, icons::ARROW_UP, false, tr!("Move up (applied earlier)")).clicked() {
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
    ui.spacing_mut().item_spacing.y = gap;
    ui.add_space(gap);
    changed
}

/// Settings of a layer (name, mode, opacity, mask, qualifier, windows).
pub fn layer_panel(ui: &mut egui::Ui, st: &mut State, l: &mut Layer, index: usize, t: Time, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    if !theme::fold(ui, "color layer", &tr!("Layer: {name}", name = layer_name(l, index)), None, true) {
        return None;
    }
    let hint = layer_name(&Layer { name: String::new(), ..l.clone() }, index);
    if theme::row(ui, tr!("Name"), "", |ui| ui.add(egui::TextEdit::singleline(&mut l.name).hint_text(hint).desired_width(ui.available_width())).changed()) {
        changed = Some(n_("Rename layer"));
    }
    if index > 0 {
        let modes = [
            (false, tr!("Serial"), tr!("The layer corrects the image already corrected by the layer above")),
            (true, tr!("Parallel"), tr!("The layer reads the same image as the layer above and their corrections add up: two isolated colors don't get in each other's way")),
        ];
        if theme::row(ui, tr!("Mode"), tr!("What the layer reads"), |ui| theme::choice(ui, &mut l.parallel, &modes)) {
            changed = Some(n_("Layer mode"));
        }
    }
    if float_row(ui, tr!("Opacity"), tr!("Layer strength"), &mut l.opacity, 0.0..=1.0, 1.0, t, rate, 2) {
        changed = Some(n_("Layer opacity"));
    }
    theme::row(ui, tr!("Mask"), tr!("Show in the preview what the layer affects"), |ui| {
        let styles = [
            (None, tr!("Hidden"), tr!("The corrected image")),
            (Some(MaskStyle::Highlight), tr!("Highlight"), tr!("The selected area in color, the rest in gray")),
            (Some(MaskStyle::Matte), tr!("B&W"), tr!("The mask itself, in black and white: white = corrected")),
        ];
        theme::choice(ui, &mut st.mask_style, &styles);
    });

    // Qualifier.
    ui.add_space(3.0);
    match &mut l.qualifier {
        None => {
            if ui.button(icons::with(icons::PIPETTE, tr!("Qualifier: isolate a color"))).clicked() {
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
    ui.add_space(3.0);
    if let Some(c) = windows_ui(ui, st, &mut l.windows, index, t, rate) {
        changed = Some(c);
    }
    ui.label(theme::note(tr!("The layer's correction is set below (wheels, settings, curves).")));
    changed
}

/// Row of a simple (non-animated) setting: name, slider; double-click = `neutral`.
fn plain_row(ui: &mut egui::Ui, label: &str, tip: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, neutral: f32, digits: usize) -> bool {
    let mut changed = false;
    theme::row(ui, label, &format!("{tip}\n{}", tr!("Double-click: neutral value")), |ui| {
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
    painter.rect_stroke(rect, 2.0, Stroke::new(1.0, theme::LINE), egui::StrokeKind::Outside);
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
    let mut on = *used;
    theme::row_with(ui, |ui| drop(ui.checkbox(&mut on, label).on_hover_text(tip)), |ui| {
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
    changed |= on != *used;
    *used = on;
    changed
}

fn qualifier_ui(ui: &mut egui::Ui, st: &mut State, q: &mut Qualifier, remove: &mut bool) -> Option<&'static str> {
    let mut changed = None;
    theme::heading(ui, false, |ui| {
        ui.add_space(3.0);
        if ui.checkbox(&mut q.enabled, theme::strong(tr!("Qualifier"))).on_hover_text(tr!("Isolate a color: hue, saturation, luminance")).changed() {
            changed = Some(n_("Enable qualifier"));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            *remove |= theme::tool(ui, icons::CLOSE, tr!("Remove qualifier")).clicked();
        });
    });
    theme::flow(ui, |ui| {
        for (extend, icon, text, tip) in [(false, icons::PIPETTE, tr!("Eyedropper"), tr!("Click the color to isolate in the preview")), (true, icons::PLUS, tr!("Extend"), tr!("Click another shade to add to the selection"))] {
            let on = st.pick == Some(Pick::Qualifier { extend });
            if theme::switch(ui, icon, text, on).on_hover_text(tip).clicked() {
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
    if theme::subfold(ui, "mask refinement", tr!("Mask refinement"), false) {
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
    }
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
    /// They cut the picture out: new ones have a clean edge.
    pub cut: bool,
    /// Where new ones go.
    pub seen: Seen,
    /// The shape being drawn, and where it goes when it is for these windows.
    pub drawing: &'a mut Option<Drawing>,
    pub goal: Goal,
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
    let target = color_target(st).unwrap_or(FxTarget::VideoOutput);
    let (goal, seen) = (Goal::Layer(target, layer), Seen::of(st, target));
    let mut cx = WindowsCx { selected: &mut st.color_window, first_by_default: true, tracking: &mut st.tracking, track, effect: false, cut: false, seen, drawing: &mut st.masks.drawing, goal };
    windows_list(ui, &mut cx, windows, t, rate)
}

/// The windows: add, enable, choose, invert, animate, delete; the chosen one's settings and
/// tracking.
pub(crate) fn windows_list(ui: &mut egui::Ui, cx: &mut WindowsCx, windows: &mut Vec<Window>, t: Time, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    // An effect's mask has its own folding header.
    if !cx.effect {
        ui.label(theme::strong(tr!("Windows"))).on_hover_text(tr!("Limit the correction to an area; several windows are combined"));
    }
    theme::flow(ui, |ui| {
        let shapes = ui.button(icons::with(icons::PLUS, tr!("Shape"))).on_hover_text(if cx.cut {
            tr!("A ready shape, placed then in the preview")
        } else if cx.effect {
            tr!("A face, a license plate, a sky: the area of the effect, placed then in the preview")
        } else {
            tr!("A face, an object, a sky: the area to correct, placed then in the preview")
        });
        if let Some(shape) = egui::Popup::menu(&shapes).show(shape_tiles).and_then(|r| r.inner) {
            windows.push(cx.seen.place(shape.window(cx.cut)));
            *cx.selected = Some(windows.len() - 1);
            changed = Some(n_("Add window"));
        }
        for (tool, icon, text, tip) in [
            (Tool::Pen, icons::PEN, tr!("Pen"), tr!("Draws a shape in the preview point by point: click for a corner, drag for a curve")),
            (Tool::Freehand, icons::LASSO, tr!("Freehand"), tr!("Draws a shape in the preview by hand, around the subject")),
        ] {
            let on = cx.drawing.as_ref().is_some_and(|d| d.goal == cx.goal && d.tool == tool);
            if theme::switch(ui, icon, text, on).on_hover_text(tip).clicked() {
                *cx.drawing = (!on).then(|| Drawing::new(tool, cx.goal));
            }
        }
        if !windows.is_empty() {
            theme::help(ui, tr!("In the preview: drag a window or its handles (size, rotation). Free shape: drag its points; double-click its edge to add one, a point to make it round or sharp; Delete removes it."));
        }
    });
    let sel = chosen(cx, windows.len());
    let mut remove = None;
    let tol = half_frame(rate);
    for (i, w) in windows.iter_mut().enumerate() {
        let chosen = sel == Some(i);
        theme::heading(ui, chosen, |ui| {
            ui.add_space(3.0);
            if ui.checkbox(&mut w.enabled, "").on_hover_text(tr!("Enable window")).changed() {
                changed = Some(n_("Enable window"));
            }
            let text = RichText::new(format!("{} {}", shape_name(w), i + 1)).color(if chosen { theme::BRIGHT } else { theme::TEXT });
            // The inversion, the keyframes and the cross after it.
            if theme::heading_name(ui, text, 6).on_hover_text(tr!("Adjust it (handles in the preview)")).clicked() {
                *cx.selected = Some(i);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::tool(ui, icons::CLOSE, tr!("Delete window")).clicked() {
                    remove = Some(i);
                }
                if window_keys(ui, w, t, rate) {
                    changed = Some(n_("Animate window"));
                }
                if ui.checkbox(&mut w.invert, tr!("Invert")).on_hover_text(tr!("The outside of the window")).changed() {
                    changed = Some(n_("Invert window"));
                }
            });
        });
        if sel == Some(i) {
            let mut s = w.shape.value_at(t);
            let before = s;
            let gradient = w.kind == WindowKind::Gradient;
            theme::row(ui, tr!("Shape"), tr!("Another shape in the same place, with its keyframes and its tracking"), |ui| {
                let button = ui.button(format!("{}  {}", shape_name(w), icons::CHEVRON_DOWN));
                if let Some(shape) = egui::Popup::menu(&button).show(shape_tiles).and_then(|r| r.inner) {
                    shape.give_to(w);
                    s = w.shape.value_at(t);
                    changed = Some(n_("Window shape"));
                }
            });
            // The first one has nothing before it to be combined with.
            if i > 0 || w.join != Join::Add {
                theme::row(ui, tr!("Combine"), tr!("With the windows above it in the list"), |ui| {
                    let options = Join::ALL.map(|j| {
                        let tip = match j {
                            Join::Add => tr!("Both areas"),
                            Join::Subtract => tr!("The windows above, minus this one"),
                            Join::Intersect => tr!("Only what they have in common"),
                        };
                        (j, j.label(), tip)
                    });
                    if theme::choice(ui, &mut w.join, &options) {
                        changed = Some(n_("Combine windows"));
                    }
                });
            }
            let soft_max = if gradient { 2.0 } else { 0.6 };
            plain_row(ui, tr!("Softness"), tr!("Width of the soft edge (fraction of the frame height)"), &mut s.soft, 0.0..=soft_max, if gradient { 0.5 } else { 0.08 }, 2);
            if !gradient {
                plain_row(ui, tr!("Expand"), tr!("Pushes the edge outward, or inward (fraction of the frame height)"), &mut s.grow, -0.2..=0.2, 0.0, 3);
            }
            if theme::subfold(ui, ("window position", i), tr!("Exact position"), false) {
                theme::flow(ui, |ui| {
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
                ui.label(theme::note(tr!("Unit: the frame height, from its center.")));
            }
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
    changed
}

/// The keyframes of a window: its place and, for a free shape, its points together.
fn window_keys(ui: &mut egui::Ui, w: &mut Window, t: Time, rate: FrameRate) -> bool {
    let changed = key_buttons(ui, &mut w.shape, t, rate);
    if changed && w.kind == WindowKind::Polygon {
        if w.shape.is_constant() {
            w.path = Envelope::constant(w.path.value_at(t));
        } else {
            edit::add_key_keeping_value(&mut w.path, t);
        }
    }
    changed
}

/// Motion tracking of window `i` (on a clip only).
fn tracking_ui(ui: &mut egui::Ui, cx: &mut WindowsCx, w: &mut Window, i: usize, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    let note = |ui: &mut egui::Ui, text: String| drop(ui.label(theme::note(text)));
    let (event, host, start) = match &cx.track {
        Ok(x) => *x,
        Err(why) => {
            note(ui, why.clone());
            return None;
        }
    };
    let target = TrackTarget { event, host, window: i };
    let tracking = &mut *cx.tracking;
    theme::row(ui, tr!("Tracking"), tr!("The window follows what it surrounds (a face, an object): place it over it at the cursor, then track it forward or backward through the shot"), |ui| tracking_buttons(ui, tracking, target));
    theme::row(ui, "", "", |ui| {
        ui.checkbox(&mut tracking.allow.scale, tr!("Size")).on_hover_text(tr!("Also track zoom: the object moves closer or farther away"));
        ui.checkbox(&mut tracking.allow.rotation, tr!("Rotation")).on_hover_text(tr!("Also track the rotation of the object"));
        if w.track.is_some() && ui.button(tr!("Clear tracking")).on_hover_text(tr!("The window goes back to its place, without the tracked motion")).clicked() {
            w.track = None;
            changed = Some(n_("Clear tracking"));
        }
    });
    if let Some(m) = &w.track {
        let keys = m.keys();
        let (a, b) = (keys[0].time, keys[keys.len() - 1].time);
        note(ui, trn!("Tracked from {from} to {to} ({n} frame). It stays adjustable: moving it shifts it on top of the tracking.", "Tracked from {from} to {to} ({n} frames). It stays adjustable: moving it shifts it on top of the tracking.", keys.len(), from = rate.timecode(start + a), to = rate.timecode(start + b)));
    }
    changed
}

/// The buttons that track a window, or how far its tracking is.
pub(crate) fn tracking_buttons(ui: &mut egui::Ui, tracking: &mut crate::tracker::Tracking, target: TrackTarget) {
    if let Some((done, total)) = tracking.progress(target) {
        let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
        ui.add(egui::ProgressBar::new(frac).desired_width((ui.available_width() - 90.0).max(60.0)).text(trn!("{done} / {n} frame", "{done} / {n} frames", total, done = done)));
        if ui.button(icons::with(icons::STOP, tr!("Stop"))).on_hover_text(tr!("Stop tracking (Esc): frames already tracked are kept")).clicked() {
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
                tracking.requests.push(TrackRequest { target, forward, single, both: false });
            }
        }
    });
}

/// Button of the tracking: up to the edge of the clip, or a single frame.
fn track_button(ui: &mut egui::Ui, forward: bool, single: bool, tip: &str) -> bool {
    let icon = match (forward, single) {
        (false, false) => icons::BACKWARD,
        (false, true) => icons::ARROW_LEFT,
        (true, true) => icons::ARROW_RIGHT,
        (true, false) => icons::FORWARD,
    };
    theme::transport(ui, icon, false, tip).clicked()
}

/// Adjusted window: the chosen one, otherwise the first.
pub(crate) fn selected_window(st: &State, n: usize) -> Option<usize> {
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
