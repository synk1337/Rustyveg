//! Reframing a clip directly in the preview: its outline shows under the mouse; dragged, the
//! picture moves; its corners zoom, its handle turns it. It snaps to the middle and the edges of
//! the frame. A click on another clip's picture selects it; a right-click gives the usual frames.
//! The way of a picture that moves in the frame shows too ([`crate::path_ui`]): its keyframes are
//! moved the same way, wherever the cursor is.
//!
//! What changes is the clip's Pan/Crop, seen from the other side: here one moves the picture, in
//! the Pan/Crop panel the frame placed on it. A clip that was never reframed takes its first frame
//! as a whole; then every change is made at the cursor, as in the panel, and the others stay.

use eframe::egui::{self, CursorIcon, PointerButton, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Time, tr};
use rveg_engine::attached::{Scene, moved};
use rveg_engine::attaching::Thing;
use rveg_engine::{Id, Quality, edit};
use rveg_video::tracking::Motion;
use rveg_video::{Bars, CropRect, Fit, PanCrop, Placing};

use crate::app::State;
use crate::grip;
use crate::inspector::half_frame;
use crate::path_ui::{self, Way};
use crate::theme;

/// How near a guide attracts, and how near a handle is grabbed (px on screen).
const PULL: f32 = 7.0;
const GRAB: f32 = 11.0;

#[derive(Copy, Clone, Debug)]
enum Hold {
    /// The picture; at the cursor, or at one of its keyframes.
    Move { from: Pos2, key: Option<Time> },
    Zoom { from: f32 },
    Turn { from: f32 },
}

/// What the overlay remembers: whether it is on, and the drag in progress (the frame when it
/// began).
pub struct Reframe {
    pub on: bool,
    drag: Option<(Id, Hold, CropRect)>,
    /// The keyframe the menu was opened on.
    point: Option<Time>,
}

impl Default for Reframe {
    fn default() -> Reframe {
        Reframe { on: true, drag: None, point: None }
    }
}

/// The picture of a clip in the output: how to change its frame so that the picture moves, grows
/// or turns on screen.
#[derive(Copy, Clone)]
struct View {
    src: (u32, u32),
    out: (u32, u32),
    fit: Fit,
}

impl View {
    fn placing(&self, r: &CropRect) -> Placing {
        Placing::new(r, self.fit, self.out.0 as f64, self.out.1 as f64)
    }

    /// The corners of the picture in the output (output pixels).
    fn corners(&self, r: &CropRect) -> [(f64, f64); 4] {
        let (p, w, h) = (self.placing(r), self.src.0 as f64, self.src.1 as f64);
        [p.output(0.0, 0.0), p.output(w, 0.0), p.output(w, h), p.output(0.0, h)]
    }

    fn middle(&self, r: &CropRect) -> (f64, f64) {
        self.placing(r).output(self.src.0 as f64 / 2.0, self.src.1 as f64 / 2.0)
    }

    /// The box around the picture in the output: left, top, right, bottom.
    fn bounds(&self, r: &CropRect) -> [f64; 4] {
        self.corners(r).into_iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, (x, y)| [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)])
    }

    /// The picture moved by (`dx`, `dy`) output pixels: the frame goes the other way.
    fn moved(&self, r: &CropRect, dx: f64, dy: f64) -> CropRect {
        let p = self.placing(r);
        let (x, y) = (-dx * p.step.0, -dy * p.step.1);
        r.centered_at(r.center_x + x * p.cos - y * p.sin, r.center_y + x * p.sin + y * p.cos)
    }

    /// The picture `k` times larger around its own middle.
    fn zoomed(&self, r: &CropRect, k: f64) -> CropRect {
        let (mx, my) = (self.src.0 as f64 / 2.0, self.src.1 as f64 / 2.0);
        r.zoom(k).centered_at(mx - (mx - r.center_x) / k, my - (my - r.center_y) / k)
    }

    /// The picture turned by `degrees` (clockwise on screen) around its own middle.
    fn turned(&self, r: &CropRect, degrees: f64) -> CropRect {
        let d = if self.fit.flip_h != self.fit.flip_v { -degrees } else { degrees };
        let (sin, cos) = (-d).to_radians().sin_cos();
        let (mx, my) = (self.src.0 as f64 / 2.0, self.src.1 as f64 / 2.0);
        let (x, y) = (r.center_x - mx, r.center_y - my);
        r.rotated(r.rotation - d).centered_at(mx + x * cos - y * sin, my + x * sin + y * cos)
    }
}

