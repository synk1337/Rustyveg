//! The pitch of the sound clips, in semitones, their length staying the same: the setting in their
//! properties, the menu of the clips, and what the keys do (`=` and `-`, as in Vegas).

use eframe::egui;
use rveg_core::i18n::n_;
use rveg_core::tr;
use rveg_engine::edit;
use rveg_engine::{AudioEvent, Id, MAX_SEMITONES, Project};

use crate::app::State;
use crate::keys::{Cmd, key_of};
use crate::{icons, theme};

/// "+3", "-2.5", "0".
pub fn text(semitones: f32) -> String {
    if semitones == 0.0 { "0".into() } else { format!("{semitones:+}") }
}

/// The pitches of the sounds `ids`, each value once, from the lowest.
fn values(p: &Project, ids: &[Id]) -> String {
    let mut all: Vec<f32> = ids.iter().filter_map(|id| edit::audio_event(p, *id)).map(|e| e.semitones).collect();
    all.sort_by(f32::total_cmp);
    all.dedup();
    all.into_iter().map(text).collect::<Vec<_>>().join(", ")
}

/// Moves the sounds of the selection by `semitones` more.
pub fn nudge(st: &mut State, semitones: f32) {
    let ids = edit::sounds_of(&st.doc.project, &st.selection);
    transpose(st, &ids, semitones);
}

/// Gives the sounds of the selection their own pitch back.
pub fn reset(st: &mut State) {
    let ids = edit::sounds_of(&st.doc.project, &st.selection);
    restore(st, &ids);
}

fn transpose(st: &mut State, ids: &[Id], semitones: f32) {
    if ids.is_empty() {
        return;
    }
    st.doc.edit(n_("Pitch"), |p| edit::transpose(p, ids, semitones));
    st.status = tr!("Pitch, in semitones: {values}", values = values(&st.doc.project, ids));
}

fn restore(st: &mut State, ids: &[Id]) {
    if ids.is_empty() {
        return;
    }
    st.doc.edit(n_("Pitch"), |p| {
        for id in ids {
            if let Some(e) = edit::audio_event_mut(p, *id) {
                e.semitones = 0.0;
            }
        }
    });
    st.status = tr!("Original pitch").into();
}

fn natural_box(ui: &mut egui::Ui, on: &mut bool) -> bool {
    ui.checkbox(on, tr!("Natural voice")).on_hover_text(tr!("The voice sings higher or lower and stays that of the same person, neither a mouse nor a giant. Drums and consonants keep their sound.")).changed()
}

/// The rows of a clip's properties. `true`: changed.
pub fn rows(ui: &mut egui::Ui, e: &mut AudioEvent) -> bool {
    let mut changed = false;
    theme::name(ui, tr!("Pitch")).on_hover_text(tr!("In semitones: 12 make an octave. The length does not change."));
    ui.horizontal(|ui| {
        let mut v = e.semitones;
        let slider = crate::grip::slider(ui, &mut v, -MAX_SEMITONES..=MAX_SEMITONES, |s| s.max_decimals(2).suffix(format!(" {}", tr!("st"))));
        let r = slider.on_hover_text(tr!("Drag: by semitones · type a number for anything in between"));
        if r.changed() {
            // Whole semitones under the mouse, up to the frame it is released.
            e.semitones = if r.dragged() || r.drag_stopped() { v.round() } else { (v * 100.0).round() / 100.0 };
            changed = true;
        }
        if e.semitones != 0.0 && theme::tool(ui, icons::RESET, tr!("Original pitch")).clicked() {
            e.semitones = 0.0;
            changed = true;
        }
    });
    ui.end_row();
    if e.semitones != 0.0 {
        ui.label("");
        changed |= natural_box(ui, &mut e.natural);
        ui.end_row();
    }
    changed
}

/// The pitch in the menu of the clips `ids` (and in the panel of several clips), for their sounds.
/// `true`: done.
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let sounds = edit::sounds_of(&st.doc.project, ids);
    if sounds.is_empty() {
        return false;
    }
    let moved: Vec<bool> = sounds.iter().filter_map(|id| edit::audio_event(&st.doc.project, *id)).filter(|e| e.semitones != 0.0).map(|e| e.natural).collect();
    let mut done = false;
    ui.menu_button(tr!("Pitch"), |ui| {
        ui.label(theme::note(tr!("In semitones: {values}", values = values(&st.doc.project, &sounds))));
        for (name, cmd, by) in [
            (tr!("One semitone higher"), Cmd::PitchUp, 1.0),
            (tr!("One semitone lower"), Cmd::PitchDown, -1.0),
            (tr!("One octave higher"), Cmd::PitchOctaveUp, 12.0),
            (tr!("One octave lower"), Cmd::PitchOctaveDown, -12.0),
        ] {
            if ui.button(theme::entry(&format!("{name}\t{}", key_of(cmd)))).clicked() {
                transpose(st, &sounds, by);
                done = true;
            }
        }
        ui.separator();
        if ui.add_enabled(!moved.is_empty(), egui::Button::new(theme::entry(&format!("{}\t{}", tr!("Original pitch"), key_of(Cmd::PitchReset))))).clicked() {
            restore(st, &sounds);
            done = true;
        }
        ui.add_enabled_ui(!moved.is_empty(), |ui| {
            let mut on = !moved.is_empty() && moved.iter().all(|n| *n);
            if natural_box(ui, &mut on) {
                st.doc.edit(n_("Natural voice"), |p| {
                    for id in &sounds {
                        if let Some(e) = edit::audio_event_mut(p, *id) {
                            e.natural = on;
                        }
                    }
                });
                done = true;
            }
        });
    });
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{PluginRef, Time};
    use rveg_engine::{Document, MediaSource, ProjectSettings};

    #[test]
    fn the_keys_move_the_selected_sounds() {
        let mut p = Project::new(ProjectSettings::default());
        let tone = p.add_media("Tone", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        let (a, b) = (p.new_id(), p.new_id());
        p.add_audio_track("A1").add(AudioEvent::new(a, tone, Time::ZERO, Time::from_seconds(1.0)));
        p.audio_tracks[0].add(AudioEvent::new(b, tone, Time::from_seconds(2.0), Time::from_seconds(1.0)));
        let mut st = State::new(Document::new(p));
        // Nothing selected: nothing moves.
        nudge(&mut st, 1.0);
        assert!(st.doc.project.audio_tracks[0].events.iter().all(|e| e.semitones == 0.0));
        st.selection = vec![a];
        nudge(&mut st, 1.0);
        nudge(&mut st, 0.01);
        st.selection = vec![b, a];
        nudge(&mut st, -12.0);
        assert_eq!(values(&st.doc.project, &[a, b]), "-12, -10.99");
        reset(&mut st);
        assert_eq!(values(&st.doc.project, &[a, b]), "0");
        // One undo step each.
        st.doc.undo();
        assert_eq!(values(&st.doc.project, &[a, b]), "-12, -10.99");
        assert_eq!((text(3.0), text(-2.5), text(0.0)), ("+3".into(), "-2.5".into(), "0".into()));
    }
}
