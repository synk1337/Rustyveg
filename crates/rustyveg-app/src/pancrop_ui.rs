//! Pan/Crop panel: the "F" frame placed on the source image (opened by a video event's
//! Pan/Crop icon; dockable like the other panels).
//!
//! - drag inside the frame: move it (pan);
//! - drag a corner: resize it around the center (zoom), proportions locked
//!   by default;
//! - drag outside the frame: rotate (Shift: by 15°);
//! - mouse wheel: zoom;
//! - right-click: the frame's options (reset, fit, fill, center, zoom 100 %, straighten, quarter
//!   turns, proportions, flips, copy and paste, keyframes).
//!
//! Besides the frame itself, the panel offers ready-made camera moves ([`crate::moves_ui`]), a
//! subject for the frame to follow, and the options of the picture (bars, motion blur, flips).
//!
//! Under it, the clip's keyframes on a timeline of their own: a ruler (click or drag: the
//! cursor), the "Position" track (click: the cursor or a keyframe, drag a keyframe: moves it,
//! double-click: adds one, right-click: its curve and options), the wheel zooms around the mouse
//! (Shift: scrolls) and a scroll bar shows when zoomed in.
//!
//! As in Vegas, every change is made **at the cursor instant**: if no keyframe
//! exists there, one is created. Placing the cursor at the end and zooming is therefore enough
//! to make a "Ken Burns effect".

use rveg_core::i18n::{n_, trc};
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, Time, tr, trn};
use rveg_engine::edit;
use rveg_engine::{Id, VideoEvent};
use rveg_video::secondary::WindowShape;
use rveg_video::{Bars, CropRect, Follow, PanCrop, VideoSource};
use eframe::egui::{self, Align2, Color32, PointerButton, Pos2, Rect, Sense, Stroke, pos2, vec2};

use crate::app::State;
use crate::{icons, theme};
use crate::inspector::set_at;
use crate::timeline::{BG, CURSOR, DIM, HEADER_BG, LANE_A, TEXT, ruler_steps, snap_to_frame};

/// The keyframe timeline: its header column, ruler, track and scroll bar (px).
const HEAD_W: f32 = 96.0;
const RULER_H: f32 = 22.0;
const LANE_H: f32 = 34.0;
const BAR_H: f32 = 10.0;
/// Room at both ends of the clip in the track (px), so its first and last keys can be grabbed.
const PAD: f32 = 10.0;
/// Selected keyframes.
const SELECTED: Color32 = theme::ACCENT;

/// What the panel shows above the keyframes.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
enum Mode {
    #[default]
    Frame,
    Moves,
    Follow,
    Options,
}

enum Drag {
    Move { start: CropRect, p0: Pos2 },
    Corner { start: CropRect },
    Rotate { start: CropRect, a0: f64 },
    /// The keyframes `picked` (indices in `start`, the keys when the drag began), `anchor` the one
    /// held, from instant `t0`.
    Keys { start: Vec<Keyframe<CropRect>>, picked: Vec<usize>, anchor: usize, t0: Time },
    /// A frame drawn from `from` that selects the keyframes it covers, besides those `before`.
    Marquee { from: Pos2, before: Vec<Time> },
    /// The cursor, along the ruler.
    Scrub,
    /// The scroll bar's thumb, grabbed `grab` px from its left.
    Thumb { grab: f32 },
}

/// What the keyframe timeline shows: for which clip, its zoom (pixels per second; `None`: the
/// whole clip) and its first instant (s from the clip's start).
#[derive(Default)]
struct KeyView {
    clip: Option<Id>,
    px_per_sec: Option<f32>,
    scroll: f64,
    /// The cursor last seen (local): when it moves out of sight, the view follows it.
    seen: Time,
    /// The zoom that shows the whole clip, as last laid out.
    fit: f32,
}

/// What the panel changes this frame.
#[derive(Default)]
struct Change {
    /// The frame at the cursor (a keyframe is made there if needed).
    rect: Option<CropRect>,
    /// The whole Pan/Crop (keyframes, options).
    pc: Option<PanCrop>,
    /// What it did, for the history ("Pan/Crop" otherwise).
    label: Option<&'static str>,
    /// Back to the default frame, every keyframe removed.
    reset: bool,
    /// The cursor (s from the clip's start).
    cursor: Option<Time>,
}

pub struct PanCropEditor {
    mode: Mode,
    texture: Option<((usize, i64), egui::TextureHandle)>,
    drag: Option<Drag>,
    lock_aspect: bool,
    /// The frame copied ("Copy the frame"), to paste at another instant or on another clip.
    copied: Option<CropRect>,
    view: KeyView,
    /// Under the mouse when the keyframe timeline's menu opened: a keyframe (its index), the
    /// instant.
    menu_at: (Option<usize>, Time),
    /// The keyframes selected (their instants): Delete removes them, their curve changes together.
    selected: Vec<Time>,
    /// When the panel was last drawn, and where: a click outside it lets go of the selection.
    drawn_at: Option<std::time::Instant>,
    area: Rect,
    /// Automated captures: every keyframe selected, the keyframes zoomed in by this factor, at
    /// the next drawing.
    pub capture: (bool, f32),
    /// Where the panel ends (y): the picture takes what the rest leaves.
    bottom: f32,
    /// The whole panel scrolls: there is little room.
    scrolled: bool,
    /// The height of the buttons under the keyframes, as last laid out (one or two rows).
    row_h: f32,
}