/// The nearest of the places where an edge or the middle of the picture meets those of the frame,
/// along one axis (`lo`, `hi`: the picture's edges; `size`: the frame's): how far to go, and where
/// the guide shows.
fn snap(lo: f64, hi: f64, size: f64, pull: f64) -> Option<(f64, f64)> {
    let mid = (lo + hi) / 2.0;
    [(size / 2.0 - mid, size / 2.0), (0.0 - lo, 0.0), (size - hi, size)].into_iter().filter(|(d, _)| d.abs() <= pull).min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
}

/// The clip reframed in the preview: the only video clip selected, under the cursor.
fn target(st: &State) -> Option<Id> {
    let mut clips = st.selection.iter().filter_map(|id| edit::video_event(&st.doc.project, *id));
    let e = clips.next()?;
    (clips.next().is_none() && shown(st, e)).then_some(e.id)
}

fn shown(st: &State, e: &rveg_engine::VideoEvent) -> bool {
    st.cursor >= e.start && st.cursor < e.end()
}

/// The clip whose picture is at `at` (0..1 of the frame): the highest one that is not transparent
/// there.
fn clip_at(st: &State, at: Vec2) -> Option<Id> {
    let p = &st.doc.project;
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let tracks = p.video_tracks.iter().filter(|t| t.plays(solo) && !rveg_engine::is_matte(p, t.id));
    let events = tracks.flat_map(|t| t.events.iter().rev().filter(|e| shown(st, e) && !p.is_adjustment(e.media)));
    let q = Quality::preview((320.0 / p.settings.width.max(1) as f32).min(1.0));
    events.into_iter().find(|e| {
        let f = rveg_engine::render_event(p, &st.rt, e, st.cursor, q);
        let (w, h) = f.size();
        f.get(((at.x * w as f32) as u32).min(w - 1), ((at.y * h as f32) as u32).min(h - 1)).a > 0.04
    }).map(|e| e.id)
}

