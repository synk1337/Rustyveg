//! The keyframes of a panel on a timeline of their own, drawn like the main one: a header column
//! with the cursor's timecode, a ruler (click or drag: the cursor), a lane for each thing that is
//! animated, and a scroll bar when zoomed in. Pan/Crop has one lane ([`crate::pancrop_ui`]), the
//! Effects panel one for each animated setting.
//!
//! On a lane: a click places the cursor or selects a keyframe, a drag moves the selected ones or
//! draws a frame that selects those it covers (Ctrl: adds them), across lanes, a double-click adds
//! one, a right-click gives their curve and options. The wheel zooms around the mouse (Shift:
//! scrolls); over the header column, it goes through the lanes when they do not all fit.
//!
//! Keyframes are copied and pasted from a clip to another ([`crate::keys_clip`]).
//!
//! [`KeysView`] does not know what it edits: it is given a value ([`Timed::value`]) and how to find
//! its lanes, and returns the value changed.

use eframe::egui::{self, Align2, Color32, PointerButton, Pos2, Rect, Sense, Stroke, pos2, vec2};
use rveg_core::window::{Window, WindowKind};
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, Lerp, ParamSpec, ParamValue, Time, tr, trn};
use rveg_video::PanCrop;

use crate::timeline::{BG, CURSOR, DIM, HEADER_BG, LANE_A, TEXT, ruler_steps, snap_to_frame};
use crate::{icons, theme};

const RULER_H: f32 = 22.0;
const LANE_H: f32 = 34.0;
const BAR_H: f32 = 10.0;
/// Room at both ends of the clip in the lanes (px), so its first and last keys can be grabbed.
const PAD: f32 = 10.0;
/// Selected keyframes.
const SELECTED: Color32 = theme::ACCENT;

/// What a lane shows and changes. Keys are named by their instants.
pub trait Keys {
    fn keys(&self) -> Vec<(Time, Curve)>;
    /// A key at `t` that changes nothing.
    fn add(&mut self, t: Time);
    fn set_curve(&mut self, times: &[Time], curve: Curve);
    fn shift(&mut self, times: &[Time], by: Time);
    /// Without the keys at `times`; none left: a fixed value, the one at `local`.
    fn remove(&mut self, times: &[Time], local: Time);
    /// How much each key glides ([`Keyframe::glide`]), for what has a path; empty for the rest.
    fn glides(&self) -> Vec<(Time, f32)> {
        Vec::new()
    }
    fn set_glide(&mut self, _times: &[Time], _glide: f32) {}
    /// For what has a few values and nothing between them ([`Steps`]): the one of these keys.
    fn choose(&mut self, _times: &[Time], _step: u32) {}
}

/// So that a lane can borrow what it shows.
impl<K: Keys + ?Sized> Keys for &mut K {
    fn keys(&self) -> Vec<(Time, Curve)> {
        (**self).keys()
    }

    fn add(&mut self, t: Time) {
        (**self).add(t);
    }

    fn set_curve(&mut self, times: &[Time], curve: Curve) {
        (**self).set_curve(times, curve);
    }

    fn shift(&mut self, times: &[Time], by: Time) {
        (**self).shift(times, by);
    }

    fn remove(&mut self, times: &[Time], local: Time) {
        (**self).remove(times, local);
    }

    fn glides(&self) -> Vec<(Time, f32)> {
        (**self).glides()
    }

    fn set_glide(&mut self, times: &[Time], glide: f32) {
        (**self).set_glide(times, glide);
    }

    fn choose(&mut self, times: &[Time], step: u32) {
        (**self).choose(times, step);
    }
}

impl<T: Lerp> Keys for Envelope<T> {
    fn keys(&self) -> Vec<(Time, Curve)> {
        Envelope::keys(self).iter().map(|k| (k.time, k.curve)).collect()
    }

    fn add(&mut self, t: Time) {
        rveg_engine::edit::animate(self, t);
    }

    fn set_curve(&mut self, times: &[Time], curve: Curve) {
        for i in 0..Envelope::keys(self).len() {
            if times.contains(&Envelope::keys(self)[i].time) {
                Envelope::set_curve(self, i, curve);
            }
        }
    }

    fn shift(&mut self, times: &[Time], by: Time) {
        let (moved, others): (Vec<_>, Vec<_>) = Envelope::keys(self).iter().cloned().partition(|k| times.contains(&k.time));
        *self = Envelope::from_keys(others.into_iter().chain(moved.into_iter().map(|k| Keyframe { time: k.time + by, ..k }))).animated();
    }

    fn remove(&mut self, times: &[Time], local: Time) {
        let kept: Vec<_> = Envelope::keys(self).iter().filter(|k| !times.contains(&k.time)).cloned().collect();
        *self = if kept.is_empty() { Envelope::constant(self.value_at(local)) } else { Envelope::from_keys(kept).animated() };
    }
}

/// What is on or off, or chosen in a list: each value is held until the next key.
pub struct StepKeys<'a>(pub &'static ParamSpec, pub &'a mut ParamValue);

impl StepKeys<'_> {
    fn change(&mut self, f: impl FnOnce(&mut Envelope<f32>)) {
        let mut env = self.0.stepped(Some(self.1));
        f(&mut env);
        *self.1 = self.0.of_steps(env);
    }
}

impl Keys for StepKeys<'_> {
    fn keys(&self) -> Vec<(Time, Curve)> {
        Keys::keys(&self.0.stepped(Some(self.1)))
    }

    fn add(&mut self, t: Time) {
        self.change(|env| env.add(t));
    }

    fn set_curve(&mut self, _times: &[Time], _curve: Curve) {}

    fn shift(&mut self, times: &[Time], by: Time) {
        self.change(|env| env.shift(times, by));
    }

    fn remove(&mut self, times: &[Time], local: Time) {
        self.change(|env| Keys::remove(env, times, local));
    }

    fn choose(&mut self, times: &[Time], step: u32) {
        self.change(|env| {
            for t in times.iter().filter(|t| Envelope::keys(env).iter().any(|k| k.time == **t)).copied().collect::<Vec<_>>() {
                env.insert(Keyframe::new(t, step as f32, Curve::Hold));
            }
        });
    }
}

