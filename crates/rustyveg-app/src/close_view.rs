//! A picture looked at from closer, to place something on it precisely: the wheel zooms where the
//! mouse is, the middle button held moves the view. Only how large the picture is on screen
//! changes, never the project.

use eframe::egui::{self, PointerButton, Pos2, Rect, Vec2, pos2, vec2};
use rveg_core::tr;

use crate::theme;

/// How far the view goes: from a quarter of the usual size, for a frame larger than the picture.
const RANGE: std::ops::RangeInclusive<f64> = 0.25..=40.0;

/// How much the wheel zooms, per point: 1.2 times per notch, as on the timeline.
const WHEEL: f64 = 1.0045;

/// Room beside the button, for the handles held at the edge of the view.
const EDGE: f32 = 20.0;

/// The wheel stops at the whole picture; it goes past it once it has been let go that long (s).
const PAUSE: f64 = 0.2;

#[derive(Copy, Clone, Debug)]
pub struct CloseView {
    /// How large the picture is: 1, as it fits.
    zoom: f64,
    /// Its point in the middle of the view (0 to 1 of its width and of its height).
    center: [f64; 2],
    /// Held by the middle button.
    sliding: bool,
    /// When the wheel last turned, and whether it has just come back to the whole picture.
    turned: f64,
    stopped: bool,
}

/// Where a picture is looked at.
#[derive(Copy, Clone)]
pub struct Stage {
    pub area: Rect,
    /// The picture as it fits, in the middle of the area.
    pub whole: Rect,
    /// How far from its middle there is something to see (0.5: its edges).
    pub reach: [f64; 2],
}

impl Default for CloseView {
    fn default() -> Self {
        CloseView { zoom: 1.0, center: [0.5; 2], sliding: false, turned: f64::NEG_INFINITY, stopped: false }
    }
}