impl Default for PanCropEditor {
    fn default() -> Self {
        PanCropEditor { mode: Mode::Frame, texture: None, drag: None, lock_aspect: true, copied: None, view: KeyView::default(), menu_at: (None, Time::ZERO), selected: Vec::new(), drawn_at: None, area: Rect::NOTHING, capture: (false, 1.0), bottom: 0.0, scrolled: false, row_h: 24.0 }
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

/// The corners of a frame, in source pixels.
pub(crate) fn corners(r: &CropRect) -> [(f64, f64); 4] {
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
        // A click elsewhere (not in a menu of the panel) lets go of the selected keyframes.
        let pressed = ui.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten());
        if pressed.is_some_and(|p| !self.area.contains(p)) && !egui::Popup::is_any_open(ui.ctx()) {
            self.selected.clear();
        }
        self.area = ui.max_rect();
        self.drawn_at = Some(std::time::Instant::now());
        if st.pancrop.is_some_and(|id| edit::video_event(&st.doc.project, id).is_none()) {
            st.pancrop = None;
            self.drag = None;
        }
        let target = st.pancrop.or_else(|| match st.selection.as_slice() {
            [id] if edit::video_event(&st.doc.project, *id).is_some() => Some(*id),
            _ => None,
        });
        let Some(id) = target else {
            theme::empty(ui, icons::ZONE, tr!("Click the Pan/Crop icon of a video event (top right of the clip) to reframe it here."));
            return;
        };
        let Some(e) = edit::video_event(&st.doc.project, id).cloned() else { return };
        let name = st.doc.project.media_item(e.media).map_or("?".into(), |m| m.name.clone());
        // On a small screen, the panel scrolls rather than hide the keyframes.
        const LEAST: f32 = 330.0;
        self.scrolled = ui.available_height() < LEAST;
        if self.scrolled {
            theme::scroll(ui, "pancrop", |ui| {
                self.bottom = ui.cursor().top() + LEAST;
                self.contents(ui, st, id, &e, &name);
            });
        } else {
            self.bottom = ui.cursor().top() + ui.available_height();
            self.contents(ui, st, id, &e, &name);
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui, st: &mut State, id: Id, e: &VideoEvent, name: &str) {
        let rate = st.doc.project.settings.frame_rate;
        let (out_w, out_h) = (st.doc.project.settings.width, st.doc.project.settings.height);
        let out_aspect = out_w as f64 / out_h as f64;
        let src = st.rt.video(e.media);
        let (sw, sh) = src.size();
        let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
        let pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::default_for((sw, sh), (out_w, out_h)));
        let (src_size, out) = ((sw, sh), (out_w, out_h));
        let rect = pc.rect_at(local, src_size, out);
        let tolerance = rate.frame_duration().scale(0.5);
        let mut ch = Change::default();
        let mode = &mut self.mode;
        let modes = [
            (Mode::Frame, trc("pan/crop", "Frame"), tr!("What shows of the picture: move, size and turn the frame on it")),
            (Mode::Moves, trc("camera", "Moves"), tr!("Ready-made camera moves, over the clip or on the beat")),
            (Mode::Follow, trc("camera", "Follow"), tr!("The frame follows a face or an object")),
            (Mode::Options, tr!("Options"), tr!("Bars, motion blur, flips")),
        ];
        // Beside the clip's name where there is room, to leave as much as possible to the picture.
        let width = theme::choice_width(ui, &modes);
        if ui.available_width() - width >= 130.0 {
            let room = vec2(ui.available_width(), 28.0);
            ui.allocate_ui_with_layout(room, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let left = ui.available_width() - width - ui.spacing().item_spacing.x;
                ui.allocate_ui_with_layout(vec2(left, theme::ROW), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(left);
                    theme::title(ui, icons::FILM, name, "");
                });
                theme::choice(ui, mode, &modes);
            });
        } else {
            theme::title(ui, icons::FILM, name, "");
            theme::choice(ui, mode, &modes);
        }
        ui.add_space(2.0);
        self.picture(ui, st, id, e, local);
        // ---- What the mode offers ----
        let keys_h = RULER_H + LANE_H + BAR_H + self.row_h + 2.0 * ui.spacing().item_spacing.y + 4.0;
        match self.mode {
            Mode::Frame => self.frame_tools(ui, rect, src_size, out_aspect, &mut ch),
            Mode::Follow => follow_tools(ui, st, id, &pc, rect, src_size, out_aspect, &mut ch),
            Mode::Moves | Mode::Options => {
                // In the place of the picture, to scroll through.
                // Its scroll bar beside that of the panel, on a small screen.
                let width = ui.available_width() - if self.scrolled { theme::MARGIN } else { 0.0 };
                let (area, _) = ui.allocate_exact_size(vec2(width, (self.bottom - ui.cursor().top() - keys_h).max(110.0)), Sense::hover());
                let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(area));
                inner.set_clip_rect(area.expand2(vec2(theme::MARGIN, 0.0)).intersect(ui.clip_rect()));
                let moves = self.mode == Mode::Moves;
                let sample = self.texture.as_ref().map(|(_, t)| crate::moves_ui::Sample { texture: t.id(), size: src_size });
                theme::scroll(&mut inner, ("pancrop", moves), |ui| {
                    if moves {
                        if crate::moves_ui::options(ui, &mut st.moves.options) {
                            crate::moves_ui::renew(st, id);
                        }
                        ui.add_space(4.0);
                        crate::moves_ui::gallery(ui, st, id, sample);
                    } else {
                        options(ui, &pc, &mut ch);
                    }
                });
            }
        }
        if matches!(self.mode, Mode::Frame | Mode::Follow) {
            self.canvas(ui, st, e, &pc, rect, local, src_size, out, keys_h, &mut ch);
        }
        let keys = pc.frame.keys();
        let at_cursor = keys.iter().position(|k| (k.time - local).0.abs() <= tolerance.0);

        // ---- Keyframes ----
        ui.add_space(4.0);
        self.timeline(ui, id, e, &pc, local, rate, &mut ch);
        let rule = trn!("{n} keyframe · changing the frame creates a key at the cursor", "{n} keyframes · changing the frame creates a key at the cursor", keys.len());
        let row = theme::flow(ui, |ui| {
            if ui.add_enabled(at_cursor.is_none(), egui::Button::new(icons::with(icons::KEY, tr!("Keyframe at cursor")))).on_hover_text(&rule).on_disabled_hover_text(&rule).clicked() {
                let mut p = pc.clone();
                p.add_key(local);
                ch.pc = Some(p);
            }
            if self.selected.is_empty() {
                if ui.add_enabled(at_cursor.is_some() && keys.len() > 1, egui::Button::new(tr!("Delete keyframe"))).clicked() {
                    let mut p = pc.clone();
                    p.frame.remove(at_cursor.unwrap_or(0));
                    ch.pc = Some(p);
                }
            } else if ui.button(delete_label(self.selected.len())).on_hover_text(tr!("Or press Delete")).clicked() {
                ch.pc = Some(without(&pc, &self.selected, local));
                self.selected.clear();
            }
            // A space, not a separator, and the zoom buttons together: on a narrow panel they go
            // to a second row as one group.
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::tool(ui, icons::MINUS, tr!("Zoom out")).clicked() {
                    self.zoom_by(1.0 / 1.6, local.seconds());
                }
                if theme::tool(ui, icons::PLUS, tr!("Zoom in")).clicked() {
                    self.zoom_by(1.6, local.seconds());
                }
                if ui.add_enabled(self.view.px_per_sec.is_some(), egui::Button::new(tr!("Whole clip"))).on_hover_text(tr!("Zoom to see the whole clip")).clicked() {
                    self.view.px_per_sec = None;
                }
            });
        });
        let h = row.response.rect.height();
        if (h - self.row_h).abs() > 0.5 {
            self.row_h = h;
            ui.ctx().request_repaint();
        }

        // ---- Applying ----
        if ch.reset {
            if let Some(ev) = edit::video_event_mut(&mut st.doc.project, id) {
                ev.pan_crop = None;
            }
            st.live(n_("Pan/Crop"));
        } else if ch.rect.is_some() || ch.pc.is_some() {
            let mut pc = ch.pc.unwrap_or(pc);
            if let Some(r) = ch.rect {
                // During a drag we start again from the starting frame: the key at the cursor is
                // created at the first movement, then updated.
                let keyed = pc.keyed_for(r, local, src_size);
                set_at(&mut pc.frame, local, tolerance, keyed);
            }
            if let Some(ev) = edit::video_event_mut(&mut st.doc.project, id) {
                ev.pan_crop = Some(pc);
            }
            st.live(ch.label.unwrap_or(n_("Pan/Crop")));
        }
        if let Some(t) = ch.cursor {
            st.set_cursor(snap_to_frame(e.start + t, rate));
        }
    }

    /// What the panel shows: `frame`, `moves`, `follow` or `options` (captures).
    pub fn set_mode(&mut self, name: &str) {
        self.mode = match name {
            "moves" => Mode::Moves,
            "follow" => Mode::Follow,
            "options" => Mode::Options,
            _ => Mode::Frame,
        };
    }

    /// The usual frames, and the numbers of the one at the cursor.
    fn frame_tools(&mut self, ui: &mut egui::Ui, rect: CropRect, (sw, sh): (u32, u32), out_aspect: f64, ch: &mut Change) {
        // The whole source in a frame turned by `rotation`.
        let fit = |rotation: f64| CropRect::fit_turned(sw, sh, out_aspect, rotation);
        theme::flow(ui, |ui| {
            if ui.button(tr!("Fit to output")).on_hover_text(tr!("The whole source visible, with bars if needed")).clicked() {
                ch.rect = Some(fit(rect.rotation));
            }
            if ui.button(tr!("Fill output")).on_hover_text(tr!("Crop to remove the bars")).clicked() {
                ch.rect = Some(CropRect::fill_turned(sw, sh, out_aspect, rect.rotation));
            }
            if ui.button(trc("verb", "Center")).clicked() {
                ch.rect = Some(rect.centered_at(sw as f64 / 2.0, sh as f64 / 2.0));
            }
            ui.checkbox(&mut self.lock_aspect, tr!("Lock aspect ratio"));
        });
        theme::flow(ui, |ui| {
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
            let zoom = (fit(r.rotation).width / r.width) * 100.0;
            ui.label(theme::note(tr!("zoom {value}%", value = format!("{zoom:.0}"))));
            if c {
                ch.rect = Some(r);
            }
        });
    }

    /// Reads the source's picture at the cursor instant; for an adjustment clip, what lies beneath
    /// it (again after each edit).
    fn picture(&mut self, ui: &egui::Ui, st: &State, id: Id, e: &VideoEvent, local: Time) {
        let src = st.rt.video(e.media);
        let (sw, sh) = src.size();
        let rate = st.doc.project.settings.frame_rate;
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
                let f = src.frame_for(index, (tw.max(1), th.max(1)), true);
                if (tw, th) == f.size() { f } else { f.downscale(tw.max(1), th.max(1)) }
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
    }

    /// The source's picture with the frame on it, to move, size and turn.
    #[allow(clippy::too_many_arguments)]
    fn canvas(&mut self, ui: &mut egui::Ui, st: &State, e: &VideoEvent, pc: &PanCrop, rect: CropRect, local: Time, (sw, sh): (u32, u32), out: (u32, u32), keys_h: f32, ch: &mut Change) {
        let rate = st.doc.project.settings.frame_rate;
        let tolerance = rate.frame_duration().scale(0.5);
        let out_aspect = out.0 as f64 / out.1 as f64;
        let fit = |rotation: f64| CropRect::fit_turned(sw, sh, out_aspect, rotation);
        let (canvas, resp) = ui.allocate_exact_size(vec2(ui.available_width(), (self.bottom - ui.cursor().top() - keys_h).max(110.0)), Sense::click_and_drag());
        let painter = ui.painter_at(canvas);
        painter.rect_filled(canvas, theme::ROUND, theme::STAGE);
        let k = (canvas.width() as f64 / (sw as f64 * 1.5)).min(canvas.height() as f64 / (sh as f64 * 1.5));
        let origin = canvas.center() - vec2((sw as f64 * k / 2.0) as f32, (sh as f64 * k / 2.0) as f32);
        let to_screen = |x: f64, y: f64| pos2(origin.x + (x * k) as f32, origin.y + (y * k) as f32);
        let to_src = |p: Pos2| (((p.x - origin.x) as f64) / k, ((p.y - origin.y) as f64) / k);

        let src_rect = Rect::from_min_max(to_screen(0.0, 0.0), to_screen(sw as f64, sh as f64));
        if let Some((_, tex)) = &self.texture {
            painter.image(tex.id(), src_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(150));
        }
        painter.rect_stroke(src_rect, 0.0, Stroke::new(1.0, theme::FAINT), egui::StrokeKind::Outside);

        crate::moves_ui::draw_path(&painter, pc, e.length, (sw, sh), out, to_screen);

        // The frame, and its "F" as the output shows it (turned, mirrored).
        let shown = ch.rect.unwrap_or(rect);
        let pts: Vec<Pos2> = corners(&shown).iter().map(|(x, y)| to_screen(*x, *y)).collect();
        // While a subject is chosen, the frame only shows: its window takes the mouse.
        let following = self.mode == Mode::Follow && pc.follow.is_some();
        let orange = if following { theme::ACCENT } else { theme::MARK };
        painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(2.0, orange)));
        if !following {
            for p in &pts {
                painter.rect_filled(Rect::from_center_size(*p, vec2(9.0, 9.0)), 1.0, orange);
            }
        }
        if !following {
            let center = to_screen(shown.center_x, shown.center_y);
            let size = shown.width.abs().min(shown.height.abs()) * 0.22;
            let mirror = (if pc.flip_h { -size } else { size }, if pc.flip_v { -size } else { size });
            let (sin, cos) = shown.rotation.to_radians().sin_cos();
            let at = |x: f64, y: f64| {
                let (x, y) = (x * mirror.0, y * mirror.1);
                to_screen(shown.center_x + x * cos - y * sin, shown.center_y + x * sin + y * cos)
            };
            let f_stroke = Stroke::new(((size * k) as f32 / 9.0).clamp(1.5, 5.0), orange.gamma_multiply(0.8));
            for (a, b) in [((-0.3, -0.5), (-0.3, 0.5)), ((-0.3, -0.5), (0.35, -0.5)), ((-0.3, 0.0), (0.2, 0.0))] {
                painter.line_segment([at(a.0, a.1), at(b.0, b.1)], f_stroke);
            }
            painter.circle_stroke(center, 4.0, Stroke::new(1.0, orange));
        }

        // ---- Interaction with the frame ----
        let hover_corner = |p: Pos2| pts.iter().position(|c| c.distance(p) < 10.0);
        let inside = |p: Pos2| {
            let (x, y) = to_src(p);
            let (lx, ly) = to_local(&rect, x, y);
            lx.abs() <= rect.width / 2.0 && ly.abs() <= rect.height / 2.0
        };
        let over = ui.input(|i| i.pointer.hover_pos()).filter(|_| ui.rect_contains_pointer(canvas) && (resp.hovered() || following));
        if let Some(p) = over {
            if self.drag.is_none() && !following {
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
                // The wheel was for the frame, not for the panel around it.
                ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
                ch.rect = Some(rect.zoom(1.0015f64.powf(scroll as f64)));
            }
        }
        if resp.drag_started_by(PointerButton::Primary) {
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
        if let (true, Some(p)) = (resp.dragged_by(PointerButton::Primary), resp.interact_pointer_pos()) {
            let (x, y) = to_src(p);
            match &self.drag {
                Some(Drag::Move { start, p0 }) => {
                    let d = p - *p0;
                    ch.rect = Some(start.centered_at(start.center_x + d.x as f64 / k, start.center_y + d.y as f64 / k));
                }
                Some(Drag::Corner { start }) => {
                    let (lx, ly) = to_local(start, x, y);
                    let (mut w, mut h) = ((2.0 * lx.abs()).max(4.0), (2.0 * ly.abs()).max(4.0));
                    if self.lock_aspect {
                        let s = (w / start.width).max(h / start.height);
                        (w, h) = (start.width * s, start.height * s);
                    }
                    ch.rect = Some(CropRect { width: w, height: h, ..*start });
                }
                Some(Drag::Rotate { start, a0 }) => {
                    let a = (y - start.center_y).atan2(x - start.center_x).to_degrees();
                    let mut rot = start.rotation + (a - a0);
                    if ui.input(|i| i.modifiers.shift) {
                        rot = (rot / 15.0).round() * 15.0;
                    }
                    ch.rect = Some(start.rotated(rot));
                }
                _ => {}
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
        }

        if following {
            self.subject(ui, pc, local, tolerance, canvas, (to_screen(sw as f64 / 2.0, sh as f64 / 2.0), (sh as f64 * k) as f32), (sw, sh), ch);
            return;
        }

        // ---- The frame's options (right-click) ----
        let keys = pc.frame.keys();
        let at_cursor = keys.iter().position(|k| (k.time - local).0.abs() <= tolerance.0);
        resp.context_menu(|ui| {
            ui.label(theme::note(tr!("Frame at {time}", time = rate.timecode(local))));
            let mut pick = |ui: &mut egui::Ui, text: &str, hint: &str, r: CropRect| {
                let b = ui.button(text);
                let b = if hint.is_empty() { b } else { b.on_hover_text(hint) };
                if b.clicked() {
                    ch.rect = Some(r);
                    ui.close();
                }
            };
            pick(ui, tr!("Reset the frame"), tr!("The whole source, upright, at the output's proportions"), CropRect::fit(sw, sh, out_aspect));
            pick(ui, tr!("Fit to output"), tr!("The whole source visible, with bars if needed"), fit(rect.rotation));
            pick(ui, tr!("Fill output"), tr!("Crop to remove the bars"), CropRect::fill_turned(sw, sh, out_aspect, rect.rotation));
            pick(ui, trc("verb", "Center"), "", rect.centered_at(sw as f64 / 2.0, sh as f64 / 2.0));
            let whole = fit(rect.rotation);
            pick(ui, tr!("Zoom 100 %"), tr!("The size that shows the whole source, keeping the place and the angle"), CropRect { width: whole.width, height: whole.width * rect.height / rect.width, ..rect });
            ui.separator();
            pick(ui, tr!("Straighten (0°)"), "", rect.rotated(0.0));
            // A quarter turn keeps how close the frame is: zoomed in as much on the turned picture.
            let quarter = |turn: f64| {
                let rotation = (rect.rotation + turn + 180.0).rem_euclid(360.0) - 180.0;
                let s = fit(rotation).width / fit(rect.rotation).width;
                CropRect { width: rect.width * s, height: rect.height * s, rotation, ..rect }
            };
            pick(ui, tr!("Turn the picture 90° clockwise"), "", quarter(-90.0));
            pick(ui, tr!("Turn the picture 90° counterclockwise"), "", quarter(90.0));
            ui.separator();
            pick(ui, tr!("Match output aspect"), tr!("The frame takes the proportions of the project"), CropRect { height: rect.width / out_aspect, ..rect });
            pick(ui, tr!("Match source aspect"), tr!("The frame takes the proportions of the media"), CropRect { height: rect.width * sh as f64 / sw.max(1) as f64, ..rect });
            ui.separator();
            let (mut flip_h, mut flip_v, mut stretch) = (pc.flip_h, pc.flip_v, pc.stretch_to_fill);
            let flipped_h = ui.checkbox(&mut flip_h, tr!("Flip horizontally")).changed();
            let flipped_v = ui.checkbox(&mut flip_v, tr!("Flip vertically")).changed();
            ui.checkbox(&mut self.lock_aspect, tr!("Lock aspect ratio"));
            let stretched = ui.checkbox(&mut stretch, tr!("Stretch to fill")).changed();
            if flipped_h || flipped_v || stretched {
                ch.pc = Some(PanCrop { flip_h, flip_v, stretch_to_fill: stretch, ..pc.clone() });
            }
            ui.separator();
            if ui.button(tr!("Copy the frame")).clicked() {
                self.copied = Some(pc.keyed_at(local));
                ui.close();
            }
            if ui.add_enabled(self.copied.is_some(), egui::Button::new(tr!("Paste the frame"))).on_hover_text(tr!("At the cursor (a keyframe is made there if needed)")).clicked() {
                let mut p = pc.clone();
                set_at(&mut p.frame, local, tolerance, self.copied.unwrap_or(rect));
                ch.pc = Some(p);
                ui.close();
            }
            ui.separator();
            if ui.add_enabled(at_cursor.is_none(), egui::Button::new(tr!("Keyframe at cursor"))).clicked() {
                let mut p = pc.clone();
                p.add_key(local);
                ch.pc = Some(p);
                ui.close();
            }
            if ui.add_enabled(at_cursor.is_some() && keys.len() > 1, egui::Button::new(tr!("Delete keyframe"))).clicked() {
                let mut p = pc.clone();
                p.frame.remove(at_cursor.unwrap_or(0));
                ch.pc = Some(p);
                ui.close();
            }
            if ui.add_enabled(keys.len() > 1, egui::Button::new(tr!("Delete the other keyframes"))).on_hover_text(tr!("The frame at the cursor for the whole clip")).clicked() {
                ch.pc = Some(PanCrop { frame: Envelope::constant(pc.keyed_at(local)), ..pc.clone() });
                ui.close();
            }
            if ui.button(tr!("Reset Pan/Crop")).on_hover_text(tr!("Every keyframe and option removed: the default frame")).clicked() {
                ch.reset = true;
                ui.close();
            }
        });
    }

    /// The window around the subject the frame follows, to place on the picture (`center` and
    /// `height` of the picture on screen). Until it is tracked, the frame goes along with it.
    #[allow(clippy::too_many_arguments)]
    fn subject(&mut self, ui: &mut egui::Ui, pc: &PanCrop, local: Time, tolerance: Time, canvas: Rect, (center, height): (Pos2, f32), src: (u32, u32), ch: &mut Change) {
        let Some(mut follow) = pc.follow.clone() else { return };
        let map = crate::window_overlay::Map::upright(center, height);
        let mut chosen = Some(0);
        if crate::window_overlay::windows_overlay(ui, &map, std::slice::from_mut(&mut follow.window), &mut chosen, &mut Default::default(), local, tolerance, canvas, egui::Id::unique("pancrop subject")).is_some() {
            let placed = follow.window.track.is_none();
            let mut p = PanCrop { follow: Some(follow), ..pc.clone() };
            if placed {
                p.center_on_subject(src);
            }
            ch.pc = Some(p);
        }
    }

    /// Zooms the keyframe timeline by `factor` around instant `around` (s from the clip's start).
    fn zoom_by(&mut self, factor: f32, around: f64) {
        let v = &mut self.view;
        if v.fit <= 0.0 {
            return;
        }
        let pps = v.px_per_sec.unwrap_or(v.fit);
        let new = (pps * factor).max(v.fit);
        v.scroll = (around - (around - v.scroll) * pps as f64 / new as f64).max(0.0);
        v.px_per_sec = (new > v.fit * 1.0001).then_some(new);
    }

    /// Delete: the keyframes selected in the panel, if it shows some (else `false`, and the
    /// selected clips are deleted). The last one left keeps the frame at the cursor.
    pub fn delete_selected_keys(&mut self, st: &mut State) -> bool {
        let recent = self.drawn_at.is_some_and(|t| t.elapsed().as_secs_f32() < 0.5);
        let (Some(id), false, true) = (self.view.clip, self.selected.is_empty(), recent) else { return false };
        let Some(e) = edit::video_event(&st.doc.project, id) else { return false };
        let Some(pc) = e.pan_crop.clone() else { return false };
        let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
        let pc = without(&pc, &self.selected, local);
        if let Some(ev) = edit::video_event_mut(&mut st.doc.project, id) {
            ev.pan_crop = Some(pc);
        }
        st.live(n_("Delete keyframes"));
        self.selected.clear();
        true
    }

    /// The clip's keyframes on a timeline of their own: a header column, a ruler, the "Position"
    /// track and, zoomed in, a scroll bar.
    #[allow(clippy::too_many_arguments)]
    fn timeline(&mut self, ui: &mut egui::Ui, id: Id, e: &VideoEvent, pc: &PanCrop, local: Time, rate: FrameRate, ch: &mut Change) {
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), RULER_H + LANE_H + BAR_H), Sense::hover());
        let ruler = Rect::from_min_max(pos2(area.left() + HEAD_W, area.top()), pos2(area.right(), area.top() + RULER_H));
        let lane = Rect::from_min_max(pos2(ruler.left(), ruler.bottom()), pos2(area.right(), ruler.bottom() + LANE_H));
        let bar = Rect::from_min_max(pos2(ruler.left(), lane.bottom()), area.max);
        let head = Rect::from_min_max(area.min, pos2(ruler.left(), lane.bottom()));
        let len = e.length.seconds().max(1e-6);
        let keys = pc.frame.keys().to_vec();
        let tolerance = rate.frame_duration().scale(0.5);

        // ---- The view: zoom and scrolling ----
        if self.view.clip != Some(id) {
            self.view = KeyView { clip: Some(id), seen: local, ..KeyView::default() };
            self.selected.clear();
        }
        self.selected.retain(|t| keys.iter().any(|k| k.time == *t));
        let inner = (lane.width() - 2.0 * PAD).max(20.0);
        let fit = inner / len as f32;
        self.view.fit = fit;
        if self.capture != (false, 1.0) {
            if self.capture.0 {
                self.selected = keys.iter().map(|k| k.time).collect();
            }
            // As the + button: around the cursor.
            (self.view.px_per_sec, self.view.scroll) = (None, 0.0);
            self.zoom_by(self.capture.1, local.seconds());
            self.capture = (false, 1.0);
        }
        let most = (rate.fps() as f32 * 60.0).max(fit);
        let mut pps = self.view.px_per_sec.unwrap_or(fit).clamp(fit, most);
        let mut scroll = self.view.scroll;
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| area.contains(*p)) {
            let (delta, pinch, shift) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift));
            let along = delta.x + if shift { delta.y } else { 0.0 };
            let factor = pinch * if shift { 1.0 } else { 1.0015f32.powf(delta.y) };
            if factor != 1.0 {
                let around = scroll + ((p.x - lane.left() - PAD) / pps) as f64;
                let new = (pps * factor).clamp(fit, most);
                scroll = around - (around - scroll) * pps as f64 / new as f64;
                pps = new;
            }
            if along != 0.0 {
                scroll -= (along / pps) as f64;
            }
            if delta != egui::Vec2::ZERO {
                // The wheel was for the keyframes, not for the panel around them.
                ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            }
        }
        let span = inner as f64 / pps as f64;
        // A cursor that moves out of sight (playback, a jump) is followed.
        if local != self.view.seen && !matches!(self.drag, Some(Drag::Thumb { .. })) {
            let t = local.seconds();
            if t < scroll || t > scroll + span {
                scroll = t - span * 0.1;
            }
        }
        self.view.seen = local;
        scroll = scroll.clamp(0.0, (len - span).max(0.0));
        self.view.scroll = scroll;
        self.view.px_per_sec = (pps > fit * 1.0001).then_some(pps);
        let x_of = |t: f64| lane.left() + PAD + ((t - scroll) * pps as f64) as f32;
        let t_of = |x: f32| Time::from_seconds((scroll + ((x - lane.left() - PAD) / pps) as f64).clamp(0.0, len));
        let snap = |t: Time| snap_to_frame(t, rate).min(e.length);

        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, BG);

        // ---- Ruler ----
        painter.rect_filled(ruler, 0.0, theme::BAR);
        let rp = painter.with_clip_rect(ruler);
        let (label_step, minor) = ruler_steps(rate, pps);
        let first = ((scroll / minor).floor() * minor).max(0.0);
        let last = (scroll + span + (PAD / pps) as f64).min(len);
        let mut n = 0;
        loop {
            let t = first + minor * n as f64;
            if t > last + 1e-9 || n > 5000 {
                break;
            }
            let x = x_of(t);
            let is_label = ((t / label_step).round() * label_step - t).abs() < minor * 0.01;
            rp.vline(x, (ruler.bottom() - if is_label { 10.0 } else { 4.0 })..=ruler.bottom(), Stroke::new(1.0, DIM));
            if is_label {
                let label = rp.layout_no_wrap(rate.timecode(Time::from_seconds(t)), theme::digits(theme::TINY), DIM);
                // Whole, or not at all.
                if x + 3.0 + label.size().x <= ruler.right() {
                    rp.galley(pos2(x + 3.0, ruler.top() + 2.0), label, DIM);
                }
            }
            n += 1;
        }

        // ---- The "Position" track ----
        painter.rect_filled(lane, 0.0, LANE_A);
        let lp = painter.with_clip_rect(lane);
        let (start, end) = (x_of(0.0), x_of(len));
        // Outside the clip.
        lp.rect_filled(Rect::from_min_max(lane.min, pos2(start, lane.bottom())), 0.0, BG);
        lp.rect_filled(Rect::from_min_max(pos2(end, lane.top()), lane.max), 0.0, BG);
        let y = lane.center().y;
        let line = theme::FAINT;
        // The frame held before the first key and after the last.
        if let (Some(a), Some(b)) = (keys.first(), keys.last()) {
            lp.line_segment([pos2(start, y), pos2(x_of(a.time.seconds()), y)], Stroke::new(1.0, line.gamma_multiply(0.6)));
            lp.line_segment([pos2(x_of(b.time.seconds()), y), pos2(end, y)], Stroke::new(1.0, line.gamma_multiply(0.6)));
        }
        for w in keys.windows(2) {
            let (a, b) = (x_of(w[0].time.seconds()), x_of(w[1].time.seconds()));
            lp.line_segment([pos2(a, y), pos2(b, y)], Stroke::new(2.0, line));
            let label = lp.layout_no_wrap(w[0].curve.label().to_owned(), theme::font(theme::TINY), DIM);
            if label.size().x + 24.0 < b - a {
                lp.galley(pos2((a + b - label.size().x) / 2.0, lane.top() + 2.0), label, DIM);
            }
        }
        let lane_resp = ui.interact(lane, ui.scope_id().with(("pancrop keys", id)), Sense::click_and_drag());
        let hovered_key = lane_resp.hover_pos().and_then(|h| {
            let near = |i: usize| (h.x - x_of(keys[i].time.seconds())).abs();
            (0..keys.len()).filter(|&i| near(i) < 9.0 && (h.y - y).abs() < 14.0).min_by(|&a, &b| near(a).total_cmp(&near(b)))
        });
        // Smaller where they are many (a move on the beat, a hand-held camera).
        let gap = match keys.as_slice() {
            [a, .., b] => (x_of(b.time.seconds()) - x_of(a.time.seconds())) / (keys.len() - 1) as f32,
            _ => f32::MAX,
        };
        let size = (gap * 0.45).clamp(3.0, 7.0);
        for (i, kf) in keys.iter().enumerate() {
            let p = pos2(x_of(kf.time.seconds()), y);
            let here = (kf.time - local).0.abs() <= tolerance.0;
            let chosen = self.selected.contains(&kf.time);
            let r = if hovered_key == Some(i) { size + 2.0 } else { size };
            let c = if chosen { SELECTED } else if here { CURSOR } else if hovered_key == Some(i) { theme::BRIGHT } else { theme::TEXT };
            let edge = if chosen && here { Stroke::new(2.0, CURSOR) } else if chosen { Stroke::new(1.5, Color32::WHITE) } else { Stroke::new(1.0, Color32::BLACK) };
            lp.add(egui::Shape::convex_polygon(vec![p + vec2(0.0, -r), p + vec2(r, 0.0), p + vec2(0.0, r), p + vec2(-r, 0.0)], c, edge));
        }

        // ---- Header column ----
        painter.rect_filled(head, 0.0, HEADER_BG);
        painter.hline(head.x_range(), ruler.bottom(), Stroke::new(1.0, BG));
        painter.text(pos2(head.left() + 8.0, ruler.center().y), Align2::LEFT_CENTER, rate.timecode(local), theme::digits(12.0), CURSOR);
        painter.text(pos2(head.left() + 8.0, y), Align2::LEFT_CENTER, tr!("Position"), theme::font(12.0), TEXT);
        let count = if self.selected.is_empty() { format!("{} {}", icons::KEY, keys.len()) } else { format!("{}/{}", self.selected.len(), keys.len()) };
        painter.text(pos2(head.right() - 6.0, y), Align2::RIGHT_CENTER, count, theme::font(theme::TINY), if self.selected.is_empty() { DIM } else { SELECTED });

        // ---- Cursor ----
        let ruler_resp = ui.interact(ruler, ui.scope_id().with(("pancrop ruler", id)), Sense::click_and_drag());
        let cx = x_of(local.seconds());
        let hot = ruler_resp.hovered() || matches!(self.drag, Some(Drag::Scrub));
        if cx >= lane.left() && cx <= lane.right() {
            theme::playhead(&painter, cx, (ruler.top()..=lane.bottom()).into(), hot);
        }

        // ---- Scroll bar ----
        painter.rect_filled(bar, 0.0, theme::FIELD);
        // Zoomed in (not the whole clip, up to the rounding of `fit`).
        if pps > fit * 1.0001 {
            let w = ((span / len) as f32 * bar.width()).max(24.0).min(bar.width());
            let x = bar.left() + (scroll / (len - span)) as f32 * (bar.width() - w);
            let thumb = Rect::from_min_max(pos2(x, bar.top() + 2.0), pos2(x + w, bar.bottom() - 2.0));
            let bar_resp = ui.interact(bar, ui.scope_id().with(("pancrop bar", id)), Sense::click_and_drag());
            let grabbed = matches!(self.drag, Some(Drag::Thumb { .. }));
            painter.rect_filled(thumb, 3.0, if grabbed || bar_resp.hovered() { theme::DIM } else { theme::FAINT });
            let place = |left: f32| ((left - bar.left()) / (bar.width() - w).max(1.0)).clamp(0.0, 1.0) as f64 * (len - span);
            if bar_resp.drag_started_by(PointerButton::Primary) {
                if let Some(p) = bar_resp.interact_pointer_pos() {
                    self.drag = Some(Drag::Thumb { grab: if thumb.contains(p) { p.x - x } else { w / 2.0 } });
                }
            }
            if let (Some(Drag::Thumb { grab }), Some(p)) = (&self.drag, bar_resp.interact_pointer_pos().filter(|_| bar_resp.dragged())) {
                self.view.scroll = place(p.x - grab);
                ui.ctx().request_repaint();
            } else if bar_resp.clicked() {
                if let Some(p) = bar_resp.interact_pointer_pos() {
                    self.view.scroll = place(p.x - w / 2.0);
                }
            }
            if bar_resp.drag_stopped() {
                self.drag = None;
            }
        }

        // ---- Ruler: the cursor ----
        if ruler_resp.clicked() || ruler_resp.dragged_by(PointerButton::Primary) {
            if let Some(p) = ruler_resp.interact_pointer_pos() {
                ch.cursor = Some(t_of(p.x));
                self.drag = Some(Drag::Scrub);
            }
        }
        if ruler_resp.drag_stopped() || ruler_resp.clicked() {
            self.drag = None;
        }

        // ---- Track: select, move, add ----
        let ctrl = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
        if lane_resp.drag_started_by(PointerButton::Primary) {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(lane.center());
            self.drag = Some(match hovered_key {
                // A key: it and the others selected move together.
                Some(i) => {
                    if !self.selected.contains(&keys[i].time) {
                        if !ctrl {
                            self.selected.clear();
                        }
                        self.selected.push(keys[i].time);
                    }
                    let picked: Vec<usize> = (0..keys.len()).filter(|j| self.selected.contains(&keys[*j].time)).collect();
                    if keys.len() > 1 { Drag::Keys { start: keys.clone(), picked, anchor: i, t0: t_of(origin.x) } } else { Drag::Scrub }
                }
                // Elsewhere: a frame that selects the keys it covers (Ctrl: adds them).
                None => Drag::Marquee { from: origin, before: if ctrl { self.selected.clone() } else { Vec::new() } },
            });
        }
        if let (true, Some(p)) = (lane_resp.dragged_by(PointerButton::Primary), lane_resp.interact_pointer_pos()) {
            match &self.drag {
                Some(Drag::Keys { start, picked, anchor, t0 }) => {
                    // The keys keep their gaps, inside the clip; the cursor follows the one held.
                    let lo = picked.iter().map(|&j| start[j].time).min().unwrap_or(Time::ZERO);
                    let hi = picked.iter().map(|&j| start[j].time).max().unwrap_or(Time::ZERO);
                    let shift = snap(start[*anchor].time + (t_of(p.x) - *t0)) - start[*anchor].time;
                    let shift = shift.max(Time::ZERO - lo).min(e.length - hi);
                    let others = start.iter().enumerate().filter(|(j, _)| !picked.contains(j)).map(|(_, k)| k.clone());
                    let moved = picked.iter().map(|&j| Keyframe { time: start[j].time + shift, ..start[j] });
                    let mut p2 = pc.clone();
                    p2.frame = Envelope::from_keys(others.chain(moved));
                    self.selected = picked.iter().map(|&j| start[j].time + shift).collect();
                    ch.cursor = Some(start[*anchor].time + shift);
                    ch.pc = Some(p2);
                }
                Some(Drag::Marquee { from, before }) => {
                    let (a, b) = (from.x.min(p.x), from.x.max(p.x));
                    let mut chosen = before.clone();
                    for k in &keys {
                        let x = x_of(k.time.seconds());
                        if x >= a - 3.0 && x <= b + 3.0 && !chosen.contains(&k.time) {
                            chosen.push(k.time);
                        }
                    }
                    self.selected = chosen;
                    let frame = Rect::from_two_pos(pos2(a, from.y.clamp(lane.top() + 1.0, lane.bottom() - 1.0)), pos2(b, p.y.clamp(lane.top() + 1.0, lane.bottom() - 1.0)));
                    lp.rect_filled(frame, 0.0, SELECTED.gamma_multiply(0.15));
                    lp.rect_stroke(frame, 0.0, Stroke::new(1.0, SELECTED), egui::StrokeKind::Inside);
                }
                _ => {}
            }
        }
        if lane_resp.clicked() {
            if let Some(p) = lane_resp.interact_pointer_pos() {
                match hovered_key {
                    Some(i) => {
                        let t = keys[i].time;
                        if ctrl {
                            if let Some(at) = self.selected.iter().position(|s| *s == t) {
                                self.selected.remove(at);
                            } else {
                                self.selected.push(t);
                            }
                        } else {
                            self.selected = vec![t];
                            ch.cursor = Some(t);
                        }
                    }
                    None => {
                        if !ctrl {
                            self.selected.clear();
                        }
                        ch.cursor = Some(t_of(p.x));
                    }
                }
            }
        }
        if lane_resp.double_clicked() && hovered_key.is_none() {
            if let Some(p) = lane_resp.interact_pointer_pos() {
                let t = snap(t_of(p.x));
                let mut added = pc.clone();
                added.add_key(t);
                ch.pc = Some(added);
                ch.cursor = Some(t);
                self.selected = vec![t];
            }
        }
        if lane_resp.drag_stopped() {
            self.drag = None;
        }
        match hovered_key {
            Some(i) => {
                lane_resp.clone().on_hover_text(tr!("Keyframe {time} — drag to move it, right-click for the curve", time = rate.timecode(keys[i].time)));
            }
            None if self.drag.is_none() => {
                lane_resp.clone().on_hover_text(tr!("Click: the cursor · drag: select keyframes (Ctrl: add) · double-click: a keyframe · right-click: options · wheel: zoom (Shift: scroll)"));
            }
            None => {}
        }

        // ---- Right-click: the selected keyframes', a keyframe's or the track's options ----
        if lane_resp.secondary_clicked() {
            if let Some(p) = lane_resp.interact_pointer_pos() {
                if let Some(i) = hovered_key.filter(|i| !self.selected.contains(&keys[*i].time)) {
                    self.selected = vec![keys[i].time];
                }
                self.menu_at = (hovered_key, snap(t_of(p.x)));
            }
        }
        let picked: Vec<usize> = (0..keys.len()).filter(|j| self.selected.contains(&keys[*j].time)).collect();
        lane_resp.context_menu(|ui| match self.menu_at {
            (Some(i), _) if i < keys.len() => {
                let key = &keys[i];
                if picked.len() > 1 {
                    ui.label(theme::note(trn!("{n} keyframe selected", "{n} keyframes selected", picked.len())));
                } else {
                    ui.label(theme::note(tr!("Keyframe {time}", time = rate.timecode(key.time))));
                    if ui.button(tr!("Go to this keyframe")).clicked() {
                        ch.cursor = Some(key.time);
                        ui.close();
                    }
                }
                ui.separator();
                // The curve toward the next key, for each one selected.
                let targets = if picked.is_empty() { vec![i] } else { picked.clone() };
                for c in Curve::ALL {
                    let all = targets.iter().all(|&j| keys[j].curve == c);
                    if ui.selectable_label(all, c.label()).clicked() {
                        let mut p = pc.clone();
                        for &j in &targets {
                            p.frame.set_curve(j, c);
                        }
                        ch.pc = Some(p);
                        ui.close();
                    }
                }
                ui.separator();
                if picked.len() <= 1 {
                    if ui.button(tr!("Copy the frame")).clicked() {
                        self.copied = Some(key.value);
                        ui.close();
                    }
                    if ui.add_enabled(self.copied.is_some(), egui::Button::new(tr!("Paste the frame"))).clicked() {
                        let mut p = pc.clone();
                        p.frame.move_key(i, key.time, self.copied.unwrap_or(key.value));
                        ch.pc = Some(p);
                        ui.close();
                    }
                }
                if ui.add_enabled(keys.len() > 1, egui::Button::new(delete_label(targets.len()))).clicked() {
                    let times: Vec<Time> = targets.iter().map(|&j| keys[j].time).collect();
                    ch.pc = Some(without(pc, &times, local));
                    self.selected.clear();
                    ui.close();
                }
            }
            (_, t) => {
                ui.label(theme::note(rate.timecode(t)));
                if ui.button(tr!("Add a keyframe here")).clicked() {
                    let mut p = pc.clone();
                    p.add_key(t);
                    ch.pc = Some(p);
                    ch.cursor = Some(t);
                    ui.close();
                }
                if ui.add_enabled(self.copied.is_some(), egui::Button::new(tr!("Paste the frame here"))).clicked() {
                    let mut p = pc.clone();
                    if let Some(v) = self.copied {
                        match p.frame.keys().iter().position(|k| (k.time - t).0.abs() <= tolerance.0) {
                            Some(i) => {
                                let time = p.frame.keys()[i].time;
                                p.frame.move_key(i, time, v);
                            }
                            None => {
                                let curve = p.frame.keys()[p.frame.keys().partition_point(|k| k.time <= t).saturating_sub(1)].curve;
                                p.frame.insert(Keyframe::new(t, v, curve));
                            }
                        }
                    }
                    ch.pc = Some(p);
                    ch.cursor = Some(t);
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(keys.len() > 1, egui::Button::new(tr!("Select all keyframes"))).clicked() {
                    self.selected = keys.iter().map(|k| k.time).collect();
                    ui.close();
                }
                if !picked.is_empty() && ui.button(delete_label(picked.len())).clicked() {
                    ch.pc = Some(without(pc, &self.selected, local));
                    self.selected.clear();
                    ui.close();
                }
                if ui.add_enabled(self.view.px_per_sec.is_some(), egui::Button::new(tr!("Zoom to see the whole clip"))).clicked() {
                    self.view.px_per_sec = None;
                    ui.close();
                }
                if ui.add_enabled(keys.len() > 1, egui::Button::new(tr!("Delete the other keyframes"))).on_hover_text(tr!("The frame at the cursor for the whole clip")).clicked() {
                    ch.pc = Some(PanCrop { frame: Envelope::constant(pc.keyed_at(local)), ..pc.clone() });
                    ui.close();
                }
                if ui.button(tr!("Reset Pan/Crop")).on_hover_text(tr!("Every keyframe and option removed: the default frame")).clicked() {
                    ch.reset = true;
                    ui.close();
                }
            }
        });
    }
}