/// The frame: none of its keys when it is not animated ([`PanCrop::is_still`] says so, not the
/// envelope).
impl Keys for PanCrop {
    fn keys(&self) -> Vec<(Time, Curve)> {
        if self.is_still() { Vec::new() } else { Keys::keys(&self.frame) }
    }

    fn add(&mut self, t: Time) {
        self.add_key(t);
    }

    fn set_curve(&mut self, times: &[Time], curve: Curve) {
        Keys::set_curve(&mut self.frame, times, curve);
    }

    fn shift(&mut self, times: &[Time], by: Time) {
        self.frame.shift(times, by);
        self.frame = Envelope::from_keys(self.frame.keys().to_vec());
    }

    fn remove(&mut self, times: &[Time], local: Time) {
        let kept: Vec<_> = self.frame.keys().iter().filter(|k| !times.contains(&k.time)).cloned().collect();
        self.frame = if kept.is_empty() { Envelope::constant(self.keyed_at(local)) } else { Envelope::from_keys(kept) };
    }

    fn glides(&self) -> Vec<(Time, f32)> {
        if self.is_still() { Vec::new() } else { self.frame.keys().iter().map(|k| (k.time, k.glide)).collect() }
    }

    fn set_glide(&mut self, times: &[Time], glide: f32) {
        PanCrop::set_glide(self, times, glide);
    }
}

/// The window of a mask: its place and, for a free shape, its points with it.
pub struct WindowKeys<'a>(pub &'a mut Window);

impl WindowKeys<'_> {
    fn each(&mut self, f: impl Fn(&mut dyn Keys)) {
        f(&mut self.0.shape);
        if self.0.kind == WindowKind::Polygon {
            f(&mut self.0.path);
        }
    }
}

impl Keys for WindowKeys<'_> {
    fn keys(&self) -> Vec<(Time, Curve)> {
        let mut all = if self.0.shape.is_animated() { Keys::keys(&self.0.shape) } else { Vec::new() };
        if self.0.kind == WindowKind::Polygon && self.0.path.is_animated() {
            all.extend(Keys::keys(&self.0.path));
        }
        all.sort_by_key(|k| k.0);
        all.dedup_by_key(|k| k.0);
        all
    }

    fn add(&mut self, t: Time) {
        self.each(|k| k.add(t));
    }

    fn set_curve(&mut self, times: &[Time], curve: Curve) {
        self.each(|k| k.set_curve(times, curve));
    }

    fn shift(&mut self, times: &[Time], by: Time) {
        self.each(|k| if k.keys().iter().any(|(t, _)| times.contains(t)) { k.shift(times, by) });
    }

    fn remove(&mut self, times: &[Time], local: Time) {
        self.each(|k| if k.keys().iter().any(|(t, _)| times.contains(t)) { k.remove(times, local) });
    }
}

/// The values of what has nothing between two of them.
#[derive(Clone, Debug, Default)]
pub struct Steps {
    /// In the order of their places. None: a number, or what has no values to draw.
    pub names: Vec<String>,
    /// The first one says that it is off.
    pub off: bool,
}

/// One animated thing.
pub struct Lane<'a> {
    pub id: egui::Id,
    pub name: String,
    /// What it belongs to (an effect), above its name; may be empty.
    pub group: String,
    /// Its value, to draw; `None`: only its keys and their curves.
    pub level: Option<Envelope<f32>>,
    /// What this value stands for, when it is a place among a few.
    pub steps: Steps,
    pub keys: Box<dyn Keys + 'a>,
}

/// How to find the lanes of a value.
pub type Lanes<'a, D> = &'a dyn for<'b> Fn(&'b mut D) -> Vec<Lane<'b>>;

/// What is shown, and over which time.
pub struct Timed<'a, D> {
    /// The clip, the track…: another one starts from a whole view.
    pub owner: egui::Id,
    pub value: &'a D,
    pub lanes: Lanes<'a, D>,
    /// Width of the header column, and how many lanes are seen at once.
    pub head: f32,
    pub most: usize,
    pub length: Time,
    pub local: Time,
    pub rate: FrameRate,
    /// Of a sound: its keyframes go anywhere, not only on frames.
    pub free: bool,
    /// Over a clip, else over the whole project (a track, an output).
    pub clip: bool,
    /// Keyframes copied can be pasted here.
    pub paste: bool,
}

impl<D: Clone> Timed<'_, D> {
    /// The value with `f` done to its lanes.
    fn with(&self, from: &D, mut f: impl FnMut(&mut Lane)) -> D {
        let mut value = from.clone();
        (self.lanes)(&mut value).iter_mut().for_each(&mut f);
        value
    }
}

/// What the timeline asks for this frame.
pub struct Outcome<D> {
    pub value: Option<D>,
    /// The cursor (from the start of the clip).
    pub cursor: Option<Time>,
    /// The keys to copy.
    pub copy: Option<Picked>,
    /// Where to paste those copied, the first one there.
    pub paste: Option<Time>,
}

/// What the buttons under the timeline ask for.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Press {
    Delete,
    Copy,
    Paste,
}

/// Where the menu opened: a lane, the key under the mouse, the instant.
#[derive(Copy, Clone, Debug)]
pub struct Spot {
    pub lane: egui::Id,
    pub key: Option<Time>,
    pub time: Time,
}

/// Selected keys: their lanes and instants.
pub type Picked = Vec<(egui::Id, Time)>;

enum Drag<D> {
    /// The keys `picked` of `start` (the value when the drag began), `anchor` the instant of the one
    /// held, from instant `t0`.
    Keys { start: D, picked: Picked, anchor: Time, t0: Time },
    /// A frame drawn from `from` that selects the keys it covers, besides those `before`.
    Marquee { from: Pos2, before: Picked },
    /// The cursor, along the ruler.
    Scrub,
    /// The scroll bar's thumb, grabbed `grab` px from its left.
    Thumb { grab: f32 },
}

/// The view (zoom, scrolling), the selection and the drag in progress.
pub struct KeysView<D> {
    owner: Option<egui::Id>,
    /// Pixels per second; `None`: the whole clip.
    px_per_sec: Option<f32>,
    /// The first instant shown (s from the clip's start).
    scroll: f64,
    /// The cursor last seen (local): when it moves out of sight, the view follows it.
    seen: Time,
    /// The zoom that shows the whole clip, as last laid out.
    fit: f32,
    drag: Option<Drag<D>>,
    selected: Picked,
    /// What [`KeysView::choose`] was asked for.
    chosen: Option<(egui::Id, Picked)>,
    menu_at: Option<Spot>,
    /// Where its panel is: a click outside it lets go of the selected keys.
    panel: Rect,
    /// When it was last drawn.
    drawn_at: Option<std::time::Instant>,
    /// Automated captures: every key selected, zoomed in by this factor, at the next drawing.
    pub capture: (bool, f32),
}

