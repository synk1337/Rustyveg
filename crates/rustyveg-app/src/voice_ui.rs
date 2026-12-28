//! "Clean the voice", in the menu of clips and audio tracks: the effect [`VoiceCleanup`] in one click.

use eframe::egui;
use rveg_audio::voice::VoiceCleanup;
use rveg_core::i18n::n_;
use rveg_core::{PluginRef, tr};
use rveg_engine::apart::Part;
use rveg_engine::{AudioEvent, Id, Project, Runtime, edit};

use crate::app::State;

fn is_clean(chain: &[PluginRef]) -> bool {
    chain.iter().any(|r| r.plugin == VoiceCleanup::INFO.id && r.enabled)
}

/// Turned off, the effect stays in the chain with its setting; new, it comes before the others.
pub fn clean(chain: &mut Vec<PluginRef>, on: bool) {
    let mut there = false;
    for r in chain.iter_mut().filter(|r| r.plugin == VoiceCleanup::INFO.id) {
        r.enabled = on;
        there = true;
    }
    if on && !there {
        chain.insert(0, PluginRef::with_defaults(&VoiceCleanup::INFO));
    }
}

/// Where the voice is, for a menu opened on `id` with the clips `ids` chosen. From a sound: this one in each
/// recording, for the game has its own next to the microphone. From a picture: its sound, if it was recorded with
/// only one, or the voice that was taken apart of it.
fn voices(p: &Project, rt: &Runtime, id: Id, ids: &[Id]) -> Vec<Id> {
    // A part goes by its name: its number is not the same in every recording.
    let part = |e: &AudioEvent| p.media_item(e.media).and_then(|m| m.part_of(e.stream)).map(|(_, part)| part);
    let which = |e: &AudioEvent| part(e).ok_or(e.stream);
    match edit::audio_event(p, id).map(which) {
        Some(one) => ids.iter().copied().filter(|id| edit::audio_event(p, *id).is_some_and(|e| which(e) == one)).collect(),
        None => edit::sounds_of(p, ids).into_iter().filter(|id| edit::audio_event(p, *id).is_some_and(|e| rt.own_sounds(e.media) <= 1 && part(e).is_none_or(|q| q == Part::Voice))).collect(),
    }
}

fn entry(ui: &mut egui::Ui, mut on: bool) -> Option<bool> {
    let said = tr!("Hiss, a fan, a keyboard, the street go away behind the voice. Not for music. How much: in the Effects panel");
    ui.checkbox(&mut on, tr!("Clean the voice")).on_hover_text(said).changed().then_some(on)
}

/// Its line in the menu of a clip; `true`: chosen.
pub fn clip_menu(ui: &mut egui::Ui, st: &mut State, id: Id, ids: &[Id]) -> bool {
    let voices = voices(&st.doc.project, &st.rt, id, ids);
    if voices.is_empty() {
        return false;
    }
    let all = voices.iter().all(|id| edit::audio_event(&st.doc.project, *id).is_some_and(|e| is_clean(&e.fx)));
    let Some(on) = entry(ui, all) else { return false };
    st.doc.edit(n_("Clean the voice"), |p| {
        for id in &voices {
            if let Some(e) = edit::audio_event_mut(p, *id) {
                clean(&mut e.fx, on);
            }
        }
    });
    true
}

/// Its line in the menu of an audio track, for the tracks `ids`; `true`: chosen.
pub fn track_menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let all = st.doc.project.audio_tracks.iter().filter(|t| ids.contains(&t.id)).all(|t| is_clean(&t.fx));
    let Some(on) = entry(ui, all) else { return false };
    st.doc.edit(n_("Clean the voice"), |p| p.audio_tracks.iter_mut().filter(|t| ids.contains(&t.id)).for_each(|t| clean(&mut t.fx, on)));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;
    use rveg_core::params::values;
    use rveg_engine::MediaSource;

    #[test]
    fn it_keeps_its_setting_when_it_is_turned_off() {
        let mut chain = vec![PluginRef::new("rveg.compressor", Default::default())];
        clean(&mut chain, false);
        assert_eq!((chain.len(), is_clean(&chain)), (1, false));
        clean(&mut chain, true);
        assert_eq!((chain.len(), chain[0].plugin.as_str(), is_clean(&chain)), (2, VoiceCleanup::INFO.id, true));
        chain[0].params = values([("amount", 60.0.into())]);
        let set = chain.clone();
        clean(&mut chain, false);
        assert!(!is_clean(&chain) && chain[0].params == set[0].params);
        clean(&mut chain, true);
        assert_eq!(chain, set);
    }

    #[test]
    fn the_sound_of_the_game_is_left_alone() {
        let mut p = Project::default();
        let media = p.add_media("match", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        let mut clip = |stream: usize, at: f64| {
            let id = p.new_id();
            p.add_audio_track("A");
            let last = p.audio_tracks.len() - 1;
            p.audio_tracks[last].add(AudioEvent { stream, ..AudioEvent::new(id, media, Time::from_seconds(at), Time::from_seconds(1.0)) });
            id
        };
        let (game, voice, later) = (clip(1, 0.0), clip(2, 0.0), clip(2, 1.0));
        let rt = Runtime::for_project(&p);
        assert_eq!(voices(&p, &rt, voice, &[game, voice, later]), [voice, later]);
        assert_eq!(voices(&p, &rt, game, &[game]), [game]);
    }
}
