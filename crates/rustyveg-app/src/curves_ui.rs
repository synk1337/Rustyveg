//! The Curves panel: every setting of the selected clip that can move, as a line over the time, with
//! handles that say how it speeds up and slows down. The settings are on the left, one of them is drawn
//! and changed on the right ([`crate::curves`] knows what they are), others may be left in sight behind.
//!
//! On the line: drag a keyframe in time and in value, or a handle; the two handles of a keyframe that are
//! in line stay so (Alt: this one alone, or handles pulled out of the keyframe itself; Shift: straight
//! along one direction, a flat handle). Dragging the line between two keyframes raises or lowers both.
//! A double-click adds a keyframe without changing the line, on a keyframe it gives the usual value back.
//! The time is that of the keyframes' timeline ([`crate::time_view`]); Ctrl and the wheel: the heights.
//!
//! How fast it goes can be drawn at the bottom, as a hill: a corner of the line is a step there.

use eframe::egui::{self, Align2, Color32, PointerButton, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Curve, FrameRate, Time, tr, trn};
use rveg_engine::{Id, edit};

use crate::app::{FxTarget, State};
use crate::curves::{self, Line, Scale, Side, What, Which};
use crate::dock::Tab;
use crate::keys_clip::Place;
use crate::keys_view::{copy_label, delete_label, zoom_out_label};
use crate::shapes::{self, Shape, Shapes};
use crate::time_view::{self, Along, BAR_H, RULER_H, TimeView};
use crate::timeline::snap_to_frame;
use crate::{fx_keys, grip, icons, theme};

/// The settings on the left, as wide as the panel allows (px).
const LIST_W: std::ops::RangeInclusive<f32> = 104.0..=196.0;
/// The values, between them and the line.
const AXIS_W: f32 = 46.0;
/// The line keeps this height; the panel scrolls below.
const LEAST_H: f32 = 120.0;
/// How far a keyframe or a handle is caught (px), and the line.
const NEAR: f32 = 8.0;
const NEAR_LINE: f32 = 6.0;
/// Up to so many parts in sight, all their handles show, if they are at least so wide (px).
const FEW: usize = 6;
const WIDE: f32 = 44.0;

/// What is under the mouse.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    /// The keyframe of this number.
    Key(usize),
    /// Its handle on this side.
    Handle(usize, Side),
    /// The line; between the keyframe of this number and the next one, if it is between two.
    Line(Option<usize>),
}

/// What the mouse holds: from the line as it was, and as far beside as it was taken.
enum Drag {
    Keys { start: Box<Line>, picked: Vec<Time>, held: usize, beside: Vec2, from: Pos2, upright: bool },
    Handle { start: Box<Line>, key: usize, side: Side, beside: Vec2, from: Pos2, both: bool },
    /// The line of what does not move.
    Level { start: Box<Line>, beside: f32, from: Pos2 },
    /// Handles pulled out of a keyframe.
    Aim { start: Box<Line>, key: usize, from: Pos2 },
    Marquee { from: Pos2, before: Vec<Time> },
    Scrub,
}

/// Where the menu opened.
#[derive(Clone, Copy, Debug)]
struct Spot {
    key: Option<Time>,
    part: Option<usize>,
    /// From the start of the line's clip.
    time: Time,
}

#[derive(Default)]
pub struct Curves {
    /// What the panel is about, as last drawn.
    owner: Option<FxTarget>,
    chosen: Option<Which>,
    /// The one asked for from elsewhere ([`open`]).
    asked: Option<Which>,
    /// Shown although it is not what is selected, until something else is.
    held: Option<(FxTarget, Vec<Id>)>,
    /// Those left in sight behind the chosen one.
    behind: Vec<Which>,
    view: TimeView,
    /// The heights shown, lowest and highest; `by_hand`: they no longer follow the line.
    tall: Option<(f64, f64)>,
    by_hand: bool,
    easing: bool,
    /// The keyframes selected, from the start of the clip of the chosen line.
    picked: Vec<Time>,
    drag: Option<Drag>,
    menu_at: Option<Spot>,
    /// Where the panel is, and when it was last drawn.
    panel: Option<Rect>,
    drawn_at: Option<std::time::Instant>,
    #[cfg(test)]
    seen: Option<Shown>,
}

/// What the panel is over.
struct Over {
    /// From the start of the project.
    start: Time,
    length: Time,
    /// The cursor, from `start`; `beyond`: it is before or after.
    local: Time,
    beyond: bool,
    rate: FrameRate,
    clip: bool,
    paste: bool,
}

/// The settings that do not move, asked for once their menu is open ([`curves::still`]).
type Still<'a> = &'a dyn Fn() -> Vec<(Which, String, String)>;

/// What is asked for in this frame.
#[derive(Default)]
struct Outcome {
    value: Option<curves::Value>,
    /// The cursor, from the start of the panel's clip.
    cursor: Option<Time>,
    /// These keyframes, to copy.
    copy: Option<Vec<Time>>,
    paste: Option<Place>,
    /// To say at the bottom of the window.
    status: Option<String>,
}

/// Opens the panel on the setting `which`.
pub fn open(st: &mut State, which: Which) {
    if !targets(st).contains(&which.of) {
        st.curves.held = Some((which.of, st.selection.clone()));
    }
    st.curves.asked = Some(which);
    st.show_tab(Tab::Curves);
}

/// What the panel shows: the selected clip and the sounds that go with it, or the selected track.
fn targets(st: &State) -> Vec<FxTarget> {
    let p = &st.doc.project;
    let held = st.curves.held.as_ref().filter(|(of, was)| *was == st.selection && fx_keys::span(p, *of).is_some()).map(|h| h.0);
    let clip = |id: &Id| if edit::video_event(p, *id).is_some() { Some(FxTarget::Event(*id)) } else { edit::audio_event(p, *id).map(|_| FxTarget::AudioEvent(*id)) };
    let first = held.or_else(|| if st.selection.is_empty() { crate::inspector::fx_selected(st) } else { st.selection.iter().find_map(clip) });
    match first {
        Some(FxTarget::Event(id)) => std::iter::once(FxTarget::Event(id)).chain(edit::linked_sounds(p, id).into_iter().map(FxTarget::AudioEvent)).collect(),
        Some(FxTarget::AudioEvent(id)) => std::iter::once(FxTarget::AudioEvent(id)).chain(edit::audio_event(p, id).and_then(|e| edit::linked_picture(p, e)).map(FxTarget::Event)).collect(),
        other => other.into_iter().collect(),
    }
}

/// The name of a clip or of a track, and its icon.
fn name(st: &State, of: FxTarget) -> (&'static str, String) {
    let p = &st.doc.project;
    match of {
        FxTarget::Event(id) => (icons::FILM, edit::video_event(p, id).and_then(|e| p.media_item(e.media)).map_or(String::new(), |m| m.name.clone())),
        FxTarget::AudioEvent(id) => (icons::SPEAKER, edit::audio_event(p, id).map_or(String::new(), |e| crate::clip_sounds::clip_name(p, &st.rt, e))),
        FxTarget::VideoTrack(id) => (icons::FILM, p.video_tracks.iter().find(|t| t.id == id).map_or(String::new(), |t| t.name.clone())),
        FxTarget::AudioTrack(id) => (icons::SPEAKER, p.audio_tracks.iter().find(|t| t.id == id).map_or(String::new(), |t| t.name.clone())),
        FxTarget::Bus(id) => (icons::SPEAKER, p.bus(id).map_or(String::new(), |b| b.name.clone())),
        FxTarget::VideoOutput => (icons::FILM, tr!("Video output").to_owned()),
        FxTarget::Master => (icons::SPEAKER, tr!("Audio master").to_owned()),
    }
}

/// The color of each line: those the timeline draws keep theirs.
fn colors(lines: &[Line]) -> Vec<Color32> {
    const OTHERS: [Color32; 5] = [Color32::from_rgb(196, 152, 255), Color32::from_rgb(86, 214, 212), Color32::from_rgb(255, 142, 190), Color32::from_rgb(200, 220, 110), Color32::from_rgb(255, 164, 104)];
    let mut n = 0;
    lines
        .iter()
        .map(|l| match l.which.what {
            What::Speed => Color32::from_rgb(120, 255, 150),
            What::Opacity => Color32::from_rgb(90, 170, 255),
            What::Volume => Color32::from_rgb(236, 247, 255),
            What::Pan => Color32::from_rgb(255, 130, 90),
            What::Depth => crate::around_ui::COLOR,
            What::Send(_) => Color32::from_rgb(110, 214, 160),
            What::Frame => theme::MARK,
            What::Setting { .. } | What::Mask { .. } | What::Color { .. } | What::Wheel { .. } | What::Window { .. } => {
                n += 1;
                OTHERS[(n - 1) % OTHERS.len()]
            }
        })
        .collect()
}

pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let pressed = ui.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten());
    if pressed.is_some_and(|p| st.curves.panel.is_some_and(|r| !r.contains(p))) && !egui::Popup::is_any_open(ui.ctx()) {
        st.curves.picked.clear();
    }
    st.curves.panel = Some(ui.max_rect());
    let all = targets(st);
    let lines = curves::lines(&st.doc.project, &st.rt, &all, st.curves.asked.as_ref().or(st.curves.chosen.as_ref()));
    let Some(over) = all.first().and_then(|of| over(st, *of, &lines)) else {
        theme::empty(ui, icons::CURVE, tr!("Select a clip: its speed, its frame, its opacity, its volume, its colors and the settings of its effects show here as lines, with handles that say how they speed up and slow down."));
        return;
    };
    let Some(active) = st.curves.settle(all[0], &lines) else {
        theme::empty(ui, icons::CURVE, tr!("Nothing moves here yet: the key button of a setting of its effects animates it."));
        return;
    };
    let names: Vec<_> = all.iter().map(|of| (*of, name(st, *of))).collect();
    let (mut c, mut shapes) = (std::mem::take(&mut st.curves), std::mem::take(&mut st.shapes));
    shapes.load();
    let still = || curves::still(&st.doc.project, &st.rt, &all);
    let out = theme::scroll(ui, "curves", |ui| c.draw(ui, &lines, active, &names, &still, &over, &mut shapes));
    (st.curves, st.shapes) = (c, shapes);
    let line = &lines[active];
    if let Some(value) = out.value {
        curves::write(&mut st.doc.project, &line.which, value);
        st.live(line.which.what.undo_label());
    }
    if let Some(status) = out.status {
        st.status = status;
    }
    if let Some(t) = out.cursor {
        st.set_cursor(snap_to_frame(over.start + t, over.rate));
    }
    if let Some(times) = out.copy {
        crate::keys_clip::copy_line(st, ui.ctx(), &lines[active].which, &times);
    }
    if let Some(place) = out.paste {
        paste(st, place);
    }
}