/// The options of the picture, whatever the frame does: its bars, its flips, how the frame moves.
fn options(ui: &mut egui::Ui, pc: &PanCrop, ch: &mut Change) {
    let mut p = pc.clone();
    let percent = |ui: &mut egui::Ui, v: &mut f32| {
        let mut x = *v * 100.0;
        if ui.add(egui::Slider::new(&mut x, 0.0..=100.0).suffix(trc("unit suffix", "%")).max_decimals(0)).changed() {
            *v = x / 100.0;
        }
    };
    #[derive(Copy, Clone, PartialEq)]
    enum Kind {
        Empty,
        Blur,
        Color,
    }
    theme::row(ui, tr!("Bars"), tr!("What shows around the picture, where it does not fill the frame"), |ui| {
        let was = match p.bars {
            Bars::Empty => Kind::Empty,
            Bars::Blur { .. } => Kind::Blur,
            Bars::Color(_) => Kind::Color,
        };
        let mut kind = was;
        theme::choice(ui, &mut kind, &[
            (Kind::Empty, trc("bars", "Empty"), tr!("The tracks beneath, or black")),
            (Kind::Blur, tr!("Blurred picture"), tr!("The picture itself, enlarged and blurred: for a phone video in a wide project")),
            (Kind::Color, tr!("Color"), ""),
        ]);
        if kind != was {
            p.bars = match kind {
                Kind::Empty => Bars::Empty,
                Kind::Blur => Bars::BLUR,
                Kind::Color => Bars::Color([0.02, 0.02, 0.025]),
            };
        }
    });
    match &mut p.bars {
        Bars::Empty => {}
        Bars::Blur { blur, dim } => {
            theme::row(ui, tr!("Blur"), "", |ui| percent(ui, blur));
            theme::row(ui, tr!("Darkness"), tr!("So that the picture in front stands out"), |ui| percent(ui, dim));
        }
        Bars::Color(c) => {
            theme::row(ui, tr!("Color"), "", |ui| {
                let mut color = [c[0], c[1], c[2], 1.0];
                if ui.color_edit_button_rgba_unmultiplied(&mut color).changed() {
                    *c = [color[0], color[1], color[2]];
                }
            });
        }
    }
    ui.add_space(4.0);
    theme::row(ui, tr!("Motion blur"), tr!("How long the shutter stays open while the frame moves: 0%, sharp; 50%, like a film camera"), |ui| percent(ui, &mut p.motion_blur));
    theme::row(ui, tr!("Zoom"), "", |ui| {
        ui.checkbox(&mut p.even, tr!("At an even pace")).on_hover_text(tr!("The picture grows as fast at the end as at the start. Otherwise, the size of the frame changes evenly, and a zoom in seems to speed up."));
    });
    theme::row(ui, tr!("Mirror"), "", |ui| {
        theme::flow(ui, |ui| {
            ui.checkbox(&mut p.flip_h, tr!("Flip horizontally"));
            ui.checkbox(&mut p.flip_v, tr!("Flip vertically"));
        });
    });
    theme::row(ui, tr!("Proportions"), "", |ui| {
        ui.checkbox(&mut p.stretch_to_fill, tr!("Stretch to fill"));
    });
    if p != *pc {
        ch.pc = Some(p);
    }
}

