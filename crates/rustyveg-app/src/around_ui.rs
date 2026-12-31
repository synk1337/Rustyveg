//! Where a track or a bus is heard around who listens, in a project on six speakers ([`rveg_audio::around`]): the
//! square of the mixer, seen from above, with who listens in its middle; and what goes with it in the Properties
//! panel and in the menu of the square.

use eframe::egui::{self, Color32, CursorIcon, Rect, Response, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_audio::around::{AROUND, Place};
use rveg_core::i18n::n_;
use rveg_core::{Envelope, FrameRate, Time, tr};
use rveg_engine::{Around, Id, Project};

use crate::hand::{self, Grip};
use crate::inspector::{float_env, half_frame};
use crate::theme;

/// Its line, on the timeline and in the Curves panel.
pub const COLOR: Color32 = Color32::from_rgb(214, 150, 255);

/// The names of the six speakers, in their order.
pub fn speakers() -> [&'static str; AROUND] {
    [tr!("left"), tr!("right"), tr!("center"), tr!("low speaker"), tr!("left, behind"), tr!("right, behind")]
}

/// Where the speakers are in the square, from its left (0) and from its top, but the low one, which is anywhere.
const PLACES: [Option<(f32, f32)>; AROUND] = [Some((0.0, 0.0)), Some((1.0, 0.0)), Some((0.5, 0.0)), None, Some((0.0, 1.0)), Some((1.0, 1.0))];

/// How far behind something is: "front", "40% back".
pub fn depth_text(depth: f32) -> String {
    match (depth * 100.0).round() as i32 {
        ..=0 => tr!("front").to_owned(),
        100.. => tr!("back").to_owned(),
        n => tr!("{value}% back", value = n),
    }
}

/// The pan and the place around who listens of a track or a bus.
pub fn of(p: &Project, id: Id) -> Option<(&Envelope<f32>, &Around)> {
    p.audio_tracks.iter().find(|t| t.id == id).map(|t| (&t.pan, &t.around)).or_else(|| p.bus(id).map(|b| (&b.pan, &b.around)))
}

pub fn of_mut(p: &mut Project, id: Id) -> Option<(&mut Envelope<f32>, &mut Around)> {
    match p.audio_tracks.iter_mut().find(|t| t.id == id) {
        Some(t) => Some((&mut t.pan, &mut t.around)),
        None => p.buses.iter_mut().find(|b| b.id == id).map(|b| (&mut b.pan, &mut b.around)),
    }
}

/// The square of `id`, in `area`: a point dragged to where its sound comes from, the front at the top. Returns the
/// name of what changed.
pub fn square(ui: &egui::Ui, p: &mut Project, id: Id, area: Rect, uid: egui::Id, t: Time, accent: Color32) -> Option<&'static str> {
    let rate = p.settings.frame_rate;
    let (pan, around) = of_mut(p, id)?;
    let ids = [uid.with("around pan"), uid.with("around depth")];
    let place = Place {
        pan: hand::value(ui, ids[0]).unwrap_or_else(|| pan.value_at(t)),
        depth: hand::value(ui, ids[1]).unwrap_or_else(|| around.depth.value_at(t)),
        center: around.center,
    };
    let resp = ui.interact(area, uid.with("around"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::Grab);
    crate::grip::point(&resp);
    let hot = resp.hovered() || resp.dragged();

    let painter = ui.painter();
    painter.rect_filled(area, 2.0, theme::FIELD);
    let room = area.shrink(6.0);
    painter.rect_stroke(room, 0.0, Stroke::new(1.0, theme::faded(theme::FAINT, 0.5)), StrokeKind::Middle);
    // Who listens, and what is in front of them.
    painter.circle_stroke(room.center(), 2.5, Stroke::new(1.0, theme::FAINT));
    painter.vline(room.center().x, (room.center().y - 5.0)..=(room.center().y - 2.5), Stroke::new(1.0, theme::FAINT));
    // Each speaker, lit as much as it plays of it.
    let ways = place.ways(2);
    for (speaker, at) in PLACES.iter().enumerate() {
        let Some((x, y)) = at else { continue };
        let plays = ways[speaker][0].hypot(ways[speaker][1]).min(1.0);
        let r = Rect::from_center_size(pos2(egui::lerp(room.x_range(), *x), egui::lerp(room.y_range(), *y)), vec2(6.0, 4.0));
        painter.rect_filled(r, 0.0, theme::PRESSED);
        painter.rect_filled(r, 0.0, theme::faded(accent, plays));
    }
    let at = pos2(egui::lerp(room.x_range(), (place.pan + 1.0) / 2.0), egui::lerp(room.y_range(), place.depth));
    painter.circle(at, if hot { 4.5 } else { 4.0 }, theme::BRIGHT, Stroke::new(1.5, theme::BG));

    let mut new = (None, None);
    if resp.double_clicked() {
        new = (Some(0.0), Some(0.0));
    } else if resp.dragged() {
        // Fine adjustment, as for the faders.
        let fine = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.2 } else { 1.0 };
        let by = crate::grip::by(&resp) * fine;
        new = (Some((place.pan + 2.0 * by.x / room.width()).clamp(-1.0, 1.0)), Some((place.depth + by.y / room.height()).clamp(0.0, 1.0)));
    }
    let (across, back) = (hand::along(-1.0, 1.0), hand::along(0.0, 1.0));
    let held = |id, at| Grip { id, t, near: half_frame(rate), held: resp.dragged(), at };
    let moved = hand::set(ui, pan, new.0, held(ids[0], &across));
    let moved = hand::set(ui, &mut around.depth, new.1, held(ids[1], &back)) || moved;
    menu(resp, around, t, rate, &place).or(moved.then_some(n_("Place around the listener")))
}

