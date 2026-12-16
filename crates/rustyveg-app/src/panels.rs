//! Panneaux « bibliothèque » : médias du projet, effets vidéo, transitions, effets audio.
//! Tout se glisse sur la timeline. Chacun est un onglet ancrable (voir `dock`).

use rveg_core::{PluginInfo, PluginRef, Time};
use rveg_engine::edit;
use rveg_engine::{Id, MediaSource};
use eframe::egui::{self, Color32, RichText};

use crate::app::{Payload, State};
use crate::dock::Tab;

/// Contenu d'un onglet bibliothèque (le défilement est géré par le dock).
pub fn show(ui: &mut egui::Ui, st: &mut State, tab: Tab) {
    ui.add_space(4.0);
    match tab {
        Tab::Media => media(ui, st),
        Tab::Effects => {
            hint(ui, "Glissez un effet sur un événement, sur l'en-tête de piste (zone vide d'une piste) ou hors des pistes pour la sortie vidéo.");
            let infos: Vec<&'static PluginInfo> = st.rt.registry.video_fx.iter().map(|f| f.info()).collect();
            plugin_list(ui, &infos, Payload::VideoFx);
        }
        Tab::Transitions => {
            hint(ui, "Superposez deux événements d'une même piste : un fondu enchaîné apparaît. Pour en changer, glissez une transition sur ce chevauchement. Clic droit dans un fondu : sa courbe.");
            let infos: Vec<&'static PluginInfo> = st.rt.registry.transitions.iter().map(|f| f.info()).collect();
            plugin_list(ui, &infos, Payload::Transition);
        }
        Tab::AudioFx => {
            hint(ui, "Glissez un effet sur une piste audio, ou hors des pistes pour le bus maître.");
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
        ui.label(RichText::new(cat).strong().color(Color32::from_rgb(150, 170, 220)));
        for info in infos.iter().filter(|i| i.category == cat) {
            let id = egui::Id::unique(("plugin", info.id));
            ui.dnd_drag_source(id, payload(info.id), |ui| {
                ui.add(egui::Label::new(format!("  • {}", info.name)).selectable(false));
            })
            .response
            .on_hover_text(format!("{}\n{} paramètre(s) — glissez-le sur la timeline", info.id, info.params.len()));
        }
        ui.add_space(4.0);
    }
}

fn media(ui: &mut egui::Ui, st: &mut State) {
    ui.horizontal_wrapped(|ui| {
        if ui.button("Importer…").on_hover_text("Vidéos, images, sons (Ctrl+I) ; vous pouvez aussi les déposer sur la fenêtre").clicked() {
            st.import = crate::app::pick_media();
        }
        ui.menu_button("＋ Générateur vidéo", |ui| {
            let gens: Vec<&'static PluginInfo> = st.rt.registry.video_generators.iter().map(|g| g.info()).collect();
            for info in gens {
                if ui.button(info.name).clicked() {
                    let (w, h) = (st.doc.project.settings.width, st.doc.project.settings.height);
                    let mut id = None;
                    st.doc.edit("Ajouter un générateur", |p| {
                        id = Some(p.add_media(info.name, MediaSource::VideoGenerator { generator: PluginRef::with_defaults(info), width: w, height: h }))
                    });
                    st.selected_media = id;
                    st.selection.clear();
                    st.selected_track = None;
                    ui.close();
                }
            }
        });
        ui.menu_button("＋ Bruitage / son", |ui| {
            let gens: Vec<&'static PluginInfo> = st.rt.registry.audio_generators.iter().map(|g| g.info()).collect();
            for info in gens {
                if ui.button(info.name).clicked() {
                    let mut id = None;
                    st.doc.edit("Ajouter un bruitage", |p| id = Some(p.add_media(info.name, MediaSource::AudioGenerator { generator: PluginRef::with_defaults(info) })));
                    st.selected_media = id;
                    st.selection.clear();
                    st.selected_track = None;
                    ui.close();
                }
            }
        });
    });
    hint(ui, "Glissez un média sur la timeline, ou double-cliquez pour le poser au curseur.");
    let rate = st.doc.project.settings.frame_rate;
    // (id, nom, icône, durée, erreur)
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
            Some(e) => resp.on_hover_text(format!("Hors ligne : {e}")),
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
            if ui.button("Poser au curseur").clicked() {
                place_at_cursor(st, id);
                ui.close();
            }
            if ui.button("Retirer du projet").clicked() {
                let used = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).any(|e| e.media == id) || st.doc.project.audio_tracks.iter().flat_map(|t| &t.events).any(|e| e.media == id);
                if used {
                    st.status = "Ce média est utilisé sur la timeline : supprimez d'abord ses événements".into();
                } else {
                    st.doc.edit("Retirer un média", |p| p.media.retain(|m| m.id != id));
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
    st.doc.edit(if ripple.is_on() { "Insérer un média" } else { "Ajouter un média" }, |p| {
        created = edit::place_media(p, &rt, media, t, vt, at);
        edit::insert_ripple(p, &created, t, ripple);
    });
    st.selection = created;
}
