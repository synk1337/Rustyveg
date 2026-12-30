//! The time along a panel that shows a clip, or the whole project: how far it is zoomed in, its ruler
//! and its scroll bar. The keyframes ([`crate::keys_view`]) and the curves ([`crate::curves_ui`]) have
//! the same.
//!
//! The wheel zooms around the mouse; with Shift, it scrolls.

use eframe::egui::{self, PointerButton, Pos2, Rect, Sense, Stroke, pos2};
use rveg_core::{FrameRate, Time};

use crate::theme;
use crate::timeline::{DIM, ruler_steps};

pub const RULER_H: f32 = 22.0;
pub const BAR_H: f32 = 10.0;
/// Room at both ends of the clip (px), so its first and last keys can be grabbed.
pub const PAD: f32 = 10.0;

/// The zoom and the scrolling.
#[derive(Default)]
pub struct TimeView {
    /// Pixels per second; `None`: the whole clip.
    px_per_sec: Option<f32>,
    /// The first instant shown (s from the clip's start).
    scroll: f64,
    /// The cursor last seen: when it moves out of sight, the view follows it.
    seen: Option<Time>,
    /// The zoom that shows the whole clip, as last laid out.
    fit: f32,
    /// The scroll bar's thumb, held so many px from its left.
    thumb: Option<f32>,
}

/// Where the instants are on the screen, for this frame.
#[derive(Copy, Clone, Debug)]
pub struct Along {
    left: f32,
    pps: f32,
    scroll: f64,
    /// How long is shown, and how long there is (s).
    span: f64,
    len: f64,
}

impl Along {
    pub fn x(&self, t: f64) -> f32 {
        self.left + ((t - self.scroll) * self.pps as f64) as f32
    }

    /// The instant at `x` (s), wherever it is.
    pub fn seconds(&self, x: f32) -> f64 {
        self.scroll + ((x - self.left) / self.pps) as f64
    }

    /// The instant at `x`, within the clip.
    pub fn time(&self, x: f32) -> Time {
        Time::from_seconds(self.seconds(x).clamp(0.0, self.len))
    }

    /// Pixels per second.
    pub fn zoom(&self) -> f32 {
        self.pps
    }
}

impl TimeView {
    /// Whether only a part is shown.
    pub fn is_zoomed(&self) -> bool {
        self.px_per_sec.is_some()
    }

    /// The whole clip.
    pub fn whole(&mut self) {
        (self.px_per_sec, self.scroll) = (None, 0.0);
    }

    /// Zooms by `factor` around instant `around` (s from the clip's start).
    pub fn zoom_by(&mut self, factor: f32, around: f64) {
        if self.fit <= 0.0 {
            return;
        }
        let pps = self.px_per_sec.unwrap_or(self.fit);
        let new = (pps * factor).max(self.fit);
        self.scroll = (around - (around - self.scroll) * pps as f64 / new as f64).max(0.0);
        self.px_per_sec = (new > self.fit * 1.0001).then_some(new);
    }