impl<D> Default for KeysView<D> {
    fn default() -> Self {
        KeysView { owner: None, px_per_sec: None, scroll: 0.0, seen: Time::ZERO, fit: 0.0, drag: None, selected: Vec::new(), chosen: None, menu_at: None, panel: Rect::NOTHING, drawn_at: None, capture: (false, 1.0) }
    }
}

/// "Copy this keyframe", or the `n` selected.
fn copy_label(n: usize) -> String {
    if n == 1 { tr!("Copy this keyframe").to_owned() } else { trn!("Copy the {n} selected keyframe", "Copy the {n} selected keyframes", n) }
}

/// "Delete this keyframe", or the `n` selected.
pub fn delete_label(n: usize) -> String {
    if n == 1 { tr!("Delete this keyframe").to_owned() } else { trn!("Delete the {n} selected keyframe", "Delete the {n} selected keyframes", n) }
}

fn zoom_out_label(clip: bool) -> &'static str {
    if clip { tr!("Zoom to see the whole clip") } else { tr!("Zoom to see the whole project") }
}

/// The instants of `picked` on the lane `id`.
fn on(picked: &Picked, id: egui::Id) -> Vec<Time> {
    picked.iter().filter(|(lane, _)| *lane == id).map(|(_, t)| *t).collect()
}

/// Where the value of a lane is at each instant (y on screen).
type Level<'a> = Box<dyn Fn(Time) -> f32 + 'a>;

/// What a lane shows, read once.
struct Row {
    id: egui::Id,
    name: String,
    group: String,
    level: Option<Envelope<f32>>,
    steps: Steps,
    keys: Vec<(Time, Curve)>,
    glides: Vec<(Time, f32)>,
}

impl<D: Clone> KeysView<D> {
    /// The height it takes with `lanes` lanes.
    pub fn height(lanes: usize, most: usize) -> f32 {
        RULER_H + LANE_H * lanes.clamp(1, most) as f32 + BAR_H
    }