/// `pc` with a subject to follow, whose window is at first in the middle of the frame `rect` that
/// shows. The frame fills the output (a wide video in a tall project shows a slice of it); as large
/// as the picture, it could not go anywhere: it gets closer.
fn following(pc: &PanCrop, rect: CropRect, src: (u32, u32), out_aspect: f64) -> PanCrop {
    let mut p = pc.clone();
    let filling = |r: CropRect| r.seen(pc.fit(), out_aspect).kept_inside(src);
    let mut seen = filling(rect);
    let room = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)].into_iter().map(|d| seen.room(src, d)).fold(0.0, f64::max);
    let closer = if room < 0.04 * seen.width { 1.4 } else { 1.0 };
    p.frame = Envelope::from_keys(pc.frame.keys().iter().map(|k| Keyframe { value: filling(k.value).zoom(closer), ..*k }));
    seen = seen.zoom(closer);
    let h = src.1.max(1) as f64;
    let size = seen.width.min(seen.height) / h;
    let mut follow = Follow::default();
    follow.window.shape = Envelope::constant(WindowShape {
        x: ((seen.center_x - src.0 as f64 / 2.0) / h) as f32,
        y: ((seen.center_y - src.1 as f64 / 2.0) / h) as f32,
        width: (0.35 * size) as f32,
        height: (0.45 * size) as f32,
        ..WindowShape::default()
    });
    p.follow = Some(follow);
    p
}

