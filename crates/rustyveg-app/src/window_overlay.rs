//! The windows over the preview: those of the adjusted color layer, or the mask of the adjusted
//! effect. Their outlines, their handles (place, size, rotation), and the points of a free shape.

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::path::Path;
use rveg_core::plane::Warp;
use rveg_core::window::{Motion, Window, WindowKind, WindowOp, WindowShape};
use rveg_core::{Envelope, Time, tr, trn};
use rveg_engine::attached::Scene;
use rveg_engine::edit;
use rveg_video::CropRect;

use crate::app::{FxTarget, State};
use crate::color_ui::{color_target, grade_of, local_time, slot};
use crate::inspector::{half_frame, set_at};
use crate::layers_ui::selected_window;
use crate::masks::Goal;
use crate::theme;

const WINDOW_LINE: Color32 = Color32::from_rgb(235, 235, 240);
const WINDOW_SELECTED: Color32 = theme::MARK;

/// How close to a handle the mouse takes it (points).
const NEAR: f32 = 9.0;

/// Mapping from the windows' coordinate frame (frame heights, from the center of the graded frame)
/// to the screen: an affine transform (Pan/Crop included for a clip), or one in perspective for a clip laid on a
/// surface.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    o: Pos2,
    /// Columns: images of (1, 0) and (0, 1), as they would be if it were as large everywhere as at its center.
    a: Vec2,
    b: Vec2,
    /// How much smaller it gets along each side, in perspective.
    far: Vec2,
    /// Where its center is: somewhere that is seen.
    at: [f32; 2],
}

impl Map {
    /// An upright picture whose center is at `o` and which is `height` tall on screen.
    pub(crate) fn upright(o: Pos2, height: f32) -> Map {
        Map { o, a: vec2(height, 0.0), b: vec2(0.0, height), far: Vec2::ZERO, at: [0.0; 2] }
    }

    /// The map that does what `f` does, which keeps lines straight.
    pub(crate) fn through(f: impl Fn([f32; 2]) -> Pos2) -> Map {
        let o = f([0.0, 0.0]);
        let flat = Map { o, a: f([1.0, 0.0]) - o, b: f([0.0, 1.0]) - o, far: Vec2::ZERO, at: [0.0; 2] };
        const SIDE: [[f32; 2]; 4] = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
        let seen = SIDE.map(&f);
        let size = (flat.a.length() + flat.b.length()).max(1e-3);
        if seen.iter().zip(SIDE).all(|(q, p)| q.distance(flat.screen(p)) < 1e-3 * size) {
            return flat;
        }
        // In perspective, from its four corners.
        let corners = seen.map(|q| [f64::from(q.x), f64::from(q.y)]);
        Warp::onto(&corners).map_or(flat, |w| Map::in_perspective(&Warp::placed([1.0; 2], [0.5; 2]).then(&w), [0.0; 2]))
    }

    /// `w`: from how far a place is from `at` to the screen, seen at `at`.
    fn in_perspective(w: &Warp, at: [f32; 2]) -> Map {
        let [a, b, x, c, d, y, g, h, _] = w.0.map(|v| (v / w.0[8]) as f32);
        let (o, far) = (pos2(x, y), vec2(g, h));
        Map { o, a: vec2(a, c) - o.to_vec2() * far.x, b: vec2(b, d) - o.to_vec2() * far.y, far, at }
    }

    /// The same as a warp.
    fn warp(&self) -> Warp {
        let (o, f) = ((f64::from(self.o.x), f64::from(self.o.y)), (f64::from(self.far.x), f64::from(self.far.y)));
        let [a, b] = [self.a, self.b].map(|v| (f64::from(v.x), f64::from(v.y)));
        let own = Warp([a.0 + o.0 * f.0, b.0 + o.0 * f.1, o.0, a.1 + o.1 * f.0, b.1 + o.1 * f.1, o.1, f.0, f.1, 1.0]);
        Warp::placed([1.0; 2], self.at.map(|v| -f64::from(v))).then(&own)
    }

    /// From the own place of a window: on a surface, in perspective.
    pub(crate) fn of(&self, w: &Window) -> Map {
        let Some(warp) = &w.warp else { return *self };
        // The place nearest to the middle of the picture that is as far from the eye as the middle of the surface.
        let (g, h, i) = (warp.0[6], warp.0[7], warp.0[8]);
        let k = (1.0 - i) / (g * g + h * h).max(1e-12);
        let at = [g * k, h * k];
        let seen = warp.apply(at).is_some_and(|q| 1.0 + f64::from(self.far.x) * (q[0] - f64::from(self.at[0])) + f64::from(self.far.y) * (q[1] - f64::from(self.at[1])) > 0.02);
        let there = Warp::placed([1.0; 2], at).then(warp).then(&self.warp());
        if seen && there.0.iter().all(|v| v.is_finite()) { Map::in_perspective(&there, at.map(|v| v as f32)) } else { *self }
    }

    /// How much smaller it is than at its center, this far from it.
    fn depth(&self, d: [f32; 2]) -> f32 {
        // What is behind the eye stays far away.
        (1.0 + self.far.x * d[0] + self.far.y * d[1]).max(0.02)
    }

    pub(crate) fn screen(&self, p: [f32; 2]) -> Pos2 {
        let d = [p[0] - self.at[0], p[1] - self.at[1]];
        self.o + (self.a * d[0] + self.b * d[1]) / self.depth(d)
    }

