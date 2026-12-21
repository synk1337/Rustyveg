//! Pan/Crop panel: the "F" frame placed on the source image (opened by a video event's
//! Pan/Crop icon; dockable like the other panels).
//!
//! - drag inside the frame: move it (pan);
//! - drag a corner: resize it around the center (zoom), proportions locked
//!   by default;
//! - drag outside the frame: rotate;
//! - mouse wheel: zoom.
//!
//! As in Vegas, every change is made **at the cursor instant**: if no keyframe
//! exists there, one is created. Placing the cursor at the end and zooming is therefore enough
//! to make a "Ken Burns effect".

use rveg_core::i18n::{n_, trc};
use rveg_core::{Curve, Time, tr, trn};
use rveg_engine::edit;
use rveg_engine::{Id, VideoEvent};
use rveg_video::{CropRect, PanCrop, VideoSource};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, pos2, vec2};

use crate::app::State;
use crate::inspector::set_at;

enum Drag {
    Move { start: CropRect, p0: Pos2 },
    Corner { start: CropRect },
    Rotate { start: CropRect, a0: f64 },
    Key { index: usize },
}

pub struct PanCropEditor {
    texture: Option<((usize, i64), egui::TextureHandle)>,
    drag: Option<Drag>,
    lock_aspect: bool,
}

impl Default for PanCropEditor {
    fn default() -> Self {
        PanCropEditor { texture: None, drag: None, lock_aspect: true }
    }
}

fn source_index(e: &VideoEvent, src: &dyn VideoSource, local: Time) -> i64 {
    let mut s = e.source_seconds(local);
    if let Some(d) = src.duration() {
        let d = d.seconds();
        s = if e.loop_media { s.rem_euclid(d) } else { s.clamp(0.0, (d - 1e-6).max(0.0)) };
    }
    (s * src.frame_rate().fps()).floor() as i64
}

fn corners(r: &CropRect) -> [(f64, f64); 4] {
    let (sin, cos) = r.rotation.to_radians().sin_cos();
    let (hw, hh) = (r.width / 2.0, r.height / 2.0);
    [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)].map(|(dx, dy)| (r.center_x + dx * cos - dy * sin, r.center_y + dx * sin + dy * cos))
}

/// Coordinates in the frame's coordinate system (not rotated, origin at the center).
fn to_local(r: &CropRect, x: f64, y: f64) -> (f64, f64) {
    let (sin, cos) = r.rotation.to_radians().sin_cos();
    let (dx, dy) = (x - r.center_x, y - r.center_y);
    (dx * cos + dy * sin, -dx * sin + dy * cos)
}

