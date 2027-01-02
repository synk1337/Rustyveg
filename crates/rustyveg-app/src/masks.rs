//! Masks made by hand: the pen and the freehand tool over the preview, the ready shapes, and the
//! "Mask" menu of a clip, which cuts it out along a shape. What is drawn becomes a window
//! ([`rveg_core::window`]), adjusted then in the preview ([`crate::window_overlay`]).

use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, Sense, Shape as Paint, Stroke, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::path::{Path, PathPoint, READY_SHAPES, ReadyShape};
use rveg_core::window::{Window, WindowKind, WindowShape};
use rveg_core::{Envelope, PluginRef, Time, tr, trn};
use rveg_engine::{Id, Project, edit};

use crate::app::{FxTarget, State};
use crate::color_ui::{color_target, grade_of, local_time, slot};
use crate::dock::Tab;
use crate::window_overlay::{self, Map, Points, Seen};
use crate::{icons, theme};

/// The effect that cuts a picture out.
pub const MASK: &str = "rveg.mask";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Pen,
    Freehand,
}

/// Where a drawn shape goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    /// The mask of an effect of a chain.
    Effect(FxTarget, usize),
    /// The windows of a layer of a color grade (0: the first layer).
    Layer(FxTarget, usize),
    /// The Mask effect of a clip, which gets one if it has none.
    Clip(Id),
}

/// A shape being drawn (windows' coordinate frame).
pub struct Drawing {
    pub tool: Tool,
    pub goal: Goal,
    /// The pen's points so far.
    points: Vec<PathPoint>,
    /// The freehand line so far.
    stroke: Vec<[f32; 2]>,
    /// The mouse holds the first point again: the shape closes when it lets go.
    closing: bool,
}

impl Drawing {
    pub fn new(tool: Tool, goal: Goal) -> Drawing {
        Drawing { tool, goal, points: Vec::new(), stroke: Vec::new(), closing: false }
    }

    /// Points already placed by the pen (automated checks).
    pub fn with_points(self, points: Vec<PathPoint>) -> Drawing {
        Drawing { points, ..self }
    }

    /// What was drawn, if it is a shape. `tolerance`: how close to the hand (frame heights).
    fn path(&self, tolerance: f32) -> Option<Path> {
        match self.tool {
            Tool::Pen => {
                let curved = self.points.iter().any(|p| !p.is_corner());
                (self.points.len() >= if curved { 2 } else { 3 }).then(|| Path::new(self.points.clone()))
            }
            Tool::Freehand => Path::from_stroke(&self.stroke, tolerance),
        }
    }
}

/// The masks' part of the shared state.
#[derive(Default)]
pub struct Masks {
    pub drawing: Option<Drawing>,
    /// The points chosen on the free shape adjusted in the preview.
    pub points: Points,
}

/// Starts drawing a shape in the preview.
pub fn start(st: &mut State, tool: Tool, goal: Goal) {
    if let Goal::Clip(id) = goal {
        let Some((from, to)) = edit::video_event(&st.doc.project, id).map(|e| (e.start, e.end())) else { return };
        st.selection = vec![id];
        // It is drawn over the clip's picture.
        if st.cursor < from || st.cursor >= to {
            st.set_cursor(from);
        }
    }
    st.pick = None;
    st.masks.drawing = Some(Drawing::new(tool, goal));
    st.status = help(tool).to_owned();
}

fn help(tool: Tool) -> &'static str {
    match tool {
        Tool::Pen => tr!("Click: a corner · Drag: a curve · First point or Enter: done · Backspace: undo the last point · Esc: cancel"),
        Tool::Freehand => tr!("Hold the button and draw around the subject; let go to close the shape · Esc: cancel"),
    }
}

