//! The sounds of a recording that keeps several apart (the game, the microphone, the chat):
//! their names, which ones a media brings on the timeline, and which ones a clip plays.

use eframe::egui;
use rveg_audio::Aside;
use rveg_core::i18n::n_;
use rveg_core::{tr, trn};
use rveg_engine::streams;
use rveg_engine::{AudioEvent, Id, Project, Runtime, edit};

use crate::app::State;
use crate::{icons, theme};

/// Whether a media has several sounds: with one, nothing of all this is shown.
pub fn has_several(rt: &Runtime, media: Id) -> bool {
    rt.sounds(media).len() > 1
}

/// The name of a sound: its own, otherwise its number.
pub fn label(rt: &Runtime, media: Id, stream: usize) -> String {
    match rt.sounds(media).get(stream) {
        Some(s) if !s.name.is_empty() => s.name.clone(),
        // It is the only one, with what was taken apart of it.
        _ if stream == 0 && rt.own_sounds(media) == 1 => tr!("Original sound").to_owned(),
        _ => tr!("Sound {n}", n = stream + 1),
    }
}

/// The name of an audio clip: that of its media, after that of its sound when there are several.
pub fn clip_name(p: &Project, rt: &Runtime, e: &AudioEvent) -> String {
    let media = p.media_item(e.media).map_or("?", |m| m.name.as_str());
    // The names of its sounds come with them.
    if rt.is_opening(e.media) && rt.sounds(e.media).is_empty() {
        return media.to_owned();
    }
    if e.stream > 0 || rt.own_sounds(e.media) > 1 { format!("{} · {media}", label(rt, e.media, e.stream)) } else { media.to_owned() }
}

/// A sound in a list: its name, and in a few words why it does not come with the others.
fn entry(rt: &Runtime, media: Id, stream: usize) -> String {
    let name = label(rt, media, stream);
    let why = match rt.sounds(media).get(stream).and_then(|s| s.aside) {
        None => return name,
        Some(Aside::Silent) => tr!("silent").to_owned(),
        Some(Aside::Mix) => tr!("mix of the others").to_owned(),
        Some(Aside::Same(k)) => tr!("same as “{name}”", name = label(rt, media, k)),
        Some(Aside::Within(k)) => tr!("already in “{name}”", name = label(rt, media, k)),
        Some(Aside::Language) => tr!("other language").to_owned(),
        Some(Aside::Part(_)) => tr!("separated").to_owned(),
    };
    format!("{name}  ·  {why}")
}

/// What to know about it.
fn tip(rt: &Runtime, media: Id, stream: usize) -> &'static str {
    match rt.sounds(media).get(stream).and_then(|s| s.aside) {
        None => tr!("One of the sounds of the recording"),
        Some(Aside::Silent) => tr!("Nothing is heard in it"),
        Some(Aside::Mix) => tr!("It holds all the others: with them, everything is heard twice"),
        Some(Aside::Same(_)) | Some(Aside::Within(_)) => tr!("With the other one, it is heard twice"),
        Some(Aside::Language) => tr!("The same thing in another language"),
        Some(Aside::Part(_)) => tr!("Separated from the original sound by the AI engine: with it, it is heard twice"),
    }
}

/// What was just placed, when a recording brought several sounds.
pub fn note(st: &State, clips: &[Id]) -> Option<String> {
    let p = &st.doc.project;
    let e = clips.iter().filter_map(|id| edit::audio_event(p, *id)).find(|e| st.rt.own_sounds(e.media) > 1)?;
    let aside: Vec<String> = (0..st.rt.own_sounds(e.media)).filter(|i| !st.rt.placed_sounds(e.media).contains(i)).map(|i| label(&st.rt, e.media, i)).collect();
    let n = st.rt.placed_sounds(e.media).len();
    let placed = trn!("{n} sound of the recording", "{n} sounds of the recording, each on its own track", n);
    Some(if aside.is_empty() { placed } else { format!("{placed}  ·  {}", tr!("left aside: {names} (right-click the clip, “Sounds”)", names = aside.join(", "))) })
}

/// `status`, followed by [`note`].
pub fn with_note(st: &State, status: String, clips: &[Id]) -> String {
    match note(st, clips) {
        Some(note) => format!("{status}  ·  {note}"),
        None => status,
    }
}

/// The clips of `ids` that play a media with several sounds, one per group.
fn targets(p: &Project, rt: &Runtime, ids: &[Id]) -> Vec<Id> {
    let mut groups = Vec::new();
    let mut targets = Vec::new();
    for id in ids {
        let Some((media, group)) = edit::video_event(p, *id).map(|e| (e.media, e.group)).or_else(|| edit::audio_event(p, *id).map(|e| (e.media, e.group))) else { continue };
        if has_several(rt, media) && group.is_none_or(|g| !groups.contains(&g)) {
            groups.extend(group);
            targets.push(*id);
        }
    }
    targets
}