/// The subject the frame follows: its tracking, and how the frame goes with it.
#[allow(clippy::too_many_arguments)]
fn follow_tools(ui: &mut egui::Ui, st: &mut State, id: Id, pc: &PanCrop, rect: CropRect, src: (u32, u32), out_aspect: f64, ch: &mut Change) {
    let Some(follow) = &pc.follow else {
        ui.horizontal(|ui| {
            if theme::main_button(ui, true, tr!("Follow a subject")).clicked() {
                ch.pc = Some(following(pc, rect, src, out_aspect));
                ch.label = Some(n_("Follow a subject"));
            }
            theme::help(ui, tr!("A window appears on the picture: place it over a face or an object, then track it. The frame goes with it, whatever its size and its keyframes."));
        });
        return;
    };
    let target = crate::tracker::TrackTarget { event: id, host: crate::tracker::WindowHost::Frame, window: 0 };
    let busy = st.tracking.busy();
    theme::flow(ui, |ui| {
        if !busy && theme::main_button(ui, true, tr!("Track the whole clip")).on_hover_text(tr!("From the cursor to the end, then to the start (Esc stops)")).clicked() {
            st.tracking.requests.push(crate::tracker::TrackRequest { target, forward: true, single: false, both: true });
        }
        crate::layers_ui::tracking_buttons(ui, &mut st.tracking, target);
        if busy {
            return;
        }
        if ui.button(tr!("Center it")).on_hover_text(tr!("The subject in the middle of the frame, all along. To place it elsewhere, move the frame.")).clicked() {
            let mut p = pc.clone();
            p.center_on_subject(src);
            ch.pc = Some(p);
        }
        if ui.button(tr!("Stop following")).clicked() {
            ch.pc = Some(PanCrop { follow: None, ..pc.clone() });
            ch.label = Some(n_("Stop following"));
        }
    });
    let mut f = follow.clone();
    theme::row(ui, tr!("Smoothness"), tr!("How calm the frame is: at 0, it is glued to the subject"), |ui| {
        ui.add(egui::Slider::new(&mut f.smooth, 0.0..=2.0).suffix(format!(" {}", tr!("s"))).max_decimals(2));
    });
    theme::flow(ui, |ui| {
        ui.checkbox(&mut f.size, tr!("Keep its size")).on_hover_text(tr!("The frame also zooms: the subject stays as large when it moves closer or farther away"));
        ui.checkbox(&mut f.inside, tr!("Stay in the picture")).on_hover_text(tr!("The frame stops at the edges of the picture: never any bars"));
    });
    if follow.window.track.is_none() {
        ui.label(theme::note(tr!("Place the window over the subject at the cursor, then track it.")));
    }
    if f != *follow {
        ch.pc = Some(PanCrop { follow: Some(f), ..pc.clone() });
    }
}