/// The keys of the pen, taken before the shortcuts.
pub fn keys(st: &mut State, ctx: &egui::Context) {
    let Some(d) = &mut st.masks.drawing else { return };
    let take = |k: Key, m: Modifiers| ctx.input_mut(|i| i.consume_key(m, k));
    if take(Key::Escape, Modifiers::NONE) {
        st.masks.drawing = None;
        st.status = tr!("Drawing canceled").to_owned();
    } else if take(Key::Backspace, Modifiers::NONE) || (!d.points.is_empty() && take(Key::Z, Modifiers::COMMAND)) {
        d.points.pop();
    } else if take(Key::Enter, Modifiers::NONE) {
        finish(st, 0.005);
    }
}

/// Closes the shape being drawn and gives it to what it is for.
pub fn finish(st: &mut State, tolerance: f32) {
    let Some(d) = st.masks.drawing.take() else { return };
    // A cut-out has a clean edge, a correction or an effect fades into the rest.
    let soft = if cuts_out(st, d.goal) { 0.0 } else { 0.04 };
    let Some(window) = d.path(tolerance).and_then(|p| Window::drawn(&p, soft)) else {
        // Not a shape yet: the pen keeps its points, a line too short is forgotten.
        st.masks.drawing = Some(Drawing { stroke: Vec::new(), closing: false, ..d });
        return;
    };
    let step = match d.goal {
        Goal::Clip(_) => n_("Mask"),
        Goal::Effect(..) => n_("Draw mask"),
        Goal::Layer(..) => n_("Draw window"),
    };
    give(st, d.goal, step, |_| Some(window));
    st.status = tr!("Shape drawn: drag its points to adjust it, double-click its edge to add one").to_owned();
}

/// Gives the window that `make` makes to what it is for, in one step of the history: it is the one
/// adjusted then.
pub fn give(st: &mut State, goal: Goal, step: &str, make: impl FnOnce(&mut Project) -> Option<Window>) {
    let soft = if cuts_out(st, goal) { 0.0 } else { 0.01 };
    let make = |p: &mut Project| {
        let mut w = make(p)?;
        // Known to the pixel, or nearly: enough for a correction not to show where it stops.
        if w.object.is_some() {
            w.shape = Envelope::constant(WindowShape { soft, ..w.shape.value_at(Time::ZERO) });
        }
        Some(w)
    };
    match goal {
        Goal::Clip(id) => cut_out_with(st, &[id], step, make),
        Goal::Effect(target, index) => {
            let mut at = None;
            st.doc.edit(step, |p| {
                let Some(window) = make(p) else { return };
                if let Some(fx) = crate::fx_library::chain_of_mut(p, target).and_then(|c| c.get_mut(index)) {
                    fx.mask.push(window);
                    at = Some((target, index, fx.mask.len() - 1));
                }
            });
            st.fx_mask = at.or(st.fx_mask);
        }
        Goal::Layer(target, layer) => {
            let mut at = None;
            st.doc.edit(step, |p| {
                let Some(window) = make(p) else { return };
                if let Some(l) = slot(p, target).and_then(|g| g.as_mut()).and_then(|g| g.layers.get_mut(layer)) {
                    l.windows.push(window);
                    at = Some(l.windows.len() - 1);
                }
            });
            st.color_window = at.or(st.color_window);
        }
    }
}

/// Whether the shapes of `goal` cut the picture out (their edge is clean).
fn cuts_out(st: &mut State, goal: Goal) -> bool {
    match goal {
        Goal::Clip(_) => true,
        Goal::Effect(target, index) => crate::fx_library::chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get(index)).is_some_and(|f| f.plugin == MASK),
        Goal::Layer(..) => false,
    }
}

/// Cuts clips out along `window`, added to the Mask effect of each (which gets one, before the
/// effects that surround the picture, if it has none): shown then in the Effects panel.
pub fn cut_out(st: &mut State, clips: &[Id], window: Window) {
    cut_out_with(st, clips, n_("Mask"), |_| Some(window));
}