/// What the square says, and the settings of its right-click.
fn menu(resp: Response, around: &mut Around, t: Time, rate: FrameRate, place: &Place) -> Option<&'static str> {
    let tip = tr!("Seen from above: the front is at the top.\n{pan} · {depth}\nDouble-click: in front, in the middle · right-click: center and low speakers", pan = crate::mixer::balance_text(place.pan), depth = depth_text(place.depth));
    let resp = resp.on_hover_text(tip);
    let shown = egui::Popup::context_menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_min_width(300.0);
        let mut changed = None;
        theme::grid(ui, "around", |ui| changed = rows(ui, around, t, rate));
        changed
    });
    shown.and_then(|r| r.inner)
}

/// Its settings, but the pan: rows of a grid.
pub fn rows(ui: &mut egui::Ui, around: &mut Around, t: Time, rate: FrameRate) -> Option<&'static str> {
    let mut changed = None;
    theme::name(ui, tr!("Front / back")).on_hover_text(tr!("0: in front · 1: behind who listens"));
    if float_env(ui, &mut around.depth, (0.0, 1.0, 0.0), "", t, rate) {
        changed = Some(n_("Place around the listener"));
    }
    ui.end_row();
    theme::name(ui, tr!("Center speaker")).on_hover_text(tr!("How much of what is in front comes from the speaker in the middle: a voice stays on the screen, wherever people sit"));
    let mut center = around.center * 100.0;
    if crate::grip::slider(ui, &mut center, 0.0..=100.0, |s| s.fixed_decimals(0).suffix(" %")).changed() {
        around.center = center / 100.0;
        changed = Some(n_("Center speaker"));
    }
    ui.end_row();
    theme::name(ui, tr!("Low speaker")).on_hover_text(tr!("The speaker of the lowest sounds plays those of this one, under 120 Hz: explosions, impacts. On two speakers it is not heard"));
    ui.horizontal(|ui| {
        if ui.checkbox(&mut around.low, "").changed() {
            changed = Some(n_("Low speaker"));
        }
        let (on, mut db) = (around.low, around.low_db);
        theme::for_sliders(ui, ui.available_width());
        if ui.add_enabled_ui(on, |ui| crate::grip::slider(ui, &mut db, -30.0..=12.0, |s| s.fixed_decimals(1).suffix(" dB"))).inner.changed() {
            around.low_db = db;
            changed = Some(n_("Low speaker"));
        }
    });
    ui.end_row();
    changed
}

