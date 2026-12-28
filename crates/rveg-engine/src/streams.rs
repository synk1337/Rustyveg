//! The sounds of a recording that keeps several apart: the game, the microphone, the chat, each
//! on its own track of the timeline.
//!
//! A clip and its sounds form one group, as a video and its single sound do: cut, moved, slowed
//! down or deleted together. The next recording finds the same tracks again: the microphone goes
//! with the microphone, never on the music that happens to be under the game.

use rveg_core::{Time, tr};

use crate::edit::{self, Footprint};
use crate::model::{AudioEvent, AudioTrack, Id, Project};
use crate::runtime::Runtime;

/// A sound that a media brings on the timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stream {
    /// Its number among the sounds of the media.
    pub index: usize,
    /// The name it was given, if any.
    pub name: String,
}

/// The name of the sound number `stream` of `media`; empty: it only has a number.
pub fn name_of(p: &Project, rt: &Runtime, media: Id, stream: usize) -> String {
    match p.media_item(media).and_then(|m| m.part_of(stream)) {
        Some((_, part)) => part.label().to_owned(),
        None => rt.sounds(media).get(stream).map_or_else(String::new, |s| s.name.clone()),
    }
}

/// The sounds that `media` brings.
pub fn of_media(rt: &Runtime, media: Id) -> Vec<Stream> {
    let sounds = rt.sounds(media);
    rt.placed_sounds(media).into_iter().map(|index| Stream { index, name: sounds[index].name.clone() }).collect()
}

/// Whether `track` already plays this sound of other recordings: the same name, or the same
/// number when it has none.
fn carries(p: &Project, rt: &Runtime, track: &AudioTrack, sound: &Stream) -> bool {
    track.events.iter().any(|e| {
        let sounds = rt.sounds(e.media).len();
        let part = p.media_item(e.media).is_some_and(|m| m.part_of(e.stream).is_some());
        let there = part || (sounds > 1 && e.stream < sounds);
        there && name_of(p, rt, e.media, e.stream) == sound.name && (!sound.name.is_empty() || e.stream == sound.index)
    })
}

/// The audio tracks where `sounds` go, from `start` to `end`; numbers past the last track are
/// tracks to create. A single sound goes to `wanted`. Several: each with those of the same name,
/// or on an empty track, or on a new one. `pushes`: what is there will make room.
pub fn tracks_for(p: &Project, rt: &Runtime, sounds: &[Stream], span: (Time, Time), wanted: usize, pushes: bool) -> Vec<usize> {
    if sounds.len() == 1 && sounds[0].name.is_empty() {
        return vec![wanted];
    }
    let mut lanes: Vec<Option<usize>> = Vec::new();
    for sound in sounds {
        let taken: Vec<usize> = lanes.iter().flatten().copied().collect();
        lanes.push(same_sound_track(p, rt, sound, span, Some(wanted), &taken, pushes));
    }
    // Those heard for the first time.
    for i in 0..lanes.len() {
        if lanes[i].is_none() {
            let taken: Vec<usize> = lanes.iter().flatten().copied().collect();
            let above = if i > 0 { lanes[i - 1] } else { None };
            lanes[i] = Some(other_track(p, span, (i == 0).then_some(wanted), above, &taken));
        }
    }
    lanes.into_iter().flatten().collect()
}

/// How long `e` plays between two instants (below zero: not at all).
fn overlap(e: &AudioEvent, (start, end): (Time, Time)) -> Time {
    e.end().min(end) - e.start.max(start)
}

/// The track that already plays `sound`, `wanted` rather than another. Over the end of the
/// previous recording: a crossfade, like the pictures; but not beside one that plays at the same
/// time.
fn same_sound_track(p: &Project, rt: &Runtime, sound: &Stream, span: (Time, Time), wanted: Option<usize>, taken: &[usize], pushes: bool) -> Option<usize> {
    let room = |e: &AudioEvent| pushes || overlap(e, span) < e.length.min(span.1 - span.0).scale(0.5);
    let fits = |i: &usize| !taken.contains(i) && p.audio_tracks.get(*i).is_some_and(|t| carries(p, rt, t, sound) && t.events.iter().all(room));
    wanted.filter(fits).or_else(|| (0..p.audio_tracks.len()).find(fits))
}

