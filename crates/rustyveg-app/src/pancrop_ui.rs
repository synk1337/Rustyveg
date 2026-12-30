//! Pan/Crop panel: the "F" frame placed on the source image (opened by a video event's
//! Pan/Crop icon; dockable like the other panels).
//!
//! - drag inside the frame: move it (pan);
//! - drag a corner: resize it around the center (zoom), proportions locked
//!   by default;
//! - drag outside the frame: rotate (Shift: by 15°);
//! - mouse wheel: zoom the view on the picture ([`crate::close_view`]), to place the frame precisely;
//!   middle button held: move the view. Ctrl + wheel sizes the frame, or the wheel alone if the user
//!   prefers so ([`PanCropEditor::wheel_frame`]);
//! - drag a keyframe on the way the frame goes ([`crate::path_ui`]): move it, wherever the cursor is;
//! - right-click: the frame's options (reset, fit, fill, center, zoom 100 %, straighten, quarter
//!   turns, proportions, flips, copy and paste, keyframes).
//!
//! Besides the frame itself, the panel offers ready-made camera moves ([`crate::moves_ui`]), a
//! subject for the frame to follow, and the options of the picture (bars, motion blur, flips).
//!
//! Under it, the clip's keyframes on a timeline of their own ([`crate::keys_view`]).
//!
//! Every change is made **at the cursor instant**: if no keyframe exists there, one is created. The
//! first one, at the start of the clip, counts like the others: what the start shows stays when the
//! frame is changed later. Placing the cursor at the end and zooming is therefore enough to make a
//! "Ken Burns effect". "Animate" turned off: one frame for the whole clip, wherever the cursor is.

use rveg_core::i18n::{n_, trc};
use rveg_core::{Envelope, FrameRate, Time, tr, trn};
use rveg_engine::attached::Scene;
use rveg_engine::attaching::Thing;
use rveg_engine::edit;
use rveg_engine::{Id, VideoEvent};
use rveg_video::{Bars, CropRect, PanCrop, VideoSource};
use eframe::egui::{self, Color32, PointerButton, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};

use crate::app::{FxTarget, State};
use crate::close_view::{CloseView, Stage};
use crate::crosses::Request;
use crate::curves::{What, Which};
use crate::{grip, icons, theme};
use crate::keys_clip::{self, Place};
use crate::keys_view::{Keys, KeysView, Lane, Press, Steps, Timed};
use crate::path_ui::{self, Way};
use crate::timeline::snap_to_frame;

/// The header column of the keyframes (px).
const HEAD_W: f32 = 96.0;

/// How wide the picture is read (px): at first, and at most once looked at from close.
const READ: u32 = 720;
const MOST: u32 = 4096;
/// How long the cursor rests before a finer picture is read (s).
const REST: f64 = 0.15;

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
    /// A corner, `beside` the mouse.
    Corner { start: CropRect, beside: Vec2 },
    Rotate { start: CropRect, a0: f64 },
    /// The keyframe at `time`, whose frame was `start`.
    Key { time: Time, start: CropRect, p0: Pos2 },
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
    /// The keyframes to copy, and where to paste those copied.
    copy: Option<Vec<Time>>,
    paste: Option<Place>,
    /// Shows them in the Curves panel.
    curves: bool,
}

/// The picture read: of what and at which frame, how wide.
struct Shown {
    key: (usize, i64),
    wide: u32,
    texture: egui::TextureHandle,
}

/// A finer one, being read in the background.
type Finer = std::sync::mpsc::Receiver<((usize, i64), u32, egui::ColorImage)>;

pub struct PanCropEditor {
    mode: Mode,
    texture: Option<Shown>,
    finer: Option<Finer>,
    /// How wide the picture is on screen (px), and since when it is the same one (s).
    detail: f32,
    since: f64,
    /// How close the picture is looked at, and of which clip.
    view: CloseView,
    viewed: Option<Id>,
    /// The mouse wheel sizes the frame, and zooms the view with Ctrl; otherwise the reverse.
    pub wheel_frame: bool,
    drag: Option<Drag>,
    lock_aspect: bool,
    /// The frame copied ("Copy the frame", on the picture), to paste at another instant or on another
    /// clip.
    copied: Option<CropRect>,
    /// The keyframe the menu was opened on, on the picture.
    point: Option<Time>,
    /// The timeline of its keyframes.
    pub keys: KeysView<PanCrop>,
    /// Where the panel ends (y): the picture takes what the rest leaves.
    bottom: f32,
    /// The whole panel scrolls: there is little room.
    scrolled: bool,
    /// The height of the buttons under the keyframes, as last laid out (one or two rows).
    row_h: f32,
}