fn cut_out_with(st: &mut State, clips: &[Id], step: &str, make: impl FnOnce(&mut Project) -> Option<Window>) {
    let rt = st.rt.clone();
    let Some(info) = rt.registry.info(MASK) else { return };
    let mut shown = None;
    st.doc.edit(step, |p| {
        let Some(window) = make(p) else { return };
        for id in clips {
            let Some(e) = edit::video_event_mut(p, *id) else { continue };
            let index = mask_of(&e.fx).unwrap_or_else(|| {
                let at = rveg_engine::framed_from(&rt, &e.fx);
                e.fx.insert(at, PluginRef::with_defaults(info));
                at
            });
            let fx = &mut e.fx[index];
            fx.enabled = true;
            fx.mask.push(window.clone());
            shown.get_or_insert((FxTarget::Event(*id), index, fx.mask.len() - 1));
        }
    });
    let Some(shown) = shown else { return };
    if let FxTarget::Event(id) = shown.0
        && !st.selection.contains(&id)
    {
        st.selection = vec![id];
    }
    st.fx_target = Some(shown.0);
    st.fx_mask = Some(shown);
    st.show_tab(Tab::Fx);
}

/// The Mask effect of a chain.
fn mask_of(chain: &[PluginRef]) -> Option<usize> {
    chain.iter().rposition(|f| f.plugin == MASK)
}

/// A shape to start from.
#[derive(Clone, Copy)]
pub enum Shape {
    Plain(WindowKind),
    Ready(&'static ReadyShape),
}

impl Shape {
    const PLAIN: [WindowKind; 3] = [WindowKind::Ellipse, WindowKind::Rectangle, WindowKind::Gradient];

    pub fn all() -> impl Iterator<Item = Shape> {
        let [round, square, fade] = Shape::PLAIN.map(Shape::Plain);
        [round, square].into_iter().chain(READY_SHAPES.iter().map(Shape::Ready)).chain([fade])
    }

    /// Its identifier (automated checks).
    pub fn id(self) -> &'static str {
        match self {
            Shape::Plain(WindowKind::Ellipse) => "ellipse",
            Shape::Plain(WindowKind::Rectangle) => "rectangle",
            Shape::Plain(_) => "gradient",
            Shape::Ready(s) => s.id,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shape::Plain(kind) => kind.label(),
            Shape::Ready(s) => tr(s.name),
        }
    }

    /// The shape as a window; `cut`: with the clean edge of a cut-out.
    pub fn window(self, cut: bool) -> Window {
        let placed = |kind, width, height| Window { shape: Envelope::constant(WindowShape { width, height, ..WindowShape::default() }), ..Window::new(kind) };
        match self {
            Shape::Plain(WindowKind::Ellipse) if cut => placed(WindowKind::Ellipse, 0.8, 0.8),
            Shape::Plain(WindowKind::Rectangle) if cut => placed(WindowKind::Rectangle, 1.1, 0.7),
            Shape::Plain(kind) => Window::new(kind),
            Shape::Ready(s) => {
                let mut w = Window::ready(s, 0.7);
                if !cut {
                    w.shape = Envelope::constant(WindowShape { soft: 0.04, ..w.shape.value_at(Time::ZERO) });
                }
                w
            }
        }
    }

    /// Gives this shape to a window that stays where it is, as tall, with its edge, its
    /// keyframes and its tracking.
    pub fn give_to(self, w: &mut Window) {
        let new = self.window(true);
        let ratio = |w: &Window| {
            let s = w.shape.value_at(Time::ZERO);
            s.width / s.height.max(1e-3)
        };
        let k = ratio(&new) / ratio(w).max(1e-3);
        if w.kind != WindowKind::Gradient && new.kind != WindowKind::Gradient {
            let keys = w.shape.keys().iter().map(|k0| rveg_core::Keyframe { value: WindowShape { width: k0.value.width * k, ..k0.value }, ..k0.clone() });
            w.shape = Envelope::from_keys(keys.collect::<Vec<_>>());
        }
        (w.kind, w.path) = (new.kind, new.path);
    }
}