/// The sounds of the clips `ids`, to add or take away; for clips of a recording with several.
pub fn menu(ui: &mut egui::Ui, st: &mut State, id: Id, ids: &[Id]) {
    let Some(media) = edit::video_event(&st.doc.project, id).map(|e| e.media).or_else(|| edit::audio_event(&st.doc.project, id).map(|e| e.media)) else { return };
    if !has_several(&st.rt, media) {
        return;
    }
    // Several can be ticked one after another.
    theme::settings_menu(ui, tr!("Sounds"), |ui| {
        ui.set_min_width(180.0);
        let ids = targets(&st.doc.project, &st.rt, ids);
        if ids.len() > 1 {
            ui.label(theme::note(trn!("For the {n} selected clip", "For the {n} selected clips", ids.len())));
        }
        let rt = st.rt.clone();
        for i in 0..rt.sounds(media).len() {
            let all = ids.iter().all(|id| streams::of_clip(&st.doc.project, *id).iter().any(|(s, _)| *s == i));
            let mut on = all;
            if ui.checkbox(&mut on, entry(&rt, media, i)).on_hover_text(tip(&rt, media, i)).changed() {
                st.doc.edit(n_("Sounds of the clip"), |p| {
                    for id in &ids {
                        streams::set_clip_sound(p, &rt, *id, i, on);
                    }
                });
                keep_known(st);
                // The clip of this menu is gone with it.
                if edit::span(&st.doc.project, id).is_none() {
                    ui.close();
                }
            }
        }
    });
}

/// Clips taken away are no longer selected.
fn keep_known(st: &mut State) {
    let p = &st.doc.project;
    st.selection.retain(|id| edit::span(p, *id).is_some());
}

/// The sounds that `media` brings on the timeline, ticked. Returns the choice made.
pub fn choice(ui: &mut egui::Ui, rt: &Runtime, media: Id) -> Option<Vec<usize>> {
    let mut placed = rt.placed_sounds(media);
    let mut changed = false;
    for i in 0..rt.sounds(media).len() {
        let mut on = placed.contains(&i);
        // At least one: without any, its picture alone can be placed.
        let last = on && placed.len() == 1;
        if ui.add_enabled_ui(!last, |ui| ui.checkbox(&mut on, entry(rt, media, i))).inner.on_hover_text(tip(rt, media, i)).changed() {
            placed.retain(|k| *k != i);
            if on {
                placed.push(i);
                placed.sort_unstable();
            }
            changed = true;
        }
    }
    changed.then_some(placed)
}

/// The project keeps the choice made for a media; its clips on the timeline stay as they are.
pub fn choose(st: &mut State, media: Id, sounds: Vec<usize>) {
    // Back to what it is without a choice: none is written.
    let own: Vec<usize> = st.rt.sounds(media).iter().enumerate().filter(|(_, s)| s.aside.is_none()).map(|(i, _)| i).collect();
    let choice = (sounds != own).then_some(sounds);
    st.doc.edit(n_("Sounds of the media"), |p| {
        if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
            m.sounds = choice;
        }
    });
}

/// The clips of `media` on the timeline that do not play the sounds it brings.
fn others(st: &State, media: Id) -> Vec<Id> {
    let p = &st.doc.project;
    let placed = st.rt.placed_sounds(media);
    let clips = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media).map(|e| e.id).chain(p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media).map(|e| e.id));
    let clips = targets(p, &st.rt, &clips.collect::<Vec<_>>());
    let playing = |id: Id| {
        let mut s: Vec<usize> = streams::of_clip(p, id).into_iter().map(|(s, _)| s).collect();
        s.dedup();
        s
    };
    // A sound alone on its track was taken from its group on purpose.
    clips.into_iter().filter(|id| edit::span(p, *id).is_some_and(|s| s.2.is_some()) && playing(*id) != placed).collect()
}