impl PanCropEditor {
    pub fn new(wheel_frame: bool) -> Self {
        PanCropEditor { mode: Mode::Frame, texture: None, finer: None, detail: 0.0, since: 0.0, view: CloseView::default(), viewed: None, wheel_frame, drag: None, lock_aspect: true, copied: None, point: None, keys: KeysView::default(), bottom: 0.0, scrolled: false, row_h: 24.0 }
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

/// The size to read a picture of `size` at, `wide` pixels wide, at most `most` on its longest side.
fn read_size((w, h): (u32, u32), wide: u32, most: u32) -> (u32, u32) {
    let k = (wide as f64 / w.max(1) as f64).min(most as f64 / w.max(h).max(1) as f64);
    if k >= 1.0 { (w, h) } else { [w, h].map(|v| ((v as f64 * k).round() as u32).max(1)).into() }
}

/// How wide a picture of `size` is to be read to fill `detail` pixels on screen: twice as wide each
/// time, up to its own width.
fn finer(detail: f32, size: (u32, u32), most: u32) -> u32 {
    let mut wide = READ;
    while (wide as f32) < detail && read_size(size, wide, most).0 < read_size(size, u32::MAX, most).0 {
        wide *= 2;
    }
    wide
}

/// Frame `index` of a source, as the panel shows it.
fn read(src: &dyn VideoSource, index: i64, size: (u32, u32), wide: u32) -> egui::ColorImage {
    let (w, h) = read_size(size, wide, MOST);
    let f = src.frame_for(index, (w, h), true);
    image(&if (w, h) == f.size() { f } else { f.downscale(w, h) })
}

/// What lies beneath an adjustment clip, drawn over the whole source rectangle.
fn beneath(project: &rveg_engine::Project, rt: &rveg_engine::Runtime, id: Id, t: Time, (w, _): (u32, u32), wide: u32) -> egui::ColorImage {
    let q = rveg_engine::Quality::preview((wide as f32 / w.max(1) as f32).min(1.0));
    image(&rveg_engine::render_beneath(project, rt, id, t, q))
}

fn image(f: &rveg_video::Frame) -> egui::ColorImage {
    egui::ColorImage::from_rgb([f.width() as usize, f.height() as usize], &f.to_rgb8(rveg_video::Rgba::BLACK))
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

/// The frame `start` whose corner is brought to `(x, y)`, from its center in its own axes. With its
/// proportions (`locked`), it follows the mouse along its diagonal: every pixel counts, inward too.
fn sized(start: &CropRect, (x, y): (f64, f64), locked: bool) -> CropRect {
    let (w, h) = (start.width.abs() / 2.0, start.height.abs() / 2.0);
    if !locked {
        return CropRect { width: (2.0 * x.abs()).max(4.0), height: (2.0 * y.abs()).max(4.0), ..*start };
    }
    let s = ((x.abs() * w + y.abs() * h) / (w * w + h * h).max(1e-9)).max(4.0 / (2.0 * w.min(h)).max(1e-9));
    CropRect { width: start.width * s, height: start.height * s, ..*start }
}

impl PanCropEditor {
    /// Contents of the panel: the event chosen through its icon, otherwise the selected
    /// video event.
    pub fn panel(&mut self, ui: &mut egui::Ui, st: &mut State) {
        self.keys.let_go(ui);
        if st.pancrop.is_some_and(|id| edit::video_event(&st.doc.project, id).is_none()) {
            st.pancrop = None;
            self.drag = None;
        }
        let Some(id) = target(st) else {
            theme::empty(ui, icons::ZONE, tr!("Click the Pan/Crop icon of a video event (top right of the clip) to reframe it here."));
            return;
        };
        let Some(e) = edit::video_event(&st.doc.project, id).cloned() else { return };
        if st.rt.awaits_picture(e.media) {
            theme::empty(ui, icons::REFRESH, tr!("Reading…"));
            return;
        }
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
        let src = st.rt.shown(e);
        let (sw, sh) = src.size();
        let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
        let pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::default_for((sw, sh), (out_w, out_h))).settled(e.length);
        let (src_size, out) = ((sw, sh), (out_w, out_h));
        let rect = Scene::new(&st.doc.project, &st.rt).solved(e, &pc, local).rect_at(local, src_size, out);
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
        if matches!(self.mode, Mode::Moves | Mode::Options) {
            // Not on screen: as small as it comes.
            self.detail = 0.0;
        }
        self.picture(ui, st, id, e, local);
        // ---- What the mode offers ----
        let keys_h = KeysView::<PanCrop>::height(1, 1) + self.row_h + 2.0 * ui.spacing().item_spacing.y + 4.0;
        match self.mode {
            Mode::Frame => self.frame_tools(ui, rect, src_size, out_aspect, &mut ch),
            Mode::Follow => follow_tools(ui, st, e, &pc, src_size, &mut ch),
            Mode::Moves | Mode::Options => {
                // In the place of the picture, to scroll through.
                // Its scroll bar beside that of the panel, on a small screen.
                let width = ui.available_width() - if self.scrolled { theme::MARGIN } else { 0.0 };
                let (area, _) = ui.allocate_exact_size(vec2(width, (self.bottom - ui.cursor().top() - keys_h).max(110.0)), Sense::hover());
                let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(area));
                inner.set_clip_rect(area.expand2(vec2(theme::MARGIN, 0.0)).intersect(ui.clip_rect()));
                let moves = self.mode == Mode::Moves;
                let sample = self.texture.as_ref().map(|t| crate::moves_ui::Sample { texture: t.texture.id(), size: src_size });
                theme::scroll(&mut inner, ("pancrop", moves), |ui| {
                    if moves {
                        if crate::moves_ui::options(ui, &mut st.moves.options) {
                            crate::moves_ui::renew(st, id);
                        }
                        ui.add_space(4.0);
                        crate::moves_ui::gallery(ui, st, id, sample);
                    } else {
                        options(ui, &pc, &mut ch);
                        ui.add_space(4.0);
                        crate::inspector::points_follow_box(ui, tr!("Keyframes follow the clip's edges"), &mut st.points_follow);
                    }
                });
            }
        }
        if matches!(self.mode, Mode::Frame | Mode::Follow) {
            self.canvas(ui, st, e, &pc, rect, local, src_size, out, keys_h, &mut ch);
        }
        // None when the frame is not animated.
        let keys = Keys::keys(&pc);
        let at_cursor = keys.iter().map(|k| k.0).find(|t| (*t - local).0.abs() <= tolerance.0);

        // ---- Keyframes ----
        ui.add_space(4.0);
        let holds = st.keys_clip.holds(true);
        st.shapes.load();
        self.timeline(ui, id, e, &pc, local, rate, (holds, st.shapes.own()), &mut ch);
        let rule = trn!("{n} keyframe · changing the frame creates a key at the cursor", "{n} keyframes · changing the frame creates a key at the cursor", keys.len());
        let row = theme::flow(ui, |ui| {
            let mut animated = !pc.is_still();
            if ui.checkbox(&mut animated, tr!("Animate")).on_hover_text(tr!("On: each change makes a keyframe at the cursor, and the start stays as you set it. Off: one frame for the whole clip, the one at the cursor.")).changed() {
                let mut p = pc.clone();
                p.set_still(!animated, local);
                ch.pc = Some(p);
            }
            // The selected keyframes, or all of them.
            let mut on = self.keys.selected(owner(id));
            if on.is_empty() {
                on = keys.iter().map(|k| k.0).collect();
            }
            let mut smooth = !on.is_empty() && pc.frame.keys().iter().filter(|k| on.contains(&k.time)).all(|k| k.glide > 0.0);
            let hint = format!("{}\n{}", path_ui::glide_hint(), tr!("For the selected keyframes, or all of them if none is selected."));
            if ui.add_enabled(!on.is_empty(), egui::Checkbox::new(&mut smooth, tr!("Smooth path"))).on_hover_text(&hint).on_disabled_hover_text(&hint).changed() {
                let mut p = pc.clone();
                p.set_glide(&on, if smooth { 1.0 } else { 0.0 });
                ch.pc = Some(p);
                ch.label = Some(n_("Smooth path"));
            }
            if ui.add_enabled(at_cursor.is_none(), egui::Button::new(icons::with(icons::KEY, tr!("Keyframe at cursor")))).on_hover_text(&rule).on_disabled_hover_text(&rule).clicked() {
                let mut p = pc.clone();
                p.add_key(local);
                ch.pc = Some(p);
            }
            let here = at_cursor.filter(|_| keys.len() > 1);
            let press = self.keys.buttons(ui, local, true, here.map(|_| tr!("Delete keyframe")), holds);
            match press {
                // Without a keyframe, the frame of the whole clip.
                Some(Press::Copy) => ch.copy = Some(if on.is_empty() { pc.frame.keys().iter().map(|k| k.time).collect() } else { on }),
                Some(Press::Paste) => ch.paste = Some(Place::Panel),
                Some(Press::Curves) => ch.curves = true,
                _ => {}
            }
            if press == Some(Press::Delete) {
                ch.pc = self.keys.delete_selected(owner(id), &pc, &position, local).or_else(|| {
                    let mut p = pc.clone();
                    Keys::remove(&mut p, here.as_slice(), local);
                    Some(p)
                });
            }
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
                let keyed = Scene::new(&st.doc.project, &st.rt).solved(e, &pc, local).keyed_for(r, local, src_size);
                pc.set_at(local, tolerance, keyed);
            }
            if let Some(ev) = edit::video_event_mut(&mut st.doc.project, id) {
                ev.pan_crop = Some(pc);
            }
            st.live(ch.label.unwrap_or(n_("Pan/Crop")));
        }
        if let Some(t) = ch.cursor {
            st.set_cursor(snap_to_frame(e.start + t, rate));
        }
        if let Some(times) = ch.copy {
            keys_clip::copy_frames(st, ui.ctx(), id, &times);
        }
        if let Some(place) = ch.paste {
            self.paste(st, place);
        }
        if ch.curves {
            crate::curves_ui::open(st, Which { of: FxTarget::Event(id), what: What::Frame });
        }
    }

    /// Ctrl+C: the keyframes selected in the panel, if it shows some (else `false`).
    pub fn copy_selected_keys(&mut self, st: &mut State, ctx: &egui::Context) -> bool {
        let Some(id) = target(st) else { return false };
        let times: Vec<Time> = self.keys.picked(owner(id)).iter().map(|k| k.1).collect();
        if !times.is_empty() {
            keys_clip::copy_frames(st, ctx, id, &times);
        }
        !times.is_empty()
    }

    /// Pastes the keyframes copied, which are then those selected.
    pub fn paste(&mut self, st: &mut State, place: Place) {
        let shown = target(st);
        let given = keys_clip::paste(st, shown.map(FxTarget::Event), place);
        // The panel goes to the clip that got them, if it was held on another.
        if let ([(FxTarget::Event(id), _)], true) = (given.as_slice(), st.pancrop.is_some()) {
            st.pancrop = Some(*id);
        }
        for (to, times) in given {
            if let FxTarget::Event(id) = to {
                self.keys.choose(owner(id), times.into_iter().map(|t| (position_id(), t)).collect());
            }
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
            ui.checkbox(&mut self.wheel_frame, tr!("Wheel sizes the frame")).on_hover_text(tr!("Off: the mouse wheel zooms the view, to place the frame precisely. On: it makes the frame smaller or larger. Ctrl + wheel does the other one."));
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
    /// it (again after each edit). Looked at from close, it is read again finer once the cursor rests.
    fn picture(&mut self, ui: &egui::Ui, st: &State, id: Id, e: &VideoEvent, local: Time) {
        let src = st.rt.shown(e);
        let size = src.size();
        let rate = st.doc.project.settings.frame_rate;
        let adjust = st.doc.project.is_adjustment(e.media);
        let index = if adjust { rate.frame_at(st.cursor) } else { source_index(e, src.as_ref(), local) };
        let key = (if adjust { usize::MAX - st.doc.history.len() } else { std::sync::Arc::as_ptr(&src) as *const () as usize }, index);
        let now = ui.input(|i| i.time);
        if self.texture.as_ref().is_none_or(|t| t.key != key) {
            let image = if adjust { beneath(&st.doc.project, &st.rt, id, st.cursor, size, READ) } else { read(src.as_ref(), index, size, READ) };
            self.show(ui.ctx(), key, READ, image);
            self.since = now;
        }
        if let Some((of, wide, image)) = self.finer.as_ref().and_then(|f| f.try_recv().ok()) {
            self.finer = None;
            if of == key {
                self.show(ui.ctx(), key, wide, image);
            }
        }
        let most = MOST.min(ui.input(|i| i.max_texture_side) as u32);
        let wide = finer(self.detail, size, most);
        if self.finer.is_some() || self.texture.as_ref().is_none_or(|t| wide <= t.wide) {
            return;
        }
        let left = REST - (now - self.since);
        if left > 0.0 {
            ui.ctx().request_repaint_after_secs(left as f32);
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.finer = Some(rx);
        let (ctx, at) = (ui.ctx().clone(), st.cursor);
        let under = adjust.then(|| (st.doc.project.clone(), st.rt.clone()));
        std::thread::spawn(move || {
            let image = match &under {
                Some((project, rt)) => beneath(project, rt, id, at, size, wide),
                None => read(src.as_ref(), index, size, wide),
            };
            let _ = tx.send((key, wide, image));
            ctx.request_repaint();
        });
    }

    fn show(&mut self, ctx: &egui::Context, key: (usize, i64), wide: u32, image: egui::ColorImage) {
        match &mut self.texture {
            Some(t) => {
                t.texture.set(image, egui::TextureOptions::LINEAR);
                (t.key, t.wide) = (key, wide);
            }
            None => self.texture = Some(Shown { key, wide, texture: ctx.load_texture("pancrop", image, egui::TextureOptions::LINEAR) }),
        }
    }

    /// The source's picture with the frame on it, to move, size and turn.
    #[allow(clippy::too_many_arguments)]
    fn canvas(&mut self, ui: &mut egui::Ui, st: &mut State, e: &VideoEvent, pc: &PanCrop, rect: CropRect, local: Time, (sw, sh): (u32, u32), out: (u32, u32), keys_h: f32, ch: &mut Change) {
        let rate = st.doc.project.settings.frame_rate;
        let tolerance = rate.frame_duration().scale(0.5);
        let out_aspect = out.0 as f64 / out.1 as f64;
        let fit = |rotation: f64| CropRect::fit_turned(sw, sh, out_aspect, rotation);
        let (canvas, resp) = ui.allocate_exact_size(vec2(ui.available_width(), (self.bottom - ui.cursor().top() - keys_h).max(110.0)), Sense::click_and_drag());
        let painter = ui.painter_at(canvas);
        painter.rect_filled(canvas, theme::ROUND, theme::STAGE);
        // While the subject is chosen or corrected, the frame only shows: the cross takes the mouse.
        let following = self.mode == Mode::Follow;
        let over = ui.input(|i| i.pointer.hover_pos()).filter(|_| ui.rect_contains_pointer(canvas) && (resp.hovered() || following));
        let k = (canvas.width() as f64 / (sw as f64 * 1.5)).min(canvas.height() as f64 / (sh as f64 * 1.5));
        let whole = Rect::from_center_size(canvas.center(), vec2((sw as f64 * k) as f32, (sh as f64 * k) as f32));
        if self.viewed != Some(e.id) {
            (self.viewed, self.view) = (Some(e.id), CloseView::default());
        }
        // The frame, with a little room around it, may go past the picture.
        let reach = corners(&rect).iter().fold([0.5f64; 2], |far, (x, y)| [far[0].max((x / sw as f64 - 0.5).abs() * 1.1), far[1].max((y / sh as f64 - 0.5).abs() * 1.1)]);
        let turned = self.view.steer(ui, over, Stage { area: canvas, whole, reach }, self.drag.is_some(), Some(self.wheel_frame));
        if turned != 0.0 {
            ch.rect = Some(rect.zoom(1.0015f64.powf(turned as f64)));
        }
        let (origin, k) = (self.view.place(whole).min, k * self.view.zoom());
        self.detail = (sw as f64 * k) as f32 * ui.ctx().pixels_per_point();
        let to_screen = |x: f64, y: f64| pos2(origin.x + (x * k) as f32, origin.y + (y * k) as f32);
        let to_src = |p: Pos2| (((p.x - origin.x) as f64) / k, ((p.y - origin.y) as f64) / k);

        let src_rect = Rect::from_min_max(to_screen(0.0, 0.0), to_screen(sw as f64, sh as f64));
        if let Some(t) = &self.texture {
            painter.image(t.texture.id(), src_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(150));
        }
        painter.rect_stroke(src_rect, 0.0, Stroke::new(1.0, theme::FAINT), egui::StrokeKind::Outside);

        // With the motion of the object the frame goes with.
        let whole = Scene::new(&st.doc.project, &st.rt).solved_whole(e, pc).into_owned();
        let way = Way::new(pc, e.length, rate, |t| {
            let r = whole.rect_at(t, (sw, sh), out);
            to_screen(r.center_x, r.center_y)
        });
        let on_way = |p: Pos2| way.as_ref().and_then(|w| w.key_at(p, local, tolerance));

        // The frame, and its "F" as the output shows it (turned, mirrored).
        let shown = ch.rect.unwrap_or(rect);
        let pts: Vec<Pos2> = corners(&shown).iter().map(|(x, y)| to_screen(*x, *y)).collect();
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
        // The way over it, and the frame of the keyframe under the mouse or held.
        let hover_corner = |p: Pos2| pts.iter().position(|c| c.distance(p) < 10.0);
        let hot = match &self.drag {
            Some(Drag::Key { time, .. }) => Some(*time),
            Some(_) => None,
            None => resp.hover_pos().filter(|p| !following && hover_corner(*p).is_none()).and_then(on_way),
        };
        if let Some(t) = hot {
            let frame = corners(&whole.rect_at(t, (sw, sh), out)).map(|(x, y)| to_screen(x, y));
            painter.add(egui::Shape::closed_line(frame.to_vec(), Stroke::new(1.2, theme::BRIGHT.gamma_multiply(0.7))));
        }
        if let Some(way) = &way {
            way.draw(&painter, hot, local, tolerance);
        }

        // ---- Interaction with the frame ----
        let inside = |p: Pos2| {
            let (x, y) = to_src(p);
            let (lx, ly) = to_local(&rect, x, y);
            lx.abs() <= rect.width / 2.0 && ly.abs() <= rect.height / 2.0
        };
        if let Some(p) = over.filter(|_| self.drag.is_none() && !following && !self.view.is_held()) {
            ui.ctx().set_cursor_icon(if hover_corner(p).is_some() {
                egui::CursorIcon::ResizeNwSe
            } else if hot.is_some() {
                egui::CursorIcon::Grab
            } else if inside(p) {
                egui::CursorIcon::Move
            } else {
                egui::CursorIcon::Alias
            });
        }
        if let Some(p) = grip::pressed(&resp) {
            // Around the frame, a click only leaves something else.
            if hover_corner(p).is_some() || on_way(p).is_some() || inside(p) { grip::point(&resp) } else { grip::body(&resp) }
        }
        if resp.drag_started_by(PointerButton::Primary) {
            if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                self.drag = Some(if let Some(c) = hover_corner(p) {
                    Drag::Corner { start: rect, beside: pts[c] - p }
                } else if let Some(time) = on_way(p).filter(|_| !following) {
                    Drag::Key { time, start: whole.rect_at(time, (sw, sh), out), p0: p }
                } else if inside(p) {
                    Drag::Move { start: rect, p0: p }
                } else {
                    let (x, y) = to_src(p);
                    Drag::Rotate { start: rect, a0: (y - rect.center_y).atan2(x - rect.center_x).to_degrees() }
                });
            }
        }
        // Held without moving, it changes nothing.
        let still = ui.input(|i| i.pointer.total_drag_delta()) == Some(Vec2::ZERO) && matches!(&self.drag, Some(Drag::Move { start, .. } | Drag::Corner { start, .. } | Drag::Rotate { start, .. }) if *start == rect);
        if let (true, Some(p)) = (resp.dragged_by(PointerButton::Primary) && !still, resp.interact_pointer_pos()) {
            let (x, y) = to_src(p);
            match &self.drag {
                Some(Drag::Move { start, p0 }) => {
                    let d = p - *p0;
                    ch.rect = Some(start.centered_at(start.center_x + d.x as f64 / k, start.center_y + d.y as f64 / k));
                }
                Some(Drag::Key { time, start, p0 }) => {
                    let d = p - *p0;
                    let shown = start.centered_at(start.center_x + d.x as f64 / k, start.center_y + d.y as f64 / k);
                    ch.pc = Some(path_ui::with_key(pc, *time, whole.keyed_for(shown, *time, (sw, sh))));
                    ch.label = Some(n_("Move a keyframe"));
                }
                Some(Drag::Corner { start, beside }) => {
                    let (x, y) = to_src(p + *beside);
                    ch.rect = Some(sized(start, to_local(start, x, y), self.lock_aspect));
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
            crate::crosses::on_picture(ui, st, e, src_rect, canvas, self.texture.as_ref().map(|t| t.texture.id()));
            self.view.button(ui, canvas);
            return;
        }
        if resp.clicked() && hot.is_some() {
            ch.cursor = hot;
        }
        if resp.secondary_clicked() {
            self.point = hot;
        }
        if let Some(t) = hot.filter(|_| self.drag.is_none()) {
            resp.clone().on_hover_text(path_ui::key_hint(t, rate));
        }

        self.view.button(ui, canvas);

        // ---- The frame's options (right-click) ----
        let keys = Keys::keys(pc);
        let at_cursor = keys.iter().map(|k| k.0).find(|t| (*t - local).0.abs() <= tolerance.0);
        resp.context_menu(|ui| {
            if let Some(t) = self.point {
                let asked = path_ui::key_menu(ui, pc, t, local, rate);
                ch.pc = asked.pc;
                ch.cursor = asked.cursor;
                return;
            }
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
                p.set_at(local, tolerance, self.copied.unwrap_or(rect));
                ch.pc = Some(p);
                ui.close();
            }
            if crate::own_moves_ui::copy_menu(ui, st, e.id, &[e.id]) {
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
                Keys::remove(&mut p, at_cursor.as_slice(), local);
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

    /// Whether keyframes of the "Position" lane are selected.
    pub fn any_key_selected(&self) -> bool {
        self.keys.any_selected()
    }

    pub fn select_no_key(&mut self) {
        self.keys.select_none();
    }

    /// Delete: the keyframes selected in the panel, if it shows some (else `false`, and the
    /// selected clips are deleted). The last one left keeps the frame at the cursor.
    pub fn delete_selected_keys(&mut self, st: &mut State) -> bool {
        let Some(e) = target(st).and_then(|id| edit::video_event(&st.doc.project, id)) else { return false };
        let (id, local) = (e.id, (st.cursor - e.start).max(Time::ZERO).min(e.length));
        let Some(pc) = e.pan_crop.clone().map(|pc| pc.settled(e.length)) else { return false };
        let Some(pc) = self.keys.delete_selected(owner(id), &pc, &position, local) else { return false };
        if let Some(ev) = edit::video_event_mut(&mut st.doc.project, id) {
            ev.pan_crop = Some(pc);
        }
        st.live(n_("Delete keyframes"));
        true
    }

    /// The clip's keyframes on a timeline of their own ([`crate::keys_view`]): the "Position" lane.
    #[allow(clippy::too_many_arguments)]
    fn timeline(&mut self, ui: &mut egui::Ui, id: Id, e: &VideoEvent, pc: &PanCrop, local: Time, rate: FrameRate, (paste, shapes): (bool, &[crate::shapes::Own]), ch: &mut Change) {
        let of = Timed { owner: owner(id), value: pc, lanes: &position, head: HEAD_W, most: 1, length: e.length, local, rate, free: false, clip: true, paste, shapes };
        let mut reset = false;
        let out = self.keys.show(ui, &of, &mut |ui, spot, out| {
            if spot.key.is_some() {
                return;
            }
            if ui.add_enabled(pc.frame.keys().len() > 1, egui::Button::new(tr!("Delete the other keyframes"))).on_hover_text(tr!("The frame at the cursor for the whole clip")).clicked() {
                out.value = Some(PanCrop { frame: Envelope::constant(pc.keyed_at(local)), ..pc.clone() });
                ui.close();
            }
            if ui.button(tr!("Reset Pan/Crop")).on_hover_text(tr!("Every keyframe and option removed: the default frame")).clicked() {
                reset = true;
                ui.close();
            }
        });
        ch.reset |= reset;
        if out.value.is_some() {
            ch.pc = out.value;
        }
        if out.cursor.is_some() {
            ch.cursor = out.cursor;
        }
        if let Some(picked) = out.copy {
            ch.copy = Some(picked.into_iter().map(|k| k.1).collect());
        }
        if let Some(t) = out.paste {
            ch.paste = Some(Place::At(t));
        }
        if out.curves.is_some() {
            ch.curves = true;
        }
    }
}

/// The clip of the panel: the one chosen through its icon, otherwise the selected video event.
fn target(st: &State) -> Option<Id> {
    st.pancrop.or_else(|| match st.selection.as_slice() {
        [id] if edit::video_event(&st.doc.project, *id).is_some() => Some(*id),
        _ => None,
    })
}

/// Whose keyframes the timeline shows.
fn owner(id: Id) -> egui::Id {
    egui::Id::unique(("pancrop keys", id))
}

fn position_id() -> egui::Id {
    egui::Id::unique("position")
}

/// The only lane of the keyframes: the frame.
fn position(pc: &mut PanCrop) -> Vec<Lane<'_>> {
    vec![Lane { id: position_id(), what: What::Frame, name: tr!("Position").to_owned(), group: String::new(), level: None, steps: Steps::default(), keys: Box::new(pc) }]
}

/// The options of the picture, whatever the frame does: its bars, its flips, how the frame moves.
fn options(ui: &mut egui::Ui, pc: &PanCrop, ch: &mut Change) {
    let mut p = pc.clone();
    let percent = |ui: &mut egui::Ui, v: &mut f32| {
        let mut x = *v * 100.0;
        if grip::slider(ui, &mut x, 0.0..=100.0, |s| s.suffix(trc("unit suffix", "%")).max_decimals(0)).changed() {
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

/// The subject the frame follows: the cross on it, and how the frame goes with it.
fn follow_tools(ui: &mut egui::Ui, st: &mut State, e: &VideoEvent, pc: &PanCrop, src: (u32, u32), ch: &mut Change) {
    let tip = tr!("Click a face or an object of this clip: a cross is put on it and followed by itself. The frame goes with it, whatever its size and its keyframes.");
    let Some(follow) = &pc.follow else {
        theme::flow(ui, |ui| crate::crosses::frame_buttons(ui, &mut st.crosses, e.id, e.media, tip));
        return;
    };
    let thing = Thing::Frame(e.id);
    // The cross is on what this clip shows; the frame may come from another one.
    match follow.window.attach.as_ref().filter(|a| a.media == e.media) {
        Some(a) => {
            crate::crosses::goes_with(ui, &mut st.crosses, &thing, a, Some(e.media));
            if follow.size {
                crate::crosses::second_cross(ui, &mut st.crosses, &thing, a);
            }
        }
        None => theme::flow(ui, |ui| {
            crate::crosses::frame_buttons(ui, &mut st.crosses, e.id, e.media, tip);
            if ui.button(tr!("Stop following")).clicked() {
                ch.pc = Some(PanCrop { follow: None, ..pc.clone() });
                ch.label = Some(n_("Stop following"));
            }
        }).inner,
    }
    let mut f = follow.clone();
    theme::row(ui, tr!("Smoothness"), tr!("How calm the frame is: at 0, it is glued to the subject"), |ui| {
        grip::slider(ui, &mut f.smooth, 0.0..=2.0, |s| s.suffix(format!(" {}", tr!("s"))).max_decimals(2));
    });
    theme::flow(ui, |ui| {
        ui.checkbox(&mut f.size, tr!("Keep its size")).on_hover_text(tr!("The frame also zooms: the subject stays as large when it moves closer or farther away"));
        ui.checkbox(&mut f.inside, tr!("Stay in the picture")).on_hover_text(tr!("The frame stops at the edges of the picture: never any bars"));
        if ui.button(tr!("Center it")).on_hover_text(tr!("The subject in the middle of the frame, all along. To place it elsewhere, move the frame.")).clicked() {
            let mut p = pc.clone();
            p.center_on_subject(src);
            ch.pc = Some(p);
        }
        if f.window.attach.is_some() && ui.button(tr!("Turn into keyframes")).on_hover_text(tr!("The same motion, as ordinary keyframes to change by hand: it is no longer attached")).clicked() {
            st.crosses.ask(Request::Keys(vec![thing.clone()]));
        }
    });
    if f != *follow {
        ch.pc = Some(PanCrop { follow: Some(f), ..pc.clone() });
    }
}

/// For the captures: blurred bars on the clip `id`.
pub fn automate(st: &mut State, id: Id) {
    let out = (st.doc.project.settings.width, st.doc.project.settings.height);
    let Some(e) = edit::video_event(&st.doc.project, id) else { return };
    let mut pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::default_for(st.rt.shown(e).size(), out));
    pc.bars = Bars::BLUR;
    st.doc.edit(n_("Pan/Crop"), |p| {
        if let Some(e) = edit::video_event_mut(p, id) {
            e.pan_crop = Some(pc);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_looked_at_from_close_is_read_finer() {
        let hd = (1920, 1080);
        assert_eq!([0.0, 700.0, 800.0, 1500.0, 30_000.0].map(|d| finer(d, hd, MOST)), [720, 720, 1440, 2880, 2880]);
        assert_eq!([720, 1440, 2880].map(|w| read_size(hd, w, MOST)), [(720, 405), (1440, 810), hd]);
        // A large photo, wide or tall: never more than the graphics card takes, nor asked for twice.
        for photo in [(8256, 5504), (5504, 8256)] {
            let wide = finer(1e6, photo, MOST);
            let (w, h) = read_size(photo, wide, MOST);
            assert_eq!(w.max(h), MOST);
            assert!(read_size(photo, wide / 2, MOST).0 < w);
        }
        // A small one is whole at once.
        assert_eq!((finer(5000.0, (320, 240), MOST), read_size((320, 240), READ, MOST)), (READ, (320, 240)));
    }

    #[test]
    fn a_corner_follows_the_mouse_both_ways() {
        let start = CropRect { center_x: 960.0, center_y: 540.0, width: 1600.0, height: 900.0, rotation: 0.0 };
        let same = |r: &CropRect, w: f64, h: f64| assert!((r.width - w).abs() < 1e-6 && (r.height - h).abs() < 1e-6, "{r:?}");
        for locked in [true, false] {
            same(&sized(&start, (800.0, 450.0), locked), 1600.0, 900.0);
            same(&sized(&start, (-800.0, 450.0), locked), 1600.0, 900.0);
        }
        // One pixel aside, outward or inward, sizes it as much.
        let by = |x: f64, y: f64| sized(&start, (800.0 + x, 450.0 + y), true).width - 1600.0;
        assert!(by(1.0, 0.0) > 1.0 && by(0.0, 1.0) > 0.5, "{} {}", by(1.0, 0.0), by(0.0, 1.0));
        assert!((by(1.0, 0.0) + by(-1.0, 0.0)).abs() < 1e-6 && (by(0.0, 1.0) + by(0.0, -1.0)).abs() < 1e-6);
        same(&sized(&start, (810.0, 440.0), false), 1620.0, 880.0);
        // Never down to nothing.
        assert!(sized(&start, (0.0, 0.0), true).height >= 3.9 && sized(&start, (0.0, 0.0), false).height >= 3.9);
    }

    #[test]
    fn the_frame_leaves_by_one_pixel() {
        let ctx = egui::Context::default();
        crate::grip::install(&ctx, false);
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let id = st.doc.project.video_tracks[1].events[0].id;
        st.pancrop = Some(id);
        let mut editor = PanCropEditor::new(false);
        let mut time = 0.0;
        // Slowly enough not to be a click that trembles.
        let mut frame = |events: Vec<egui::Event>, st: &mut State| {
            time += 0.12;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 800.0))), time: Some(time), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| editor.panel(ui, st));
        };
        let rect = |st: &State| edit::video_event(&st.doc.project, id).unwrap().pan_crop.as_ref().map_or(CropRect::fill(640, 360, 16.0 / 9.0), |p| p.frame.value_at(Time::ZERO));
        for _ in 0..3 {
            frame(vec![], &mut st);
        }
        let was = rect(&st);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        // The picture is in the middle of the canvas: anywhere around there is inside the frame.
        let at = pos2(330.0, 330.0);
        frame(vec![egui::Event::PointerMoved(at)], &mut st);
        frame(vec![], &mut st);
        frame(vec![button(at, true)], &mut st);
        frame(vec![], &mut st);
        assert_eq!(rect(&st), was, "pressed");
        frame(vec![egui::Event::PointerMoved(at + vec2(1.0, 0.0))], &mut st);
        let one = rect(&st).center_x - was.center_x;
        frame(vec![egui::Event::PointerMoved(at + vec2(11.0, 0.0))], &mut st);
        let eleven = rect(&st).center_x - was.center_x;
        assert!(one.abs() > 0.1 && (eleven / one - 11.0).abs() < 0.5, "{one} {eleven}");
        frame(vec![button(at + vec2(11.0, 0.0), false)], &mut st);
    }

    #[test]
    fn a_frame_that_follows_has_room_to_move() {
        for (src, out) in [((1920, 1080), (1920, 1080)), ((1920, 1080), (1080, 1920)), ((1080, 1920), (1920, 1080))] {
            let aspect = out.0 as f64 / out.1 as f64;
            let pc = PanCrop::default_for(src, out);
            let p = pc.following(pc.keyed_at(Time::ZERO), src, aspect);
            let r = p.rect_at(Time::ZERO, src, out);
            assert!(rveg_video::Placing::new(&r, p.fit(), out.0 as f64, out.1 as f64).covers(src), "{src:?} in {out:?}: {r:?}");
            assert!([(1.0, 0.0), (0.0, 1.0)].iter().any(|d| r.room(src, *d) > 0.1 * r.width.min(r.height)), "{src:?} in {out:?}: {r:?}");
            // The window: in the middle of what shows, smaller than it.
            let w = p.follow.unwrap().window.shape.value_at(Time::ZERO);
            assert!(w.width as f64 * (src.1 as f64) < r.width && w.height as f64 * (src.1 as f64) < r.height);
        }
    }
}