impl PanCropEditor {
    /// Contents of the panel: the event chosen through its icon, otherwise the selected
    /// video event.
    pub fn panel(&mut self, ui: &mut egui::Ui, st: &mut State) {
        if st.pancrop.is_some_and(|id| edit::video_event(&st.doc.project, id).is_none()) {
            st.pancrop = None;
            self.drag = None;
        }
        let target = st.pancrop.or_else(|| match st.selection.as_slice() {
            [id] if edit::video_event(&st.doc.project, *id).is_some() => Some(*id),
            _ => None,
        });
        let Some(id) = target else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr!("Click the Pan/Crop icon of a video event (top right of the clip) to reframe it here.")).color(Color32::GRAY));
            return;
        };
        let Some(e) = edit::video_event(&st.doc.project, id).cloned() else { return };
        let name = st.doc.project.media_item(e.media).map_or("?".into(), |m| m.name.clone());
        ui.label(egui::RichText::new(format!("🎞 {name}")).strong());
        self.contents(ui, st, id, &e);
    }

    fn contents(&mut self, ui: &mut egui::Ui, st: &mut State, id: Id, e: &VideoEvent) {
        let rate = st.doc.project.settings.frame_rate;
        let (out_w, out_h) = (st.doc.project.settings.width, st.doc.project.settings.height);
        let out_aspect = out_w as f64 / out_h as f64;
        let src = st.rt.video(e.media);
        let (sw, sh) = src.size();
        let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
        let pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::default_for((sw, sh), (out_w, out_h)));
        let rect = pc.frame.value_at(local);
        let tolerance = rate.frame_duration().scale(0.5);
        let mut new_rect: Option<CropRect> = None;
        let mut new_pc: Option<PanCrop> = None;

        // ---- Toolbar ----
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr!("Fit to output")).on_hover_text(tr!("The whole source visible, with bars if needed")).clicked() {
                new_rect = Some(CropRect::fit(sw, sh, out_aspect).rotated(rect.rotation));
            }
            if ui.button(tr!("Fill output")).on_hover_text(tr!("Crop to remove the bars")).clicked() {
                new_rect = Some(CropRect::fill(sw, sh, out_aspect).rotated(rect.rotation));
            }
            if ui.button(trc("verb", "Center")).clicked() {
                new_rect = Some(rect.centered_at(sw as f64 / 2.0, sh as f64 / 2.0));
            }
            ui.checkbox(&mut self.lock_aspect, tr!("Lock aspect ratio"));
            let mut stretch = pc.stretch_to_fill;
            if ui.checkbox(&mut stretch, tr!("Stretch to fill")).changed() {
                let mut p = pc.clone();
                p.stretch_to_fill = stretch;
                new_pc = Some(p);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let mut r = rect;
            let mut c = false;
            ui.label(tr!("Center"));
            c |= ui.add(egui::DragValue::new(&mut r.center_x).speed(1.0).fixed_decimals(1)).changed();
            c |= ui.add(egui::DragValue::new(&mut r.center_y).speed(1.0).fixed_decimals(1)).changed();
            ui.label(tr!("Size"));
            let w0 = r.width;
            c |= ui.add(egui::DragValue::new(&mut r.width).range(1.0..=100_000.0).speed(1.0).fixed_decimals(1)).changed();
            if self.lock_aspect && r.width != w0 {
                r.height *= r.width / w0;
            }
            let h0 = r.height;
            c |= ui.add(egui::DragValue::new(&mut r.height).range(1.0..=100_000.0).speed(1.0).fixed_decimals(1)).changed();
            if self.lock_aspect && r.height != h0 && r.width == w0 {
                r.width *= r.height / h0;
            }
            ui.label(tr!("Rotation"));
            c |= ui.add(egui::DragValue::new(&mut r.rotation).speed(0.5).suffix("°").fixed_decimals(1)).changed();
            let zoom = (CropRect::fit(sw, sh, out_aspect).width / r.width) * 100.0;
            ui.label(egui::RichText::new(tr!("zoom {value}%", value = format!("{zoom:.0}"))).color(Color32::GRAY));
            if c {
                new_rect = Some(r);
            }
        });

        // ---- Work area ----
        let avail = ui.available_size();
        let strip_h = 46.0;
        let (canvas, resp) = ui.allocate_exact_size(vec2(avail.x, (avail.y - strip_h - 36.0).max(160.0)), Sense::click_and_drag());
        let painter = ui.painter_at(canvas);
        painter.rect_filled(canvas, 0.0, Color32::from_rgb(20, 20, 24));
        let k = (canvas.width() as f64 / (sw as f64 * 1.5)).min(canvas.height() as f64 / (sh as f64 * 1.5));
        let origin = canvas.center() - vec2((sw as f64 * k / 2.0) as f32, (sh as f64 * k / 2.0) as f32);
        let to_screen = |x: f64, y: f64| pos2(origin.x + (x * k) as f32, origin.y + (y * k) as f32);
        let to_src = |p: Pos2| (((p.x - origin.x) as f64) / k, ((p.y - origin.y) as f64) / k);

        // Source image at the cursor instant; for an adjustment clip, what lies beneath it (again
        // after each edit).
        let adjust = st.doc.project.is_adjustment(e.media);
        let index = if adjust { rate.frame_at(st.cursor) } else { source_index(e, src.as_ref(), local) };
        let key = (if adjust { usize::MAX - st.doc.history.len() } else { std::sync::Arc::as_ptr(&src) as *const () as usize }, index);
        if self.texture.as_ref().is_none_or(|(k, _)| *k != key) {
            let (tw, th) = if sw > 720 { (720, (720.0 * sh as f32 / sw as f32) as u32) } else { (sw, sh) };
            let small = if adjust {
                // Already at most 720 pixels wide; drawn over the whole source rectangle.
                let q = rveg_engine::Quality::preview((720.0 / sw.max(1) as f32).min(1.0));
                rveg_engine::render_beneath(&st.doc.project, &st.rt, id, st.cursor, q)
            } else {
                let f = src.frame(index);
                if (tw, th) == (sw, sh) { f } else { f.downscale(tw.max(1), th.max(1)) }
            };
            let rgb = small.to_rgb8(rveg_video::Rgba::BLACK);
            let img = egui::ColorImage::from_rgb([small.width() as usize, small.height() as usize], &rgb);
            match &mut self.texture {
                Some((k, t)) => {
                    t.set(img, egui::TextureOptions::LINEAR);
                    *k = key;
                }
                None => self.texture = Some((key, ui.ctx().load_texture("pancrop", img, egui::TextureOptions::LINEAR))),
            }
        }
        let src_rect = Rect::from_min_max(to_screen(0.0, 0.0), to_screen(sw as f64, sh as f64));
        if let Some((_, tex)) = &self.texture {
            painter.image(tex.id(), src_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(150));
        }
        painter.rect_stroke(src_rect, 0.0, Stroke::new(1.0, Color32::from_gray(90)), egui::StrokeKind::Outside);

        // The frame.
        let shown = new_rect.unwrap_or(rect);
        let pts: Vec<Pos2> = corners(&shown).iter().map(|(x, y)| to_screen(*x, *y)).collect();
        let orange = Color32::from_rgb(255, 160, 60);
        painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(2.0, orange)));
        for p in &pts {
            painter.rect_filled(Rect::from_center_size(*p, vec2(9.0, 9.0)), 1.0, orange);
        }
        let center = to_screen(shown.center_x, shown.center_y);
        painter.text(center, Align2::CENTER_CENTER, "F", FontId::proportional((22.0 * (shown.height * k) as f32 / 200.0).clamp(12.0, 64.0)), orange.gamma_multiply(0.8));
        painter.circle_stroke(center, 4.0, Stroke::new(1.0, orange));

        // ---- Interaction with the frame ----
        let hover_corner = |p: Pos2| pts.iter().position(|c| c.distance(p) < 10.0);
        let inside = |p: Pos2| {
            let (x, y) = to_src(p);
            let (lx, ly) = to_local(&rect, x, y);
            lx.abs() <= rect.width / 2.0 && ly.abs() <= rect.height / 2.0
        };
        if let Some(p) = resp.hover_pos() {
            if self.drag.is_none() {
                ui.ctx().set_cursor_icon(if hover_corner(p).is_some() {
                    egui::CursorIcon::ResizeNwSe
                } else if inside(p) {
                    egui::CursorIcon::Move
                } else {
                    egui::CursorIcon::Alias
                });
            }
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                new_rect = Some(rect.zoom(1.0015f64.powf(scroll as f64)));
            }
        }
        if resp.drag_started() {
            if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                self.drag = Some(if hover_corner(p).is_some() {
                    Drag::Corner { start: rect }
                } else if inside(p) {
                    Drag::Move { start: rect, p0: p }
                } else {
                    let (x, y) = to_src(p);
                    Drag::Rotate { start: rect, a0: (y - rect.center_y).atan2(x - rect.center_x).to_degrees() }
                });
            }
        }
        if let (true, Some(p)) = (resp.dragged(), resp.interact_pointer_pos()) {
            let (x, y) = to_src(p);
            match &self.drag {
                Some(Drag::Move { start, p0 }) => {
                    let d = p - *p0;
                    new_rect = Some(start.centered_at(start.center_x + d.x as f64 / k, start.center_y + d.y as f64 / k));
                }
                Some(Drag::Corner { start }) => {
                    let (lx, ly) = to_local(start, x, y);
                    let (mut w, mut h) = ((2.0 * lx.abs()).max(4.0), (2.0 * ly.abs()).max(4.0));
                    if self.lock_aspect {
                        let s = (w / start.width).max(h / start.height);
                        (w, h) = (start.width * s, start.height * s);
                    }
                    new_rect = Some(CropRect { width: w, height: h, ..*start });
                }
                Some(Drag::Rotate { start, a0 }) => {
                    let a = (y - start.center_y).atan2(x - start.center_x).to_degrees();
                    let mut rot = start.rotation + (a - a0);
                    if ui.input(|i| i.modifiers.shift) {
                        rot = (rot / 15.0).round() * 15.0;
                    }
                    new_rect = Some(start.rotated(rot));
                }
                _ => {}
            }
        }

        // ---- Keyframes ----
        ui.add_space(4.0);
        let (strip, sresp) = ui.allocate_exact_size(vec2(avail.x, strip_h), Sense::click_and_drag());
        let sp = ui.painter_at(strip);
        sp.rect_filled(strip, 3.0, Color32::from_rgb(32, 34, 40));
        let len = e.length.seconds().max(1e-6);
        let x_of = |t: Time| strip.left() + 8.0 + ((t.seconds() / len) as f32) * (strip.width() - 16.0);
        let t_of = |x: f32| Time::from_seconds((((x - strip.left() - 8.0) / (strip.width() - 16.0)) as f64 * len).clamp(0.0, len));
        let keys = pc.frame.keys().to_vec();
        for w in keys.windows(2) {
            let (a, b) = (x_of(w[0].time), x_of(w[1].time));
            sp.line_segment([pos2(a, strip.center().y), pos2(b, strip.center().y)], Stroke::new(2.0, Color32::from_rgb(110, 110, 130)));
            sp.text(pos2((a + b) / 2.0, strip.top() + 8.0), Align2::CENTER_CENTER, w[0].curve.label(), FontId::proportional(10.0), Color32::GRAY);
        }
        let mut hovered_key = None;
        for (i, kf) in keys.iter().enumerate() {
            let x = x_of(kf.time);
            let at_cursor = (kf.time - local).0.abs() <= tolerance.0;
            let c = if at_cursor { orange } else { Color32::from_rgb(200, 200, 215) };
            let p = pos2(x, strip.center().y);
            sp.add(egui::Shape::convex_polygon(vec![p + vec2(0.0, -8.0), p + vec2(8.0, 0.0), p + vec2(0.0, 8.0), p + vec2(-8.0, 0.0)], c, Stroke::new(1.0, Color32::BLACK)));
            if sresp.hover_pos().is_some_and(|h| h.distance(p) < 10.0) {
                hovered_key = Some(i);
            }
        }
        let cx = x_of(local);
        sp.vline(cx, strip.y_range(), Stroke::new(1.5, Color32::from_rgb(255, 140, 40)));
        sp.text(pos2(strip.left() + 6.0, strip.bottom() - 8.0), Align2::LEFT_CENTER, rate.timecode(local), FontId::monospace(10.5), Color32::GRAY);

        if sresp.drag_started() {
            self.drag = hovered_key.filter(|i| *i > 0 || keys.len() > 1).map(|index| Drag::Key { index });
        }
        if sresp.clicked() || (sresp.dragged() && self.drag.is_none()) {
            if let Some(p) = sresp.interact_pointer_pos() {
                let t = t_of(p.x);
                let t = crate::timeline::snap_to_frame(e.start + t, rate);
                st.set_cursor(t);
            }
        }
        if let (true, Some(p), Some(Drag::Key { index })) = (sresp.dragged(), sresp.interact_pointer_pos(), &self.drag) {
            let t = crate::timeline::snap_to_frame(t_of(p.x), rate);
            let mut p2 = pc.clone();
            let v = p2.frame.keys()[*index].value;
            let ni = p2.frame.move_key(*index, t, v);
            self.drag = Some(Drag::Key { index: ni });
            new_pc = Some(p2);
        }
        let mut menu_pc = None;
        if let Some(i) = hovered_key {
            sresp.clone().on_hover_text(tr!("Keyframe {time} — drag to move it, right-click for the curve", time = rate.timecode(keys[i].time)));
        }
        sresp.context_menu(|ui| {
            let i = keys.iter().rposition(|k| k.time <= local + tolerance).unwrap_or(0);
            ui.label(tr!("Keyframe {time}", time = rate.timecode(keys[i].time)));
            for c in Curve::ALL {
                if ui.selectable_label(keys[i].curve == c, c.label()).clicked() {
                    let mut p2 = pc.clone();
                    p2.frame.set_curve(i, c);
                    menu_pc = Some(p2);
                    ui.close();
                }
            }
            if keys.len() > 1 && ui.button(tr!("Delete this keyframe")).clicked() {
                let mut p2 = pc.clone();
                p2.frame.remove(i);
                menu_pc = Some(p2);
                ui.close();
            }
        });
        if menu_pc.is_some() {
            new_pc = menu_pc;
        }
        ui.horizontal(|ui| {
            if ui.button(format!("◆ {}", tr!("Keyframe at cursor"))).clicked() {
                let mut p2 = pc.clone();
                edit::add_key_keeping_value(&mut p2.frame, local);
                new_pc = Some(p2);
            }
            let at = keys.iter().position(|k| (k.time - local).0.abs() <= tolerance.0);
            if ui.add_enabled(at.is_some() && keys.len() > 1, egui::Button::new(tr!("Delete keyframe"))).clicked() {
                let mut p2 = pc.clone();
                p2.frame.remove(at.unwrap_or(0));
                new_pc = Some(p2);
            }
            ui.label(egui::RichText::new(trn!("{n} keyframe · changing the frame creates a key at the cursor", "{n} keyframes · changing the frame creates a key at the cursor", keys.len())).size(11.5).color(Color32::GRAY));
        });

        if resp.drag_stopped() || sresp.drag_stopped() {
            self.drag = None;
        }

        // ---- Applying ----
        if new_rect.is_some() || new_pc.is_some() {
            let mut pc = new_pc.unwrap_or(pc);
            if let Some(r) = new_rect {
                // During a drag we start again from the starting frame: the key at the cursor is
                // created at the first movement, then updated.
                set_at(&mut pc.frame, local, tolerance, r);
            }
            if let Some(ev) = edit::video_event_mut(&mut st.doc.project, id) {
                ev.pan_crop = Some(pc);
            }
            st.live(n_("Pan/Crop"));
        }
    }
}