/// The track of a sound that none plays yet: `wanted` if nothing plays there at that time,
/// otherwise an empty one, below the track `above` if possible, otherwise a new one.
fn other_track(p: &Project, span: (Time, Time), wanted: Option<usize>, above: Option<usize>, taken: &[usize]) -> usize {
    let tracks = &p.audio_tracks;
    let free = |i: &usize| tracks.get(*i).is_some_and(|t| t.events.iter().all(|e| overlap(e, span) <= Time::ZERO));
    let empty = |i: &usize| tracks[*i].events.is_empty() && !taken.contains(i);
    let below = above.map_or(0, |t| t + 1);
    wanted
        .filter(|i| free(i) && !taken.contains(i))
        .or_else(|| (below..tracks.len()).chain(0..below.min(tracks.len())).find(empty))
        .unwrap_or_else(|| tracks.len().max(taken.iter().max().map_or(0, |t| t + 1)))
}

/// The track number `index`, created if it does not exist, with those before it. An empty track
/// that only has a number takes the name of the sound that arrives.
pub(crate) fn ready_track<'a>(p: &'a mut Project, index: usize, sound: &Stream) -> &'a mut AudioTrack {
    while p.audio_tracks.len() <= index {
        let n = p.audio_tracks.len() + 1;
        p.add_audio_track(&tr!("Audio {n}", n = n));
    }
    let track = &mut p.audio_tracks[index];
    if track.events.is_empty() && !sound.name.is_empty() && (1..=99).any(|n| track.name == tr!("Audio {n}", n = n)) {
        track.name = sound.name.clone();
    }
    track
}

/// The sounds that play with the clip `id` (itself, if it is one), from the same media: their
/// numbers, and their clips.
pub fn of_clip(p: &Project, id: Id) -> Vec<(usize, Id)> {
    let (media, group) = match (edit::video_event(p, id), edit::audio_event(p, id)) {
        (Some(v), _) => (v.media, v.group),
        (_, Some(a)) => (a.media, a.group),
        _ => return Vec::new(),
    };
    let ours = |e: &&AudioEvent| e.id == id || (group.is_some() && e.group == group && e.media == media);
    let mut sounds: Vec<(usize, Id)> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(ours).map(|e| (e.stream, e.id)).collect();
    sounds.sort();
    sounds
}

/// Adds the sound number `stream` to the clip `id`, in time with it, or takes it away. Returns
/// whether anything changed.
pub fn set_clip_sound(p: &mut Project, rt: &Runtime, id: Id, stream: usize, on: bool) -> bool {
    let sounds = of_clip(p, id);
    if sounds.iter().any(|(s, _)| *s == stream) == on {
        return false;
    }
    if !on {
        let gone: Vec<Id> = sounds.iter().filter(|(s, _)| *s == stream).map(|(_, id)| *id).collect();
        edit::delete(p, &gone);
        return true;
    }
    let picture = edit::video_event(p, id).map(|v| v.id).or_else(|| edit::audio_event(p, id).and_then(|e| edit::linked_picture(p, e)));
    let other = sounds.first().and_then(|(_, id)| edit::audio_event(p, *id)).cloned();
    let new = p.new_id();
    // Like the sound that is already there, trimmed the same way; its level and its effects are
    // its own. Otherwise like the picture.
    let mut event = match (&other, picture.and_then(|v| edit::video_event(p, v))) {
        (Some(o), _) => AudioEvent { id: new, stream, gain_db: 0.0, volume: None, semitones: 0.0, natural: false, fx: Vec::new(), ..o.clone() },
        (None, Some(v)) => AudioEvent { stream, take_offset: v.take_offset, playback_rate: v.playback_rate, velocity: v.velocity.clone(), group: v.group, ..AudioEvent::new(new, v.media, v.start, v.length) },
        (None, None) => return false,
    };
    if rt.sound(event.media, stream).is_none() {
        return false;
    }
    if event.group.is_none() {
        let group = Some(p.new_id());
        event.group = group;
        if let Some(v) = picture.and_then(|v| edit::video_event_mut(p, v)) {
            v.group = group;
        }
        if let Some(o) = other.as_ref().and_then(|o| edit::audio_event_mut(p, o.id)) {
            o.group = group;
        }
    }
    let sound = Stream { index: stream, name: name_of(p, rt, event.media, stream) };
    let mut taken: Vec<usize> = sounds.iter().filter_map(|(_, id)| edit::locate(p, *id)).map(|l| l.track).collect();
    add_beside(p, rt, &sound, event, &mut taken);
    true
}

/// Adds `event`, which plays `sound`, on the track of that sound, or on an empty one below those of `taken`, where
/// what plays with it is; its own becomes one of them.
pub(crate) fn add_beside(p: &mut Project, rt: &Runtime, sound: &Stream, event: AudioEvent, taken: &mut Vec<usize>) {
    taken.sort_unstable();
    let span = (event.start, event.end());
    let track = same_sound_track(p, rt, sound, span, None, taken, false).unwrap_or_else(|| other_track(p, span, None, taken.last().copied(), taken));
    ready_track(p, track, sound).add(event);
    taken.push(track);
}

