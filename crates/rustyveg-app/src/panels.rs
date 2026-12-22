//! "Library" panels: project media, video effects, audio effects (transitions: `library`).
//! Everything can be dragged onto the timeline. Each one is a dockable tab (see `dock`).

use rveg_core::i18n::{n_, tr};
use rveg_core::{PluginInfo, PluginRef, Time, tr};
use rveg_engine::edit;
use rveg_engine::{Id, MediaSource};
use eframe::egui::{self, Color32, RichText};

use crate::app::{Payload, State};
use crate::dock::Tab;

/// Content of a library tab (scrolling is handled by the dock).
pub fn show(ui: &mut egui::Ui, st: &mut State, tab: Tab) {
    ui.add_space(4.0);
    match tab {
        Tab::Media => media(ui, st),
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

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(11.5).color(Color32::GRAY));
    ui.add_space(4.0);
}

fn media(ui: &mut egui::Ui, st: &mut State) {
    ui.horizontal_wrapped(|ui| {
        if ui.button(tr!("Import…")).on_hover_text(tr!("Videos, images, sounds (Ctrl+I); you can also drop them on the window")).clicked() {
            st.import = crate::app::pick_media();
        }
        ui.menu_button(format!("＋ {}", tr!("Video generator")), |ui| {
            let gens: Vec<&'static PluginInfo> = st.rt.registry.video_generators.iter().map(|g| g.info()).collect();
            for info in gens {
                if ui.button(tr(info.name)).clicked() {
                    let (w, h) = (st.doc.project.settings.width, st.doc.project.settings.height);
                    let mut id = None;
                    st.doc.edit(n_("Add generator"), |p| {
                        id = Some(p.add_media(tr(info.name), MediaSource::VideoGenerator { generator: PluginRef::with_defaults(info), width: w, height: h }))
                    });
                    st.selected_media = id;
                    st.selection.clear();
                    st.selected_track = None;
                    ui.close();
                }
            }
        });
        ui.menu_button(format!("＋ {}", tr!("Sound effect")), |ui| {
            let gens: Vec<&'static PluginInfo> = st.rt.registry.audio_generators.iter().map(|g| g.info()).collect();
            for info in gens {
                if ui.button(tr(info.name)).clicked() {
                    let mut id = None;
                    st.doc.edit(n_("Add sound effect"), |p| id = Some(p.add_media(tr(info.name), MediaSource::AudioGenerator { generator: PluginRef::with_defaults(info) })));
                    st.selected_media = id;
                    st.selection.clear();
                    st.selected_track = None;
                    ui.close();
                }
            }
        });
    });
    hint(ui, tr!("Drag media onto the timeline, or double-click to place it at the cursor."));
    let rate = st.doc.project.settings.frame_rate;
    // (id, name, icon, duration, error)
    type Row = (Id, String, &'static str, Option<Time>, Option<String>);
    let items: Vec<Row> = st
        .doc
        .project
        .media
        .iter()
        .map(|m| {
            let kind = match &m.source {
                MediaSource::File { .. } if st.rt.is_offline(m.id) => "📄",
                MediaSource::File { .. } if st.rt.has_video(m.id) && st.rt.duration(m.id).is_none() => "🖼",
                MediaSource::File { .. } if st.rt.has_video(m.id) => "🎞",
                MediaSource::File { .. } => "🎵",
                MediaSource::VideoGenerator { .. } => "🎨",
                MediaSource::AudioGenerator { .. } => "🔊",
            };
            (m.id, m.name.clone(), kind, st.rt.duration(m.id), st.rt.error(m.id).map(str::to_owned))
        })
        .collect();
    for (id, name, kind, duration, error) in items {
        let selected = st.selected_media == Some(id);
        let dur = duration.map_or("∞".to_owned(), |d| rate.timecode(d));
        let text = format!("{kind} {name}   {dur}");
        let resp = drag_source(ui, egui::Id::unique(("media", id.0)), Payload::Media(id), |ui| {
            let label = if error.is_some() { RichText::new(text).color(Color32::from_rgb(240, 120, 100)) } else { RichText::new(text) };
            ui.add(egui::Button::selectable(selected, label).sense(egui::Sense::click()));
        })
        .response;
        if resp.hovered() && !selected {
            ui.painter().rect_stroke(resp.rect, 4.0, egui::Stroke::new(1.0, Color32::from_white_alpha(60)), egui::StrokeKind::Inside);
        }
        let resp = match &error {
            Some(e) => resp.on_hover_text(tr!("Offline: {error}", error = e)),
            None => resp,
        };
        if resp.clicked() {
            st.selected_media = Some(id);
            st.selection.clear();
            st.selected_track = None;
        }
        if resp.double_clicked() {
            place_at_cursor(st, id);
        }
        resp.context_menu(|ui| {
            if ui.button(tr!("Place at cursor")).clicked() {
                place_at_cursor(st, id);
                ui.close();
            }
            if ui.button(tr!("Remove from project")).clicked() {
                let used = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).any(|e| e.media == id) || st.doc.project.audio_tracks.iter().flat_map(|t| &t.events).any(|e| e.media == id);
                if used {
                    st.status = tr!("This media is used on the timeline: delete its events first").into();
                } else {
                    st.doc.edit(n_("Remove media"), |p| p.media.retain(|m| m.id != id));
                    st.selected_media = None;
                }
                ui.close();
            }
        });
    }
}

fn place_at_cursor(st: &mut State, media: Id) {
    let rt = st.rt.clone();
    let t = crate::timeline::snap_to_frame(st.cursor, st.doc.project.settings.frame_rate);
    let (vt, at) = match st.selected_track {
        Some((edit::Kind::Video, t)) => (t, 0),
        Some((edit::Kind::Audio, t)) => (0, t),
        None => (0, 0),
    };
    let mut created = Vec::new();
    let ripple = st.ripple;
    st.doc.edit(if ripple.is_on() { n_("Insert media") } else { n_("Add media") }, |p| {
        created = edit::place_media(p, &rt, media, t, vt, at);
        edit::insert_ripple(p, &created, t, ripple);
    });
    st.selection = created;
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
            let resp = drag_source(ui, egui::Id::unique("item"), Payload::Media(Id(1)), |ui| ui.allocate_exact_size(vec2(100.0, 20.0), egui::Sense::hover())).response;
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