    /// The view over `width` px from `left`, both ends' room included. `over`: where the mouse is, when its
    /// wheel is for this.
    pub fn lay_out(&mut self, ui: &egui::Ui, (left, width): (f32, f32), length: Time, local: Time, rate: FrameRate, over: Option<Pos2>) -> Along {
        let left = left + PAD;
        let len = length.seconds().max(1e-6);
        let inner = (width - 2.0 * PAD).max(20.0);
        let fit = inner / len as f32;
        let most = (rate.fps() as f32 * 60.0).max(fit);
        self.fit = fit;
        let mut pps = self.px_per_sec.unwrap_or(fit).clamp(fit, most);
        let mut scroll = self.scroll;
        if let Some(p) = over {
            let (delta, pinch, shift) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift));
            let along = delta.x + if shift { delta.y } else { 0.0 };
            let factor = pinch * if shift { 1.0 } else { 1.0015f32.powf(delta.y) };
            if factor != 1.0 {
                let around = scroll + ((p.x - left) / pps) as f64;
                let new = (pps * factor).clamp(fit, most);
                scroll = around - (around - scroll) * pps as f64 / new as f64;
                pps = new;
            }
            if along != 0.0 {
                scroll -= (along / pps) as f64;
            }
            if delta != egui::Vec2::ZERO {
                // The wheel was for this, not for the panel around it.
                ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            }
        }
        let span = inner as f64 / pps as f64;
        // A cursor that moves out of sight (playback, a jump) is followed.
        if self.seen.is_some_and(|seen| seen != local) && self.thumb.is_none() {
            let t = local.seconds();
            if t < scroll || t > scroll + span {
                scroll = t - span * 0.1;
            }
        }
        self.seen = Some(local);
        scroll = scroll.clamp(0.0, (len - span).max(0.0));
        self.scroll = scroll;
        self.px_per_sec = (pps > fit * 1.0001).then_some(pps);
        Along { left, pps, scroll, span, len }
    }

    /// The scroll bar, in `bar`: a thumb once zoomed in.
    pub fn bar(&mut self, ui: &egui::Ui, id: egui::Id, bar: Rect, at: &Along) {
        ui.painter().rect_filled(bar, 0.0, theme::FIELD);
        if !self.is_zoomed() {
            self.thumb = None;
            return;
        }
        let (span, len, scroll) = (at.span, at.len, at.scroll);
        let w = ((span / len) as f32 * bar.width()).max(24.0).min(bar.width());
        let x = bar.left() + (scroll / (len - span)) as f32 * (bar.width() - w);
        let thumb = Rect::from_min_max(pos2(x, bar.top() + 2.0), pos2(x + w, bar.bottom() - 2.0));
        let resp = ui.interact(bar, id, Sense::click_and_drag());
        ui.painter().rect_filled(thumb, 3.0, if self.thumb.is_some() || resp.hovered() { theme::DIM } else { theme::FAINT });
        let place = |left: f32| ((left - bar.left()) / (bar.width() - w).max(1.0)).clamp(0.0, 1.0) as f64 * (len - span);
        crate::grip::point(&resp);
        if resp.drag_started_by(PointerButton::Primary)
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
        {
            self.thumb = Some(if thumb.contains(p) { p.x - x } else { w / 2.0 });
        }
        if let (Some(grab), Some(p)) = (self.thumb, resp.interact_pointer_pos().filter(|_| resp.dragged())) {
            self.scroll = place(p.x - grab);
            ui.ctx().request_repaint();
        } else if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.clicked()) {
            self.scroll = place(p.x - w / 2.0);
        }
        if resp.drag_stopped() {
            self.thumb = None;
        }
    }
}

/// The ruler, in `rect`: the time from the start of the clip.
pub fn ruler(painter: &egui::Painter, rect: Rect, rate: FrameRate, at: &Along) {
    painter.rect_filled(rect, 0.0, theme::BAR);
    let rp = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let (label_step, minor) = ruler_steps(rate, at.pps);
    let first = ((at.scroll / minor).floor() * minor).max(0.0);
    let last = (at.scroll + at.span + (PAD / at.pps) as f64).min(at.len);
    let mut n = 0;
    loop {
        let t = first + minor * n as f64;
        if t > last + 1e-9 || n > 5000 {
            break;
        }
        let x = at.x(t);
        let is_label = ((t / label_step).round() * label_step - t).abs() < minor * 0.01;
        rp.vline(x, (rect.bottom() - if is_label { 10.0 } else { 4.0 })..=rect.bottom(), Stroke::new(1.0, DIM));
        if is_label {
            let label = rp.layout_no_wrap(rate.timecode(Time::from_seconds(t)), theme::digits(theme::TINY), DIM);
            // Whole, or not at all.
            if x + 3.0 + label.size().x <= rect.right() {
                rp.galley(pos2(x + 3.0, rect.top() + 2.0), label, DIM);
            }
        }
        n += 1;
    }
}