/// The tracks of what `footprint` places at `at`: see [`tracks_for`].
pub fn tracks_of(p: &Project, rt: &Runtime, footprint: &Footprint, at: Time, wanted: usize, pushes: bool) -> Vec<usize> {
    tracks_for(p, rt, &footprint.sounds, (at, at + footprint.length), wanted, pushes)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::edit::Ripple;
    use crate::model::{MediaSource, ProjectSettings};
    use crate::pieces::{self, Piece};
    use crate::render_audio::AudioRenderer;
    use rveg_audio::source::Clip;
    use rveg_audio::{Aside, AudioBuffer};
    use rveg_core::{Envelope, PluginRef};
    use rveg_media::Sound;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A steady sound of this level.
    fn level(level: f32, name: &str, aside: Option<Aside>) -> Sound {
        let mut data = AudioBuffer::new(1, 48_000 * 10);
        data.channel_mut(0).fill(level);
        Sound { audio: Arc::new(Clip { sample_rate: 48_000, data }), name: name.to_owned(), aside }
    }

    /// Two recordings of 10 s (the mix, the game, the microphone, the chat) and a piece of music.
    fn project() -> (Project, Runtime, [Id; 3]) {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let picture = |p: &mut Project, name: &str| p.add_media(name, MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let (first, second) = (picture(&mut p, "one.mkv"), picture(&mut p, "two.mkv"));
        let music = p.add_media("Music", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        let mut rt = Runtime::for_project(&p);
        for id in [first, second] {
            rt.set_sounds(id, vec![level(0.7, "", Some(Aside::Mix)), level(0.4, "Game", None), level(0.2, "Mic", None), level(0.1, "", None)]);
        }
        (p, rt, [first, second, music])
    }

    /// The tracks, each with (start, sound number) of its clips.
    fn tracks(p: &Project) -> Vec<(&str, Vec<(f64, usize)>)> {
        p.audio_tracks.iter().map(|t| (t.name.as_str(), t.events.iter().map(|e| (e.start.seconds(), e.stream)).collect())).collect()
    }

    fn whole(p: &mut Project, rt: &Runtime, media: Id, at: f64, track: usize) -> Vec<Id> {
        pieces::place(p, rt, &Piece::whole(media), s(at), 0, track)
    }

    #[test]
    fn each_sound_of_a_recording_goes_on_its_own_track() {
        let (mut p, rt, [first, ..]) = project();
        let ids = whole(&mut p, &rt, first, 0.0, 0);
        assert_eq!(ids.len(), 4, "the picture and three sounds: not the mix");
        assert_eq!(tracks(&p), [("Game", vec![(0.0, 1)]), ("Mic", vec![(0.0, 2)]), ("Audio 3", vec![(0.0, 3)])]);
        assert_eq!(edit::with_group(&p, ids[0]).len(), 4);
        assert_eq!(edit::linked_sounds(&p, ids[0]).len(), 3);
        assert_eq!(pieces::uses(&p)[&first], 1);
        // Heard together, once.
        let mut out = AudioBuffer::new(2, 480);
        AudioRenderer::new().render(&p, &rt, 48_000, &mut out);
        assert!((out.channel(1)[200] - 0.7).abs() < 1e-4, "{}", out.channel(1)[200]);
        let heard = rt.audio(first).unwrap();
        let mut both = AudioBuffer::new(1, 10);
        heard.read(48_000, &mut both);
        assert!((both.channel(0)[3] - 0.7).abs() < 1e-6);
    }

    #[test]
    fn the_next_recording_finds_the_same_tracks() {
        let (mut p, rt, [first, second, music]) = project();
        whole(&mut p, &rt, first, 0.0, 0);
        whole(&mut p, &rt, music, 0.0, 3);
        let names = ["Game", "Mic", "Audio 3", "Audio 4"];
        // One after the other, then over its end (a crossfade), wherever it is dropped.
        whole(&mut p, &rt, second, 10.0, 0);
        whole(&mut p, &rt, first, 18.0, 3);
        assert_eq!(tracks(&p).iter().map(|t| t.0).collect::<Vec<_>>(), names);
        assert_eq!(tracks(&p)[1].1, [(0.0, 2), (10.0, 2), (18.0, 2)]);
        assert_eq!(tracks(&p)[3].1.len(), 1, "the music is alone");
        // With one more sound first: it does not take the track of the game.
        let more = [Stream { index: 0, name: "Desk".into() }, Stream { index: 1, name: "Game".into() }];
        assert_eq!(tracks_for(&p, &rt, &more, (s(40.0), s(50.0)), 0, false), [4, 0]);
        // Beside another one at the same time: tracks of its own.
        whole(&mut p, &rt, second, 0.5, 0);
        assert_eq!(tracks(&p).len(), 7);
        assert_eq!(tracks(&p)[4], ("Game", vec![(0.5, 1)]));
        // Inserted in front: what follows makes room, on the same tracks.
        let n = p.audio_tracks.len();
        let (_, length) = pieces::insert(&mut p, &rt, &Piece::whole(first), s(10.0), (0, 0), Ripple::Tracks);
        assert_eq!((p.audio_tracks.len(), length), (n, s(10.0)));
        assert_eq!(tracks(&p)[0].1, [(0.0, 1), (10.0, 1), (20.0, 1), (28.0, 1)]);
    }

    #[test]
    fn the_game_does_not_fall_on_the_music() {
        let (mut p, rt, [first, _, music]) = project();
        whole(&mut p, &rt, music, 0.0, 0);
        p.add_audio_track("Audio 2");
        p.add_audio_track("Voice");
        whole(&mut p, &rt, first, 2.0, 0);
        assert_eq!(tracks(&p), [("Audio 1", vec![(0.0, 0)]), ("Game", vec![(2.0, 1)]), ("Voice", vec![(2.0, 2)]), ("Audio 4", vec![(2.0, 3)])]);
        // A single sound goes where it is dropped, as always.
        whole(&mut p, &rt, music, 40.0, 1);
        assert_eq!(tracks(&p)[1].1.len(), 2);
    }

    #[test]
    fn the_sounds_of_a_clip_can_be_added_and_taken_away() {
        let (mut p, rt, [first, ..]) = project();
        let v = whole(&mut p, &rt, first, 1.0, 0)[0];
        edit::video_event_mut(&mut p, v).unwrap().velocity = Some(Envelope::constant(2.0));
        edit::follow_pictures(&mut p);
        let numbers = |p: &Project, id: Id| of_clip(p, id).into_iter().map(|(s, _)| s).collect::<Vec<_>>();
        assert_eq!(numbers(&p, v), [1, 2, 3]);
        assert!(set_clip_sound(&mut p, &rt, v, 2, false));
        assert!(!set_clip_sound(&mut p, &rt, v, 2, false), "already gone");
        assert_eq!(numbers(&p, v), [1, 3]);
        // Back on its track, at the speed of the picture, from one of the sounds as well.
        let game = of_clip(&p, v)[0].1;
        assert!(set_clip_sound(&mut p, &rt, game, 2, true));
        let mic = of_clip(&p, v)[1].1;
        let e = edit::audio_event(&p, mic).unwrap();
        assert_eq!((e.start, e.length, e.velocity.clone()), (s(1.0), s(10.0), Some(Envelope::constant(2.0))));
        assert_eq!(edit::locate(&p, mic).unwrap().track, 1);
        // Without any sound, then with one again: grouped with the picture.
        for n in [1, 2, 3] {
            set_clip_sound(&mut p, &rt, v, n, false);
        }
        assert_eq!(edit::with_group(&p, v), [v]);
        edit::video_event_mut(&mut p, v).unwrap().group = None;
        assert!(set_clip_sound(&mut p, &rt, v, 0, true));
        assert_eq!((numbers(&p, v), edit::with_group(&p, v).len()), (vec![0], 2));
        assert!(!set_clip_sound(&mut p, &rt, v, 9, true), "it has no such sound");
        assert_eq!(edit::with_group(&p, v).len(), 2);
    }

    #[test]
    fn the_project_chooses_what_a_media_brings() {
        let (mut p, mut rt, [first, ..]) = project();
        assert_eq!(rt.placed_sounds(first), [1, 2, 3]);
        p.media[0].sounds = Some(vec![0]);
        assert!(rt.sync(&p), "the choice changes what is heard");
        assert_eq!(rt.placed_sounds(first), [0]);
        assert_eq!(rt.sounds(first).len(), 4, "not opened again");
        let ids = whole(&mut p, &rt, first, 0.0, 0);
        assert_eq!((ids.len(), tracks(&p)), (2, vec![("Audio 1", vec![(0.0, 0)])]));
        assert!(!rt.sync(&p));
        // Kept in the file; a clip of the first sound is written as before.
        let text = crate::document::to_json(&p);
        assert!(text.contains("\"sounds\"") && !text.contains("\"stream\""));
        let back = crate::document::from_json(&text).unwrap();
        assert_eq!(back.media[0].sounds, Some(vec![0]));
    }
}