/// The time the panel shows.
fn over(st: &State, of: FxTarget, lines: &[Line]) -> Option<Over> {
    let (start, length) = fx_keys::span(&st.doc.project, of)?;
    let clip = matches!(of, FxTarget::Event(_) | FxTarget::AudioEvent(_));
    // On a track, keyframes can be beyond the last clip.
    let last = lines.iter().flat_map(|l| &l.keys).map(|k| k.time).max().filter(|_| !clip).unwrap_or(Time::ZERO);
    let length = length.max(last);
    let paste = st.curves.chosen.as_ref().is_some_and(|which| st.keys_clip.fits(which));
    let beyond = !(start..=start + length).contains(&st.cursor);
    Some(Over { start, length, local: (st.cursor - start).max(Time::ZERO).min(length), beyond, rate: st.doc.project.settings.frame_rate, clip, paste })
}

/// The line the panel shows now, if it is still in sight.
fn current(st: &State) -> Option<Line> {
    let shown = st.curves.drawn_at.is_some_and(|t| t.elapsed().as_secs_f32() < 0.5);
    let which = st.curves.chosen.as_ref().filter(|_| shown && !st.curves.picked.is_empty())?;
    curves::lines(&st.doc.project, &st.rt, &targets(st), Some(which)).into_iter().find(|l| l.which == *which)
}

/// Delete: the keyframes selected in the panel, if it shows some (else `false`).
pub fn delete_selected(st: &mut State) -> bool {
    let Some(line) = current(st) else { return false };
    let local = fx_keys::span(&st.doc.project, line.which.of).map_or(Time::ZERO, |s| (st.cursor - s.0).max(Time::ZERO));
    let mut value = line.value.clone();
    value.remove(&std::mem::take(&mut st.curves.picked), local);
    curves::write(&mut st.doc.project, &line.which, value);
    st.live(n_("Delete keyframes"));
    true
}

/// Ctrl+C: the keyframes selected in the panel, if it shows some (else `false`).
pub fn copy_selected(st: &mut State, ctx: &egui::Context) -> bool {
    let Some(line) = current(st) else { return false };
    let picked = st.curves.picked.clone();
    crate::keys_clip::copy_line(st, ctx, &line.which, &picked);
    true
}

/// Pastes the keyframes copied from a line on the same setting: of the selected clips, or of the one
/// shown.
pub fn paste(st: &mut State, place: Place) {
    let shown = st.curves.chosen.clone().filter(|w| targets(st).contains(&w.of));
    let given = crate::keys_clip::paste_line(st, shown.as_ref(), place);
    if let Some((_, times)) = given.into_iter().find(|(which, _)| Some(which) == shown.as_ref()) {
        st.curves.picked = times;
    }
}

/// For the captures: the setting shown, and its keyframes all selected if `all`.
pub fn automate(st: &mut State, which: Which, all: bool) {
    let lines = curves::lines(&st.doc.project, &st.rt, &[which.of], Some(&which));
    let keys = lines.iter().find(|l| l.which == which).map_or(Vec::new(), |l| l.keys.clone());
    open(st, which.clone());
    st.curves.settle(which.of, &lines);
    if all {
        st.curves.picked = keys.iter().map(|k| k.time).collect();
    }
}

/// A button with the drawing of a shape: `way`, the part of the way gone at each part of the time.
fn shape_button(ui: &mut egui::Ui, enabled: bool, on: bool, way: impl Fn(f64) -> f64, tip: String) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(27.0, theme::ROW), if enabled { Sense::click() } else { Sense::hover() });
    let (fill, color) = match (on, resp.is_pointer_button_down_on(), resp.hovered()) {
        _ if !enabled => (Color32::TRANSPARENT, theme::faded(theme::TEXT, 0.35)),
        (true, _, _) => (theme::CHOSEN, theme::BRIGHT),
        (_, true, _) => (theme::PRESSED, theme::BRIGHT),
        (_, _, true) => (theme::HOVER, theme::BRIGHT),
        _ => (theme::FIELD, theme::TEXT),
    };
    ui.painter().rect_filled(rect, theme::ROUND, fill);
    let inner = rect.shrink2(vec2(5.0, 6.0));
    let points = (0..=22).map(|k| k as f64 / 22.0).map(|x| pos2(inner.left() + x as f32 * inner.width(), inner.bottom() - way(x) as f32 * inner.height())).collect();
    ui.painter().add(egui::Shape::line(points, Stroke::new(1.5, color)));
    resp.on_hover_text(tip)
}

/// The heights that show all of `line` over `length`, with room around.
fn fit(line: &Line, length: Time) -> (f64, f64) {
    let (low, high) = line.scale.bounds();
    let mut all: Vec<f64> = line.keys.iter().map(|k| k.at).chain([line.at(Time::ZERO), line.at(length)]).collect();
    for part in (0..line.keys.len()).filter_map(|i| line.part(i)).filter(|p| matches!(p.a.curve, Curve::Free(_))) {
        all.extend(part.held_at().iter().flatten().map(|h| h.1));
    }
    let (mut a, mut b) = all.iter().fold((f64::MAX, f64::MIN), |(a, b), h| (a.min(*h), b.max(*h)));
    // Never so close that a hair looks like a mountain.
    let least = match &line.scale {
        Scale::Speed => 0.2,
        Scale::Volume(_) => 18.0,
        Scale::Opacity | Scale::Depth | Scale::Way => 1.0,
        Scale::Pan => 2.0,
        // What does not move: all it can be.
        Scale::Setting { .. } if !line.moves() => high - low,
        Scale::Setting { .. } => (high - low) * 0.25,
    };
    if b - a < least {
        let middle = (a + b) / 2.0;
        (a, b) = (middle - least / 2.0, middle + least / 2.0);
        let up = (low - a).max(0.0) - (b - high).max(0.0);
        (a, b) = (a + up, b + up);
    }
    let room = (b - a) * 0.14;
    (a - room, b + room)
}

impl Curves {
    /// Whether keyframes are selected.
    pub fn any_selected(&self) -> bool {
        !self.picked.is_empty()
    }

    pub fn select_none(&mut self) {
        self.picked.clear();
    }

    /// Which line is shown, among those of `owner`. Of another clip: the same setting if it moves there, else
    /// the first one that does.
    fn settle(&mut self, owner: FxTarget, lines: &[Line]) -> Option<usize> {
        let find = |f: &dyn Fn(&Line) -> bool| lines.iter().position(f);
        let mut at = self.chosen.as_ref().and_then(|which| find(&|l| l.which == *which));
        if self.owner != Some(owner) {
            let same = |l: &Line| self.chosen.as_ref().is_some_and(|w| w.what == l.which.what);
            at = find(&|l| same(l) && l.moves()).or_else(|| find(&|l| l.moves())).or_else(|| find(&same));
            let behind = std::mem::take(&mut self.behind).into_iter().filter_map(|w| lines.iter().find(|l| l.which.what == w.what && l.which.of.is_sound() == w.of.is_sound())).map(|l| l.which.clone()).collect();
            *self = Curves { owner: Some(owner), chosen: self.chosen.take(), asked: self.asked.take(), held: self.held.take(), behind, panel: self.panel, drawn_at: self.drawn_at, ..Curves::default() };
        }
        let at = self.asked.take().and_then(|which| find(&|l| l.which == which)).or(at).or_else(|| find(&|l| l.moves())).or((!lines.is_empty()).then_some(0))?;
        self.choose(&lines[at]);
        self.picked.retain(|t| lines[at].keys.iter().any(|k| k.time == *t));
        Some(at)
    }

    fn choose(&mut self, line: &Line) {
        if self.chosen.as_ref() != Some(&line.which) {
            self.chosen = Some(line.which.clone());
            self.picked.clear();
            (self.tall, self.by_hand, self.easing, self.drag) = (None, false, false, None);
        }
    }

    /// The parts of `line` a shape is given to: those between the keyframes selected, the one after a keyframe alone (or
    /// before the last one); none selected, the one at the cursor.
    fn chosen_parts(&self, line: &Line, local: Time) -> Vec<usize> {
        let picked: Vec<usize> = (0..line.keys.len()).filter(|i| self.picked.contains(&line.keys[*i].time)).collect();
        let last = line.keys.len().saturating_sub(1);
        match picked.as_slice() {
            [] => line.part_at(local).into_iter().collect(),
            [one] => if *one < last { Some(*one) } else { one.checked_sub(1) }.into_iter().collect(),
            several => several.windows(2).filter(|w| w[1] == w[0] + 1).map(|w| w[0]).collect(),
        }
    }