/// The name of a window's shape: that of a ready shape while its points are untouched.
pub fn shape_name(w: &Window) -> &'static str {
    let ready = || {
        let path = &w.path.keys().first()?.value;
        w.path.is_constant().then(|| READY_SHAPES.iter().find(|s| s.path() == *path)).flatten()
    };
    match w.kind {
        WindowKind::Polygon => ready().map_or(w.kind.label(), |s| tr(s.name)),
        kind => kind.label(),
    }
}

/// The ready shapes as tiles, to choose one in a menu.
pub fn shape_tiles(ui: &mut egui::Ui) -> Option<Shape> {
    const COLUMNS: usize = 4;
    const SIDE: f32 = 44.0;
    let shapes: Vec<Shape> = Shape::all().collect();
    let mut picked = None;
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    ui.vertical(|ui| {
        for row in shapes.chunks(COLUMNS) {
            ui.horizontal(|ui| {
                for shape in row {
                    let (rect, resp) = ui.allocate_exact_size(vec2(SIDE, SIDE), Sense::click());
                    let hot = resp.hovered();
                    ui.painter().rect_filled(rect, theme::ROUND, if hot { theme::HOVER } else { theme::FIELD });
                    draw_shape(ui.painter(), rect.shrink(9.0), *shape, if hot { theme::BRIGHT } else { theme::TEXT });
                    if resp.on_hover_text(shape.name()).clicked() {
                        picked = Some(*shape);
                    }
                }
            });
        }
    });
    picked
}

/// A shape drawn in `rect`.
fn draw_shape(painter: &egui::Painter, rect: Rect, shape: Shape, color: Color32) {
    if let Shape::Plain(WindowKind::Gradient) = shape {
        let mut mesh = egui::Mesh::default();
        for (y, a) in [(rect.top(), 1.0), (rect.bottom(), 0.0)] {
            mesh.colored_vertex(pos2(rect.left(), y), theme::faded(color, a));
            mesh.colored_vertex(pos2(rect.right(), y), theme::faded(color, a));
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 2, 3);
        painter.add(mesh);
        return;
    }
    let w = shape.window(true);
    let s = w.shape.value_at(Time::ZERO);
    let map = Map::upright(rect.center(), (rect.width() / s.width).min(rect.height() / s.height));
    window_overlay::draw_outline(painter, &map, &w, &s, Time::ZERO, 0.0, Stroke::new(1.6, color));
}

/// The "Mask" menu of video clips. Returns whether something was chosen.
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let clips: Vec<Id> = ids.iter().copied().filter(|id| edit::video_event(&st.doc.project, *id).is_some()).collect();
    if clips.is_empty() {
        return false;
    }
    let mut done = false;
    let menu = ui.menu_button(tr!("Mask"), |ui| {
        let one = clips.len() == 1;
        if crate::cutouts::menu(ui, st, &clips) {
            done = true;
        }
        for (tool, icon, text) in [(Tool::Pen, icons::PEN, tr!("Draw with the pen")), (Tool::Freehand, icons::LASSO, tr!("Draw freehand"))] {
            let b = ui.add_enabled(one, egui::Button::new(icons::with(icon, text))).on_hover_text(help(tool)).on_disabled_hover_text(tr!("One clip at a time: it is drawn over its picture"));
            if b.clicked() {
                start(st, tool, Goal::Clip(clips[0]));
                done = true;
            }
        }
        ui.separator();
        if let Some(shape) = shape_tiles(ui) {
            // One clip: where the preview shows it now.
            let seen = if one { Seen::of(st, FxTarget::Event(clips[0])) } else { Seen::ALL };
            cut_out(st, &clips, seen.place(shape.window(true)));
            st.status = trn!("“{name}”: place it in the preview, its corner sizes it", "“{name}” on {n} clips: place it on each in the preview, its corner sizes it", clips.len(), name = shape.name());
            done = true;
        }
        let masked = |st: &State, id: &Id| edit::video_event(&st.doc.project, *id).is_some_and(|e| mask_of(&e.fx).is_some());
        if clips.iter().any(|id| masked(st, id)) {
            ui.separator();
            if ui.button(tr!("Remove mask")).on_hover_text(tr!("The whole picture again")).clicked() {
                st.doc.edit(n_("Remove mask"), |p| {
                    for id in &clips {
                        if let Some(e) = edit::video_event_mut(p, *id) {
                            e.fx.retain(|f| f.plugin != MASK);
                        }
                    }
                });
                st.fx_mask = None;
                done = true;
            }
        }
    });
    menu.response.on_hover_text(tr!("Keeps the part of the picture inside a shape: the tracks beneath show around it"));
    done
}

