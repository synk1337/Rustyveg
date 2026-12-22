//! "Library" panels: project media, transitions, video effects, audio effects, sound effects.
//! Everything can be dragged onto the timeline. Each one is a dockable tab (see `dock`).

use eframe::egui;

use crate::app::{Payload, State};
use crate::dock::Tab;

/// Content of a library tab (scrolling is handled by the dock).
pub fn show(ui: &mut egui::Ui, st: &mut State, tab: Tab) {
    ui.add_space(4.0);
    match tab {
        Tab::Media => crate::media_ui::show(ui, st),
        Tab::Effects => crate::fx_library::show(ui, st),
        Tab::Transitions => crate::library::show(ui, st),
        Tab::AudioFx => crate::audio_library::show(ui, st),
        Tab::Sounds => crate::sound_library::show(ui, st),
        _ => {}
    }
}

/// An item of a panel that is dragged onto the timeline (see [`Payload`]) and that can also be
/// clicked. `egui`'s own drag source takes the item off as soon as the button goes down, so that
/// a click or a double-click never reaches it: here it is only dragged once the mouse has moved.
pub fn drag_source<R>(ui: &mut egui::Ui, id: egui::Id, payload: Payload, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    if ui.ctx().is_being_dragged(id) {
        return ui.dnd_drag_source(id, payload, add_contents);
    }
    let egui::InnerResponse { inner, response } = ui.scope(add_contents);
    let response = ui.interact(response.rect, id, egui::Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Grab);
    egui::InnerResponse::new(inner, response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

    /// One frame of a panel with one item, 100 × 20 at the top left: was it clicked,
    /// double-clicked, and is something being dragged?
    fn frame(ctx: &egui::Context, time: f64, events: Vec<Event>) -> (bool, bool, bool) {
        let mut out = (false, false, false);
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))), time: Some(time), events, ..Default::default() };
        let _ = ctx.run_ui(input, |ui| {
            let resp = drag_source(ui, egui::Id::unique("item"), Payload::Media(Vec::new()), |ui| ui.allocate_exact_size(vec2(100.0, 20.0), egui::Sense::hover())).response;
            out = (resp.clicked(), resp.double_clicked(), egui::DragAndDrop::has_any_payload(ui.ctx()));
        });
        out
    }

    fn button(pos: Pos2, pressed: bool) -> Vec<Event> {
        vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]
    }

    #[test]
    fn an_item_is_clicked_double_clicked_or_dragged() {
        let ctx = egui::Context::default();
        let at = pos2(40.0, 12.0);
        frame(&ctx, 0.0, vec![Event::PointerMoved(at)]);
        frame(&ctx, 0.1, vec![]);
        assert_eq!(frame(&ctx, 0.2, button(at, true)), (false, false, false), "pressed: not taken off yet");
        assert_eq!(frame(&ctx, 0.22, vec![]), (false, false, false));
        assert_eq!(frame(&ctx, 0.25, button(at, false)), (true, false, false));
        frame(&ctx, 0.35, button(at, true));
        assert_eq!(frame(&ctx, 0.4, button(at, false)), (true, true, false));
        // Moved while pressed: dragged, and not clicked when released.
        frame(&ctx, 2.0, button(at, true));
        frame(&ctx, 2.1, vec![Event::PointerMoved(at + vec2(30.0, 60.0))]);
        assert!(frame(&ctx, 2.2, vec![Event::PointerMoved(at + vec2(40.0, 90.0))]).2);
        assert!(!frame(&ctx, 2.3, button(at + vec2(40.0, 90.0), false)).0);
    }
}