    /// `line` with this shape on those parts.
    fn given(&self, line: &Line, parts: &[usize], shape: Shape) -> curves::Value {
        let curves: Vec<(Time, Curve)> = parts.iter().filter_map(|i| line.part(*i)).map(|part| (part.a.time, shape.on(&part, &line.scale))).collect();
        let mut value = line.value.clone();
        value.set_curves(&curves);
        value
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(&mut self, ui: &mut egui::Ui, lines: &[Line], active: usize, names: &[(FxTarget, (&'static str, String))], still: Still, over: &Over, shapes: &mut Shapes) -> Outcome {
        self.drawn_at = Some(std::time::Instant::now());
        let mut out = Outcome::default();
        self.tools(ui, &lines[active], over, shapes, &mut out);
        ui.add_space(4.0);
        let colors = colors(lines);
        let room = ui.available_size();
        let (area, _) = ui.allocate_exact_size(vec2(room.x, room.y.max(LEAST_H)), Sense::hover());
        let width = (area.width() * 0.28).clamp(*LIST_W.start(), *LIST_W.end());
        let list = Rect::from_min_max(area.min, pos2(area.left() + width, area.bottom()));
        let hovered = self.list(ui, list, lines, active, &colors, names, still);
        let graph = Rect::from_min_max(pos2(list.right() + 1.0, area.top()), area.max);
        self.graph(ui, graph, lines, active, hovered, &colors, over, shapes, &mut out);
        out
    }

    /// The buttons: the shapes, what is said of the keyframes selected, then as under the keyframes' timeline.
    fn tools(&mut self, ui: &mut egui::Ui, line: &Line, over: &Over, shapes: &mut Shapes, out: &mut Outcome) {
        let local = over.local - line.after;
        let parts = self.chosen_parts(line, local);
        let on = |shape: Shape| !parts.is_empty() && parts.iter().filter_map(|i| line.part(*i)).all(|p| shape.is_on(&p, &line.scale));
        let here = parts.first().and_then(|i| Shape::of(&line.part(*i)?));
        // Each group stays whole: under the others where it has no room.
        let group = |ui: &mut egui::Ui, width: f32| if ui.available_size_before_wrap().x < width { ui.end_row() };
        theme::flow(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (shape, name, about) in Shape::all() {
                    let about = if about.is_empty() { String::new() } else { format!("\n{about}") };
                    let tip = format!("{name}{about}\n{}", tr!("Between the selected keyframes; none selected: at the cursor"));
                    if shape_button(ui, !parts.is_empty() && shape.fits(&line.scale), on(shape), |x| shape.way(x), tip).clicked() {
                        out.value = Some(self.given(line, &parts, shape));
                    }
                }
                let tip = tr!("Goes through the selected keyframes without a corner; none selected: through all of them");
                if theme::tool_if(ui, line.keys.len() > 1, icons::SMOOTH, false, tip).clicked() {
                    out.value = Some(self.smoothed(line, &if self.picked.is_empty() { line.keys.iter().map(|k| k.time).collect() } else { self.picked.clone() }));
                }
                let new = here.filter(|s| shapes.is_new(*s));
                let keep = theme::tool_if(ui, new.is_some(), icons::STAR_OUTLINE, false, format!("{}\n{}", tr!("Keep this shape…"), tr!("It will be here for every clip and every project")));
                if let Some(shape) = new {
                    egui::Popup::menu(&keep).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                        if let Some(name) = shapes.keep_menu(ui, shape) {
                            out.status = Some(tr!("Shape “{name}” kept", name = name));
                        }
                    });
                }
            });
            self.own_shapes(ui, line, &parts, shapes, out);
            // Of the first keyframe selected, else at the cursor: always there, so that nothing moves by itself.
            let key = line.keys.iter().find(|k| self.picked.contains(&k.time));
            group(ui, 164.0);
            ui.horizontal(|ui| {
                let time = over.rate.timecode(key.map_or(over.local, |k| (k.time + line.after).max(Time::ZERO)));
                ui.label(egui::RichText::new(time).font(theme::digits(theme::SMALL)).color(if key.is_some() { theme::TEXT } else { theme::DIM }));
                if line.scale == Scale::Way {
                    return;
                }
                let scale = &line.scale;
                let (low, high) = scale.bounds();
                let (a, b) = (scale.shown(low), scale.shown(high));
                let mut n = scale.shown(key.map_or_else(|| line.at(local), |k| k.at));
                let field = egui::DragValue::new(&mut n).range(a.min(b)..=a.max(b)).speed((b - a).abs() / 500.0).max_decimals(scale.decimals()).suffix(scale.unit());
                let resp = ui.add_enabled_ui(key.is_some(), |ui| ui.add_sized([76.0, theme::ROW], field)).inner;
                if resp.on_hover_text(tr!("Its value: drag, or click to type it")).on_disabled_hover_text(tr!("Click a keyframe first, or draw a frame around several")).changed() {
                    let to = scale.round(scale.height_of(n));
                    let mut value = line.value.clone();
                    value.moved(scale, &self.picked, Time::ZERO, |_| to);
                    out.value = Some(value);
                }
            });
            group(ui, 8.0 * 26.0 + 8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let picked = !self.picked.is_empty();
                if theme::tool_if(ui, line.moves(), icons::COPY, false, tr!("Copy the selected keyframes (Ctrl+C), or all of them if none is selected")).clicked() {
                    out.copy = Some(if picked { self.picked.clone() } else { line.keys.iter().map(|k| k.time).collect() });
                }
                if theme::tool_if(ui, over.paste, icons::PASTE, false, format!("{}\n{}", tr!("Paste the keyframes copied (Ctrl+V)"), tr!("On the same setting, of this clip or of another one"))).clicked() {
                    out.paste = Some(Place::Panel);
                }
                let tip = if picked { format!("{}\n{}", delete_label(self.picked.len()), tr!("Or press Delete")) } else { tr!("Click a keyframe first, or draw a frame around several").to_owned() };
                if theme::tool_if(ui, picked, icons::TRASH, false, tip).clicked() {
                    out.value = Some(self.without(line, local));
                }
                ui.add_space(8.0);
                let tip = format!("{}\n{}", tr!("How fast it goes"), tr!("Drawn at the bottom: a hill where it is fast, a step where it jolts"));
                if theme::tool_if(ui, line.scale != Scale::Speed, icons::SPEED, shapes.pace(), tip).clicked() {
                    shapes.show_pace(!shapes.pace());
                }
                if theme::tool(ui, icons::MINUS, tr!("Zoom out")).clicked() {
                    self.view.zoom_by(1.0 / 1.6, over.local.seconds());
                }
                if theme::tool(ui, icons::PLUS, tr!("Zoom in")).clicked() {
                    self.view.zoom_by(1.6, over.local.seconds());
                }
                if theme::tool_if(ui, self.view.is_zoomed() || self.by_hand, icons::WHOLE, false, zoom_out_label(over.clip)).clicked() {
                    self.view.whole();
                    (self.by_hand, self.easing) = (false, true);
                }
                theme::help(ui, tr!("Drag a keyframe or a handle; Shift: along one direction only; Alt: this handle alone, or new handles pulled out of a keyframe\nDrag the line: both keyframes around it\nDouble-click: a keyframe that does not change the line; on a keyframe: its usual value\nWheel: zoom (Shift: scroll, Ctrl: zoom in height)"));
            });
        });
    }

    /// The user's own shapes, a button each.
    fn own_shapes(&self, ui: &mut egui::Ui, line: &Line, parts: &[usize], shapes: &mut Shapes, out: &mut Outcome) {
        let mut gone = None;
        for some in shapes.own().chunks(9) {
            if ui.available_size_before_wrap().x < some.len() as f32 * 29.0 {
                ui.end_row();
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for own in some {
                    let (shape, on) = (own.shape, !parts.is_empty() && parts.iter().filter_map(|i| line.part(*i)).all(|p| own.shape.is_on(&p, &line.scale)));
                    let tip = format!("{}\n{}\n{}", own.name, tr!("Between the selected keyframes; none selected: at the cursor"), tr!("Right-click to delete it"));
                    // Out of reach, it can still be deleted.
                    let button = shape_button(ui, !parts.is_empty() && shape.fits(&line.scale), on, |x| shape.way(x), tip).interact(Sense::click());
                    if button.clicked() && !parts.is_empty() && shape.fits(&line.scale) {
                        out.value = Some(self.given(line, parts, shape));
                    }
                    button.context_menu(|ui| {
                        ui.label(theme::note(&own.name));
                        if ui.button(tr!("Delete this shape")).clicked() {
                            gone = Some(own.name.clone());
                            ui.close();
                        }
                    });
                }
            });
        }
        if let Some(name) = gone {
            shapes.remove(&name);
            out.status = Some(tr!("Shape “{name}” deleted", name = name));
        }
    }

    fn without(&mut self, line: &Line, local: Time) -> curves::Value {
        let mut value = line.value.clone();
        value.remove(&std::mem::take(&mut self.picked), local);
        value
    }

    fn smoothed(&self, line: &Line, times: &[Time]) -> curves::Value {
        let mut value = line.value.clone();
        value.set_curves(&line.smoothed(times));
        value
    }

    /// The settings, on the left: a click shows one, its eye leaves it in sight behind the others. Returns the one
    /// under the mouse.
    #[allow(clippy::too_many_arguments)]
    fn list(&mut self, ui: &mut egui::Ui, area: Rect, lines: &[Line], active: usize, colors: &[Color32], names: &[(FxTarget, (&'static str, String))], still: Still) -> Option<usize> {
        const ROW: f32 = 23.0;
        ui.painter().rect_filled(area, 0.0, theme::PANEL);
        let mut hovered = None;
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(area).id_salt("curves list"));
        inner.set_clip_rect(area.intersect(ui.clip_rect()));
        egui::ScrollArea::vertical().id_salt("curves list").auto_shrink(false).show(&mut inner, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for (of, (icon, name)) in names {
                if names.len() > 1 && lines.iter().any(|l| l.which.of == *of) {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                    let text = theme::cut(ui.painter(), &icons::with(icon, name), theme::font(theme::TINY), theme::DIM, r.width() - 8.0);
                    ui.painter().galley(pos2(r.left() + 2.0, r.center().y - text.size().y / 2.0), text, theme::DIM);
                    resp.on_hover_text(name);
                }
                let mut group = "";
                for (i, line) in lines.iter().enumerate().filter(|(_, l)| l.which.of == *of) {
                    if line.group != group {
                        group = &line.group;
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 19.0), Sense::hover());
                        let text = theme::cut(ui.painter(), group, theme::font(theme::TINY), theme::DIM, r.width() - 8.0);
                        ui.painter().galley(pos2(r.left() + 3.0, r.bottom() - 2.0 - text.size().y), text, theme::DIM);
                        resp.on_hover_text(group);
                    }
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width() - 4.0, ROW), Sense::click());
                    let on = i == active;
                    let hot = resp.contains_pointer();
                    if on || hot {
                        ui.painter().rect_filled(r, theme::ROUND, if on { theme::CHOSEN } else { theme::HOVER });
                    }
                    if hot {
                        hovered = Some(i);
                    }
                    let shade = if line.moves() { 1.0 } else { 0.35 };
                    ui.painter().rect_filled(Rect::from_min_size(r.min + vec2(3.0, 4.0), vec2(3.0, ROW - 8.0)), 1.0, theme::faded(colors[i], shade));
                    let mut right = r.right() - 4.0;
                    if line.moves() {
                        let behind = self.behind.iter().position(|w| *w == line.which);
                        if !on && (hot || behind.is_some()) {
                            let eye = Rect::from_min_max(pos2(right - 18.0, r.top()), pos2(right, r.bottom()));
                            let eye_resp = ui.interact(eye, resp.id.with("eye"), Sense::click());
                            let color = if behind.is_some() { colors[i] } else if eye_resp.hovered() { theme::BRIGHT } else { theme::DIM };
                            ui.painter().text(eye.center(), Align2::CENTER_CENTER, icons::EYE, theme::font(13.0), color);
                            if eye_resp.on_hover_text(tr!("Leave it in sight behind the others")).clicked() {
                                match behind {
                                    Some(at) => drop(self.behind.remove(at)),
                                    None => self.behind.push(line.which.clone()),
                                }
                            }
                        } else {
                            let count = ui.painter().layout_no_wrap(line.keys.len().to_string(), theme::digits(theme::TINY), theme::DIM);
                            ui.painter().galley(pos2(right - count.size().x, r.center().y - count.size().y / 2.0), count, theme::DIM);
                        }
                        right -= 20.0;
                    }
                    let color = if on { theme::BRIGHT } else if line.moves() { theme::TEXT } else { theme::DIM };
                    let text = theme::cut(ui.painter(), &line.name, theme::font(12.0), color, right - r.left() - 12.0);
                    ui.painter().galley(pos2(r.left() + 11.0, r.center().y - text.size().y / 2.0), text, color);
                    let resp = if line.group.is_empty() { resp } else { resp.on_hover_text(format!("{} · {}", line.group, line.name)) };
                    if resp.clicked() {
                        self.choose(line);
                    }
                }
                ui.add_space(4.0);
            }
            self.others(ui, lines, still);
        });
        ui.painter().vline(area.right(), area.y_range(), Stroke::new(1.0, theme::BG));
        hovered
    }

    /// Under the list: the settings of the effects that do not move yet, to choose from.
    fn others(&mut self, ui: &mut egui::Ui, lines: &[Line], still: Still) {
        let label = theme::cut(ui.painter(), &icons::with(icons::PLUS, tr!("Another setting")), theme::font(12.0), theme::DIM, ui.available_width() - 14.0);
        ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        let button = ui.menu_button(label, |ui| {
            let still = still();
            if still.is_empty() {
                ui.label(theme::note(tr!("Put an effect on the clip: its settings are here.")));
            }
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                let mut group = "";
                for (which, name, of) in &still {
                    if of != group {
                        group = of;
                        ui.label(theme::note(of));
                    }
                    if ui.selectable_label(lines.iter().any(|l| l.which == *which), name).clicked() {
                        self.asked = Some(which.clone());
                        ui.close();
                    }
                }
            });
        });
        button.response.on_hover_text(tr!("A setting of the colors or of an effect that does not move yet: double-click its line to give it keyframes"));
    }

    #[allow(clippy::too_many_arguments)]
    fn graph(&mut self, ui: &mut egui::Ui, area: Rect, lines: &[Line], active: usize, hovered: Option<usize>, colors: &[Color32], over: &Over, shapes: &mut Shapes, out: &mut Outcome) {
        let (line, color, rate) = (&lines[active], colors[active], over.rate);
        let ruler = Rect::from_min_max(pos2(area.left() + AXIS_W, area.top()), pos2(area.right(), area.top() + RULER_H));
        let plot = Rect::from_min_max(ruler.left_bottom(), pos2(area.right(), area.bottom() - BAR_H));
        let bar = Rect::from_min_max(plot.left_bottom(), area.max);
        let mouse = ui.input(|i| i.pointer.hover_pos()).filter(|p| area.contains(*p) && ui.rect_contains_pointer(area));

        // ---- The view ----
        let (ctrl, shift, alt, dt) = ui.input(|i| (i.modifiers.ctrl || i.modifiers.command, i.modifiers.shift, i.modifiers.alt, i.stable_dt.min(0.1)));
        let wanted = fit(line, over.length);
        let (mut low, mut high) = *self.tall.get_or_insert(wanted);
        if let Some(p) = mouse.filter(|_| ctrl && self.drag.is_none()) {
            let zoom = f64::from(ui.input(|i| i.zoom_delta()));
            if zoom != 1.0 {
                let at = low + (high - low) * f64::from(((plot.bottom() - p.y) / plot.height()).clamp(0.0, 1.0));
                let all = line.scale.bounds();
                let size = ((high - low) / zoom).clamp((all.1 - all.0) * 1e-3, (all.1 - all.0) * 3.0) / (high - low);
                (low, high) = (at - (at - low) * size, at + (high - at) * size);
                self.by_hand = true;
            }
        }
        if self.drag.is_none() && !self.by_hand {
            // It moves only for what no longer fits, or is lost in it.
            let size = high - low;
            self.easing |= wanted.0 < low - 0.02 * size || wanted.1 > high + 0.02 * size || wanted.1 - wanted.0 < 0.4 * size;
            if self.easing {
                let k = 1.0 - (-18.0 * f64::from(dt)).exp();
                (low, high) = (low + (wanted.0 - low) * k, high + (wanted.1 - high) * k);
                if (low - wanted.0).abs().max((high - wanted.1).abs()) < 0.004 * (wanted.1 - wanted.0) {
                    ((low, high), self.easing) = (wanted, false);
                }
                ui.ctx().request_repaint();
            }
        }
        let at = self.view.lay_out(ui, (plot.left(), plot.width()), over.length, over.local, rate, mouse.filter(|_| !ctrl));
        let after = line.after.seconds();
        let view = Shown { at, after, low, high, plot };
        // Another line was just chosen: it will have its own heights.
        #[cfg(test)]
        {
            self.seen = Some(view);
        }
        self.tall = (self.chosen.as_ref() == Some(&line.which)).then_some((low, high));

        // ---- Behind the line ----
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, theme::BG);
        let (start, end) = (at.x(0.0).max(plot.left()), at.x(over.length.seconds()).min(plot.right()));
        let (floor, top) = line.scale.bounds();
        let inside = Rect::from_min_max(pos2(start, view.y(top).max(plot.top())), pos2(end, view.y(floor).min(plot.bottom())));
        let pp = ui.painter_at(plot);
        pp.rect_filled(if line.scale == Scale::Way { Rect::from_x_y_ranges(start..=end, plot.y_range()) } else { inside }, 0.0, theme::FIELD);
        for h in line.scale.marks(low, high, (plot.height() / 30.0) as usize) {
            let y = view.y(h);
            let strong = line.scale.usual() == Some(h);
            pp.hline(start..=end, y, Stroke::new(1.0, theme::faded(theme::LINE, if strong { 1.0 } else { 0.5 })));
            if (plot.top() + 6.0..=plot.bottom() - 6.0).contains(&y) {
                let text = theme::cut(&painter, &line.scale.mark(h), theme::digits(theme::TINY), theme::DIM, AXIS_W - 8.0);
                painter.galley(pos2(plot.left() - 5.0 - text.size().x, y - text.size().y / 2.0), text, theme::DIM);
            }
        }
        let every = 2.0 / f64::from(at.zoom());
        let trace = |line: &Line, view: &Shown| -> Vec<Pos2> {
            let (from, to) = (at.seconds(plot.left()).max(0.0) - view.after, at.seconds(plot.right()).min(over.length.seconds()) - view.after);
            if to > from { line.trace(from, to, every).into_iter().map(|p| view.pos(p)).collect() } else { Vec::new() }
        };
        let paced = shapes.pace() && line.moves() && line.scale != Scale::Speed;
        if paced {
            hill(&pp, line, &view, color);
        }
        for (i, other) in lines.iter().enumerate().filter(|(i, l)| *i != active && (self.behind.contains(&l.which) || hovered == Some(*i) && l.moves())) {
            // Each on its own heights: what they share is the time.
            let (low, high) = fit(other, over.length);
            let view = Shown { after: other.after.seconds(), low, high, ..view };
            let faint = theme::faded(colors[i], if hovered == Some(i) { 0.7 } else { 0.35 });
            pp.add(egui::Shape::line(trace(other, &view), Stroke::new(1.2, faint)));
            for k in &other.keys {
                pp.circle_filled(view.pos((k.time.seconds(), k.at)), 2.2, faint);
            }
        }

        // ---- The mouse on it ----
        // From the values on: a frame drawn around the first keyframe starts there.
        let ground = Rect::from_min_max(pos2(area.left(), plot.top()), plot.max);
        let resp = ui.interact(ground, ui.scope_id().with("curves plot"), Sense::click_and_drag());
        let in_sight: Vec<usize> = (0..line.keys.len()).filter(|i| line.part(*i).is_some_and(|p| view.x(p.b.time.seconds()) > plot.left() && view.x(p.a.time.seconds()) < plot.right())).collect();
        let under = resp.hover_pos().and_then(|p| view.line_at(line, p));
        let has_handles = |i: &usize| {
            let near = |i: usize| self.picked.contains(&line.keys[i].time);
            let wide = || line.part(*i).is_some_and(|p| view.x(p.b.time.seconds()) - view.x(p.a.time.seconds()) >= WIDE);
            in_sight.len() <= FEW && wide() || near(*i) || near(*i + 1) || under == Some(Hit::Line(Some(*i)))
        };
        let handles: Vec<(usize, Side, Pos2)> = in_sight
            .iter()
            .filter(|i| has_handles(i))
            .filter_map(|i| Some((*i, line.part(*i).filter(|p| !p.is_stuck())?.held_at()?)))
            .flat_map(|(i, [a, b])| [(i, Side::Leave, view.pos(a)), (i + 1, Side::Arrive, view.pos(b))])
            .collect();
        let hit = |p: Pos2| {
            let key = (0..line.keys.len()).map(|i| (Hit::Key(i), view.key(line, i).distance(p)));
            // A handle on its keyframe leaves the mouse to it: Alt pulls it out.
            let handle = handles.iter().filter(|(i, _, at)| at.distance(view.key(line, *i)) > 3.0).map(|(i, side, at)| (Hit::Handle(*i, *side), at.distance(p) + 1.0));
            key.chain(handle).filter(|h| h.1 <= NEAR).min_by(|a, b| a.1.total_cmp(&b.1)).map(|h| h.0).or_else(|| view.line_at(line, p))
        };
        let hot = resp.hover_pos().and_then(hit);
        if let Some(over) = grip::pressed(&resp).and_then(hit) {
            match over {
                Hit::Line(_) => grip::body(&resp),
                _ => grip::point(&resp),
            }
        }
        let start = over.start + line.after;
        let snap = |t: Time| if line.which.of.is_sound() { t } else { snap_to_frame(t + start, rate) - start };
        if resp.drag_started_by(PointerButton::Primary) {
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(plot.center());
            self.take(line, &view, hit(from), from, ctrl, alt);
        }
        if let (true, Some(p)) = (resp.dragged_by(PointerButton::Primary), resp.interact_pointer_pos()) {
            self.pull(ui, line, &view, p, shift, &snap, over, out);
            if let Some(Drag::Marquee { from, .. }) = &self.drag {
                let frame = Rect::from_two_pos(*from, p).intersect(ground);
                painter.rect_filled(frame, 0.0, theme::faded(theme::ACCENT, 0.15));
                painter.rect_stroke(frame, 0.0, Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
            }
        }
        if resp.drag_stopped() || !ui.input(|i| i.pointer.any_down()) {
            self.drag = None;
        }
        if let Some(p) = resp.interact_pointer_pos() {
            if resp.double_clicked() {
                self.double(line, hit(p), snap(Time::from_seconds(at.time(p.x).seconds() - after)), out);
            } else if resp.clicked() {
                self.click(line, hit(p), at.time(p.x), ctrl, out);
            }
            if resp.secondary_clicked() {
                let key = if let Some(Hit::Key(i)) = hit(p) { Some(line.keys[i].time) } else { None };
                if let Some(t) = key.filter(|t| !self.picked.contains(t)) {
                    self.picked = vec![t];
                }
                let time = Time::from_seconds(at.time(p.x).seconds() - after);
                self.menu_at = Some(Spot { key, part: line.part_at(time), time: snap(time) });
            }
        }
        let grabbed = matches!(self.drag, Some(Drag::Keys { .. } | Drag::Handle { .. } | Drag::Aim { .. } | Drag::Level { .. }));
        if let Some(icon) = if grabbed { Some(egui::CursorIcon::Grabbing) } else { hot.and_then(|h| match h {
            Hit::Key(_) | Hit::Handle(..) => Some(egui::CursorIcon::Grab),
            Hit::Line(_) if line.scale != Scale::Way && (line.moves() || line.is_level()) => Some(egui::CursorIcon::ResizeVertical),
            Hit::Line(_) => None,
        }) } {
            ui.ctx().set_cursor_icon(icon);
        }

        // ---- The line, its handles and its keyframes ----
        pp.add(egui::Shape::line(trace(line, &view), Stroke::new(2.0, theme::faded(color, if line.moves() { 1.0 } else { 0.55 }))));
        if let (Some(Hit::Line(Some(i))), None) = (hot, &self.drag)
            && let Some(part) = line.part(i)
        {
            let points = line.trace(part.a.time.seconds(), part.b.time.seconds(), every).into_iter().map(|p| view.pos(p)).collect();
            pp.add(egui::Shape::line(points, Stroke::new(3.0, theme::faded(color, 0.5))));
        }
        let pulled = if let Some(Drag::Handle { key, side, .. }) = &self.drag { Some((*key, *side)) } else { None };
        for (i, side, p) in &handles {
            let lit = pulled == Some((*i, *side)) || hot == Some(Hit::Handle(*i, *side));
            let shade = theme::faded(color, if lit { 0.9 } else { 0.5 });
            pp.line_segment([view.key(line, *i), *p], Stroke::new(1.0, shade));
            pp.circle(*p, if lit { 5.0 } else { 3.6 }, if lit { theme::BRIGHT } else { theme::FIELD }, Stroke::new(1.5, if lit { theme::BRIGHT } else { shade }));
        }
        let cursor = over.local - line.after;
        let near = rate.frame_duration().scale(0.5);
        for (i, k) in line.keys.iter().enumerate() {
            let (p, chosen, here) = (view.key(line, i), self.picked.contains(&k.time), (k.time - cursor).0.abs() <= near.0);
            let r = if hot == Some(Hit::Key(i)) { 7.5 } else { 5.8 };
            let fill = if chosen { theme::ACCENT } else if here { theme::CURSOR } else { theme::TEXT };
            let edge = if chosen { Stroke::new(1.5, Color32::WHITE) } else { Stroke::new(1.0, Color32::BLACK) };
            pp.add(egui::Shape::convex_polygon(vec![p - vec2(0.0, r), p + vec2(r, 0.0), p + vec2(0.0, r), p - vec2(r, 0.0)], fill, edge));
        }

        // ---- The time ----
        time_view::ruler(&painter, ruler, rate, &at);
        painter.rect_filled(Rect::from_min_max(area.min, ruler.left_bottom()), 0.0, theme::BAR);
        let ruler_resp = ui.interact(ruler, ui.scope_id().with("curves ruler"), Sense::click_and_drag());
        grip::point(&ruler_resp);
        if let Some(p) = ruler_resp.interact_pointer_pos().filter(|_| ruler_resp.clicked() || ruler_resp.dragged_by(PointerButton::Primary)) {
            out.cursor = Some(at.time(p.x));
            self.drag = Some(Drag::Scrub);
        }
        if ruler_resp.drag_stopped() || ruler_resp.clicked() {
            self.drag = None;
        }
        let x = at.x(over.local.seconds());
        if plot.x_range().contains(x) {
            theme::playhead(&painter, x, (ruler.top()..=plot.bottom()).into(), ruler_resp.hovered() || matches!(self.drag, Some(Drag::Scrub)), None);
            // What it is worth there.
            let value = line.at(cursor);
            let p = pos2(x, view.y(value));
            if !over.beyond {
                pp.circle(p, 3.5, theme::CURSOR, Stroke::new(1.0, theme::BG));
            }
            if !grabbed && !over.beyond {
                let mut text = line.scale.text(value);
                if paced && line.scale != Scale::Way {
                    let t = cursor.seconds();
                    let fast = line.pace(t, t + 1e-3, 1e-3).first().map_or(0.0, |p| p.1);
                    text += &format!(" · {}{}{}", rveg_core::i18n::decimal(fast, line.scale.decimals()), line.scale.unit(), rveg_core::i18n::trc("unit suffix", "/s"));
                }
                let text = theme::cut(&pp, &text, theme::digits(theme::SMALL), theme::BRIGHT, 170.0);
                let size = text.size() + vec2(10.0, 4.0);
                let left = if x + 10.0 + size.x < plot.right() { x + 9.0 } else { x - 9.0 - size.x };
                let chip = Rect::from_min_size(pos2(left, (p.y - size.y - 6.0).clamp(plot.top() + 2.0, (plot.bottom() - size.y - 2.0).max(plot.top() + 2.0))), size);
                pp.rect_filled(chip, theme::ROUND, theme::faded(theme::POPUP, 0.92));
                pp.galley(chip.min + vec2(5.0, 2.0), text, theme::BRIGHT);
            }
        }
        if !line.moves() {
            pp.text(pos2(plot.center().x, plot.top() + 16.0), Align2::CENTER_CENTER, tr!("Double-click the line to add a keyframe"), theme::font(theme::SMALL), theme::DIM);
        }
        self.tip(ui, line, &view, over);
        self.view.bar(ui, ui.scope_id().with("curves bar"), bar, &at);
        painter.rect_filled(Rect::from_min_max(pos2(area.left(), plot.bottom()), bar.left_bottom()), 0.0, theme::BG);
        self.menu(&resp, line, over, shapes, out);
    }

    /// The mouse takes what it pressed.
    fn take(&mut self, line: &Line, view: &Shown, hit: Option<Hit>, from: Pos2, ctrl: bool, alt: bool) {
        let start = || Box::new(line.clone());
        self.drag = Some(match hit {
            Some(Hit::Key(key)) if alt => Drag::Aim { start: start(), key, from },
            Some(Hit::Key(held)) => {
                let t = line.keys[held].time;
                if !self.picked.contains(&t) {
                    if !ctrl {
                        self.picked.clear();
                    }
                    self.picked.push(t);
                }
                Drag::Keys { start: start(), picked: self.picked.clone(), held, beside: view.key(line, held) - from, from, upright: false }
            }
            Some(Hit::Handle(key, side)) => {
                let handle = |side: Side| {
                    let part = if side == Side::Leave { line.part(key) } else { key.checked_sub(1).and_then(|j| line.part(j)) };
                    part.and_then(|p| p.held_at()).map(|h| view.pos(h[usize::from(side == Side::Arrive)]))
                };
                let (at, k) = (handle(side).unwrap_or(from), view.key(line, key));
                let other = handle(if side == Side::Leave { Side::Arrive } else { Side::Leave });
                // As the eye sees it.
                let both = !alt && other.is_some_and(|o| {
                    let (a, b) = ((at - k).normalized(), (k - o).normalized());
                    (at - k).length() > 1.0 && (k - o).length() > 1.0 && (a.x * b.y - a.y * b.x).abs() < 0.03 && a.dot(b) > 0.0
                });
                Drag::Handle { start: start(), key, side, beside: at - from, from, both }
            }
            // Its two keyframes go up and down together.
            Some(Hit::Line(Some(i))) if line.scale != Scale::Way => {
                self.picked = [i, i + 1].map(|i| line.keys[i].time).to_vec();
                Drag::Keys { start: start(), picked: self.picked.clone(), held: i, beside: view.key(line, i) - from, from, upright: true }
            }
            // Before the first keyframe, after the last one: that one.
            Some(Hit::Line(None)) if line.scale != Scale::Way && line.moves() => {
                let held = if from.x < view.key(line, 0).x { 0 } else { line.keys.len() - 1 };
                self.picked = vec![line.keys[held].time];
                Drag::Keys { start: start(), picked: self.picked.clone(), held, beside: view.key(line, held) - from, from, upright: true }
            }
            Some(Hit::Line(None)) if line.is_level() => Drag::Level { start: start(), beside: view.y(line.at(Time::ZERO)) - from.y, from },
            _ => Drag::Marquee { from, before: if ctrl { self.picked.clone() } else { Vec::new() } },
        });
    }

    /// What is held follows the mouse, at `p`.
    #[allow(clippy::too_many_arguments)]
    fn pull(&mut self, ui: &egui::Ui, line: &Line, view: &Shown, p: Pos2, shift: bool, snap: &dyn Fn(Time) -> Time, over: &Over, out: &mut Outcome) {
        let near = grip::pull(ui.ctx(), 5.0).y;
        // The height under the mouse, unless it is on something worth stopping at.
        let height = |y: f32, stops: &[f64]| {
            let caught = stops.iter().copied().filter(|h| (view.y(*h) - y).abs() <= near).min_by(|a, b| (view.y(*a) - y).abs().total_cmp(&(view.y(*b) - y).abs()));
            caught.unwrap_or_else(|| view.height(y))
        };
        // Held above or below the panel, what is seen grows that way.
        let grows = matches!(self.drag, Some(Drag::Keys { .. } | Drag::Handle { .. } | Drag::Aim { .. } | Drag::Level { .. }));
        let (past, all) = ((view.plot.top() - p.y).max(0.0) - (p.y - view.plot.bottom()).max(0.0), line.scale.bounds());
        if grows && past != 0.0 && line.scale != Scale::Way {
            let size = view.high - view.low;
            let by = size * f64::from((past / 60.0).clamp(-1.0, 1.0)) * f64::from(ui.input(|i| i.stable_dt.min(0.05))) * 1.6;
            let room = size * 0.06;
            let tall = if by > 0.0 { (view.low, (view.high + by).min((all.1 + room).max(view.high))) } else { ((view.low + by).max((all.0 - room).min(view.low)), view.high) };
            self.tall = Some(tall);
            ui.ctx().request_repaint();
        }
        match &self.drag {
            Some(Drag::Keys { start, picked, held, beside, from, upright }) => {
                let mut gone = p - *from;
                if *upright {
                    gone.x = 0.0;
                } else if shift {
                    if gone.x.abs() > gone.y.abs() { gone.y = 0.0 } else { gone.x = 0.0 }
                }
                let key = start.keys[*held];
                let gap = if line.which.of.is_sound() { Time::from_seconds(0.001) } else { over.rate.frame_duration() };
                let (low, high) = start.room(picked, gap, over.length - line.after);
                let by = if gone.x == 0.0 { Time::ZERO } else { snap(Time::from_seconds(view.at.seconds(from.x + beside.x + gone.x) - view.after)) - key.time };
                let by = by.max(low).min(high);
                let to = if gone.y == 0.0 || start.scale == Scale::Way {
                    key.at
                } else {
                    let still = |i: Option<usize>| i.and_then(|i| start.keys.get(i)).filter(|k| !picked.contains(&k.time)).map(|k| k.at);
                    let stops: Vec<f64> = start.scale.stops().into_iter().chain(still(held.checked_sub(1))).chain(still(Some(held + 1))).collect();
                    let h = height(from.y + beside.y + gone.y, &stops);
                    if stops.contains(&h) { h } else { start.scale.round(h) }
                };
                let up = to - key.at;
                let mut value = start.value.clone();
                value.moved(&start.scale, picked, by, |h| if up == 0.0 { h } else if h == key.at { to } else { start.scale.round(h + up) });
                out.value = Some(value);
                if !upright {
                    out.cursor = Some((key.time + by + line.after).max(Time::ZERO));
                }
                self.picked = picked.iter().map(|t| *t + by).collect();
            }
            Some(Drag::Level { start, beside, from }) if p.y != from.y => {
                let stops = start.scale.stops();
                let h = height(p.y + beside, &stops);
                let mut value = start.value.clone();
                value.level(&start.scale, if stops.contains(&h) { h } else { start.scale.round(h) });
                out.value = Some(value);
            }
            Some(Drag::Handle { start, key, side, beside, from, both }) if p != *from => {
                let (k, to) = (start.keys[*key], p + *beside);
                let up = if shift { k.at } else { height(to.y, &[k.at]) };
                let mut value = start.value.clone();
                value.set_curves(&start.pulled(*key, *side, (view.at.seconds(to.x) - view.after, up), *both));
                out.value = Some(value);
            }
            Some(Drag::Aim { start, key, from }) if p != *from => {
                let k = start.keys[*key];
                let to = view.key(start, *key) + (p - *from);
                let (t, up) = (view.at.seconds(to.x) - view.after, if shift { k.at } else { height(to.y, &[k.at]) });
                let side = if t >= k.time.seconds() { Side::Leave } else { Side::Arrive };
                let other = if side == Side::Leave { Side::Arrive } else { Side::Leave };
                let mut curves = start.pulled(*key, side, (t, up), false);
                // A value held until this keyframe still is.
                if !start.is_held(*key, other) {
                    curves.extend(start.pulled(*key, other, (2.0 * k.time.seconds() - t, 2.0 * k.at - up), false));
                }
                let mut value = start.value.clone();
                value.set_curves(&curves);
                out.value = Some(value);
            }
            Some(Drag::Marquee { from, before }) => {
                let frame = Rect::from_two_pos(*from, p).expand(3.0);
                let mut picked = before.clone();
                picked.extend((0..line.keys.len()).filter(|i| frame.contains(view.key(line, *i))).map(|i| line.keys[i].time).filter(|t| !before.contains(t)));
                self.picked = picked;
            }
            _ => {}
        }
    }

    fn click(&mut self, line: &Line, hit: Option<Hit>, t: Time, ctrl: bool, out: &mut Outcome) {
        match hit {
            Some(Hit::Key(i)) => {
                let time = line.keys[i].time;
                if !ctrl {
                    self.picked = vec![time];
                    out.cursor = Some((time + line.after).max(Time::ZERO));
                } else if let Some(at) = self.picked.iter().position(|p| *p == time) {
                    self.picked.remove(at);
                } else {
                    self.picked.push(time);
                }
            }
            Some(Hit::Handle(..)) => {}
            Some(Hit::Line(Some(i))) => {
                let ends = [i, i + 1].map(|i| line.keys[i].time);
                if ctrl {
                    self.picked.extend(ends.into_iter().filter(|t| !self.picked.contains(t)).collect::<Vec<_>>());
                } else {
                    self.picked = ends.to_vec();
                    out.cursor = Some(t);
                }
            }
            _ => {
                if !ctrl {
                    self.picked.clear();
                }
                out.cursor = Some(t);
            }
        }
    }

    fn double(&mut self, line: &Line, hit: Option<Hit>, t: Time, out: &mut Outcome) {
        let mut value = line.value.clone();
        match hit {
            Some(Hit::Key(i)) => {
                let Some(usual) = line.scale.usual() else { return };
                value.moved(&line.scale, &[line.keys[i].time], Time::ZERO, |_| usual);
            }
            Some(Hit::Handle(..)) => return,
            _ if t < Time::ZERO || line.keys.iter().any(|k| k.time == t) => return,
            _ => {
                value.cut(t);
                self.picked = vec![t];
                out.cursor = Some(t + line.after);
            }
        }
        out.value = Some(value);
    }

    /// What is held, said beside the mouse.
    fn tip(&self, ui: &egui::Ui, line: &Line, view: &Shown, over: &Over) {
        let Some(Drag::Keys { held, .. }) = &self.drag else { return };
        // The keyframe held is the same one, moved.
        let Some(key) = line.keys.get(*held) else { return };
        let time = over.rate.timecode((key.time + line.after).max(Time::ZERO));
        let text = if line.scale == Scale::Way { time } else { format!("{} · {time}", line.scale.text(key.at)) };
        theme::tip_at(&ui.painter_at(view.plot), view.key(line, *held) + vec2(12.0, -14.0), text, theme::BRIGHT);
    }

    /// Right-click: on a keyframe, those selected; elsewhere, the part of the line there.
    fn menu(&mut self, resp: &egui::Response, line: &Line, over: &Over, shapes: &mut Shapes, out: &mut Outcome) {
        let Some(spot) = self.menu_at else { return };
        resp.context_menu(|ui| {
            ui.set_min_width(200.0);
            let scale = &line.scale;
            let local = over.local - line.after;
            let mut done = false;
            let parts = if spot.key.is_some() { self.chosen_parts(line, local) } else { spot.part.into_iter().collect() };
            match spot.key.and_then(|t| line.keys.iter().find(|k| k.time == t)) {
                Some(key) if self.picked.len() < 2 => {
                    let time = over.rate.timecode((key.time + line.after).max(Time::ZERO));
                    let value = if *scale == Scale::Way { String::new() } else { format!(" · {}", scale.text(key.at)) };
                    ui.label(theme::note(format!("{}{value}", tr!("Keyframe {time}", time = time))));
                }
                Some(_) => {
                    ui.label(theme::note(trn!("{n} keyframe selected", "{n} keyframes selected", self.picked.len())));
                }
                None => {
                    ui.label(theme::note(over.rate.timecode((spot.time + line.after).max(Time::ZERO))));
                    if ui.button(tr!("Add a keyframe here")).clicked() {
                        let mut value = line.value.clone();
                        value.cut(spot.time.max(Time::ZERO));
                        self.picked = vec![spot.time.max(Time::ZERO)];
                        out.value = Some(value);
                        done = true;
                    }
                }
            }
            if !parts.is_empty() {
                ui.separator();
                let falling = parts.first().and_then(|i| line.part(*i)).is_some_and(|p| p.b.at < p.a.at);
                let on = |shape: Shape| parts.iter().filter_map(|i| line.part(*i)).all(|p| shape.is_on(&p, scale));
                let mut chosen = None;
                for (shape, name, _) in Shape::all().filter(|s| s.0.fits(scale)) {
                    if crate::timeline::shape_row(ui, |x| shape.way(x), name, on(shape), falling).clicked() {
                        chosen = Some(shape);
                    }
                }
                chosen = shapes::rows(ui, shapes.own(), *scale != Scale::Speed, falling, on).or(chosen);
                ui.separator();
                let here = parts.first().and_then(|i| Shape::of(&line.part(*i)?));
                if ui.add_enabled(here.is_some(), egui::Button::new(tr!("Copy the shape"))).on_hover_text(tr!("How it speeds up and slows down, to give it to another part, of this setting or of any other")).clicked() {
                    shapes.copied = here;
                    out.status = Some(tr!("Shape copied: right-click another part, of any setting, to paste it").to_owned());
                    done = true;
                }
                if let Some(copied) = shapes.copied.filter(|s| s.fits(scale))
                    && ui.button(tr!("Paste the shape")).clicked()
                {
                    chosen = Some(copied);
                }
                if let Some(shape) = chosen {
                    out.value = Some(self.given(line, &parts, shape));
                    done = true;
                }
                if let Some(here) = here.filter(|_| line.keys.len() > 2)
                    && ui.button(tr!("This shape all along")).on_hover_text(tr!("Between all the keyframes of this setting")).clicked()
                {
                    out.value = Some(self.given(line, &(0..line.keys.len() - 1).collect::<Vec<_>>(), here));
                    done = true;
                }
                if let Some(new) = here.filter(|s| shapes.is_new(*s)) {
                    ui.menu_button(tr!("Keep this shape…"), |ui| {
                        if let Some(name) = shapes.keep_menu(ui, new) {
                            out.status = Some(tr!("Shape “{name}” kept", name = name));
                            done = true;
                        }
                    });
                }
            }
            if spot.key.is_some() {
                ui.separator();
                if ui.button(icons::with(icons::SMOOTH, tr!("Go through without a corner"))).clicked() {
                    out.value = Some(self.smoothed(line, &self.picked));
                    done = true;
                }
                if let Some(usual) = scale.usual()
                    && ui.button(tr!("Back to {value}", value = scale.text(usual))).clicked()
                {
                    let mut value = line.value.clone();
                    value.moved(scale, &self.picked, Time::ZERO, |_| usual);
                    out.value = Some(value);
                    done = true;
                }
            }
            ui.separator();
            let all: Vec<Time> = line.keys.iter().map(|k| k.time).collect();
            if spot.key.is_some() {
                if ui.button(theme::entry(&format!("{}\tCtrl+C", copy_label(self.picked.len())))).clicked() {
                    out.copy = Some(self.picked.clone());
                    done = true;
                }
            } else if ui.add_enabled(!all.is_empty(), egui::Button::new(tr!("Copy all the keyframes"))).clicked() {
                out.copy = Some(all.clone());
                done = true;
            }
            if ui.add_enabled(over.paste, egui::Button::new(tr!("Paste the keyframes here"))).clicked() {
                out.paste = Some(Place::At(spot.key.unwrap_or(spot.time)));
                done = true;
            }
            ui.separator();
            if spot.key.is_none() && ui.add_enabled(all.len() > 1, egui::Button::new(tr!("Select all keyframes"))).clicked() {
                self.picked = all.clone();
                done = true;
            }
            if !self.picked.is_empty() && ui.button(delete_label(self.picked.len())).clicked() {
                out.value = Some(self.without(line, local));
                done = true;
            }
            if spot.key.is_none() && line.moves() && ui.button(tr!("Stop animating this setting")).on_hover_text(tr!("Its keyframes go away; it keeps the value it has at the cursor")).clicked() {
                self.picked = all;
                out.value = Some(self.without(line, local));
                done = true;
            }
            if done {
                ui.close();
            }
        });
    }
}

