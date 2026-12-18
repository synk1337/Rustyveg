//! "Library" panels: project media, video effects, transitions, audio effects.
//! Everything can be dragged onto the timeline. Each one is a dockable tab (see `dock`).

use rveg_core::i18n::{n_, tr};
use rveg_core::{PluginInfo, PluginRef, Time, tr, trn};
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
        Tab::Effects => {
            hint(ui, tr!("Drag an effect onto an event, onto the track header (empty area of a track), or outside the tracks for the video output."));
            let infos: Vec<&'static PluginInfo> = st.rt.registry.video_fx.iter().map(|f| f.info()).collect();
            plugin_list(ui, &infos, Payload::VideoFx);
        }
        Tab::Transitions => {
            hint(ui, tr!("Overlap two events on the same track: a crossfade appears. To change it, drag a transition onto the overlap. Right-click in a fade: its curve."));
            let infos: Vec<&'static PluginInfo> = st.rt.registry.transitions.iter().map(|f| f.info()).collect();
            plugin_list(ui, &infos, Payload::Transition);
        }
        Tab::AudioFx => {
            hint(ui, tr!("Drag an effect onto an audio track, or outside the tracks for the master bus."));
            let infos: Vec<&'static PluginInfo> = st.rt.registry.audio_fx.iter().map(|f| f.info()).collect();
            plugin_list(ui, &infos, Payload::AudioFx);
        }
        _ => {}
    }
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(11.5).color(Color32::GRAY));
    ui.add_space(4.0);
}

fn plugin_list(ui: &mut egui::Ui, infos: &[&'static PluginInfo], payload: fn(&'static str) -> Payload) {
    let mut categories: Vec<&str> = infos.iter().map(|i| i.category).collect();
    categories.dedup();
    let mut seen = Vec::new();
    for cat in categories {
        if seen.contains(&cat) {
            continue;
        }
        seen.push(cat);
        ui.label(RichText::new(tr(cat)).strong().color(Color32::from_rgb(150, 170, 220)));
        for info in infos.iter().filter(|i| i.category == cat) {
            let id = egui::Id::unique(("plugin", info.id));
            ui.dnd_drag_source(id, payload(info.id), |ui| {
                ui.add(egui::Label::new(format!("  • {}", tr(info.name))).selectable(false));
            })
            .response
            .on_hover_text(format!("{}\n{}", info.id, trn!("{n} parameter — drag it onto the timeline", "{n} parameters — drag it onto the timeline", info.params.len())));
        }
        ui.add_space(4.0);
    }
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
        let resp = ui
            .dnd_drag_source(egui::Id::unique(("media", id.0)), Payload::Media(id), |ui| {
                let label = if error.is_some() { RichText::new(text).color(Color32::from_rgb(240, 120, 100)) } else { RichText::new(text) };
                ui.add(egui::Button::selectable(selected, label).sense(egui::Sense::click()));
            })
            .response;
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