    pub(crate) fn window(&self, p: Pos2) -> [f32; 2] {
        let d = p - self.o;
        let (a, b) = (self.a - d * self.far.x, self.b - d * self.far.y);
        let det = a.x * b.y - b.x * a.y;
        if det.abs() < 1e-9 {
            return self.at;
        }
        [self.at[0] + (d.x * b.y - b.x * d.y) / det, self.at[1] + (a.x * d.y - d.x * a.y) / det]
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
        // Laid on a surface, in perspective.
        FxTarget::Event(id) if let Some((e, t, out)) = laid(st, id) => {
            let scene = Scene::new(p, &st.rt);
            return Some(Map::through(|q| {
                let [x, y] = if source { scene.from_own(e, t, q) } else { out.apply(q.map(f64::from)).map_or(q, |q| q.map(|v| v as f32)) };
                img.center() + vec2(x, y) * img.height()
            }));
        }
        FxTarget::Event(id) if source => {
            let e = edit::video_event(p, id).filter(|e| !st.rt.awaits_picture(e.media))?;
            let (sw, sh) = st.rt.shown(e).size();
            let (sw, sh) = (sw as f64, sh as f64);
            let local = local_time(st, target);
            // Where it is on screen, with the object it is attached to.
            let placed = Scene::new(p, &st.rt).placed(e, e.start + local);
            let (rect, fit) = placed.unwrap_or_else(|| (CropRect::fit(sw as u32, sh as u32, w / h), rveg_video::Fit::KEEP));
            let (sx, sy) = fit.scales(&rect, w, h);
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
    Some(Map { o, a: screen(1.0, 0.0) - o, b: screen(0.0, 1.0) - o, far: Vec2::ZERO, at: [0.0; 2] })
}

/// The clip `id` when it is laid on a surface at the cursor, with the time it is seen at, and what brings its own
/// frame onto that of the project.
fn laid(st: &State, id: rveg_engine::Id) -> Option<(&rveg_engine::VideoEvent, Time, Warp)> {
    let e = edit::video_event(&st.doc.project, id).filter(|e| e.attach.is_some() && !st.rt.awaits_picture(e.media))?;
    let t = e.start + local_time(st, FxTarget::Event(id));
    Some((e, t, Scene::new(&st.doc.project, &st.rt).laid(e, t)?.out()?))
}

/// The part of a picture that the preview shows, in the windows' coordinate frame: a new shape
/// goes there, upright on screen, even on a clip reframed by Pan/Crop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    center: [f32; 2],
    height: f32,
    angle: f32,
}

impl Seen {
    /// The whole picture, as it is.
    pub const ALL: Seen = Seen { center: [0.0, 0.0], height: 1.0, angle: 0.0 };

    /// What the preview shows of the picture of `target`.
    pub fn of(st: &State, target: FxTarget) -> Seen {
        let s = &st.doc.project.settings;
        let frame = Rect::from_min_size(Pos2::ZERO, vec2(s.width as f32 / s.height.max(1) as f32, 1.0));
        frame_map(st, target, frame).map_or(Seen::ALL, |map| Seen::through(&map, frame.center()))
    }

    /// `map`: to a frame of height 1 whose center is `center`.
    fn through(map: &Map, center: Pos2) -> Seen {
        let height = 1.0 / map.b.length().max(1e-3);
        // A picture smaller than the frame is seen whole.
        let center = if height < 0.999 { map.window(center).map(|c| c.clamp(-1.0, 1.0)) } else { [0.0, 0.0] };
        let angle = (-map.a.y).atan2(map.b.y).to_degrees();
        Seen { center, height: height.min(1.0), angle: if angle.abs() < 0.01 { 0.0 } else { angle } }
    }

    /// A window made for the whole picture, brought to what is seen of it.
    pub fn place(&self, w: Window) -> Window {
        if *self == Seen::ALL {
            return w;
        }
        let to = rveg_core::window::Motion { x: self.center[0], y: self.center[1], scale: self.height, angle: self.angle };
        let keys = w.shape.keys().iter().map(|k| rveg_core::Keyframe { value: to.shape(&k.value), ..k.clone() });
        Window { shape: rveg_core::Envelope::from_keys(keys.collect::<Vec<_>>()), ..w }
    }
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

/// The free shape `w` at time `t`, in the local frame of its placement `s`.
fn local_path(w: &Window, s: &WindowShape, t: Time) -> Path {
    Path::new(w.path.value_at(t).points.iter().map(|p| p.scaled(s.width, s.height)).collect())
}

/// A closed polygon with its edge pushed `by` outward (inward if negative), its corners rounded
/// where that opens them, as the distance to the shape has it.
fn pushed(pts: &[[f32; 2]], by: f32) -> Vec<[f32; 2]> {
    let n = pts.len();
    if n < 3 || by.abs() < 1e-5 {
        return pts.to_vec();
    }
    let area: f32 = (0..n).map(|i| pts[i][0] * pts[(i + 1) % n][1] - pts[(i + 1) % n][0] * pts[i][1]).sum();
    let side = area.signum();
    // The outward normal of the side that leaves point `i`.
    let normal = |i: usize| {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = dx.hypot(dy).max(1e-9);
        [dy / l * side, -dx / l * side]
    };
    let mut out = Vec::with_capacity(n + 16);
    for (i, p) in pts.iter().enumerate() {
        let (a, b) = (normal((i + n - 1) % n), normal(i));
        let turn = (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]);
        if turn * side * by > 0.0 && turn.abs() > 0.3 {
            let steps = (turn.abs() / 0.25).ceil() as usize;
            out.extend((0..=steps).map(|k| {
                let (sin, cos) = (turn * k as f32 / steps as f32).sin_cos();
                [p[0] + (a[0] * cos - a[1] * sin) * by, p[1] + (a[0] * sin + a[1] * cos) * by]
            }));
        } else {
            let m = [a[0] + b[0], a[1] + b[1]];
            let k = by * (2.0 / (m[0] * m[0] + m[1] * m[1]).max(1e-6)).min(3.0);
            out.push([p[0] + m[0] * k, p[1] + m[1] * k]);
        }
    }
    out
}

/// Outline of a window at time `t` (windows' coordinate frame), its edge pushed `out` farther (to
/// show the softness).
pub(crate) fn outline(w: &Window, s: &WindowShape, t: Time, out: f32) -> Vec<[f32; 2]> {
    let out = out + s.grow;
    let local: Vec<[f32; 2]> = match w.kind {
        WindowKind::Ellipse => {
            let (a, b) = ((s.width * 0.5 + out).max(0.002), (s.height * 0.5 + out).max(0.002));
            (0..72).map(|k| k as f32 / 72.0 * std::f32::consts::TAU).map(|t| [t.cos() * a, t.sin() * b]).collect()
        }
        WindowKind::Rectangle => {
            let (a, b) = (s.width * 0.5, s.height * 0.5);
            let out = out.max(0.002 - a.min(b));
            pushed(&[[-a, -b], [a, -b], [a, b], [-a, b]], out)
        }
        WindowKind::Polygon => pushed(&local_path(w, s, t).flatten(1e-3), out),
        WindowKind::Gradient => vec![[out, -4.0], [out, 4.0]],
        // Drawn by its own lines ([`draw_outline`]).
        WindowKind::Cutout => Vec::new(),
    };
    local.into_iter().map(|l| to_world(s, l)).collect()
}

fn inside(w: &Window, s: &WindowShape, t: Time, p: [f32; 2]) -> bool {
    match w.kind {
        WindowKind::Gradient => to_local(s, p)[0].abs() < 0.03,
        _ => WindowOp::placed(w, *s, t).distance(p[0], p[1]) <= 0.0,
    }
}

/// The rectangle around a window in its local frame: its smallest and largest coordinates.
fn extent(w: &Window, s: &WindowShape, t: Time) -> ([f32; 2], [f32; 2]) {
    let (a, b) = (s.width * 0.5, s.height * 0.5);
    let plain = ([-a, -b], [a, b]);
    if w.kind == WindowKind::Polygon { local_path(w, s, t).bounds().unwrap_or(plain) } else { plain }
}

/// The points chosen on the free shape adjusted in the preview.
#[derive(Default)]
pub struct Points {
    chosen: Vec<usize>,
    /// The window they belong to.
    of: Option<egui::Id>,
    /// The last frame that showed them.
    seen: u64,
    delete: bool,
}

impl Points {
    /// The points now belong to the window `of`, which has `n` of them.
    fn focus(&mut self, of: egui::Id, n: usize, frame: u64) {
        if self.of != Some(of) {
            *self = Points { of: Some(of), ..Points::default() };
        }
        self.chosen.retain(|k| *k < n);
        self.seen = frame;
    }

