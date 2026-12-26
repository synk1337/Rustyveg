//! A picture looked at from closer, to place something on it precisely: the wheel zooms where the
//! mouse is, the middle button held moves the view. Only how large the picture is on screen
//! changes, never the project.

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};

/// How far the view goes: from a quarter of the usual size, for a frame larger than the picture.
const RANGE: std::ops::RangeInclusive<f64> = 0.25..=40.0;

/// How much the wheel zooms, per point: 1.2 times per notch, as on the timeline.
const WHEEL: f64 = 1.0045;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CloseView {
    /// How large the picture is: 1, as it fits.
    zoom: f64,
    /// Its point in the middle of the view (0 to 1 of its width and of its height).
    center: [f64; 2],
}

impl Default for CloseView {
    fn default() -> Self {
        CloseView { zoom: 1.0, center: [0.5; 2] }
    }
}

impl CloseView {
    /// Where the picture is on screen; `whole`: where it is seen as it fits, in the middle of the view.
    pub fn place(&self, whole: Rect) -> Rect {
        let size = [whole.width() as f64 * self.zoom, whole.height() as f64 * self.zoom];
        let mid = whole.center();
        let min = pos2((mid.x as f64 - self.center[0] * size[0]) as f32, (mid.y as f64 - self.center[1] * size[1]) as f32);
        Rect::from_min_size(min, vec2(size[0] as f32, size[1] as f32))
    }

    /// The wheel turned by `points` with the mouse at `p`: what is under it stays there.
    pub fn turn(&mut self, whole: Rect, p: Pos2, points: f32) {
        self.magnify(whole, p, WHEEL.powf(points as f64));
    }

    /// `factor` times larger around `p`.
    pub fn magnify(&mut self, whole: Rect, p: Pos2, factor: f64) {
        let zoom = (self.zoom * factor).clamp(*RANGE.start(), *RANGE.end());
        let off = p - whole.center();
        for (c, (off, side)) in self.center.iter_mut().zip([(off.x, whole.width()), (off.y, whole.height())]) {
            let off = off as f64 / side.max(1.0) as f64;
            *c += off / self.zoom - off / zoom;
        }
        self.zoom = zoom;
    }

    /// The picture moved by `by` on screen.
    pub fn slide(&mut self, whole: Rect, by: Vec2) {
        for (c, (by, side)) in self.center.iter_mut().zip([(by.x, whole.width()), (by.y, whole.height())]) {
            *c -= by as f64 / (side.max(1.0) as f64 * self.zoom);
        }
    }

    /// Keeps something in sight: the middle of the view stays on the picture, or on what goes past it
    /// up to `reach` from its middle (0.5: its edges); what shows as it fits in `area` is centered.
    pub fn hold(&mut self, area: Rect, whole: Rect, reach: [f64; 2]) {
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
            v.hold(area, whole, [0.5; 2]);
            assert!((on(&v, whole, p) - was).length() < 1e-4, "{v:?} {p:?}");
        }
        assert!(v.zoom() > 2.5 && !v.is_whole());
        // Dragged, it follows the hand.
        let (p, by) = (pos2(400.0, 240.0), vec2(-15.0, 22.0));
        let was = on(&v, whole, p);
        v.slide(whole, by);
        v.hold(area, whole, [0.5; 2]);
        assert!((on(&v, whole, p + by) - was).length() < 1e-4);
    }

    #[test]
    fn zoomed_out_again_the_whole_picture_is_in_the_middle() {
        let (area, whole) = area();
        let mut v = CloseView::default();
        v.turn(whole, area.min, 400.0);
        v.slide(whole, vec2(5000.0, -5000.0));
        v.hold(area, whole, [0.5; 2]);
        // Never out of sight.
        assert!(v.place(whole).expand(1.0).intersects(area));
        v.turn(whole, area.max, -400.0);
        v.hold(area, whole, [0.5; 2]);
        assert!(v.is_whole(), "{v:?}");
        // No closer, no farther than its bounds.
        for turn in [1e6, -1e6] {
            v.turn(whole, area.center(), turn);
            v.hold(area, whole, [0.5; 2]);
            assert!(RANGE.contains(&v.zoom()) && v.center.iter().all(|c| c.is_finite()));
        }
        assert_eq!(v.center, [0.5; 2]);
    }

    #[test]
    fn a_frame_larger_than_the_picture_can_be_reached() {
        let (area, whole) = area();
        let mut v = CloseView::default();
        v.slide(whole, vec2(-5000.0, 0.0));
        v.hold(area, whole, [2.0, 0.5]);
        // Its edge, two pictures away from the middle, is in sight, against that of the view.
        let edge = whole.center().x as f64 + (0.5 + 2.0 - v.center[0]) * whole.width() as f64;
        assert!((edge - area.right() as f64).abs() < 1.0, "{edge}");
    }
}