impl CloseView {
    /// The view by the mouse, `over` the picture if it is: the wheel zooms, the middle button held
    /// moves it. `busy`: in the middle of a gesture, which counts from where it started; `ctrl`: the
    /// wheel zooms with Ctrl only, or without it only. Returns how much it turned otherwise, for
    /// something else.
    pub fn steer(&mut self, ui: &egui::Ui, over: Option<Pos2>, at: Stage, busy: bool, ctrl: Option<bool>) -> f32 {
        let (scroll, pinch, held, now) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.command, i.time));
        let mut left = 0.0;
        if let Some(p) = over {
            // With Ctrl, the wheel comes as a zoom.
            let turned = if held { pinch.ln() / ui.options(|o| o.input_options.scroll_zoom_speed) } else { scroll.y };
            if scroll != Vec2::ZERO {
                // The wheel was for the picture, not for what is around it.
                ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            }
            if !busy {
                if turned != 0.0 {
                    if ctrl.is_none_or(|c| c == held) {
                        self.wheel(at.whole, p, turned, now);
                    } else {
                        left = turned;
                    }
                }
                if !held && pinch != 1.0 {
                    self.magnify(at.whole, p, pinch as f64);
                }
                if scroll.x != 0.0 {
                    self.slide(at.whole, vec2(scroll.x, 0.0));
                }
            }
            if ui.input(|i| i.pointer.button_pressed(PointerButton::Middle)) {
                self.sliding = !busy;
            }
        }
        self.sliding &= ui.input(|i| i.pointer.middle_down());
        if self.sliding {
            self.slide(at.whole, ui.input(|i| i.pointer.delta()));
        }
        self.hold(at);
        left
    }

    /// Held by the middle button.
    pub fn is_held(&self) -> bool {
        self.sliding
    }

    /// Once the rest is drawn: how close the view is, in the corner of `area`, and the way back.
    pub fn button(&mut self, ui: &mut egui::Ui, area: Rect) {
        if self.sliding {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if self.is_whole() {
            return;
        }
        let text = tr!("View {value}%", value = format!("{:.0}", self.zoom * 100.0));
        let size = vec2(theme::button_width(ui, &text), theme::ROW);
        let at = Rect::from_min_size(area.right_top() + vec2(-size.x - EDGE, 6.0), size);
        let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(at));
        if corner.add(egui::Button::new(text)).on_hover_text(tr!("Click: the whole picture again. Mouse wheel: closer or farther. Middle button held: move the view.")).clicked() {
            *self = CloseView::default();
        }
    }

    /// The wheel turned by `points` at time `now`: it stops at the whole picture on its way.
    fn wheel(&mut self, whole: Rect, p: Pos2, points: f32, now: f64) {
        self.stopped &= now - self.turned < PAUSE;
        self.turned = now;
        if self.stopped {
            return;
        }
        // Closer, farther, or neither: notch by notch, it may land right on it.
        let side = |zoom: f64| if (zoom - 1.0).abs() < 1e-3 { 0.0 } else { (zoom - 1.0).signum() };
        let was = side(self.zoom);
        self.turn(whole, p, points);
        if was != 0.0 && side(self.zoom) != was {
            self.magnify(whole, p, 1.0 / self.zoom);
            (self.zoom, self.stopped) = (1.0, true);
        }
    }

    /// Where the picture is on screen; `whole`: where it is seen as it fits, in the middle of the view.
    pub fn place(&self, whole: Rect) -> Rect {
        let size = [whole.width() as f64 * self.zoom, whole.height() as f64 * self.zoom];
        let mid = whole.center();
        let min = pos2((mid.x as f64 - self.center[0] * size[0]) as f32, (mid.y as f64 - self.center[1] * size[1]) as f32);
        Rect::from_min_size(min, vec2(size[0] as f32, size[1] as f32))
    }

    /// The wheel turned by `points` with the mouse at `p`: what is under it stays there.
    fn turn(&mut self, whole: Rect, p: Pos2, points: f32) {
        self.magnify(whole, p, WHEEL.powf(points as f64));
    }

    /// `factor` times larger around `p`.
    fn magnify(&mut self, whole: Rect, p: Pos2, factor: f64) {
        let zoom = (self.zoom * factor).clamp(*RANGE.start(), *RANGE.end());
        let off = p - whole.center();
        for (c, (off, side)) in self.center.iter_mut().zip([(off.x, whole.width()), (off.y, whole.height())]) {
            let off = off as f64 / side.max(1.0) as f64;
            *c += off / self.zoom - off / zoom;
        }
        self.zoom = zoom;
    }

    /// The picture moved by `by` on screen.
    fn slide(&mut self, whole: Rect, by: Vec2) {
        for (c, (by, side)) in self.center.iter_mut().zip([(by.x, whole.width()), (by.y, whole.height())]) {
            *c -= by as f64 / (side.max(1.0) as f64 * self.zoom);
        }
    }

    /// Keeps something in sight: the middle of the view stays on the picture, or on what goes past it
    /// up to its reach; what shows as it fits is centered.
    fn hold(&mut self, Stage { area, whole, reach }: Stage) {
        let half = [area.width() / whole.width().max(1.0), area.height() / whole.height().max(1.0)].map(|v| v as f64 / 2.0);
        for ((c, half), reach) in self.center.iter_mut().zip(half).zip(reach) {
            let room = (reach.max(half) - half / self.zoom).clamp(0.0, reach);
            *c = c.clamp(0.5 - room, 0.5 + room);
        }
    }

    /// How large the picture is, 1 as it fits.
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// The picture as it fits, to the eye.
    pub fn is_whole(&self) -> bool {
        (self.zoom - 1.0).abs() < 0.01 && self.center.iter().all(|c| (c - 0.5).abs() < 0.01)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> (Rect, Rect) {
        let area = Rect::from_min_size(pos2(100.0, 40.0), vec2(600.0, 400.0));
        (area, Rect::from_center_size(area.center(), vec2(400.0, 225.0)))
    }

    /// Where `p` is on the picture (0 to 1).
    fn on(v: &CloseView, whole: Rect, p: Pos2) -> Vec2 {
        let r = v.place(whole);
        (p - r.min) / r.size()
    }

    #[test]
    fn what_is_under_the_mouse_stays_there() {
        let (area, whole) = area();
        let mut v = CloseView::default();
        assert_eq!(v.place(whole), whole);
        for p in [pos2(450.0, 210.0), pos2(300.0, 300.0), pos2(420.0, 250.0)] {
            let was = on(&v, whole, p);
            v.turn(whole, p, 80.0);
            v.hold(Stage { area, whole, reach: [0.5; 2] });
            assert!((on(&v, whole, p) - was).length() < 1e-4, "{v:?} {p:?}");
        }
        assert!(v.zoom() > 2.5 && !v.is_whole());
        // Dragged, it follows the hand.
        let (p, by) = (pos2(400.0, 240.0), vec2(-15.0, 22.0));
        let was = on(&v, whole, p);
        v.slide(whole, by);
        v.hold(Stage { area, whole, reach: [0.5; 2] });
        assert!((on(&v, whole, p + by) - was).length() < 1e-4);
    }

    #[test]
    fn zoomed_out_again_the_whole_picture_is_in_the_middle() {
        let (area, whole) = area();
        let mut v = CloseView::default();
        v.turn(whole, area.min, 400.0);
        v.slide(whole, vec2(5000.0, -5000.0));
        v.hold(Stage { area, whole, reach: [0.5; 2] });
        // Never out of sight.
        assert!(v.place(whole).expand(1.0).intersects(area));
        v.turn(whole, area.max, -400.0);
        v.hold(Stage { area, whole, reach: [0.5; 2] });
        assert!(v.is_whole(), "{v:?}");
        // No closer, no farther than its bounds.
        for turn in [1e6, -1e6] {
            v.turn(whole, area.center(), turn);
            v.hold(Stage { area, whole, reach: [0.5; 2] });
            assert!(RANGE.contains(&v.zoom()) && v.center.iter().all(|c| c.is_finite()));
        }
        assert_eq!(v.center, [0.5; 2]);
    }

    #[test]
    fn the_wheel_stops_at_the_whole_picture() {
        let (_, whole) = area();
        let mut v = CloseView::default();
        // Twice closer, a notch at a time, then back in one go: no farther than the whole picture.
        (0..4).for_each(|k| v.wheel(whole, whole.min, 40.0, k as f64 * 0.05));
        assert!(v.zoom() > 2.0);
        (0..30).for_each(|k| v.wheel(whole, whole.min, -20.0, 1.0 + k as f64 * 0.016));
        assert_eq!(v.zoom(), 1.0);
        // Turned again after a while, it goes on.
        v.wheel(whole, whole.min, -40.0, 2.0);
        assert!(v.zoom() < 0.9);
        // From there too.
        (0..30).for_each(|k| v.wheel(whole, whole.min, 20.0, 3.0 + k as f64 * 0.016));
        assert_eq!(v.zoom(), 1.0);
    }

    #[test]
    fn a_frame_larger_than_the_picture_can_be_reached() {
        let (area, whole) = area();
        let mut v = CloseView::default();
        v.slide(whole, vec2(-5000.0, 0.0));
        v.hold(Stage { area, whole, reach: [2.0, 0.5] });
        // Its edge, two pictures away from the middle, is in sight, against that of the view.
        let edge = whole.center().x as f64 + (0.5 + 2.0 - v.center[0]) * whole.width() as f64;
        assert!((edge - area.right() as f64).abs() < 1.0, "{edge}");
    }
}