/// Draws the outline and follows the mouse, on the preview `img` (within `area`: the handles can
/// be outside the picture).
pub fn overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) {
    if !st.reframe.on {
        return;
    }
    // No room for the handles: the picture is a few pixels wide.
    if area.width().min(area.height()) < 40.0 {
        st.reframe.drag = None;
        return;
    }
    let resp = ui.interact(area, ui.scope_id().with("reframe"), Sense::click_and_drag());
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
    let Some(id) = target(st) else {
        st.reframe.drag = None;
        select(st, &resp, img, None);
        return;
    };
    let Some(e) = edit::video_event(&st.doc.project, id).filter(|e| !st.rt.awaits_picture(e.media)).cloned() else { return };
    // Laid on a surface, it is moved by the corners of the surface ([`crate::surfaces`]).
    if Scene::new(&st.doc.project, &st.rt).laid(&e, st.cursor).is_some() {
        st.reframe.drag = None;
        select(st, &resp, img, Some(id));
        return;
    }
    let (src, out) = (st.rt.shown(&e).size(), (st.doc.project.settings.width, st.doc.project.settings.height));
    let pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::default_for(src, out)).settled(e.length);
    let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
    let view = View { src, out, fit: pc.fit() };
    // Attached to an object, it shows where the object brings it; what is set is its own place.
    let carried = Thing::Clip(id).motion(&st.doc.project, &st.rt, st.cursor);
    let size = (out.0 as f64, out.1 as f64);
    let carry = |r: &CropRect| if carried == Motion::IDENTITY { *r } else { moved(r, view.fit, &carried, size) };
    let own = |r: &CropRect| if carried == Motion::IDENTITY { *r } else { moved(r, view.fit, &carried.inverse(), size) };
    // With the motion of the object its frame goes with.
    let whole = Scene::new(&st.doc.project, &st.rt).solved_whole(&e, &pc).into_owned();
    let mut rect = carry(&Scene::new(&st.doc.project, &st.rt).solved(&e, &pc, local).rect_at(local, src, out));
    let k = img.width() as f64 / out.0.max(1) as f64;
    let screen = |(x, y): (f64, f64)| img.min + vec2((x * k) as f32, (y * k) as f32);
    let handles = |r: &CropRect| {
        let c = view.corners(r).map(screen);
        let mid = screen(view.middle(r));
        let reach = area.shrink(7.0);
        // A picture larger than the preview: its handles wait at the edge, on the way to its corners.
        let held = c.map(|p| pull_in(p, mid, reach));
        let top = pos2((c[0].x + c[1].x) / 2.0, (c[0].y + c[1].y) / 2.0);
        let up = (top - mid).normalized();
        let turn = if reach.contains(top + up * 26.0) { top + up * 26.0 } else { pull_in(top, mid, reach) - up * 26.0 };
        (c, held, mid, turn, top)
    };
    let (corners, held, mid, turn, _) = handles(&rect);
    let (rate, tolerance) = (st.doc.project.settings.frame_rate, half_frame(st.doc.project.settings.frame_rate));
    // A picture smaller than the frame at some time. One that always fills it does not seem to go
    // anywhere: its way is on the picture, in the panel.
    let small = pc.frame.keys().iter().any(|k| !view.placing(&k.value).covers(src));
    let way = if small { Way::new(&pc, e.length, rate, |t| screen(view.middle(&carry(&whole.rect_at(t, src, out))))) } else { None };

    // ---- The mouse ----
    let hit = |q: Pos2| -> Option<Hold> {
        let key = way.as_ref().and_then(|w| w.key_at(q, local, tolerance));
        if key.is_some() {
            Some(Hold::Move { from: q, key })
        } else if turn.distance(q) < GRAB {
            Some(Hold::Turn { from: (q - mid).angle() })
        } else if held.iter().any(|c| c.distance(q) < GRAB) {
            Some(Hold::Zoom { from: (q - mid).length().max(4.0) })
        } else {
            inside(&corners, q).then_some(Hold::Move { from: q, key: None })
        }
    };
    // A click on the picture is for the clips: it may tremble a little.
    match grip::pressed(&resp).and_then(hit) {
        Some(Hold::Move { key: None, .. }) => grip::body(&resp),
        Some(_) => grip::point(&resp),
        None => {}
    }
    if resp.drag_started_by(PointerButton::Primary) {
        let hold = ui.input(|i| i.pointer.press_origin()).and_then(hit);
        st.reframe.drag = hold.map(|h| (id, h, if let Hold::Move { key: Some(t), .. } = h { carry(&whole.rect_at(t, src, out)) } else { rect }));
    }
    let free = !st.snapping || ui.input(|i| i.modifiers.shift);
    let mut guides: Vec<[Pos2; 2]> = Vec::new();
    let mut said = None;
    if let (Some((clip, hold, start)), true, Some(q)) = (st.reframe.drag, resp.dragged_by(PointerButton::Primary), pointer)
        && clip == id
    {
        // What is already in its place leaves it at once.
        let near = |px: f32| px as f64 / k.max(1e-6);
        let (pull, any) = (grip::pull(ui.ctx(), PULL), grip::pull_any(ui.ctx(), PULL));
        let next = match hold {
            Hold::Move { from, .. } => {
                let d = (q - from) / k as f32;
                let mut r = view.moved(&start, d.x as f64, d.y as f64);
                if !free {
                    let b = view.bounds(&r);
                    let (w, h) = (out.0 as f64, out.1 as f64);
                    let (sx, sy) = (snap(b[0], b[2], w, near(pull.x)), snap(b[1], b[3], h, near(pull.y)));
                    r = view.moved(&r, sx.map_or(0.0, |s| s.0), sy.map_or(0.0, |s| s.0));
                    guides.extend(sx.map(|(_, x)| [screen((x, 0.0)), screen((x, h))]));
                    guides.extend(sy.map(|(_, y)| [screen((0.0, y)), screen((w, y))]));
                }
                r
            }
            Hold::Zoom { from } => {
                let mut f = ((q - mid).length() / from).clamp(0.02, 50.0) as f64;
                let b = view.bounds(&start);
                if !free {
                    // The width or the height of the frame, exactly.
                    let whole = [out.0 as f64 / (b[2] - b[0]).max(1e-6), out.1 as f64 / (b[3] - b[1]).max(1e-6)];
                    let far = |g: &f64| (g - f).abs() * (b[2] - b[0]).max(b[3] - b[1]) / 2.0;
                    if let Some(g) = whole.into_iter().filter(|g| far(g) <= near(any)).min_by(|x, y| far(x).total_cmp(&far(y))) {
                        f = g;
                    }
                }
                let r = view.zoomed(&start, f);
                let whole = CropRect::fit_turned(src.0, src.1, out.0 as f64 / out.1 as f64, r.rotation).seen(view.fit, out.0 as f64 / out.1 as f64);
                said = Some(tr!("zoom {value}%", value = format!("{:.0}", whole.width / r.seen(view.fit, out.0 as f64 / out.1 as f64).width * 100.0)));
                r
            }
            Hold::Turn { from } => {
                let mut d = ((q - mid).angle() - from).to_degrees() as f64;
                let sign = if view.fit.flip_h != view.fit.flip_v { -1.0 } else { 1.0 };
                // The angle the picture will have on screen, brought to the nearest upright, or every
                // 15° with Shift.
                let angle = -start.rotation * sign + d;
                let step = if ui.input(|i| i.modifiers.shift) { 15.0 } else { 90.0 };
                let round = (angle / step).round() * step;
                // Along the way of the handle.
                let off = (round - angle).abs().to_radians() * (q - mid).length() as f64;
                if step == 15.0 || (st.snapping && (round - angle).abs() < 2.0 && off <= grip::pull_any(ui.ctx(), f32::INFINITY) as f64) {
                    d += round - angle;
                }
                let shown = (angle + (d - ((q - mid).angle() - from).to_degrees() as f64) + 180.0).rem_euclid(360.0) - 180.0;
                said = Some(format!("{shown:.1}°"));
                view.turned(&start, d)
            }
        };
        if let Hold::Move { key: Some(t), .. } = hold {
            if let Some(e) = edit::video_event_mut(&mut st.doc.project, id) {
                e.pan_crop = Some(path_ui::with_key(&pc, t, whole.keyed_for(own(&next), t, src)));
            }
            st.live(n_("Move a keyframe"));
        } else if next != rect {
            rect = next;
            commit(st, id, &pc, local, own(&next), src);
        }
    }
    if resp.drag_stopped() {
        st.reframe.drag = None;
    }
    let holding = st.reframe.drag.map(|(_, h, _)| h);
    let under = pointer.filter(|_| resp.hovered()).and_then(hit);
    let hot = match holding.or(under) {
        Some(Hold::Move { key, .. }) => key,
        _ => None,
    };
    if let Some(h) = holding.or(under) {
        ui.ctx().set_cursor_icon(match h {
            Hold::Move { key: Some(_), .. } => CursorIcon::Grab,
            Hold::Move { .. } => CursorIcon::Move,
            Hold::Turn { .. } => CursorIcon::Alias,
            Hold::Zoom { .. } => pointer.map_or(CursorIcon::ResizeNwSe, |q| if ((q - mid).x > 0.0) == ((q - mid).y > 0.0) { CursorIcon::ResizeNwSe } else { CursorIcon::ResizeNeSw }),
        });
    }

    // ---- The outline, only when it is of use ----
    if resp.hovered() || holding.is_some() {
        let (corners, held, _, turn, top) = handles(&rect);
        let p = ui.painter_at(area);
        for (width, color) in [(3.0, egui::Color32::from_black_alpha(120)), (1.3, theme::MARK)] {
            p.add(egui::Shape::closed_line(corners.to_vec(), Stroke::new(width, color)));
        }
        p.line_segment([top, turn], Stroke::new(1.0, theme::MARK));
        p.circle(turn, 5.0, theme::POPUP, Stroke::new(1.5, theme::MARK));
        for c in held {
            p.rect(Rect::from_center_size(c, vec2(9.0, 9.0)), 1.0, theme::POPUP, Stroke::new(1.5, theme::MARK), egui::StrokeKind::Middle);
        }
        if let Some(way) = &way {
            way.draw(&p, hot, local, tolerance);
        }
        for g in guides {
            p.line_segment(g, Stroke::new(1.2, theme::ACCENT));
        }
        if let (Some(text), Some(q)) = (said, pointer) {
            theme::tip_at(&p, q + vec2(16.0, 18.0), text, theme::BRIGHT);
        }
    }

    if resp.secondary_clicked() {
        st.reframe.point = hot;
    }
    match hot {
        Some(t) if resp.clicked() => st.set_cursor(crate::timeline::snap_to_frame(e.start + t, rate)),
        Some(t) if holding.is_none() => {
            resp.clone().on_hover_text(path_ui::key_hint(t, rate));
        }
        _ => select(st, &resp, img, Some(id)),
    }
    menu(&resp, st, id, &pc, own(&rect), local, view);
}