/// For the captures: blurred bars on the clip `id`, or its frame following what is at `window`
/// (x, y, width, height), tracked over the whole clip.
pub fn automate(st: &mut State, id: Id, window: &[f32]) {
    let out = (st.doc.project.settings.width, st.doc.project.settings.height);
    let Some(e) = edit::video_event(&st.doc.project, id) else { return };
    let (src, local) = (st.rt.video(e.media).size(), (st.cursor - e.start).max(Time::ZERO).min(e.length));
    let mut pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::default_for(src, out));
    if let [x, y, width, height] = *window {
        pc = following(&pc, pc.rect_at(local, src, out), src, out.0 as f64 / out.1 as f64);
        if let Some(f) = &mut pc.follow {
            f.window.shape = Envelope::constant(WindowShape { x, y, width, height, angle: 0.0, soft: 0.0, ..WindowShape::default() });
        }
        pc.center_on_subject(src);
        let target = crate::tracker::TrackTarget { event: id, host: crate::tracker::WindowHost::Frame, window: 0 };
        st.tracking.requests.push(crate::tracker::TrackRequest { target, forward: true, single: false, both: true });
    } else {
        pc.bars = Bars::BLUR;
    }
    st.doc.edit(n_("Pan/Crop"), |p| {
        if let Some(e) = edit::video_event_mut(p, id) {
            e.pan_crop = Some(pc);
        }
    });
}