    fn shown(&self, ctx: &egui::Context) -> bool {
        !self.chosen.is_empty() && self.seen + 1 >= crate::windows::frame(ctx)
    }

    /// The Delete key: takes the chosen points away, if the preview shows some.
    pub fn delete_key(&mut self, ctx: &egui::Context) -> bool {
        self.delete = self.shown(ctx);
        self.delete
    }

    /// The Escape key: no point chosen any more, if the preview showed some.
    pub fn escape_key(&mut self, ctx: &egui::Context) -> bool {
        let shown = self.shown(ctx);
        self.chosen.clear();
        shown
    }

    /// Chooses these points (automated checks).
    pub fn choose(&mut self, of: egui::Id, points: Vec<usize>) {
        *self = Points { chosen: points, of: Some(of), ..Points::default() };
    }
}

/// The window `sel` of the mask of effect `index` of a chain, for [`Points`].
pub fn mask_id(target: FxTarget, index: usize) -> egui::Id {
    egui::Id::unique(("effect mask", target, index))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    Move,
    Width(f32),
    Height(f32),
    /// The corner: the whole size.
    Size,
    Rotate,
    /// A point of a free shape, and the handle of the curve that arrives at it or leaves it.
    Point(usize),
    Before(usize),
    After(usize),
    /// Handles pulled out of a point (Alt).
    Pull(usize),
    /// A rectangle around the points to choose, from there on screen.
    Around(Pos2),
}

/// Rotation handle and its attachment point: above the window, otherwise (outside the visible
/// area `bounds`) below, to the right or to the left, otherwise near the center.
fn rotate_handle(map: &Map, w: &Window, s: &WindowShape, t: Time, bounds: Rect) -> (Pos2, Pos2) {
    let at = |l: [f32; 2]| map.screen(to_world(s, l));
    let centre = at([0.0, 0.0]);
    if w.kind == WindowKind::Gradient {
        // The gradient's arrow shows the corrected side.
        return (centre, at([-0.15, 0.0]));
    }
    let (lo, hi) = extent(w, s, t);
    let (x, y) = ((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5);
    let inner = bounds.shrink(8.0);
    for (edge, out) in [([x, lo[1]], [0.0, -1.0]), ([x, hi[1]], [0.0, 1.0]), ([hi[0], y], [1.0, 0.0]), ([lo[0], y], [-1.0, 0.0])] {
        let anchor = at(edge);
        let p = anchor + (at([edge[0] + out[0], edge[1] + out[1]]) - anchor).normalized() * 24.0;
        if inner.contains(p) {
            return (anchor, p);
        }
    }
    (centre, centre + vec2(0.0, -30.0))
}

/// Handles of the chosen window, on screen, those that go first under the mouse first.
fn handles(map: &Map, w: &Window, s: &WindowShape, t: Time, bounds: Rect, points: &[usize]) -> Vec<(Grab, Pos2)> {
    let at = |l: [f32; 2]| map.screen(to_world(s, l));
    let mut out = Vec::new();
    let (a, b) = (s.width * 0.5, s.height * 0.5);
    match w.kind {
        WindowKind::Gradient => {}
        // An object is where it is: nothing to hold.
        WindowKind::Cutout => return out,
        WindowKind::Polygon => {
            let path = local_path(w, s, t);
            for &k in points {
                let Some(p) = path.points.get(k) else { continue };
                for (grab, h) in [(Grab::Before(k), p.before), (Grab::After(k), p.after)] {
                    if h != [0.0, 0.0] {
                        out.push((grab, at([p.at[0] + h[0], p.at[1] + h[1]])));
                    }
                }
            }
            out.extend(path.points.iter().enumerate().map(|(k, p)| (Grab::Point(k), at(p.at))));
            out.push((Grab::Size, at(extent(w, s, t).1)));
        }
        _ => {
            out.push((Grab::Width(1.0), at([a, 0.0])));
            out.push((Grab::Width(-1.0), at([-a, 0.0])));
            out.push((Grab::Height(1.0), at([0.0, b])));
            out.push((Grab::Height(-1.0), at([0.0, -b])));
            let k = if w.kind == WindowKind::Ellipse { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
            out.push((Grab::Size, at([a * k, b * k])));
        }
    }
    out.push((Grab::Rotate, rotate_handle(map, w, s, t, bounds).1));
    out.push((Grab::Move, at([0.0, 0.0])));
    out
}

/// The place of a free shape's edge closest to `q` on screen: the point before it, how far along
/// the curve that leaves it, and where that is.
fn nearest_on_edge(map: &Map, w: &Window, s: &WindowShape, t: Time, q: Pos2) -> Option<(usize, f32, Pos2)> {
    const STEPS: usize = 32;
    let path = local_path(w, s, t);
    let mut best: Option<(usize, f32, Pos2)> = None;
    for k in 0..path.len() {
        for i in 1..STEPS {
            let u = i as f32 / STEPS as f32;
            let p = map.screen(to_world(s, path.on_curve(k, u)));
            if best.is_none_or(|b| p.distance(q) < b.2.distance(q)) {
                best = Some((k, u, p));
            }
        }
    }
    best.filter(|b| b.2.distance(q) < NEAR)
}

/// Windows of the adjusted layer, drawn on the preview `img` and movable with the mouse in
/// the whole preview area `area` (handles may go outside the image). Returns whether it shows
/// some.
pub fn layer_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) -> bool {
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
    let own = carry(st, Goal::Layer(target, layer), &mut l.windows);
    let step = windows_overlay(ui, &map, &mut l.windows, &mut sel, &mut st.masks.points, t, tol, area, egui::Id::unique(("layer windows", target, layer)));
    st.color_window = sel;
    put_back(&mut l.windows, own);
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
    if st.pick.is_some() || crate::inspector::fx_target(st) != Some(target) || !at_cursor(st, target) {
        return;
    }
    let Some(map) = chain_map(st, target, index, img) else { return };
    let Some(mut chain) = crate::fx_library::chain_of_mut(&mut st.doc.project, target).cloned() else { return };
    let Some(fx) = chain.get_mut(index) else { return };
    if fx.mask.is_empty() {
        return;
    }
    let t = local_time(st, target);
    let tol = half_frame(st.doc.project.settings.frame_rate);
    let mut sel = Some(window.min(fx.mask.len() - 1));
    let own = carry(st, Goal::Effect(target, index), &mut fx.mask);
    let step = windows_overlay(ui, &map, &mut fx.mask, &mut sel, &mut st.masks.points, t, tol, area, mask_id(target, index));
    st.fx_mask = Some((target, index, sel.unwrap_or(0)));
    put_back(&mut fx.mask, own);
    if let Some(step) = step
        && let Some(c) = crate::fx_library::chain_of_mut(&mut st.doc.project, target)
    {
        *c = chain;
        st.live(step);
    }
}

/// What a window has of its own, while it is shown where an object brings it.
pub(crate) enum Own {
    /// Its tracking.
    Track(Option<Envelope<Motion>>),
    /// Nothing that changes: it is drawn on a surface.
    Warp,
    /// Its place, of which only the edge counts.
    Shape(Envelope<WindowShape>),
}

/// The windows of `goal` that go with an object, or are around one, where it brings them at the cursor.
/// Returns what they had of their own, for [`put_back`].
pub(crate) fn carry(st: &State, goal: Goal, windows: &mut [Window]) -> Vec<(usize, Own)> {
    let mut own = Vec::new();
    let (p, rt) = (&st.doc.project, &st.rt);
    for (i, w) in windows.iter_mut().enumerate().filter(|(_, w)| w.attach.is_some() || w.object.is_some()) {
        let Some(thing) = crate::crosses::window(goal, i) else { continue };
        if let Some(object) = w.object {
            let placed = thing.space(p, rt).and_then(|space| Scene::new(p, rt).outlined(w, &object, space, st.cursor));
            if let Some(placed) = placed {
                own.push((i, Own::Shape(std::mem::replace(&mut w.shape, placed.shape))));
                w.figure = placed.figure;
            }
        } else if let Some(warp) = w.attach.as_ref().and_then(|a| Scene::new(p, rt).warp(a, thing.space(p, rt)?, st.cursor)) {
            w.warp = Some(warp);
            own.push((i, Own::Warp));
        } else {
            own.push((i, Own::Track(w.track.replace(Envelope::constant(thing.motion(p, rt, st.cursor))))));
        }
    }
    own
}

pub(crate) fn put_back(windows: &mut [Window], own: Vec<(usize, Own)>) {
    for (i, own) in own {
        if let Some(w) = windows.get_mut(i) {
            match own {
                Own::Track(track) => w.track = track,
                Own::Warp => w.warp = None,
                Own::Shape(shape) => (w.shape, w.figure) = (shape, None),
            }
        }
    }
}

/// Whether the preview shows the target now: a clip, only while the cursor is over it.
pub(crate) fn at_cursor(st: &State, target: FxTarget) -> bool {
    match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).is_some_and(|e| st.cursor >= e.start && st.cursor < e.end()),
        _ => true,
    }
}