/// Gives the clip the frame `shown` at `local`.
fn commit(st: &mut State, id: Id, pc: &PanCrop, local: Time, shown: CropRect, src: (u32, u32)) {
    let tolerance = half_frame(st.doc.project.settings.frame_rate);
    let mut pc = pc.clone();
    let of = edit::video_event(&st.doc.project, id);
    let keyed = of.map_or(shown, |e| Scene::new(&st.doc.project, &st.rt).solved(e, &pc, local).keyed_for(shown, local, src));
    if edit::video_event(&st.doc.project, id).is_some_and(|e| e.pan_crop.is_none()) {
        // The whole clip, and a keyframe where it was set.
        pc.frame.move_key(0, local, keyed);
    } else {
        pc.set_at(local, tolerance, keyed);
    }
    if let Some(e) = edit::video_event_mut(&mut st.doc.project, id) {
        e.pan_crop = Some(pc);
    }
    st.live(n_("Pan/Crop"));
}

/// A click on the picture of a clip that is not selected selects it.
fn select(st: &mut State, resp: &egui::Response, img: Rect, current: Option<Id>) {
    let Some(q) = resp.interact_pointer_pos().filter(|q| resp.clicked() && img.contains(*q)) else { return };
    let at = (q - img.min) / img.size();
    if let Some(id) = clip_at(st, at).filter(|id| Some(*id) != current) {
        st.selection = vec![id];
        st.selected_track = None;
        st.selected_media = None;
        st.pancrop = None;
        st.fx_target = None;
    }
}