/// "Delete this keyframe", or the `n` selected.
fn delete_label(n: usize) -> String {
    if n == 1 { tr!("Delete this keyframe").to_owned() } else { trn!("Delete the {n} selected keyframe", "Delete the {n} selected keyframes", n) }
}

/// `pc` without its keyframes at `times`; all of them: the frame at `local` for the whole clip.
fn without(pc: &PanCrop, times: &[Time], local: Time) -> PanCrop {
    let kept: Vec<_> = pc.frame.keys().iter().filter(|k| !times.contains(&k.time)).cloned().collect();
    let frame = if kept.is_empty() { Envelope::constant(pc.keyed_at(local)) } else { Envelope::from_keys(kept) };
    PanCrop { frame, ..pc.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_that_follows_has_room_to_move() {
        for (src, out) in [((1920, 1080), (1920, 1080)), ((1920, 1080), (1080, 1920)), ((1080, 1920), (1920, 1080))] {
            let aspect = out.0 as f64 / out.1 as f64;
            let pc = PanCrop::default_for(src, out);
            let p = following(&pc, pc.keyed_at(Time::ZERO), src, aspect);
            let r = p.rect_at(Time::ZERO, src, out);
            assert!(rveg_video::Placing::new(&r, p.fit(), out.0 as f64, out.1 as f64).covers(src), "{src:?} in {out:?}: {r:?}");
            assert!([(1.0, 0.0), (0.0, 1.0)].iter().any(|d| r.room(src, *d) > 0.1 * r.width.min(r.height)), "{src:?} in {out:?}: {r:?}");
            // The window: in the middle of what shows, smaller than it.
            let w = p.follow.unwrap().window.shape.value_at(Time::ZERO);
            assert!(w.width as f64 * (src.1 as f64) < r.width && w.height as f64 * (src.1 as f64) < r.height);
        }
    }

    #[test]
    fn deleting_selected_keyframes_keeps_the_others_or_the_frame_at_the_cursor() {
        let s = Time::from_seconds;
        let r = |zoom: f64| CropRect::full(100, 50).zoom(zoom);
        let pc = PanCrop::new(Envelope::from_keys([Keyframe::new(s(0.0), r(1.0), Curve::Linear), Keyframe::new(s(1.0), r(2.0), Curve::Linear), Keyframe::new(s(2.0), r(4.0), Curve::Smooth)]));
        let two = without(&pc, &[s(1.0)], s(0.5));
        assert_eq!(two.frame.keys().iter().map(|k| k.time).collect::<Vec<_>>(), vec![s(0.0), s(2.0)]);
        let none = without(&pc, &[s(0.0), s(1.0), s(2.0)], s(0.5));
        assert!(none.frame.is_constant());
        assert_eq!(none.frame.value_at(Time::ZERO), pc.keyed_at(s(0.5)));
    }
}