/// The windows' coordinate frame of effect `index` of a chain: in a clip's picture, or in the
/// frame once it is framed.
pub(crate) fn chain_map(st: &mut State, target: FxTarget, index: usize, img: Rect) -> Option<Map> {
    let rt = st.rt.clone();
    let framed = matches!(target, FxTarget::Event(_)) && crate::fx_library::chain_of_mut(&mut st.doc.project, target).is_some_and(|c| index >= rveg_engine::framed_from(&rt, c));
    frame_map_in(st, target, img, !framed)
}

/// Draws `windows` with `map` and moves them with the mouse; `sel`: the chosen one, `points`: the
/// chosen points of its free shape, `of`: what the windows belong to. Returns the history step of
/// a change.
#[allow(clippy::too_many_arguments)]
pub(crate) fn windows_overlay(ui: &mut egui::Ui, map: &Map, windows: &mut [Window], sel_io: &mut Option<usize>, points: &mut Points, t: Time, tol: Time, area: Rect, of: egui::Id) -> Option<&'static str> {
    let map = *map;
    let sel = *sel_io;
    let painter = ui.painter_at(area);
    let free = sel.and_then(|i| windows.get(i)).filter(|w| w.kind == WindowKind::Polygon).map(|w| w.path.value_at(t).len());
    points.focus(of.with(sel), free.unwrap_or(0), crate::windows::frame(ui.ctx()));

    // Path of the chosen window, if it is tracked.
    if let Some(w) = sel.and_then(|i| windows.get(i))
        && let Some(track) = &w.track
    {
        let place = |k: &rveg_core::Keyframe<rveg_core::window::Motion>| {
            let s = w.shape.value_at(k.time);
            map.screen(k.value.apply([s.x, s.y]))
        };
        let path: Vec<Pos2> = track.keys().iter().map(place).collect();
        for p in path.iter().step_by(5) {
            painter.circle_filled(*p, 1.5, theme::faded(WINDOW_SELECTED, 0.6));
        }
        painter.add(egui::Shape::line(path, Stroke::new(1.0, theme::faded(WINDOW_SELECTED, 0.43))));
    }

    // Outlines.
    for (i, w) in windows.iter().enumerate() {
        let (s, map) = (w.shape_at(t), map.of(w));
        let color = theme::faded(if sel == Some(i) { WINDOW_SELECTED } else { WINDOW_LINE }, if w.enabled { 1.0 } else { 0.35 });
        // Shadow to stay legible on a light image.
        draw_outline(&painter, &map, w, &s, t, 0.0, Stroke::new(3.0, Color32::from_black_alpha(110)));
        draw_outline(&painter, &map, w, &s, t, 0.0, Stroke::new(1.5, color));
        if s.soft > 0.002 {
            let faint = Stroke::new(1.0, theme::faded(color, 0.33));
            draw_outline(&painter, &map, w, &s, t, s.soft * 0.5, faint);
            draw_outline(&painter, &map, w, &s, t, -s.soft * 0.5, faint);
        }
        if w.kind == WindowKind::Gradient {
            let (c, tip) = (map.screen(to_world(&s, [0.0, 0.0])), map.screen(to_world(&s, [-0.15, 0.0])));
            painter.arrow(c, tip - c, Stroke::new(1.5, color));
        }
    }
    if let Some(w) = sel.and_then(|i| windows.get(i)) {
        draw_handles(&painter, &map.of(w), w, t, area, &points.chosen);
    }

    // Mouse.
    let resp = ui.interact(area, of.with("mouse"), Sense::click_and_drag());
    let id = of.with("grab");
    let mut grab: Option<(usize, Grab)> = ui.data(|d| d.get_temp::<Option<(usize, Grab)>>(id)).flatten();
    let chosen = points.chosen.clone();
    let hit = |q: Pos2, windows: &[Window]| -> Option<(usize, Grab)> {
        if let Some(i) = sel {
            let w = &windows[i];
            let near = handles(&map.of(w), w, &w.shape_at(t), t, area, &chosen).into_iter().map(|(g, p)| (g, p.distance(q))).filter(|(_, d)| *d < NEAR);
            // The closest one; of two as close, the first.
            if let Some((g, _)) = near.reduce(|a, b| if b.1 + 0.5 < a.1 { b } else { a }) {
                return Some((i, g));
            }
        }
        // The chosen window first, then the others (the last one is on top).
        let order = sel.into_iter().chain((0..windows.len()).rev());
        order.into_iter().find(|i| inside(&windows[*i], &windows[*i].shape_at(t), t, map.window(q))).map(|i| (i, Grab::Move))
    };
    let (extend, alt, shift) = ui.input(|i| (i.modifiers.command || i.modifiers.shift, i.modifiers.alt, i.modifiers.shift));
    if let Some(q) = resp.hover_pos().filter(|_| grab.is_none()) {
        match hit(q, windows) {
            Some((_, Grab::Move)) | None => {
                // Where a double-click adds a point.
                let on_edge = free.and(sel).and_then(|i| nearest_on_edge(&map.of(&windows[i]), &windows[i], &windows[i].shape_at(t), t, q));
                if let Some((_, _, p)) = on_edge {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Copy);
                    painter.circle(p, 4.0, theme::faded(WINDOW_SELECTED, 0.35), Stroke::new(1.0, WINDOW_SELECTED));
                } else if hit(q, windows).is_some_and(|(i, _)| windows[i].kind != WindowKind::Cutout) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
                }
            }
            Some((_, Grab::Size)) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe),
            Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
        }
    }
    let mut step: Option<&'static str> = None;
    // A click in a window chooses it: it may tremble a little.
    match crate::grip::pressed(&resp).and_then(|q| hit(q, windows)) {
        Some((_, Grab::Move)) => crate::grip::body(&resp),
        Some(_) => crate::grip::point(&resp),
        None => {}
    }
    if resp.drag_started_by(egui::PointerButton::Primary) {
        let origin = ui.input(|i| i.pointer.press_origin());
        grab = origin.and_then(|q| hit(q, windows).or_else(|| free.and(sel).map(|i| (i, Grab::Around(q)))));
        if let Some((i, Grab::Point(k))) = &mut grab {
            if alt {
                points.chosen = vec![*k];
                grab = Some((*i, Grab::Pull(*k)));
            } else if !points.chosen.contains(k) {
                if !extend {
                    points.chosen.clear();
                }
                points.chosen.push(*k);
            }
        }
        if let Some((i, _)) = grab {
            *sel_io = Some(i);
        }
    } else if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
    {
        match hit(q, windows) {
            Some((_, Grab::Point(k))) => match points.chosen.iter().position(|c| *c == k) {
                Some(at) if extend => {
                    points.chosen.remove(at);
                }
                _ => {
                    if !extend {
                        points.chosen.clear();
                    }
                    points.chosen.push(k);
                }
            },
            Some((i, Grab::Move)) => {
                points.chosen.clear();
                *sel_io = Some(i);
            }
            Some(_) => {}
            None => points.chosen.clear(),
        }
    }
    // A click elsewhere (a clip…): the Delete key is no longer for the points.
    let elsewhere = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.contains(p))) || crate::windows::pressed_in_another(ui.ctx());
    if elsewhere && !egui::Popup::is_any_open(ui.ctx()) {
        points.chosen.clear();
    }
    if resp.dragged_by(egui::PointerButton::Primary)
        && let (Some((i, g)), Some(q)) = (grab, resp.interact_pointer_pos())
    {
        ui.ctx().set_cursor_icon(if g == Grab::Size { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::Grabbing });
        if let Grab::Around(from) = g {
            let r = Rect::from_two_pos(from, q);
            painter.rect(r, 0.0, theme::faded(WINDOW_SELECTED, 0.1), Stroke::new(1.0, WINDOW_SELECTED), egui::StrokeKind::Middle);
            let w = &windows[i];
            let s = w.shape_at(t);
            let within = handles(&map.of(w), w, &s, t, area, &[]).into_iter().filter(|(_, p)| r.contains(*p)).filter_map(|(g, _)| if let Grab::Point(k) = g { Some(k) } else { None });
            points.chosen = within.collect();
        } else if drag(&map.of(&windows[i]), &mut windows[i], g, &points.chosen, q, crate::grip::by(&resp), (alt, shift), t, tol) {
            step = Some(if matches!(g, Grab::Point(_) | Grab::Before(_) | Grab::After(_) | Grab::Pull(_)) { n_("Move points") } else { n_("Place window") });
        }
    }
    if resp.drag_stopped() {
        grab = None;
    }
    ui.data_mut(|d| d.insert_temp(id, grab));
    if let Some(i) = free.and(sel) {
        step = edit_points(&resp, &map.of(&windows[i]), &mut windows[i], points, t).or(step);
    }
    step
}