/// The usual frames, on a right-click.
fn menu(resp: &egui::Response, st: &mut State, id: Id, pc: &PanCrop, rect: CropRect, local: Time, view: View) {
    let (src, out) = (view.src, view.out);
    let aspect = out.0 as f64 / out.1 as f64;
    resp.context_menu(|ui| {
        if let Some(t) = st.reframe.point {
            let rate = st.doc.project.settings.frame_rate;
            let asked = path_ui::key_menu(ui, pc, t, local, rate);
            if let (Some(pc), Some(e)) = (asked.pc, edit::video_event_mut(&mut st.doc.project, id)) {
                e.pan_crop = Some(pc);
                st.live(n_("Pan/Crop"));
            }
            if let (Some(t), Some(e)) = (asked.cursor, edit::video_event(&st.doc.project, id)) {
                st.set_cursor(crate::timeline::snap_to_frame(e.start + t, rate));
            }
            return;
        }
        let mut frame = None;
        let mut whole = None;
        for (text, hint, r) in [
            (tr!("Fit to output"), tr!("The whole source visible, with bars if needed"), CropRect::fit_turned(src.0, src.1, aspect, rect.rotation)),
            (tr!("Fill output"), tr!("Crop to remove the bars"), CropRect::fill_turned(src.0, src.1, aspect, rect.rotation)),
            (rveg_core::i18n::trc("verb", "Center"), "", rect.centered_at(src.0 as f64 / 2.0, src.1 as f64 / 2.0)),
            (tr!("Straighten (0°)"), "", view.turned(&rect, if view.fit.flip_h != view.fit.flip_v { -rect.rotation } else { rect.rotation })),
        ] {
            let b = ui.button(text);
            if (if hint.is_empty() { b } else { b.on_hover_text(hint) }).clicked() {
                frame = Some(r);
            }
        }
        ui.separator();
        if ui.button(tr!("Flip horizontally")).clicked() {
            whole = Some(PanCrop { flip_h: !pc.flip_h, ..pc.clone() });
        }
        if ui.button(tr!("Flip vertically")).clicked() {
            whole = Some(PanCrop { flip_v: !pc.flip_v, ..pc.clone() });
        }
        let mut blurred = matches!(pc.bars, Bars::Blur { .. });
        if ui.checkbox(&mut blurred, tr!("Blurred bars")).on_hover_text(tr!("Around the picture, itself enlarged and blurred: for a phone video in a wide project")).changed() {
            whole = Some(PanCrop { bars: if blurred { Bars::BLUR } else { Bars::Empty }, ..pc.clone() });
        }
        ui.separator();
        if crate::moves_ui::menu(ui, st, &[id]) || crate::own_moves_ui::copy_menu(ui, st, id, &[id]) || crate::masks::menu(ui, st, &[id]) || crate::crosses::menu(ui, st, &[id]) {
            ui.close();
        }
        if ui.button(tr!("Open Pan/Crop…")).clicked() {
            st.pancrop = Some(id);
            st.show_tab(crate::dock::Tab::PanCrop);
            ui.close();
        }
        if e_has_own(pc, src, out) && ui.button(tr!("Reset Pan/Crop")).on_hover_text(tr!("Every keyframe and option removed: the default frame")).clicked() {
            st.doc.edit(n_("Pan/Crop"), |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.pan_crop = None;
                }
            });
            ui.close();
        }
        if let Some(r) = frame {
            commit(st, id, pc, local, r, src);
            ui.close();
        }
        if let Some(pc) = whole {
            st.doc.edit(n_("Pan/Crop"), |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.pan_crop = Some(pc);
                }
            });
            ui.close();
        }
    });
}