/// The windows already there, where the shape is drawn, and the map to the screen. `None`: what it
/// was drawn for is gone. `Some(None)`: the preview does not show it now.
#[allow(clippy::type_complexity)]
fn canvas(st: &mut State, goal: Goal, img: Rect) -> Option<Option<(Map, Vec<Window>, Time)>> {
    let mut of = goal;
    let (target, map, mut windows) = match goal {
        Goal::Clip(id) => {
            let e = edit::video_event(&st.doc.project, id)?;
            if !st.selection.contains(&id) {
                return None;
            }
            let target = FxTarget::Event(id);
            let mask = mask_of(&e.fx);
            let windows = mask.map(|i| e.fx[i].mask.clone()).unwrap_or_default();
            of = mask.map_or(goal, |i| Goal::Effect(target, i));
            let map = match mask {
                Some(i) => window_overlay::chain_map(st, target, i, img),
                None => window_overlay::frame_map(st, target, img),
            };
            (target, map?, windows)
        }
        Goal::Effect(target, index) => {
            if crate::inspector::fx_target(st) != Some(target) {
                return None;
            }
            let windows = crate::fx_library::chain_of_mut(&mut st.doc.project, target)?.get(index)?.mask.clone();
            (target, window_overlay::chain_map(st, target, index, img)?, windows)
        }
        Goal::Layer(target, layer) => {
            if color_target(st) != Some(target) {
                return None;
            }
            let windows = grade_of(&st.doc.project, target)?.layers.get(layer)?.windows.clone();
            (target, window_overlay::frame_map(st, target, img)?, windows)
        }
    };
    // Those that go with an object, where it brings them.
    window_overlay::carry(st, of, &mut windows);
    Some(window_overlay::at_cursor(st, target).then(|| (map, windows, local_time(st, target))))
}

/// The shape being drawn, over the preview `img`; it has the mouse in the whole of `area`. Returns
/// whether there is one.
pub fn overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect) -> bool {
    let Some(goal) = st.masks.drawing.as_ref().map(|d| d.goal) else { return false };
    let Some(shown) = canvas(st, goal, img) else {
        st.masks.drawing = None;
        return false;
    };
    let Some((map, windows, t)) = shown else { return false };
    let painter = ui.painter_at(area);
    for w in windows.iter().filter(|w| w.enabled) {
        window_overlay::draw_outline(&painter, &map.of(w), w, &w.shape_at(t), t, 0.0, Stroke::new(1.2, Color32::from_white_alpha(120)));
    }
    let resp = ui.interact(area, ui.scope_id().with("mask drawing"), Sense::click_and_drag());
    let (pressed, down) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
    let mouse = resp.hover_pos().or(resp.interact_pointer_pos());
    if mouse.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let Some(d) = &mut st.masks.drawing else { return false };
    let mut done = false;
    match d.tool {
        Tool::Pen => {
            let on_first = mouse.is_some_and(|q| d.points.len() >= 2 && d.points.first().is_some_and(|p| map.screen(p.at).distance(q) < 10.0));
            if let Some(q) = mouse {
                if pressed && resp.contains_pointer() {
                    if on_first {
                        d.closing = true;
                    } else {
                        d.points.push(PathPoint::corner(map.window(q)));
                    }
                } else if down && resp.is_pointer_button_down_on() {
                    // Held and dragged: the handles of the point follow the mouse.
                    let closing = d.closing;
                    let held = if closing { d.points.first_mut() } else { d.points.last_mut() };
                    if let Some(p) = held.filter(|p| map.screen(p.at).distance(q) > 4.0) {
                        let m = map.window(q);
                        let after = [m[0] - p.at[0], m[1] - p.at[1]];
                        // The first point keeps the way it leaves when the shape comes back to it.
                        *p = if closing { PathPoint { before: [-after[0], -after[1]], ..*p } } else { PathPoint::smooth(p.at, after) };
                    }
                }
            }
            done = (d.closing && !down) || resp.double_clicked();
            draw_pen(&painter, &map, &d.points, mouse.filter(|_| !down && !on_first), on_first || d.closing);
        }
        Tool::Freehand => {
            if let Some(q) = mouse.filter(|_| down && (resp.is_pointer_button_down_on() || pressed)) {
                if pressed {
                    d.stroke.clear();
                }
                d.stroke.push(map.window(q));
            } else if !down && !d.stroke.is_empty() {
                done = true;
            }
            let line: Vec<Pos2> = d.stroke.iter().map(|p| map.screen(*p)).collect();
            if let (Some(a), Some(b)) = (line.first(), line.last()) {
                painter.extend(Paint::dashed_line(&[*b, *a], Stroke::new(1.0, theme::faded(theme::MARK, 0.7)), 5.0, 4.0));
            }
            both(&painter, line);
        }
    }
    hint(&painter, img.intersect(area), &format!("{}   ·   {}", help(d.tool), tr!("Mouse wheel: closer or farther")), area.width() - 24.0);
    if done {
        // Within two points on screen of what the hand drew.
        let height = (map.screen([0.0, 1.0]) - map.screen([0.0, 0.0])).length().max(1.0);
        finish(st, (2.0 / height).clamp(0.0002, 0.02));
        ui.ctx().request_repaint();
    }
    true
}