/// The outline of a window as seen by `map`, its edge pushed `out` farther.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_outline(painter: &egui::Painter, map: &Map, w: &Window, s: &WindowShape, t: Time, out: f32, stroke: Stroke) {
    if let Some(figure) = &w.figure {
        // In heights of its picture, from its center.
        let (across, down) = (s.width / figure.aspect().max(1e-3), s.height);
        for line in figure.lines_at((out + s.grow) / down.max(1e-3)) {
            painter.add(egui::Shape::line(line.into_iter().map(|p| map.screen(to_world(s, [p[0] * across, p[1] * down]))).collect(), stroke));
        }
        return;
    }
    let pts: Vec<Pos2> = outline(w, s, t, out).into_iter().map(|p| map.screen(p)).collect();
    painter.add(if w.kind == WindowKind::Gradient { egui::Shape::line(pts, stroke) } else { egui::Shape::closed_line(pts, stroke) });
}

/// A line that shows on any picture.
pub(crate) fn draw_line(painter: &egui::Painter, points: Vec<Pos2>, color: Color32) {
    painter.add(egui::Shape::line(points.clone(), Stroke::new(3.0, Color32::from_black_alpha(110))));
    painter.add(egui::Shape::line(points, Stroke::new(1.5, color)));
}

/// A point of a path: a square for a corner, a disc for a smooth one.
pub(crate) fn draw_point(painter: &egui::Painter, p: Pos2, corner: bool, chosen: bool) {
    let (fill, edge) = if chosen { (WINDOW_SELECTED, WINDOW_LINE) } else { (WINDOW_LINE, WINDOW_SELECTED) };
    let stroke = Stroke::new(1.2, edge);
    if corner {
        painter.rect(Rect::from_center_size(p, vec2(7.0, 7.0)), 0.5, fill, stroke, egui::StrokeKind::Outside);
    } else {
        painter.circle(p, 4.2, fill, stroke);
    }
}