/// The section of a media with several sounds, in its properties.
pub fn section(ui: &mut egui::Ui, st: &mut State, media: Id) {
    if !has_several(&st.rt, media) {
        return;
    }
    theme::section(ui, &icons::with(icons::SPEAKER, tr!("Sounds")));
    ui.label(theme::note(tr!("Those ticked come with it on the timeline, each on its own track.")));
    let rt = st.rt.clone();
    if let Some(sounds) = choice(ui, &rt, media) {
        choose(st, media, sounds);
    }
    let others = others(st, media);
    if !others.is_empty() {
        let text = trn!("Give them to its {n} clip on the timeline", "Give them to its {n} clips on the timeline", others.len());
        if ui.button(text).on_hover_text(tr!("Its clips then play these sounds, and no other of the recording")).clicked() {
            let placed = rt.placed_sounds(media);
            st.doc.edit(n_("Sounds of the clip"), |p| {
                for id in &others {
                    for i in 0..rt.sounds(media).len() {
                        streams::set_clip_sound(p, &rt, *id, i, placed.contains(&i));
                    }
                }
            });
            keep_known(st);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;
    use rveg_engine::document::Document;
    use rveg_engine::pieces::{self, Piece};

    /// A recording with the mix, the game and the microphone, placed twice. `None` without FFmpeg.
    fn recording(name: &str) -> Option<(State, Id, std::path::PathBuf)> {
        let tools = rveg_media::tools()?;
        let dir = std::env::temp_dir().join(format!("rustyveg-sounds-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("match.mkv");
        let ok = rveg_media::command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=64x36:r=30:d=3", "-f", "lavfi", "-i", "anoisesrc=c=brown:a=0.4:d=3:r=48000:seed=1", "-f", "lavfi", "-i", "aevalsrc='0.3*sin(2*PI*600*t)*lt(mod(t,1),0.5)':s=48000:d=3"])
            .args(["-filter_complex", "[1:a]asplit[g][g2];[2:a]asplit[m][m2];[g2][m2]amix=inputs=2:normalize=0[all]", "-map", "0:v", "-map", "[all]", "-map", "[g]", "-map", "[m]"])
            .args(["-metadata:s:a:0", "title=Track1", "-metadata:s:a:1", "title=Game", "-metadata:s:a:2", "title=Mic", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(ok.success());
        let mut p = Project::default();
        let media = p.add_media("match.mkv", rveg_engine::MediaSource::File { path: file });
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        let rt = st.rt.clone();
        st.doc.edit("Place", |p| {
            for at in [0.0, 3.0] {
                pieces::place(p, &rt, &Piece::whole(media), Time::from_seconds(at), 0, 0);
            }
        });
        Some((st, media, dir))
    }

    fn names(st: &State) -> Vec<String> {
        st.doc.project.audio_tracks.iter().flat_map(|t| &t.events).map(|e| clip_name(&st.doc.project, &st.rt, e)).collect()
    }

    #[test]
    fn a_recording_says_what_it_brings() {
        let Some((mut st, media, dir)) = recording("brings") else { return };
        assert_eq!(names(&st), ["Game · match.mkv", "Game · match.mkv", "Mic · match.mkv", "Mic · match.mkv"]);
        assert_eq!(st.doc.project.audio_tracks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Game", "Mic"]);
        let clips: Vec<Id> = st.doc.project.audio_tracks[0].events.iter().map(|e| e.id).collect();
        let said = with_note(&st, "Added".into(), &clips);
        assert!(said.starts_with("Added  ·  2 sounds") && said.contains("left aside: Sound 1 ("), "{said}");
        assert_eq!(entry(&st.rt, media, 0), "Sound 1  ·  mix of the others");
        // Several clips of the same group: once.
        let video = st.doc.project.video_tracks[0].events[0].id;
        assert_eq!(targets(&st.doc.project, &st.rt, &[video, clips[0], clips[1]]), [video, clips[1]]);
        // An ordinary sound: nothing of all this.
        let song = st.doc.project.add_media("song", rveg_engine::MediaSource::AudioGenerator { generator: rveg_core::PluginRef::new("rveg.gen.tone", Default::default()) });
        st.sync_runtime();
        assert!(!has_several(&st.rt, song));
        let e = AudioEvent::new(Id(900), song, Time::ZERO, Time::from_seconds(1.0));
        assert_eq!(clip_name(&st.doc.project, &st.rt, &e), "song");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_choice_is_a_step_of_the_history_and_can_be_given_to_the_clips() {
        let Some((mut st, media, dir)) = recording("choice") else { return };
        assert!(others(&st, media).is_empty());
        choose(&mut st, media, vec![2]);
        st.sync_runtime();
        assert_eq!(st.rt.placed_sounds(media), [2]);
        assert_eq!(others(&st, media).len(), 2, "the clips keep what they had");
        // The same as without a choice: nothing to write in the file.
        choose(&mut st, media, vec![1, 2]);
        st.sync_runtime();
        assert_eq!(st.doc.project.media[0].sounds, None);
        assert!(others(&st, media).is_empty());
        st.doc.undo();
        st.sync_runtime();
        assert_eq!(st.rt.placed_sounds(media), [2]);
        // A sound taken out of its group is there on purpose.
        let mic = st.doc.project.audio_tracks[1].events[0].id;
        edit::audio_event_mut(&mut st.doc.project, mic).unwrap().group = None;
        assert!(!others(&st, media).contains(&mic));
        std::fs::remove_dir_all(dir).ok();
    }
}