    /// A click outside the panel of `ui` (not in one of its menus) lets go of the selected keys.
    pub fn let_go(&mut self, ui: &egui::Ui) {
        let pressed = ui.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten());
        if pressed.is_some_and(|p| !self.panel.contains(p)) && !egui::Popup::is_any_open(ui.ctx()) {
            self.selected.clear();
        }
        self.panel = ui.max_rect();
    }

    /// Whether keyframes are selected.
    pub fn any_selected(&self) -> bool {
        !self.selected.is_empty()
    }

    pub fn select_none(&mut self) {
        self.selected.clear();
    }

    /// The value without the selected keys, which are let go. `None`: no key selected for `owner`,
    /// or the timeline is no longer shown.
    pub fn delete_selected(&mut self, owner: egui::Id, value: &D, lanes: Lanes<D>, local: Time) -> Option<D> {
        let shown = self.drawn_at.is_some_and(|t| t.elapsed().as_secs_f32() < 0.5);
        if !shown || self.owner != Some(owner) || self.selected.is_empty() {
            return None;
        }
        Some(without(value, lanes, &std::mem::take(&mut self.selected), local))
    }

    /// The keys selected for `owner`; none if the timeline is no longer shown.
    pub fn picked(&self, owner: egui::Id) -> &[(egui::Id, Time)] {
        let shown = self.drawn_at.is_some_and(|t| t.elapsed().as_secs_f32() < 0.5);
        if shown && self.owner == Some(owner) { &self.selected } else { &[] }
    }

    /// Selects these keys the next time `owner` is shown.
    pub fn choose(&mut self, owner: egui::Id, picked: Picked) {
        self.chosen = Some((owner, picked));
    }

    /// The instants of the keys selected for `owner`.
    pub fn selected(&self, owner: egui::Id) -> Vec<Time> {
        if self.owner == Some(owner) { self.selected.iter().map(|(_, t)| *t).collect() } else { Vec::new() }
    }

    /// Zooms by `factor` around instant `around` (s from the clip's start).
    fn zoom_by(&mut self, factor: f32, around: f64) {
        if self.fit <= 0.0 {
            return;
        }
        let pps = self.px_per_sec.unwrap_or(self.fit);
        let new = (pps * factor).max(self.fit);
        self.scroll = (around - (around - self.scroll) * pps as f64 / new as f64).max(0.0);
        self.px_per_sec = (new > self.fit * 1.0001).then_some(new);
    }

    /// The buttons after those of the panel, together: on a narrow panel they go to a second row as
    /// one group. `here`: what the third one deletes when no key is selected (the keys at the
    /// cursor), `None` if there is nothing. `paste`: keyframes copied can be pasted.
    pub fn buttons(&mut self, ui: &mut egui::Ui, local: Time, clip: bool, here: Option<&str>, paste: bool) -> Option<Press> {
        const GAP: f32 = 8.0;
        let width = 6.0 * 24.0 + GAP + 2.0 * 6.0;
        if ui.available_size_before_wrap().x < width {
            ui.end_row();
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let tip = match self.selected.len() {
                0 => here.unwrap_or(tr!("Click a keyframe first, or draw a frame around several")).to_owned(),
                n => format!("{}\n{}", delete_label(n), tr!("Or press Delete")),
            };
            let mut press = None;
            if theme::tool(ui, icons::COPY, tr!("Copy the selected keyframes (Ctrl+C), or all of them if none is selected")).clicked() {
                press = Some(Press::Copy);
            }
            let hint = format!("{}\n{}", tr!("Paste the keyframes copied (Ctrl+V)"), tr!("All those of a clip, on another one: at the same times from its start. Otherwise, the first one at the cursor."));
            if theme::tool_if(ui, paste, icons::PASTE, false, hint).clicked() {
                press = Some(Press::Paste);
            }
            if theme::tool_if(ui, here.is_some() || !self.selected.is_empty(), icons::TRASH, false, tip).clicked() {
                press = Some(Press::Delete);
            }
            ui.add_space(GAP);
            if theme::tool(ui, icons::MINUS, tr!("Zoom out")).clicked() {
                self.zoom_by(1.0 / 1.6, local.seconds());
            }
            if theme::tool(ui, icons::PLUS, tr!("Zoom in")).clicked() {
                self.zoom_by(1.6, local.seconds());
            }
            if theme::tool_if(ui, self.px_per_sec.is_some(), icons::WHOLE, false, zoom_out_label(clip)).clicked() {
                self.px_per_sec = None;
            }
            press
        })
        .inner
    }

    /// Draws the lanes and follows the mouse. `extra`: what the panel adds to the menu of a key
    /// (before "Delete") and of a lane (at the end).
    pub fn show(&mut self, ui: &mut egui::Ui, of: &Timed<D>, extra: &mut dyn FnMut(&mut egui::Ui, Spot, &mut Outcome<D>)) -> Outcome<D> {
        let mut out = Outcome { value: None, cursor: None, copy: None, paste: None };
        self.drawn_at = Some(std::time::Instant::now());
        let (rate, local) = (of.rate, of.local);
        let rows: Vec<Row> = {
            let mut value = of.value.clone();
            let lanes = (of.lanes)(&mut value);
            lanes.into_iter().map(|l| Row { id: l.id, keys: l.keys.keys(), glides: l.keys.glides(), name: l.name, group: l.group, level: l.level, steps: l.steps }).collect()
        };
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), Self::height(rows.len(), of.most)), Sense::hover());
        let ruler = Rect::from_min_max(pos2(area.left() + of.head, area.top()), pos2(area.right(), area.top() + RULER_H));
        let mut lanes = Rect::from_min_max(pos2(ruler.left(), ruler.bottom()), pos2(area.right(), area.bottom() - BAR_H));
        let bar = Rect::from_min_max(pos2(ruler.left(), lanes.bottom()), area.max);
        let head = Rect::from_min_max(area.min, pos2(ruler.left(), lanes.bottom()));
        let len = of.length.seconds().max(1e-6);
        let tolerance = rate.frame_duration().scale(0.5);

        // ---- The view: zoom and scrolling ----
        let chosen = self.chosen.take();
        if self.owner != Some(of.owner) {
            let capture = self.capture;
            *self = KeysView { owner: Some(of.owner), seen: local, panel: self.panel, drawn_at: self.drawn_at, capture, ..KeysView::default() };
        }
        if let Some((_, picked)) = chosen.filter(|c| c.0 == of.owner) {
            self.selected = picked;
        }
        self.selected.retain(|(id, t)| rows.iter().any(|r| r.id == *id && r.keys.iter().any(|k| k.0 == *t)));
        // The lanes that do not fit are reached with a scroll bar on their right.
        let mut top = lanes.top();
        if rows.len() > of.most {
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(head.left_bottom() - vec2(0.0, lanes.height()), lanes.max)).id_salt(("keys lanes", of.owner)));
            let over_lanes = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| lanes.contains(p));
            let tall = egui::ScrollArea::vertical().auto_shrink(false).scroll_source(egui::scroll_area::ScrollSource { mouse_wheel: !over_lanes, ..egui::scroll_area::ScrollSource::SCROLL_BAR });
            top = tall.show(&mut inner, |ui| ui.allocate_exact_size(vec2(10.0, LANE_H * rows.len() as f32), Sense::hover()).0.top()).inner;
            lanes.max.x -= 12.0;
        }
        let inner = (lanes.width() - 2.0 * PAD).max(20.0);
        let fit = inner / len as f32;
        self.fit = fit;
        if self.capture != (false, 1.0) {
            if self.capture.0 {
                self.selected = rows.iter().flat_map(|r| r.keys.iter().map(|k| (r.id, k.0))).collect();
            }
            // As the + button: around the cursor.
            (self.px_per_sec, self.scroll) = (None, 0.0);
            self.zoom_by(self.capture.1, local.seconds());
            self.capture = (false, 1.0);
        }
        let most = (rate.fps() as f32 * 60.0).max(fit);
        let mut pps = self.px_per_sec.unwrap_or(fit).clamp(fit, most);
        let mut scroll = self.scroll;
        let wheel_here = |p: &Pos2| area.contains(*p) && (rows.len() <= of.most || !head.contains(*p));
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| wheel_here(p) && ui.rect_contains_pointer(area)) {
            let (delta, pinch, shift) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift));
            let along = delta.x + if shift { delta.y } else { 0.0 };
            let factor = pinch * if shift { 1.0 } else { 1.0015f32.powf(delta.y) };
            if factor != 1.0 {
                let around = scroll + ((p.x - lanes.left() - PAD) / pps) as f64;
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
        if local != self.seen && !matches!(self.drag, Some(Drag::Thumb { .. })) {
            let t = local.seconds();
            if t < scroll || t > scroll + span {
                scroll = t - span * 0.1;
            }
        }
        self.seen = local;
        scroll = scroll.clamp(0.0, (len - span).max(0.0));
        self.scroll = scroll;
        self.px_per_sec = (pps > fit * 1.0001).then_some(pps);
        let x_of = |t: f64| lanes.left() + PAD + ((t - scroll) * pps as f64) as f32;
        let t_of = |x: f32| Time::from_seconds((scroll + ((x - lanes.left() - PAD) / pps) as f64).clamp(0.0, len));
        let snap = |t: Time| if of.free { t } else { snap_to_frame(t, rate) }.min(of.length);

        let painter = ui.painter_at(area);
        painter.rect_filled(Rect::from_min_max(area.min, lanes.max), 0.0, BG);
        painter.rect_filled(bar, 0.0, BG);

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

        // ---- Lanes ----
        let lp = painter.with_clip_rect(lanes);
        let hp = painter.with_clip_rect(Rect::from_min_max(pos2(head.left(), lanes.top()), head.max));
        painter.rect_filled(head, 0.0, HEADER_BG);
        let (start, end) = (x_of(0.0), x_of(len));
        let lane_of = |i: usize| Rect::from_min_size(pos2(lanes.left(), top + LANE_H * i as f32), vec2(lanes.width(), LANE_H));
        let row_at = |y: f32| (0..rows.len()).find(|i| lane_of(*i).y_range().contains(y));
        // Where a value is in its lane: a key of a number is drawn on its line.
        let levels: Vec<Option<Level>> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let env = r.level.as_ref().filter(|_| r.steps.names.is_empty())?;
                let (lo, hi) = Envelope::keys(env).iter().fold((f32::MAX, f32::MIN), |(lo, hi), k| (lo.min(k.value), hi.max(k.value)));
                let lane = lane_of(i);
                let level = move |t: Time| if hi - lo < 1e-6 { lane.center().y } else { egui::lerp(lane.bottom() - 9.0..=lane.top() + 9.0, ((env.value_at(t) - lo) / (hi - lo)).clamp(0.0, 1.0)) };
                Some(Box::new(level) as Level)
            })
            .collect();
        let y_of = |row: usize, t: Time| levels[row].as_ref().map_or(lane_of(row).center().y, |f| f(t));
        let lanes_resp = ui.interact(lanes, ui.scope_id().with(("keys lanes", of.owner)), Sense::click_and_drag());
        let key_at = |h: Pos2| {
            let row = row_at(h.y)?;
            let near = |t: Time| (h.x - x_of(t.seconds())).abs();
            let key = rows[row].keys.iter().map(|k| k.0).filter(|t| near(*t) < 9.0).min_by(|a, b| near(*a).total_cmp(&near(*b)))?;
            Some((row, key))
        };
        let hovered = lanes_resp.hover_pos().and_then(key_at);
        for (i, row) in rows.iter().enumerate() {
            let lane = lane_of(i);
            if !lane.intersects(lanes) {
                continue;
            }
            lp.rect_filled(lane, 0.0, LANE_A);
            // Outside the clip.
            lp.rect_filled(Rect::from_min_max(lane.min, pos2(start, lane.bottom())), 0.0, BG);
            lp.rect_filled(Rect::from_min_max(pos2(end, lane.top()), lane.max), 0.0, BG);
            if i > 0 {
                painter.with_clip_rect(Rect::from_min_max(pos2(area.left(), lanes.top()), lanes.max)).hline(area.left()..=lanes.right(), lane.top(), Stroke::new(1.0, BG));
            }
            let keys = &row.keys;
            let y = lane.center().y;
            let line = theme::FAINT;
            if let Some(level) = &levels[i] {
                let points = ((end.min(lanes.right()) - start.max(lanes.left())).max(1.0) / 2.0) as usize;
                let from = start.max(lanes.left());
                let mut xs: Vec<f32> = (0..=points).map(|k| from + 2.0 * k as f32).chain(keys.iter().map(|k| x_of(k.0.seconds())).filter(|x| *x > start && *x < end)).collect();
                xs.sort_by(f32::total_cmp);
                let curve = xs.into_iter().map(|x| pos2(x, level(Time::from_seconds(scroll + ((x - lanes.left() - PAD) / pps) as f64)))).collect();
                lp.add(egui::Shape::line(curve, Stroke::new(1.5, theme::faded(theme::ACCENT, 0.75))));
            } else if let Some(env) = row.level.as_ref().filter(|_| !row.steps.names.is_empty()) {
                // A block for each value, with its name.
                let xs = keys.iter().map(|k| x_of(k.0.seconds()).clamp(start, end));
                let begins: Vec<f32> = std::iter::once(start).chain(xs).chain([end]).collect();
                for (n, w) in begins.windows(2).enumerate().filter(|(_, w)| w[1] - w[0] > 0.5 && w[1] > lanes.left() && w[0] < lanes.right()) {
                    // Before the first key, what it will be.
                    let v = Envelope::keys(env)[n.saturating_sub(1).min(keys.len() - 1)].value.round().max(0.0) as usize;
                    let block = Rect::from_min_max(pos2(w[0], lane.top() + 8.0), pos2(w[1], lane.bottom() - 8.0));
                    let on = !(row.steps.off && v == 0);
                    if on {
                        lp.rect_filled(block, 0.0, theme::faded(theme::ACCENT, 0.28));
                    } else {
                        lp.hline(block.x_range(), y, Stroke::new(1.0, line.gamma_multiply(0.6)));
                    }
                    let Some(name) = row.steps.names.get(v) else { continue };
                    // Beside its key, in sight.
                    let from = block.left().max(lanes.left()) + 10.0;
                    let label = theme::cut(&lp, name, theme::font(theme::TINY), if on { TEXT } else { DIM }, (block.right().min(lanes.right()) - from - 8.0).max(0.0));
                    if block.right() - from > 22.0 {
                        if !on {
                            lp.rect_filled(Rect::from_min_size(pos2(from - 3.0, y - 6.0), vec2(label.size().x + 6.0, 12.0)), 0.0, LANE_A);
                        }
                        lp.galley(pos2(from, y - label.size().y / 2.0), label, TEXT);
                    }
                }
            } else {
                // What is held before the first key and after the last.
                let ends = [keys.first().map(|a| (start, x_of(a.0.seconds()))), keys.last().map(|b| (x_of(b.0.seconds()), end))];
                for (a, b) in if keys.is_empty() { vec![(start, end)] } else { ends.into_iter().flatten().collect() } {
                    lp.line_segment([pos2(a, y), pos2(b, y)], Stroke::new(1.0, line.gamma_multiply(0.6)));
                }
                for w in keys.windows(2) {
                    let (a, b) = (x_of(w[0].0.seconds()), x_of(w[1].0.seconds()));
                    lp.line_segment([pos2(a, y), pos2(b, y)], Stroke::new(2.0, line));
                    let label = lp.layout_no_wrap(w[0].1.label().to_owned(), theme::font(theme::TINY), DIM);
                    if label.size().x + 24.0 < b - a {
                        lp.galley(pos2((a + b - label.size().x) / 2.0, lane.top() + 2.0), label, DIM);
                    }
                }
            }
            // Smaller where they are many (a move on the beat, a hand-held camera).
            let gap = match keys.as_slice() {
                [a, .., b] => (x_of(b.0.seconds()) - x_of(a.0.seconds())) / (keys.len() - 1) as f32,
                _ => f32::MAX,
            };
            let size = (gap * 0.45).clamp(3.0, if levels[i].is_some() { 6.0 } else { 7.0 });
            for (t, _) in keys {
                let p = pos2(x_of(t.seconds()), y_of(i, *t));
                let here = (*t - local).0.abs() <= tolerance.0;
                let chosen = self.selected.contains(&(row.id, *t));
                let hot = hovered == Some((i, *t));
                let r = if hot { size + 2.0 } else { size };
                let c = if chosen { SELECTED } else if here { CURSOR } else if hot { theme::BRIGHT } else { theme::TEXT };
                let edge = if chosen && here { Stroke::new(2.0, CURSOR) } else if chosen { Stroke::new(1.5, Color32::WHITE) } else { Stroke::new(1.0, Color32::BLACK) };
                // Round where the path is.
                if row.glides.iter().any(|(at, glide)| at == t && *glide > 0.0) {
                    lp.circle(p, r * 0.86, c, edge);
                } else {
                    lp.add(egui::Shape::convex_polygon(vec![p + vec2(0.0, -r), p + vec2(r, 0.0), p + vec2(0.0, r), p + vec2(-r, 0.0)], c, edge));
                }
            }

            // ---- Its header ----
            let chosen = on(&self.selected, row.id).len();
            let count = if chosen == 0 { format!("{} {}", icons::KEY, keys.len()) } else { format!("{chosen}/{}", keys.len()) };
            let count = hp.layout_no_wrap(count, theme::font(theme::TINY), if chosen == 0 { DIM } else { SELECTED });
            let room = of.head - 18.0 - count.size().x;
            hp.galley(pos2(head.right() - 6.0 - count.size().x, y - count.size().y / 2.0), count, DIM);
            let name = theme::cut(&hp, &row.name, theme::font(12.0), TEXT, room);
            let h = name.size().y;
            if row.group.is_empty() {
                hp.galley(pos2(head.left() + 8.0, y - h / 2.0), name, TEXT);
            } else {
                let group = theme::cut(&hp, &row.group, theme::font(theme::TINY), DIM, room);
                hp.galley(pos2(head.left() + 8.0, y - 0.5 - group.size().y), group, DIM);
                hp.galley(pos2(head.left() + 8.0, y - 0.5), name, TEXT);
                let place = Rect::from_min_max(pos2(head.left(), lane.top()), pos2(head.right(), lane.bottom())).intersect(head);
                ui.interact(place, ui.scope_id().with(("keys head", row.id)), Sense::hover()).on_hover_text(format!("{} · {}", row.group, row.name));
            }
        }
        painter.hline(head.x_range(), ruler.bottom(), Stroke::new(1.0, BG));
        painter.text(pos2(head.left() + 8.0, ruler.center().y), Align2::LEFT_CENTER, rate.timecode(local), theme::digits(12.0), CURSOR);

        // ---- Cursor ----
        let ruler_resp = ui.interact(ruler, ui.scope_id().with(("keys ruler", of.owner)), Sense::click_and_drag());
        let cx = x_of(local.seconds());
        let hot = ruler_resp.hovered() || matches!(self.drag, Some(Drag::Scrub));
        if cx >= lanes.left() && cx <= lanes.right() {
            theme::playhead(&painter, cx, (ruler.top()..=lanes.bottom()).into(), hot, None);
        }

        // ---- Scroll bar ----
        painter.rect_filled(bar, 0.0, theme::FIELD);
        // Zoomed in (not the whole clip, up to the rounding of `fit`).
        if pps > fit * 1.0001 {
            let w = ((span / len) as f32 * bar.width()).max(24.0).min(bar.width());
            let x = bar.left() + (scroll / (len - span)) as f32 * (bar.width() - w);
            let thumb = Rect::from_min_max(pos2(x, bar.top() + 2.0), pos2(x + w, bar.bottom() - 2.0));
            let bar_resp = ui.interact(bar, ui.scope_id().with(("keys bar", of.owner)), Sense::click_and_drag());
            let grabbed = matches!(self.drag, Some(Drag::Thumb { .. }));
            painter.rect_filled(thumb, 3.0, if grabbed || bar_resp.hovered() { theme::DIM } else { theme::FAINT });
            let place = |left: f32| ((left - bar.left()) / (bar.width() - w).max(1.0)).clamp(0.0, 1.0) as f64 * (len - span);
            crate::grip::point(&bar_resp);
            if bar_resp.drag_started_by(PointerButton::Primary) {
                if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                    self.drag = Some(Drag::Thumb { grab: if thumb.contains(p) { p.x - x } else { w / 2.0 } });
                }
            }
            if let (Some(Drag::Thumb { grab }), Some(p)) = (&self.drag, bar_resp.interact_pointer_pos().filter(|_| bar_resp.dragged())) {
                self.scroll = place(p.x - grab);
                ui.ctx().request_repaint();
            } else if bar_resp.clicked() {
                if let Some(p) = bar_resp.interact_pointer_pos() {
                    self.scroll = place(p.x - w / 2.0);
                }
            }
            if bar_resp.drag_stopped() {
                self.drag = None;
            }
        }

        // ---- Ruler: the cursor ----
        crate::grip::point(&ruler_resp);
        if ruler_resp.clicked() || ruler_resp.dragged_by(PointerButton::Primary) {
            if let Some(p) = ruler_resp.interact_pointer_pos() {
                out.cursor = Some(t_of(p.x));
                self.drag = Some(Drag::Scrub);
            }
        }
        if ruler_resp.drag_stopped() || ruler_resp.clicked() {
            self.drag = None;
        }

        // ---- Lanes: select, move, add ----
        let ctrl = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
        if crate::grip::pressed(&lanes_resp).and_then(key_at).is_some() {
            crate::grip::point(&lanes_resp);
        }
        if lanes_resp.drag_started_by(PointerButton::Primary) {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(lanes.center());
            // Where the button was pressed: a quick mouse is already far from the key.
            self.drag = Some(match key_at(origin) {
                // A key: it and the others selected move together.
                Some((row, t)) => {
                    let key = (rows[row].id, t);
                    if !self.selected.contains(&key) {
                        if !ctrl {
                            self.selected.clear();
                        }
                        self.selected.push(key);
                    }
                    Drag::Keys { start: of.value.clone(), picked: self.selected.clone(), anchor: t, t0: t_of(origin.x) }
                }
                // Elsewhere: a frame that selects the keys it covers (Ctrl: adds them).
                None => Drag::Marquee { from: origin, before: if ctrl { self.selected.clone() } else { Vec::new() } },
            });
        }
        if let (true, Some(p)) = (lanes_resp.dragged_by(PointerButton::Primary), lanes_resp.interact_pointer_pos()) {
            match &self.drag {
                Some(Drag::Keys { start, picked, anchor, t0 }) => {
                    // The keys keep their gaps, inside the clip; the cursor follows the one held.
                    let lo = picked.iter().map(|k| k.1).min().unwrap_or(Time::ZERO).min(*anchor);
                    let hi = picked.iter().map(|k| k.1).max().unwrap_or(Time::ZERO).max(*anchor);
                    let by = t_of(p.x) - *t0;
                    let shift = if by == Time::ZERO { by } else { snap(*anchor + by) - *anchor };
                    let shift = shift.max((Time::ZERO - lo).min(Time::ZERO)).min((of.length - hi).max(Time::ZERO));
                    out.value = Some(of.with(start, |lane| {
                        let times = on(picked, lane.id);
                        if !times.is_empty() {
                            lane.keys.shift(&times, shift);
                        }
                    }));
                    self.selected = picked.iter().map(|(id, t)| (*id, *t + shift)).collect();
                    out.cursor = Some(*anchor + shift);
                }
                Some(Drag::Marquee { from, before }) => {
                    let inside = |y: f32| y.min(lanes.bottom() - 1.0).max(lanes.top() + 1.0);
                    let frame = Rect::from_two_pos(pos2(from.x, inside(from.y)), pos2(p.x, inside(p.y)));
                    let mut chosen = before.clone();
                    for (_, row) in rows.iter().enumerate().filter(|(i, _)| lane_of(*i).y_range().intersects(frame.y_range())) {
                        for (t, _) in &row.keys {
                            let x = x_of(t.seconds());
                            if x >= frame.left() - 3.0 && x <= frame.right() + 3.0 && !chosen.contains(&(row.id, *t)) {
                                chosen.push((row.id, *t));
                            }
                        }
                    }
                    self.selected = chosen;
                    lp.rect_filled(frame, 0.0, SELECTED.gamma_multiply(0.15));
                    lp.rect_stroke(frame, 0.0, Stroke::new(1.0, SELECTED), egui::StrokeKind::Inside);
                }
                _ => {}
            }
        }
        if lanes_resp.clicked() {
            if let Some(p) = lanes_resp.interact_pointer_pos() {
                match hovered {
                    Some((row, t)) => {
                        let key = (rows[row].id, t);
                        if !ctrl {
                            self.selected = vec![key];
                            out.cursor = Some(t);
                        } else if let Some(at) = self.selected.iter().position(|s| *s == key) {
                            self.selected.remove(at);
                        } else {
                            self.selected.push(key);
                        }
                    }
                    None => {
                        if !ctrl {
                            self.selected.clear();
                        }
                        out.cursor = Some(t_of(p.x));
                    }
                }
            }
        }
        let add = |id: egui::Id, t: Time| of.with(of.value, |lane| if lane.id == id { lane.keys.add(t) });
        if lanes_resp.double_clicked() && hovered.is_none() {
            if let Some((p, row)) = lanes_resp.interact_pointer_pos().and_then(|p| Some((p, row_at(p.y)?))) {
                let t = snap(t_of(p.x));
                out.value = Some(add(rows[row].id, t));
                out.cursor = Some(t);
                self.selected = vec![(rows[row].id, t)];
            }
        }
        if lanes_resp.drag_stopped() {
            self.drag = None;
        }
        match hovered {
            Some((_, t)) => {
                lanes_resp.clone().on_hover_text(tr!("Keyframe {time} — drag to move it, right-click for the curve", time = rate.timecode(t)));
            }
            None if self.drag.is_none() => {
                lanes_resp.clone().on_hover_text(tr!("Click: the cursor · drag: select keyframes (Ctrl: add) · double-click: a keyframe · right-click: options · wheel: zoom (Shift: scroll)"));
            }
            None => {}
        }

        // ---- Right-click: the selected keyframes', a keyframe's or the lane's options ----
        if lanes_resp.secondary_clicked() {
            if let Some((p, row)) = lanes_resp.interact_pointer_pos().and_then(|p| Some((p, row_at(p.y)?))) {
                let id = rows[row].id;
                let key = hovered.map(|h| h.1);
                if let Some(t) = key.filter(|t| !self.selected.contains(&(id, *t))) {
                    self.selected = vec![(id, t)];
                }
                self.menu_at = Some(Spot { lane: id, key, time: snap(t_of(p.x)) });
            }
        }
        let Some(spot) = self.menu_at.filter(|s| rows.iter().any(|r| r.id == s.lane)) else { return out };
        lanes_resp.context_menu(|ui| match spot.key {
            Some(t) => {
                let picked = if self.selected.is_empty() { vec![(spot.lane, t)] } else { self.selected.clone() };
                if picked.len() > 1 {
                    ui.label(theme::note(trn!("{n} keyframe selected", "{n} keyframes selected", picked.len())));
                } else {
                    ui.label(theme::note(tr!("Keyframe {time}", time = rate.timecode(t))));
                    if ui.button(tr!("Go to this keyframe")).clicked() {
                        out.cursor = Some(t);
                        ui.close();
                    }
                }
                ui.separator();
                // The curve toward the next key, for each one selected; what is on or chosen has none, but values.
                let curves: Vec<Curve> = rows.iter().filter(|r| r.steps.names.is_empty()).flat_map(|r| r.keys.iter().filter(|k| picked.contains(&(r.id, k.0))).map(|k| k.1)).collect();
                for c in Curve::ALL.into_iter().filter(|_| !curves.is_empty()) {
                    if ui.selectable_label(curves.iter().all(|k| *k == c), c.label()).clicked() {
                        out.value = Some(of.with(of.value, |lane| lane.keys.set_curve(&on(&picked, lane.id), c)));
                        ui.close();
                    }
                }
                if let (Some(row), true) = (rows.iter().find(|r| r.id == spot.lane && !r.steps.names.is_empty()), picked.iter().all(|k| k.0 == spot.lane)) {
                    let held: Vec<f32> = row.level.iter().flat_map(|env| picked.iter().map(|k| env.held_at(k.1))).collect();
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for (k, name) in row.steps.names.iter().enumerate() {
                            if ui.selectable_label(held.iter().all(|v| *v == k as f32), name).clicked() {
                                out.value = Some(of.with(of.value, |lane| lane.keys.choose(&on(&picked, lane.id), k as u32)));
                                ui.close();
                            }
                        }
                    });
                }
                ui.separator();
                let glide = rows.iter().flat_map(|r| r.glides.iter().filter(|k| picked.contains(&(r.id, k.0))).map(|k| k.1)).reduce(f32::max);
                if let Some(glide) = glide {
                    if let Some(glide) = crate::path_ui::glide_slider(ui, glide) {
                        out.value = Some(of.with(of.value, |lane| lane.keys.set_glide(&on(&picked, lane.id), glide)));
                    }
                    ui.separator();
                }
                if ui.button(theme::entry(&format!("{}\tCtrl+C", copy_label(picked.len())))).clicked() {
                    out.copy = Some(picked.clone());
                    ui.close();
                }
                if of.paste && ui.button(tr!("Paste the keyframes here")).clicked() {
                    out.paste = Some(t);
                    ui.close();
                }
                if picked.len() == 1 {
                    extra(ui, spot, &mut out);
                }
                if ui.button(delete_label(picked.len())).clicked() {
                    out.value = Some(without(of.value, of.lanes, &picked, local));
                    self.selected.clear();
                    ui.close();
                }
            }
            None => {
                ui.label(theme::note(rate.timecode(spot.time)));
                if ui.button(tr!("Add a keyframe here")).clicked() {
                    out.value = Some(add(spot.lane, spot.time));
                    out.cursor = Some(spot.time);
                    ui.close();
                }
                ui.separator();
                let all: Picked = rows.iter().flat_map(|r| r.keys.iter().map(|k| (r.id, k.0))).collect();
                if ui.add_enabled(!all.is_empty(), egui::Button::new(tr!("Copy all the keyframes"))).clicked() {
                    out.copy = Some(all.clone());
                    ui.close();
                }
                if ui.add_enabled(of.paste, egui::Button::new(tr!("Paste the keyframes here"))).clicked() {
                    out.paste = Some(spot.time);
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(all.len() > 1, egui::Button::new(tr!("Select all keyframes"))).clicked() {
                    self.selected = all;
                    ui.close();
                }
                if !self.selected.is_empty() && ui.button(delete_label(self.selected.len())).clicked() {
                    out.value = Some(without(of.value, of.lanes, &self.selected, local));
                    self.selected.clear();
                    ui.close();
                }
                if ui.add_enabled(self.px_per_sec.is_some(), egui::Button::new(zoom_out_label(of.clip))).clicked() {
                    self.px_per_sec = None;
                    ui.close();
                }
                extra(ui, spot, &mut out);
            }
        });
        out
    }
}