/// A line of the drawing, on its shadow.
fn both(painter: &egui::Painter, line: Vec<Pos2>) {
    painter.add(Paint::line(line.clone(), Stroke::new(3.0, Color32::from_black_alpha(110))));
    painter.add(Paint::line(line, Stroke::new(1.6, theme::MARK)));
}

/// The pen's points, the curve through them and the piece that follows the `mouse`; `closes`: the
/// first point is about to close the shape.
fn draw_pen(painter: &egui::Painter, map: &Map, points: &[PathPoint], mouse: Option<Pos2>, closes: bool) {
    let mut all = points.to_vec();
    if closes && let Some(first) = points.first() {
        all.push(*first);
    } else if let Some(q) = mouse {
        all.push(PathPoint::corner(map.window(q)));
    }
    let path = Path::new(all);
    let pieces = path.len().saturating_sub(1);
    let line: Vec<Pos2> = (0..pieces).flat_map(|k| (0..=24).map(move |i| (k, i as f32 / 24.0))).map(|(k, u)| map.screen(path.on_curve(k, u))).collect();
    if line.len() > 1 {
        both(painter, line);
    }
    if let Some(p) = points.last() {
        for h in [p.before, p.after] {
            if h != [0.0, 0.0] {
                window_overlay::draw_curve_handle(painter, map.screen(p.at), map.screen([p.at[0] + h[0], p.at[1] + h[1]]));
            }
        }
    }
    for (k, p) in points.iter().enumerate() {
        let at = map.screen(p.at);
        window_overlay::draw_point(painter, at, p.is_corner(), k + 1 == points.len());
        if k == 0 && closes {
            painter.circle_stroke(at, 9.0, Stroke::new(1.5, theme::MARK));
        }
    }
}