#[cfg(test)]
mod tests {
    use rveg_core::Curve;
    use rveg_engine::ProjectSettings;

    use super::*;

    /// The mouse on the square of a track, 100 × 60 at (10, 10).
    struct Hand {
        ctx: egui::Context,
        p: Project,
        id: Id,
        time: f64,
        t: Time,
    }

    impl Hand {
        fn new() -> Hand {
            let ctx = egui::Context::default();
            crate::grip::install(&ctx, false);
            let mut p = Project::new(ProjectSettings { channels: AROUND, ..Default::default() });
            let id = p.add_audio_track("Mic").id;
            Hand { ctx, p, id, time: 0.0, t: Time::ZERO }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Option<&'static str> {
            self.time += 0.016;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))), time: Some(self.time), events, ..Default::default() };
            let (p, id, t, mut said) = (&mut self.p, self.id, self.t, None);
            let _ = self.ctx.clone().run_ui(input, |ui| said = square(ui, p, id, Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 60.0)), egui::Id::unique("square"), t, theme::AUDIO));
            said
        }

        fn drag(&mut self, from: egui::Pos2, by: egui::Vec2) {
            let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.time += 1.0;
            for events in [vec![egui::Event::PointerMoved(from)], vec![], vec![press(from, true)]] {
                self.frame(events);
            }
            for i in 1..=4 {
                self.frame(vec![egui::Event::PointerMoved(from + by * i as f32 / 4.0)]);
            }
            self.frame(vec![press(from + by, false)]);
            self.frame(vec![]);
        }
    }

    #[test]
    fn the_point_goes_as_far_as_the_mouse_from_wherever_it_is_taken() {
        let mut h = Hand::new();
        assert_eq!(h.frame(vec![]), None);
        // 88 × 48 inside its edges.
        h.drag(pos2(80.0, 50.0), vec2(22.0, 12.0));
        let (pan, around) = of(&h.p, h.id).unwrap();
        assert!((pan.value_at(Time::ZERO) - 0.5).abs() < 0.01 && (around.depth.value_at(Time::ZERO) - 0.25).abs() < 0.01, "{pan:?} {around:?}");
        assert!(!pan.is_animated() && !around.depth.is_animated());
        // Never out of the square.
        h.drag(pos2(60.0, 30.0), vec2(-200.0, 200.0));
        let (pan, around) = of(&h.p, h.id).unwrap();
        assert_eq!((pan.value_at(Time::ZERO), around.depth.value_at(Time::ZERO)), (-1.0, 1.0));
    }

    #[test]
    fn a_place_that_moves_gets_a_keyframe_where_the_cursor_is() {
        let mut h = Hand::new();
        let id = h.id;
        of_mut(&mut h.p, id).unwrap().1.depth = Envelope::ramp(Time::ZERO, 0.0, Time::from_seconds(4.0), 0.0, Curve::Linear);
        h.t = Time::from_seconds(2.0);
        h.drag(pos2(60.0, 30.0), vec2(0.0, 24.0));
        let depth = &of(&h.p, h.id).unwrap().1.depth;
        assert_eq!(depth.keys().len(), 3);
        assert!((depth.value_at(h.t) - 0.5).abs() < 0.02 && depth.value_at(Time::ZERO) == 0.0);
    }

    #[test]
    fn how_far_behind_is_said_in_words() {
        assert_eq!([0.0, 0.4, 1.0].map(depth_text), ["front", "40% back", "back"]);
    }
}