/// `value` without the keys `picked`; a lane left without any keeps its value at `local`.
pub fn without<D: Clone>(value: &D, lanes: Lanes<D>, picked: &[(egui::Id, Time)], local: Time) -> D {
    let mut value = value.clone();
    for lane in &mut lanes(&mut value) {
        let times: Vec<Time> = picked.iter().filter(|(id, _)| *id == lane.id).map(|(_, t)| *t).collect();
        if !times.is_empty() {
            lane.keys.remove(&times, local);
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_video::CropRect;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn times(k: &dyn Keys) -> Vec<f64> {
        k.keys().iter().map(|k| k.0.seconds()).collect()
    }

    #[test]
    fn deleting_keyframes_keeps_the_others_or_the_frame_at_the_cursor() {
        let r = |zoom: f64| CropRect::full(100, 50).zoom(zoom);
        let pc = PanCrop::new(Envelope::from_keys([Keyframe::new(s(0.0), r(1.0), Curve::Linear), Keyframe::new(s(1.0), r(2.0), Curve::Linear), Keyframe::new(s(2.0), r(4.0), Curve::Smooth)]));
        let mut two = pc.clone();
        Keys::remove(&mut two, &[s(1.0)], s(0.5));
        assert_eq!(times(&two), [0.0, 2.0]);
        let mut none = pc.clone();
        Keys::remove(&mut none, &[s(0.0), s(1.0), s(2.0)], s(0.5));
        assert!(none.frame.is_constant());
        assert_eq!(none.frame.value_at(Time::ZERO), pc.keyed_at(s(0.5)));
        // Not animated: no keyframe to show.
        none.set_still(true, Time::ZERO);
        assert!(Keys::keys(&none).is_empty());
    }

    #[test]
    fn keyframes_of_a_setting_move_and_go() {
        let mut e = Envelope::from_keys([(0.0, 1.0), (1.0, 2.0), (3.0, 5.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Linear)));
        e.shift(&[s(1.0), s(3.0)], s(0.5));
        assert_eq!(times(&e), [0.0, 1.5, 3.5]);
        Keys::set_curve(&mut e, &[s(1.5)], Curve::Hold);
        assert_eq!(Envelope::keys(&e).iter().map(|k| k.curve).collect::<Vec<_>>(), [Curve::Linear, Curve::Hold, Curve::Linear]);
        // One left: still a keyframe. None: the value at the cursor.
        Keys::remove(&mut e, &[s(0.0), s(3.5)], s(0.0));
        assert!(e.is_animated() && e.is_constant());
        let mut fixed = Envelope::from_keys([(0.0, 1.0), (2.0, 3.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Linear)));
        Keys::remove(&mut fixed, &[s(0.0), s(2.0)], s(1.0));
        assert!(!fixed.is_animated() && fixed.value_at(s(9.0)) == 2.0);
    }

    #[test]
    fn the_points_of_a_free_shape_go_with_its_place() {
        let mut w = Window::new(WindowKind::Polygon);
        assert!(WindowKeys(&mut w).keys().is_empty());
        WindowKeys(&mut w).add(Time::ZERO);
        WindowKeys(&mut w).add(s(2.0));
        assert_eq!(times(&WindowKeys(&mut w)), [0.0, 2.0]);
        WindowKeys(&mut w).shift(&[s(2.0)], s(1.0));
        assert_eq!((times(&w.shape), times(&w.path)), (vec![0.0, 3.0], vec![0.0, 3.0]));
        WindowKeys(&mut w).remove(&[s(0.0), s(3.0)], Time::ZERO);
        assert!(!w.shape.is_animated() && !w.path.is_animated());
    }
}