/// A few words at the bottom of what is `seen` of the preview, on several lines if needed.
pub(crate) fn hint(painter: &egui::Painter, seen: Rect, text: &str, width: f32) {
    let bottom = seen.center_bottom() - vec2(0.0, 12.0);
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), theme::font(theme::SMALL), theme::BRIGHT, width);
    job.halign = egui::Align::Center;
    let galley = painter.layout_job(job);
    let size = galley.size();
    let rect = Rect::from_min_size(pos2(bottom.x - size.x / 2.0, bottom.y - size.y - 5.0), size);
    painter.rect_filled(rect.expand2(vec2(10.0, 5.0)), theme::ROUND, Color32::from_black_alpha(190));
    painter.galley(pos2(bottom.x, rect.top()), galley, theme::BRIGHT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    fn demo() -> (State, Id) {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        st.cursor = Time::from_seconds(4.5);
        let id = st.doc.project.video_tracks[1].events.iter().find(|e| st.cursor >= e.start && st.cursor < e.end()).expect("a clip").id;
        st.selection = vec![id];
        (st, id)
    }

    fn chain(st: &State, id: Id) -> Vec<PluginRef> {
        edit::video_event(&st.doc.project, id).unwrap().fx.clone()
    }

    #[test]
    fn a_shape_drawn_on_a_clip_cuts_it_out_in_one_step() {
        let (mut st, id) = demo();
        start(&mut st, Tool::Pen, Goal::Clip(id));
        let corners = [[-0.3, -0.2], [0.3, -0.2], [0.0, 0.3]].map(PathPoint::corner).to_vec();
        // Two corners are not a shape: the pen keeps them.
        st.masks.drawing.as_mut().unwrap().points = corners[..2].to_vec();
        finish(&mut st, 0.005);
        assert_eq!(st.masks.drawing.as_ref().unwrap().points.len(), 2);
        assert!(chain(&st, id).iter().all(|f| f.plugin != MASK));
        st.masks.drawing.as_mut().unwrap().points = corners;
        finish(&mut st, 0.005);
        assert!(st.masks.drawing.is_none());
        let fx = chain(&st, id);
        let index = mask_of(&fx).expect("a Mask effect");
        assert_eq!(fx[index].mask.len(), 1);
        assert_eq!(st.fx_mask, Some((FxTarget::Event(id), index, 0)), "its points shown in the preview");
        // A second one joins the first; one undo takes it back.
        start(&mut st, Tool::Freehand, Goal::Clip(id));
        st.masks.drawing.as_mut().unwrap().stroke = (0..80).map(|k| (k as f32 / 80.0 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| [c * 0.3, s * 0.2]).collect();
        finish(&mut st, 0.004);
        assert_eq!(chain(&st, id)[index].mask.len(), 2);
        st.doc.undo();
        assert_eq!(chain(&st, id)[index].mask.len(), 1);
    }

    #[test]
    fn a_mask_goes_before_the_effects_around_the_picture() {
        let (mut st, id) = demo();
        let fx = |id: &str, st: &State| PluginRef::with_defaults(st.rt.registry.info(id).unwrap());
        let (blur, shadow) = (fx("rveg.gaussian_blur", &st), fx("rveg.drop_shadow", &st));
        st.doc.edit("test", |p| edit::video_event_mut(p, id).unwrap().fx = vec![blur, shadow]);
        cut_out(&mut st, &[id], Shape::Plain(WindowKind::Ellipse).window(true));
        let order: Vec<String> = chain(&st, id).into_iter().map(|f| f.plugin).collect();
        assert_eq!(order, ["rveg.gaussian_blur", MASK, "rveg.drop_shadow"]);
    }

    #[test]
    fn another_shape_keeps_the_place_of_a_window() {
        let mut w = Shape::Plain(WindowKind::Ellipse).window(true);
        w.shape = Envelope::constant(WindowShape { x: 0.2, y: -0.1, angle: 15.0, ..w.shape.value_at(Time::ZERO) });
        for shape in Shape::all() {
            let before = w.shape.value_at(Time::ZERO);
            shape.give_to(&mut w);
            let s = w.shape.value_at(Time::ZERO);
            assert_eq!((s.x, s.y, s.angle, s.height), (before.x, before.y, before.angle, before.height), "{}", shape.name());
            let own = shape.window(true).shape.value_at(Time::ZERO);
            assert!(matches!(shape, Shape::Plain(WindowKind::Gradient)) || (s.width / s.height - own.width / own.height).abs() < 1e-3, "{}", shape.name());
        }
    }
}