/// How fast `line` goes, as a hill at the bottom of the panel: as high as the fastest it goes, or as a few times its
/// usual speed where it is nearly a jump.
fn hill(painter: &egui::Painter, line: &Line, view: &Shown, color: Color32) {
    let (plot, zoom) = (view.plot, f64::from(view.at.zoom()));
    let ends = [line.keys.first(), line.keys.last()].map(|k| k.map_or(0.0, |k| k.time.seconds()));
    // The whole of it, wherever the panel looks.
    let every = (ends[1] - ends[0]) / 500.0;
    let all = line.pace(ends[0], ends[1], every);
    let (mut most, mut gone, mut time) = (0.0f64, 0.0, 0.0);
    for w in all.windows(2).filter(|w| w[1].0 > w[0].0 && w[0].1.max(w[1].1) > 0.0) {
        most = most.max(w[0].1).max(w[1].1);
        gone += (w[0].1 + w[1].1) / 2.0 * (w[1].0 - w[0].0);
        time += w[1].0 - w[0].0;
    }
    if gone <= 0.0 {
        return;
    }
    let most = most.min(6.0 * gone / time);
    let high = (plot.height() * 0.3).clamp(18.0, 90.0);
    let from = (view.at.seconds(plot.left()) - view.after).max(ends[0]);
    let to = (view.at.seconds(plot.right()) - view.after).min(ends[1]);
    let top: Vec<Pos2> = line.pace(from, to, 2.0 / zoom).into_iter().map(|(t, v)| pos2(view.x(t), plot.bottom() - (v / most).min(1.0) as f32 * high)).collect();
    let mut mesh = egui::Mesh::default();
    let shade = theme::faded(color, 0.16);
    for (i, p) in top.iter().enumerate() {
        mesh.colored_vertex(*p, shade);
        mesh.colored_vertex(pos2(p.x, plot.bottom()), shade);
        if i > 0 {
            let k = 2 * i as u32;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k + 1, k);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.add(egui::Shape::line(top, Stroke::new(1.0, theme::faded(color, 0.5))));
}

/// Where the instants of a line and its heights are on the screen.
#[derive(Clone, Copy)]
struct Shown {
    at: Along,
    /// The clip of the line starts so long after the one of the panel (s).
    after: f64,
    low: f64,
    high: f64,
    plot: Rect,
}

impl Shown {
    fn x(&self, t: f64) -> f32 {
        self.at.x(t + self.after)
    }

    fn y(&self, height: f64) -> f32 {
        self.plot.bottom() - ((height - self.low) / (self.high - self.low)) as f32 * self.plot.height()
    }

    fn height(&self, y: f32) -> f64 {
        self.low + f64::from((self.plot.bottom() - y) / self.plot.height()) * (self.high - self.low)
    }

    fn pos(&self, (t, height): (f64, f64)) -> Pos2 {
        pos2(self.x(t), self.y(height))
    }

    fn key(&self, line: &Line, i: usize) -> Pos2 {
        self.pos((line.keys[i].time.seconds(), line.keys[i].at))
    }

    /// The line, if it goes by `p`.
    fn line_at(&self, line: &Line, p: Pos2) -> Option<Hit> {
        let t = self.at.seconds(p.x) - self.after;
        // Where it climbs, it is as near from the side.
        let step = f64::from(NEAR_LINE / self.at.zoom());
        let points: Vec<Pos2> = line.trace(t - step, t + step, step / 4.0).into_iter().map(|q| self.pos(q)).collect();
        let near = points.windows(2).any(|w| {
            let (a, along) = (w[0], w[1] - w[0]);
            let u = if along.length_sq() > 0.0 { ((p - a).dot(along) / along.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
            (a + along * u).distance(p) <= NEAR_LINE
        });
        near.then(|| Hit::Line(line.part_at(Time::from_seconds(t))))
    }
}

#[cfg(test)]
mod tests {
    use rveg_engine::Document;

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// The panel and a mouse.
    struct Hand {
        ctx: egui::Context,
        st: State,
        time: f64,
        keys: egui::Modifiers,
        which: Which,
    }

    impl Hand {
        /// On the clip number `n` of the demo's pictures.
        fn new(n: usize, what: What) -> Hand {
            let ctx = egui::Context::default();
            grip::install(&ctx, false);
            let mut st = State::new(Document::new(rveg_engine::demo::build()));
            let id = st.doc.project.video_tracks[1].events[n].id;
            st.selection = vec![id];
            let which = Which { of: FxTarget::Event(id), what };
            open(&mut st, which.clone());
            let mut h = Hand { ctx, st, time: 0.0, keys: Default::default(), which };
            h.still();
            h
        }

        fn frame(&mut self, mut events: Vec<egui::Event>) {
            self.time += 0.016;
            events.insert(0, egui::Event::ModifiersChanged(self.keys));
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(620.0, 420.0))), time: Some(self.time), events, ..Default::default() };
            let st = &mut self.st;
            let _ = self.ctx.clone().run_ui(input, |ui| show(ui, st));
        }

        /// Until nothing eases.
        fn still(&mut self) {
            for _ in 0..40 {
                self.frame(vec![]);
            }
        }

        fn to(&mut self, p: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(p)]);
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![egui::Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: self.keys }]);
        }

        fn press(&mut self, p: Pos2) {
            self.to(p);
            self.frame(vec![]);
            self.button(p, true);
            self.time += 0.25;
            self.frame(vec![]);
        }

        /// From `a` to `b`, as a hand does.
        fn drag(&mut self, a: Pos2, b: Pos2) {
            self.press(a);
            for k in 1..=8 {
                self.to(a.lerp(b, k as f32 / 8.0));
            }
            self.button(b, false);
            self.still();
        }

        fn double(&mut self, p: Pos2) {
            self.to(p);
            self.frame(vec![]);
            for pressed in [true, false, true, false] {
                self.button(p, pressed);
            }
            self.still();
        }

        fn line(&self) -> Line {
            curves::lines(&self.st.doc.project, &self.st.rt, &targets(&self.st), Some(&self.which)).into_iter().find(|l| l.which == self.which).unwrap()
        }

        fn view(&self) -> Shown {
            self.st.curves.seen.unwrap()
        }

        fn key(&self, i: usize) -> Pos2 {
            self.view().key(&self.line(), i)
        }

        fn handle(&self, i: usize, side: Side) -> Pos2 {
            let line = self.line();
            let part = line.part(if side == Side::Leave { i } else { i - 1 }).unwrap();
            self.view().pos(part.held_at().unwrap()[usize::from(side == Side::Arrive)])
        }
    }

    /// The setting `name` of the demo's third picture, whose saturation goes up.
    fn saturation() -> Hand {
        let h = Hand::new(3, What::Setting { fx: 1, name: "saturation".into() });
        assert_eq!(h.line().keys.len(), 2);
        h
    }

    #[test]
    fn a_keyframe_leaves_by_one_pixel() {
        for beside in [vec2(0.0, 0.0), vec2(3.0, -2.0)] {
            let mut h = saturation();
            let (from, was) = (h.key(1), h.line().keys[1]);
            h.press(from + beside);
            assert_eq!(h.line().keys[1], was, "pressed {beside} beside");
            for down in [1.0, 2.0, 7.0, 30.0] {
                h.to(from + beside + vec2(0.0, down));
                let by = h.key(1) - from;
                assert!((by.y - down).abs() < 0.8 && by.x.abs() < 0.01, "{beside}: moved by {down}, it went by {by}");
            }
            // In time, from frame to frame; the view does not move under the hand.
            h.to(from + beside + vec2(-60.0, 30.0));
            let by = h.key(1) - from;
            assert!((by.x + 60.0).abs() < 4.0 && h.st.curves.picked == [h.line().keys[1].time], "{by}");
            h.to(from + beside);
            assert_eq!(h.line().keys[1], was, "back where it was");
        }
    }

    #[test]
    fn a_handle_follows_the_mouse_and_bends_the_line() {
        let mut h = saturation();
        let (from, middle) = (h.handle(0, Side::Leave), s(1.85));
        let before = h.line().at(middle);
        h.drag(from + vec2(2.0, 1.0), from + vec2(-3.0, -39.0));
        let to = h.handle(0, Side::Leave);
        assert!((to - from - vec2(-5.0, -40.0)).length() < 1.5, "{from} to {to}");
        assert!(h.line().at(middle) > before && matches!(h.line().keys[0].curve, Curve::Free(_)));
        // Flat again with Shift, wherever the mouse is.
        h.keys = egui::Modifiers::SHIFT;
        h.drag(to, to + vec2(-5.0, -30.0));
        assert!((h.handle(0, Side::Leave).y - h.key(0).y).abs() < 0.5);
    }

    #[test]
    fn the_handles_of_a_keyframe_turn_together_unless_alt_is_held() {
        let mut h = saturation();
        // One in the middle: the line goes through it straight.
        let k = h.view().pos((1.85, h.line().at(s(1.85))));
        h.double(k);
        assert_eq!(h.line().keys.len(), 3);
        let slope = |h: &Hand, side: Side| {
            let to = h.handle(1, side) - h.key(1);
            to.y / to.x
        };
        assert!((slope(&h, Side::Leave) - slope(&h, Side::Arrive)).abs() < 0.03);
        let (from, was) = (h.handle(1, Side::Leave), slope(&h, Side::Leave));
        h.drag(from, from + vec2(4.0, 25.0));
        assert!((slope(&h, Side::Leave) - slope(&h, Side::Arrive)).abs() < 0.03 && slope(&h, Side::Leave) > was + 0.3, "{was}: {} {}", slope(&h, Side::Leave), slope(&h, Side::Arrive));
        let (from, other) = (h.handle(1, Side::Leave), h.handle(1, Side::Arrive));
        h.keys = egui::Modifiers::ALT;
        h.drag(from, from + vec2(0.0, 40.0));
        assert!((h.handle(1, Side::Arrive) - other).length() < 0.5, "the other one stays");
        // Pulled out of the keyframe: both of them, in line.
        let k = h.key(1);
        h.drag(k, k + vec2(12.0, 0.0));
        assert!(slope(&h, Side::Leave).abs() < 0.02 && slope(&h, Side::Arrive).abs() < 0.02);
        assert!((h.handle(1, Side::Leave).x - k.x - 12.0).abs() < 1.0);
    }

    #[test]
    fn a_double_click_adds_a_keyframe_or_gives_the_usual_value_back() {
        let mut h = saturation();
        let line = h.line();
        let t = 1.7;
        let p = h.view().pos((t, line.at(s(t))));
        h.double(p);
        let after = h.line();
        assert_eq!(after.keys.len(), 3);
        for t in [1.4, 1.6, 1.8, 2.0, 2.3] {
            assert!((after.at(s(t)) - line.at(s(t))).abs() < 2e-3, "at {t}: {} was {}", after.at(s(t)), line.at(s(t)));
        }
        let p = h.key(1);
        h.double(p);
        assert_eq!((h.line().keys.len(), h.line().keys[1].at), (3, line.scale.usual().unwrap()));
    }

    #[test]
    fn a_frame_selects_and_the_line_carries_both_keyframes() {
        let mut h = saturation();
        // From the values, left of the first instant.
        let plot = h.view().plot;
        h.drag(plot.left_top() + vec2(-20.0, 3.0), plot.right_bottom() - vec2(4.0, 4.0));
        assert_eq!(h.st.curves.picked.len(), 2);
        assert!(delete_selected(&mut h.st));
        h.still();
        // Still shown, though it does not move any more: double-click to start again.
        assert!(h.line().keys.is_empty() && h.st.curves.chosen.as_ref() == Some(&h.which));
        assert!(!delete_selected(&mut h.st));

        let mut h = saturation();
        let line = h.line();
        let p = h.view().pos((1.85, line.at(s(1.85))));
        h.drag(p, p + vec2(30.0, -20.0));
        let after = h.line();
        let up = -20.0 / f64::from(h.view().plot.height()) * -(h.view().high - h.view().low);
        for (a, b) in line.keys.iter().zip(&after.keys) {
            assert!(a.time == b.time && (b.at - a.at - up).abs() < 0.02, "{} to {}, {up} expected", a.at, b.at);
        }
    }

    #[test]
    fn what_does_not_move_is_raised_by_its_line_and_the_ends_carry_their_keyframe() {
        let mut h = Hand::new(3, What::Opacity);
        assert!(h.line().is_level() && h.line().at(s(1.0)) == 1.0);
        let p = h.view().pos((1.0, 1.0));
        h.press(p + vec2(0.0, 2.0));
        // A click on the line may tremble: it chooses, and a double one adds a keyframe.
        for down in [3.0, 4.0, 20.0, 50.0] {
            h.to(p + vec2(0.0, 2.0 + down));
            let by = h.view().pos((1.0, h.line().at(s(1.0)))) - p;
            assert!((by.y - down).abs() < 1.2 && by.y > 0.0, "moved by {down}, it went by {by}");
        }
        assert!(!h.line().moves());

        // After the last keyframe: that one goes up and down, not in time.
        let mut h = saturation();
        let was = h.line();
        let p = h.view().pos((2.8, was.at(s(2.8))));
        h.drag(p, p + vec2(-25.0, 40.0));
        let now = h.line();
        assert!(now.keys[0] == was.keys[0] && now.keys[1].time == was.keys[1].time && now.keys[1].at < was.keys[1].at - 0.1, "{:?}", now.keys);
    }

    #[test]
    fn a_setting_never_touched_can_be_chosen_and_animated() {
        let h = saturation();
        let still = curves::still(&h.st.doc.project, &h.st.rt, &[h.which.of]);
        let named = |name: &str| still.iter().any(|(w, ..)| matches!(&w.what, What::Setting { fx: 1, name: n } if n == name));
        // The demo says nothing of the gain; the saturation moves already.
        assert!(named("gain") && !named("saturation"), "{still:?}");
        let mut h = Hand::new(3, What::Setting { fx: 1, name: "gain".into() });
        assert!(h.line().keys.is_empty());
        let p = h.view().pos((1.0, h.line().at(s(1.0))));
        h.double(p);
        assert_eq!(h.line().keys.len(), 1);
    }

    #[test]
    fn a_color_never_touched_gets_keyframes_and_the_clip_its_grade() {
        let mut h = Hand::new(3, What::Color { layer: None, name: "exposure" });
        let FxTarget::Event(id) = h.which.of else { panic!() };
        edit::video_event_mut(&mut h.st.doc.project, id).unwrap().grade = None;
        h.still();
        assert!(!h.line().moves());
        let view = h.view();
        h.double(pos2(view.x(1.0), view.y(0.0)));
        h.double(pos2(view.x(3.0), view.y(0.0)));
        let grade = |h: &Hand| edit::video_event(&h.st.doc.project, id).unwrap().grade.clone();
        assert_eq!(grade(&h).unwrap().exposure.keys().len(), 2);
        let up = h.key(1);
        h.drag(up, up - vec2(0.0, 40.0));
        assert!(grade(&h).unwrap().exposure.value_at(s(3.0)) > 0.3);
        // One step back at a time, to a clip without a grade.
        while h.st.doc.undo().is_some() && grade(&h).is_some() {}
        assert!(grade(&h).is_none());
    }

    #[test]
    fn a_shape_kept_is_a_button_for_every_clip() {
        let mut h = saturation();
        let way = [0.9, 0.0, 0.1, 1.0];
        h.st.shapes.keep("Snap", Shape::Way(way));
        h.st.curves.picked = h.line().keys.iter().map(|k| k.time).take(2).collect();
        h.still();
        // On the first row, after the others.
        let find = |h: &mut Hand| {
            let before = h.line().keys[0].curve;
            for x in (300..616).step_by(6) {
                for y in [14.0, 42.0] {
                    h.to(pos2(x as f32, y));
                    h.frame(vec![]);
                    for pressed in [true, false] {
                        h.button(pos2(x as f32, y), pressed);
                    }
                    h.still();
                    if Shape::Way(way).is_on(&h.line().part(0).unwrap(), &h.line().scale) {
                        return before;
                    }
                    h.st.curves.picked = h.line().keys.iter().map(|k| k.time).take(2).collect();
                }
            }
            panic!("no button for it");
        };
        find(&mut h);
        assert!(!h.st.shapes.is_new(Shape::of(&h.line().part(0).unwrap()).unwrap()));
    }

    #[test]
    fn a_setting_stays_shown_from_clip_to_clip() {
        let mut h = Hand::new(0, What::Speed);
        assert_eq!(h.st.curves.chosen, Some(h.which.clone()));
        // The next one has no speed of its own that moves, but a frame that does or not: the first line that moves, or the same setting.
        let all: Vec<Id> = h.st.doc.project.video_tracks[1].events.iter().map(|e| e.id).collect();
        for id in &all[1..] {
            h.st.selection = vec![*id];
            h.still();
            let chosen = h.st.curves.chosen.clone().unwrap();
            assert_eq!(chosen.of, FxTarget::Event(*id));
            let lines = curves::lines(&h.st.doc.project, &h.st.rt, &targets(&h.st), None);
            assert!(lines.iter().all(|l| !l.moves()) || lines.iter().any(|l| l.which == chosen && l.moves()), "{chosen:?}");
        }
        // Nothing selected: nothing shown, and no keyframe is there to delete.
        h.st.selection.clear();
        h.still();
        assert!(!delete_selected(&mut h.st));
    }

    #[test]
    fn keyframes_go_to_the_same_setting_of_another_clip() {
        let mut h = Hand::new(0, What::Speed);
        let times: Vec<Time> = h.line().keys.iter().map(|k| k.time).collect();
        h.st.curves.picked = times[..4].to_vec();
        let ctx = h.ctx.clone();
        assert!(copy_selected(&mut h.st, &ctx) && h.st.keys_clip.holds_line() && h.st.keys_clip.fits(&h.which));
        let was = h.line();
        let to = h.st.doc.project.video_tracks[1].events[4].id;
        h.st.selection = vec![to];
        h.which.of = FxTarget::Event(to);
        h.still();
        assert!(h.line().keys.is_empty());
        paste(&mut h.st, Place::At(s(0.5)));
        let keys = h.line().keys;
        assert_eq!(keys.len(), 4);
        for (a, b) in was.keys.iter().zip(&keys) {
            assert!(a.curve == b.curve && a.at == b.at && (b.time - a.time - (s(0.5) - times[0])).0.abs() <= 1, "{a:?} {b:?}");
        }
        // Not on a setting that is something else.
        assert!(!h.st.keys_clip.fits(&Which { what: What::Opacity, ..h.which.clone() }));
    }
}