/// The handle of a curve and the line to its point.
pub(crate) fn draw_curve_handle(painter: &egui::Painter, point: Pos2, p: Pos2) {
    painter.line_segment([point, p], Stroke::new(1.0, WINDOW_SELECTED));
    painter.circle(p, 3.4, theme::POPUP, Stroke::new(1.3, WINDOW_SELECTED));
}

fn draw_handles(painter: &egui::Painter, map: &Map, w: &Window, t: Time, area: Rect, chosen: &[usize]) {
    let s = w.shape_at(t);
    let free = w.kind == WindowKind::Polygon;
    let path = if free { local_path(w, &s, t) } else { Path::default() };
    if free {
        let (lo, hi) = extent(w, &s, t);
        let corners: Vec<Pos2> = [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]].into_iter().map(|l| map.screen(to_world(&s, l))).collect();
        painter.add(egui::Shape::closed_line(corners, Stroke::new(1.0, theme::faded(WINDOW_SELECTED, 0.3))));
        // The path itself, when its edge is pushed away from it.
        if s.grow != 0.0 {
            draw_outline(painter, map, w, &s, t, -s.grow, Stroke::new(1.0, theme::faded(WINDOW_SELECTED, 0.6)));
        }
    }
    // Those that go first under the mouse are painted last.
    for (grab, p) in handles(map, w, &s, t, area, chosen).into_iter().rev() {
        match grab {
            Grab::Rotate => {
                if w.kind != WindowKind::Gradient {
                    painter.line_segment([rotate_handle(map, w, &s, t, area).0, p], Stroke::new(1.0, WINDOW_SELECTED));
                }
                painter.circle(p, 5.0, theme::POPUP, Stroke::new(1.5, WINDOW_SELECTED));
            }
            Grab::Move => {
                painter.rect(Rect::from_center_size(p, vec2(9.0, 9.0)), 1.0, theme::POPUP, Stroke::new(1.5, WINDOW_SELECTED), egui::StrokeKind::Middle);
            }
            Grab::Size => {
                painter.rect(Rect::from_center_size(p, vec2(8.0, 8.0)), 1.0, WINDOW_SELECTED, Stroke::new(1.0, Color32::from_black_alpha(160)), egui::StrokeKind::Middle);
            }
            Grab::Point(k) => draw_point(painter, p, path.points[k].is_corner(), chosen.contains(&k)),
            Grab::Before(k) | Grab::After(k) => draw_curve_handle(painter, map.screen(to_world(&s, path.points[k].at)), p),
            _ => {
                painter.circle(p, 4.5, WINDOW_SELECTED, Stroke::new(1.0, Color32::from_black_alpha(160)));
            }
        }
    }
}

/// The mouse, now at `q`, moved by `moved` while it holds `grab` of the window `w`. Returns
/// whether something changed.
#[allow(clippy::too_many_arguments)]
fn drag(map: &Map, w: &mut Window, grab: Grab, chosen: &[usize], q: Pos2, moved: Vec2, (alt, shift): (bool, bool), t: Time, tol: Time) -> bool {
    // An object is where it is.
    if moved == Vec2::ZERO || w.kind == WindowKind::Cutout {
        return false;
    }
    // We adjust the seen position (tracking included); the window keeps its place under the tracking.
    let seen = w.shape_at(t);
    let mut s = seen;
    let (now, before) = (map.window(q), map.window(q - moved));
    let d = [now[0] - before[0], now[1] - before[1]];
    // The movement in the local frame, then in the path's.
    let ld = to_local(&WindowShape { x: 0.0, y: 0.0, ..s }, d);
    let size = [s.width.max(1e-4), s.height.max(1e-4)];
    let step = [ld[0] / size[0], ld[1] / size[1]];
    let mut path = w.path.value_at(t);
    match grab {
        Grab::Move => {
            s.x += d[0];
            s.y += d[1];
        }
        Grab::Width(sign) => s.width = (s.width + 2.0 * sign * ld[0]).max(0.01),
        Grab::Height(sign) => s.height = (s.height + 2.0 * sign * ld[1]).max(0.01),
        Grab::Size => {
            let (a, b) = (to_local(&s, before), to_local(&s, now));
            let [x, y] = if shift {
                // Its two sides each on their own.
                [0, 1].map(|i| if a[i].abs() > 0.005 { b[i] / a[i] } else { 1.0 })
            } else {
                [b[0].hypot(b[1]) / a[0].hypot(a[1]).max(0.005); 2]
            };
            s.width = (s.width * x.clamp(0.2, 5.0)).max(0.01);
            s.height = (s.height * y.clamp(0.2, 5.0)).max(0.01);
        }
        Grab::Rotate => {
            // Relative rotation: the angle swept by the mouse around the center.
            let turn = |p: [f32; 2]| (p[1] - s.y).atan2(p[0] - s.x).to_degrees();
            let d = (turn(now) - turn(before) + 540.0).rem_euclid(360.0) - 180.0;
            s.angle = (s.angle + d + 540.0).rem_euclid(360.0) - 180.0;
        }
        Grab::Point(_) => {
            for k in chosen {
                if let Some(p) = path.points.get_mut(*k) {
                    p.at = [p.at[0] + step[0], p.at[1] + step[1]];
                }
            }
        }
        Grab::Before(k) | Grab::After(k) => {
            let Some(p) = path.points.get_mut(k) else { return false };
            let together = p.is_smooth() && !alt;
            let (mine, other) = if matches!(grab, Grab::After(_)) { (&mut p.after, &mut p.before) } else { (&mut p.before, &mut p.after) };
            *mine = [mine[0] + step[0], mine[1] + step[1]];
            if together {
                // The other one turns with it, as seen, and keeps its length.
                let (m, o) = ([mine[0] * size[0], mine[1] * size[1]], [other[0] * size[0], other[1] * size[1]]);
                let k = -o[0].hypot(o[1]) / m[0].hypot(m[1]).max(1e-6);
                *other = [mine[0] * k, mine[1] * k];
            }
        }
        Grab::Pull(k) => {
            let Some(p) = path.points.get_mut(k) else { return false };
            let l = to_local(&s, now);
            let to = [l[0] / size[0] - p.at[0], l[1] / size[1] - p.at[1]];
            *p = rveg_core::path::PathPoint::smooth(p.at, to);
        }
        Grab::Around(_) => return false,
    }
    if s != seen {
        let base = w.motion_at(t).inverse().shape(&s);
        set_at(&mut w.shape, t, tol, base);
    }
    if path != w.path.value_at(t) {
        set_at(&mut w.path, t, tol, path);
    }
    true
}