/// Whether the clip has a Pan/Crop of its own.
fn e_has_own(pc: &PanCrop, src: (u32, u32), out: (u32, u32)) -> bool {
    *pc != PanCrop::default_for(src, out)
}

/// `p`, or where the way from `mid` to it leaves `area`.
fn pull_in(p: Pos2, mid: Pos2, area: Rect) -> Pos2 {
    if area.contains(p) || area.is_negative() {
        return p;
    }
    let from = area.clamp(mid);
    let d = p - from;
    let along = |from: f32, d: f32, lo: f32, hi: f32| if d > 1e-3 { (hi - from) / d } else if d < -1e-3 { (lo - from) / d } else { f32::INFINITY };
    let t = along(from.x, d.x, area.left(), area.right()).min(along(from.y, d.y, area.top(), area.bottom())).clamp(0.0, 1.0);
    area.clamp(from + d * t)
}

fn inside(corners: &[Pos2; 4], q: Pos2) -> bool {
    let side = |i: usize| {
        let (a, b) = (corners[i], corners[(i + 1) % 4]);
        (b - a).x * (q - a).y - (b - a).y * (q - a).x
    };
    let s: Vec<f32> = (0..4).map(side).collect();
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).hypot(a.1 - b.1) < 1e-6
    }

    #[test]
    fn what_the_start_shows_stays_when_the_picture_is_moved_later() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let id = st.doc.project.video_tracks[1].events[0].id;
        edit::video_event_mut(&mut st.doc.project, id).unwrap().pan_crop = None;
        let (src, s) = ((1920, 1080), Time::from_seconds);
        let zoom = |k: f64| CropRect::full(1920, 1080).zoom(k);
        let pc = |st: &State| edit::video_event(&st.doc.project, id).unwrap().pan_crop.clone();
        // The first time: the whole clip, wherever the cursor is.
        commit(&mut st, id, &PanCrop::default_for(src, src), s(1.0), zoom(2.0), src);
        let first = pc(&st).unwrap();
        assert_eq!((first.keyed_at(Time::ZERO), first.keyed_at(s(2.0))), (zoom(2.0), zoom(2.0)));
        // The same drag goes on: still one keyframe.
        commit(&mut st, id, &first, s(1.0), zoom(3.0), src);
        let first = pc(&st).unwrap();
        assert_eq!((first.frame.keys().len(), first.keyed_at(Time::ZERO)), (1, zoom(3.0)));
        // Later in the clip: the start stays.
        commit(&mut st, id, &first, s(2.0), zoom(5.0), src);
        let both = pc(&st).unwrap();
        assert_eq!((both.keyed_at(Time::ZERO), both.keyed_at(s(1.0)), both.keyed_at(s(2.0))), (zoom(3.0), zoom(3.0), zoom(5.0)));
    }

    #[test]
    fn the_picture_follows_the_mouse() {
        let base = CropRect::full(1600, 1200).zoom(1.7).rotated(25.0).centered_at(700.0, 500.0);
        for (flip_h, flip_v, stretch) in [(false, false, false), (true, false, false), (true, true, false), (false, true, true)] {
            let view = View { src: (1600, 1200), out: (1920, 1080), fit: Fit { stretch, flip_h, flip_v } };
            let (m, c) = (view.middle(&base), view.corners(&base));
            // Moved: every point goes by as much.
            let r = view.moved(&base, 40.0, -25.0);
            for (a, b) in c.iter().zip(view.corners(&r)) {
                assert!(near((a.0 + 40.0, a.1 - 25.0), b), "{a:?} {b:?}");
            }
            if stretch {
                continue;
            }
            // Zoomed and turned: around the middle of the picture, which stays.
            let r = view.zoomed(&base, 1.5);
            assert!(near(view.middle(&r), m));
            let a = (c[0].0 - m.0, c[0].1 - m.1);
            assert!(near(view.corners(&r)[0], (m.0 + 1.5 * a.0, m.1 + 1.5 * a.1)));
            let r = view.turned(&base, 30.0);
            assert!(near(view.middle(&r), m));
            let (sin, cos) = 30f64.to_radians().sin_cos();
            assert!(near(view.corners(&r)[0], (m.0 + a.0 * cos - a.1 * sin, m.1 + a.0 * sin + a.1 * cos)), "flips {flip_h} {flip_v}");
        }
    }

    #[test]
    fn guides_attract_the_nearest_edge_or_middle() {
        assert_eq!(snap(4.0, 104.0, 200.0, 7.0), Some((-4.0, 0.0)));
        assert_eq!(snap(97.0, 197.0, 200.0, 7.0), Some((3.0, 200.0)));
        assert_eq!(snap(48.0, 148.0, 200.0, 7.0), Some((2.0, 100.0)));
        assert_eq!(snap(20.0, 120.0, 200.0, 7.0), None);
    }

    #[test]
    fn handles_of_a_large_picture_stay_within_reach() {
        let area = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 60.0));
        let p = pull_in(pos2(300.0, 180.0), pos2(50.0, 30.0), area);
        assert!((p - pos2(100.0, 60.0)).length() < 0.01, "{p:?}");
        assert_eq!(pull_in(pos2(20.0, 20.0), pos2(50.0, 30.0), area), pos2(20.0, 20.0));
        assert!(area.contains(pull_in(pos2(-400.0, 30.0), pos2(500.0, 30.0), area)));
        // A preview narrower than its margins.
        assert_eq!(pull_in(pos2(20.0, 20.0), pos2(50.0, 30.0), Rect::from_min_max(pos2(9.0, 9.0), pos2(5.0, 90.0))), pos2(20.0, 20.0));
    }

    #[test]
    fn the_clip_under_the_mouse_is_the_highest_that_shows() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        st.cursor = Time::from_seconds(1.0);
        let id = clip_at(&st, vec2(0.5, 0.5)).expect("a clip in the middle");
        assert!(edit::video_event(&st.doc.project, id).is_some_and(|e| shown(&st, e)));
        // With a clip above it that covers everything, that one.
        let below = edit::locate(&st.doc.project, id).unwrap();
        let mut copy = st.doc.project.video_tracks[below.track].events[below.index].clone();
        copy.id = st.doc.project.new_id();
        copy.pan_crop = None;
        copy.fx.clear();
        let above = copy.id;
        let track = st.doc.project.new_id();
        let mut t = rveg_engine::VideoTrack::new(track, "Above");
        t.add(copy);
        st.doc.project.video_tracks.insert(0, t);
        assert_eq!(clip_at(&st, vec2(0.5, 0.5)), Some(above));
    }
}