/// Fewest points of a free shape.
const FEWEST: usize = 3;

/// What changes the points of the chosen free shape other than moving them: a double-click (on its
/// edge: a new point; on a point: round or sharp), the menu of a point, the Delete key. The same
/// at every keyframe of the shape.
fn edit_points(resp: &egui::Response, map: &Map, w: &mut Window, points: &mut Points, t: Time) -> Option<&'static str> {
    let s = w.shape_at(t);
    let path = local_path(w, &s, t);
    let at_point = |q: Pos2| {
        let far = |k: &usize| map.screen(to_world(&s, path.points[*k].at)).distance(q);
        (0..path.len()).min_by(|a, b| far(a).total_cmp(&far(b))).filter(|k| far(k) < NEAR)
    };
    let mut step = None;
    let mut remove = std::mem::take(&mut points.delete);
    let mut round = None;
    if resp.double_clicked()
        && let Some(q) = resp.interact_pointer_pos()
    {
        if let Some(k) = at_point(q) {
            points.chosen = vec![k];
            round = Some(path.points[k].is_corner());
        } else if let Some((k, u, _)) = nearest_on_edge(map, w, &s, t, q) {
            w.edit_path(|p| {
                p.insert_on(k, u);
            });
            points.chosen = vec![k + 1];
            step = Some(n_("Add point"));
        }
    }
    let menu = resp.id.with("on a point");
    if resp.secondary_clicked() {
        let k = resp.interact_pointer_pos().and_then(at_point);
        if let Some(k) = k.filter(|k| !points.chosen.contains(k)) {
            points.chosen = vec![k];
        }
        resp.ctx.data_mut(|d| d.insert_temp(menu, k.is_some()));
    }
    if resp.ctx.data(|d| d.get_temp(menu)) == Some(true) {
        resp.context_menu(|ui| {
            let n = points.chosen.len();
            if ui.button(trn!("Smooth point", "Smooth points", n)).on_hover_text(tr!("The curve passes through it without a break")).clicked() {
                round = Some(true);
            }
            if ui.button(trn!("Corner point", "Corner points", n)).clicked() {
                round = Some(false);
            }
            ui.separator();
            if ui.add_enabled(path.len() >= n + FEWEST, egui::Button::new(theme::entry(&format!("{}\t{}", trn!("Delete point", "Delete {n} points", n), rveg_core::i18n::trc("key", "Delete"))))).clicked() {
                remove = true;
            }
        });
    }
    let chosen = &points.chosen;
    if let Some(round) = round {
        w.edit_path(|p| {
            for &k in chosen {
                if round { p.smooth_out(k) } else { p.sharpen(k) }
            }
        });
        step = Some(if round { n_("Smooth points") } else { n_("Corner points") });
    }
    if remove && !chosen.is_empty() && path.len() >= chosen.len() + FEWEST {
        w.edit_path(|p| {
            let mut k = 0;
            p.points.retain(|_| {
                k += 1;
                !chosen.contains(&(k - 1))
            });
        });
        points.chosen.clear();
        step = Some(n_("Delete points"));
    }
    step
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::path::PathPoint;

    fn square() -> Window {
        Window { path: rveg_core::Envelope::constant(Path::corners([[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]])), ..Window::new(WindowKind::Polygon) }
    }

    fn place(w: &mut Window, s: WindowShape) {
        w.shape = rveg_core::Envelope::constant(s);
    }

    const MAP: Map = Map { o: pos2(500.0, 300.0), a: vec2(400.0, 0.0), b: vec2(0.0, 400.0), far: Vec2::ZERO, at: [0.0; 2] };

    fn pull(w: &mut Window, grab: Grab, chosen: &[usize], to: Pos2, by: Vec2, keys: (bool, bool)) {
        assert!(drag(&MAP, w, grab, chosen, to, by, keys, Time::ZERO, Time(1)));
    }

    #[test]
    fn points_follow_the_mouse_in_a_turned_and_stretched_shape() {
        let mut w = square();
        place(&mut w, WindowShape { x: 0.1, width: 0.8, height: 0.4, angle: 90.0, ..WindowShape::default() });
        let seen = |w: &Window, k: usize| {
            let s = w.shape_at(Time::ZERO);
            MAP.screen(to_world(&s, local_path(w, &s, Time::ZERO).points[k].at))
        };
        let before: Vec<Pos2> = (0..4).map(|k| seen(&w, k)).collect();
        pull(&mut w, Grab::Point(1), &[1, 2], pos2(0.0, 0.0), vec2(30.0, -12.0), (false, false));
        for (k, was) in before.iter().enumerate() {
            let moved = if k == 1 || k == 2 { vec2(30.0, -12.0) } else { Vec2::ZERO };
            assert!((seen(&w, k) - *was - moved).length() < 0.01, "point {k}");
        }
    }

    #[test]
    fn a_window_on_a_surface_is_held_where_it_is_seen() {
        let mut w = square();
        place(&mut w, WindowShape { x: 0.4, y: 0.1, width: 0.6, height: 0.5, angle: 10.0, ..WindowShape::default() });
        // Far on one side: the middle of the picture is behind the eye.
        for warp in [[0.8, 0.1, 0.1, -0.05, 1.2, -0.03, 0.6, -0.2, 1.0], [1.2, 0.0, -0.3, 0.1, 1.0, 0.0, 3.0, 0.0, -0.2]] {
            w.warp = Some(Warp(warp));
            let (base, map) = (MAP, MAP.of(&w));
            for p in [[0.4, 0.1], [0.2, -0.1], [0.7, 0.3]] {
                let q = Warp(warp).apply(p.map(f64::from)).unwrap();
                let at = base.screen(q.map(|v| v as f32));
                assert!(map.screen(p).distance(at) < 0.05 && (map.window(at)[0] - p[0]).hypot(map.window(at)[1] - p[1]) < 1e-3, "{:?} {at:?}", map.screen(p));
            }
            // A point goes with the mouse, as the whole window does.
            let seen = |w: &Window, k: usize| {
                let s = w.shape_at(Time::ZERO);
                map.screen(to_world(&s, local_path(w, &s, Time::ZERO).points[k].at))
            };
            let (from, by) = (seen(&w, 2), vec2(-14.0, 9.0));
            let mut moved = w.clone();
            assert!(drag(&map, &mut moved, Grab::Point(2), &[2], from + by, by, (false, false), Time::ZERO, Time(1)));
            assert!(seen(&moved, 2).distance(from + by) < 0.05 && seen(&moved, 0) == seen(&w, 0));
        }
        w.warp = None;
        assert_eq!(MAP.of(&w).screen([0.3, 0.2]), MAP.screen([0.3, 0.2]));
    }

    #[test]
    fn smooth_handles_turn_together_until_alt_breaks_them() {
        let mut w = square();
        place(&mut w, WindowShape { width: 1.0, height: 0.5, ..WindowShape::default() });
        let at = |w: &Window| w.path.value_at(Time::ZERO).points[0];
        // Handles pulled out of a corner go opposite ways.
        let corner = MAP.screen([-0.5, -0.25]);
        pull(&mut w, Grab::Pull(0), &[0], corner + vec2(40.0, 0.0), vec2(40.0, 0.0), (true, false));
        assert!(at(&w).is_smooth() && (at(&w).after[0] - 0.1).abs() < 1e-5, "{:?}", at(&w));
        pull(&mut w, Grab::After(0), &[0], Pos2::ZERO, vec2(-40.0, 40.0), (false, false));
        assert!(at(&w).is_smooth() && at(&w).after[0].abs() < 1e-5, "{:?}", at(&w));
        assert!((at(&w).before[1] + 0.2).abs() < 1e-4, "the other one keeps its length on screen: {:?}", at(&w));
        let kept = at(&w).before;
        pull(&mut w, Grab::After(0), &[0], Pos2::ZERO, vec2(40.0, 0.0), (true, false));
        assert!(!at(&w).is_smooth() && at(&w).before == kept);
    }

    #[test]
    fn the_corner_sizes_the_whole_shape_and_shift_each_side() {
        let mut w = Window::new(WindowKind::Rectangle);
        place(&mut w, WindowShape { width: 0.4, height: 0.2, ..WindowShape::default() });
        let size = |w: &Window| [w.shape_at(Time::ZERO).width, w.shape_at(Time::ZERO).height];
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4;
        pull(&mut w, Grab::Size, &[], MAP.screen([0.4, 0.2]), MAP.screen([0.4, 0.2]) - MAP.screen([0.2, 0.1]), (false, false));
        assert!(near(size(&w), [0.8, 0.4]), "{:?}", size(&w));
        pull(&mut w, Grab::Size, &[], MAP.screen([0.2, 0.2]), MAP.screen([0.2, 0.2]) - MAP.screen([0.4, 0.2]), (false, true));
        assert!(near(size(&w), [0.4, 0.4]), "{:?}", size(&w));
    }

    #[test]
    fn a_new_shape_goes_where_the_picture_is_seen() {
        let center = pos2(0.8, 0.5);
        // The picture as it is, then smaller than the frame: its whole.
        assert_eq!(Seen::through(&Map::upright(center, 1.0), center), Seen::ALL);
        assert_eq!(Seen::through(&Map::upright(pos2(0.3, 0.3), 0.4), center), Seen::ALL);
        // Twice as big, turned and off center: the shape is upright, in the middle, half as tall.
        let (sin, cos) = 30f32.to_radians().sin_cos();
        let map = Map { o: pos2(0.5, 0.9), a: vec2(cos, sin) * 2.0, b: vec2(-sin, cos) * 2.0, far: Vec2::ZERO, at: [0.0; 2] };
        let w = Seen::through(&map, center).place(Window::new(WindowKind::Rectangle));
        let s = w.shape_at(Time::ZERO);
        let whole = Window::new(WindowKind::Rectangle).shape_at(Time::ZERO);
        assert!((map.screen([s.x, s.y]) - center).length() < 1e-4);
        assert!((s.height * 2.0 - whole.height).abs() < 1e-4);
        let side = map.screen(to_world(&s, [0.1, 0.0])) - map.screen(to_world(&s, [0.0, 0.0]));
        assert!(side.y.abs() < 1e-5 && side.x > 0.0, "{side:?}");
    }

    #[test]
    fn an_outline_pushed_out_is_where_the_mask_puts_its_edge() {
        let l = Path::corners([[-0.5, -0.5], [0.5, -0.5], [0.5, 0.0], [0.0, 0.0], [0.0, 0.5], [-0.5, 0.5]]);
        let round = Path::new([[0.0, -0.5], [0.5, 0.0], [0.0, 0.5], [-0.5, 0.0]].iter().enumerate().map(|(k, at)| PathPoint::smooth(*at, [[0.27, 0.0], [0.0, 0.27], [-0.27, 0.0], [0.0, -0.27]][k])).collect());
        for (path, name) in [(l, "a corner inside"), (round, "round")] {
            for grow in [0.05, -0.04] {
                let mut w = Window { path: rveg_core::Envelope::constant(path.clone()), ..Window::new(WindowKind::Polygon) };
                place(&mut w, WindowShape { width: 0.8, height: 0.6, angle: 20.0, grow, ..WindowShape::default() });
                let s = w.shape_at(Time::ZERO);
                let op = WindowOp::new(&w, Time::ZERO);
                for p in outline(&w, &s, Time::ZERO, 0.0) {
                    assert!(op.distance(p[0], p[1]).abs() < 0.004, "{name}, {grow}: {} at {p:?}", op.distance(p[0], p[1]));
                }
            }
        }
        for kind in [WindowKind::Rectangle, WindowKind::Ellipse] {
            let mut w = Window::new(kind);
            place(&mut w, WindowShape { width: 0.5, height: 0.5, grow: 0.06, ..WindowShape::default() });
            let op = WindowOp::new(&w, Time::ZERO);
            for p in outline(&w, &w.shape_at(Time::ZERO), Time::ZERO, 0.0) {
                assert!(op.distance(p[0], p[1]).abs() < 0.004, "{kind:?}: {p:?}");
            }
        }
    }
}
