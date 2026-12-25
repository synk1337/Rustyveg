//! Placing sound effects: a sound goes on the timeline by the moment it strikes (the crack of a
//! whip, the middle of a whoosh, the end of a riser: see [`rveg_audio::sounds::moment`]), on a
//! track where nothing else plays.

use std::path::Path;
use std::sync::Arc;

use rveg_audio::AudioSource;
use rveg_audio::sounds::moment;
use rveg_core::{Time, tr};

use crate::model::{AudioEvent, Fade, Id, MediaSource, Pitch, Project};
use crate::runtime::Runtime;

/// A file longer than this is not a sound effect (seconds).
const EFFECT_WITHIN: f64 = rveg_audio::sounds::STRIKES_WITHIN;
/// Fades given to an ambience, which would otherwise start and stop dead.
const AMBIENCE_FADE: Time = Time(rveg_core::FLICKS_PER_SECOND / 2);

/// What a sound takes on the timeline: its length, and the moment it strikes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub length: Time,
    pub moment: Time,
}

impl Shape {
    pub fn of(src: &dyn AudioSource) -> Option<Shape> {
        Some(Shape { length: src.duration()?, moment: Time::from_seconds(moment(src)) })
    }

    /// Start and end on the timeline, and how much of its beginning is left out, for the sound
    /// to strike at `at`: before the project's start, its beginning is cut.
    pub fn at(&self, at: Time) -> (Time, Time, Time) {
        let start = at - self.moment;
        let skipped = (Time::ZERO - start).max(Time::ZERO);
        (start.max(Time::ZERO), start + self.length, skipped)
    }
}

/// Reads the sound of a file, whole (long files take a while: not on the interface's thread).
pub fn open(path: &Path, sample_rate: u32) -> Result<Arc<dyn AudioSource>, String> {
    crate::runtime::open_file(path, sample_rate, 2, rveg_core::FrameRate::FPS_30, &mut |_| ())?.sounds.into_iter().next().map(|s| s.audio).ok_or_else(|| tr!("no sound in this file").into())
}

/// Is this media a sound effect: a generated one (not the test tone, nor the demo music), or a
/// short sound file?
pub fn is_effect(p: &Project, rt: &Runtime, media: Id) -> bool {
    match p.media_item(media).map(|m| &m.source) {
        Some(MediaSource::AudioGenerator { generator }) => !matches!(generator.plugin.as_str(), "rveg.gen.tone" | "rveg.gen.demo_song" | rveg_audio::source::METRONOME_ID),
        Some(MediaSource::File { .. }) => !rt.has_video(media) && rt.duration(media).is_some_and(|d| d.seconds() <= EFFECT_WITHIN),
        _ => false,
    }
}

/// Where the clip strikes, from its start, if it plays that moment of its media (`moment`).
pub fn strike(e: &AudioEvent, moment: Time) -> Option<Time> {
    let local = e.locals_of(&[moment]).first()?.1;
    (local > Time::ZERO && local < e.length).then_some(local)
}

/// The audio track where a sound from `start` to `end` goes: `wanted` if nothing plays there at
/// that time, otherwise the first free one among those that hold only sound effects.
/// `None`: a track of its own, to be created.
pub fn track_for(p: &Project, rt: &Runtime, start: Time, end: Time, wanted: Option<usize>) -> Option<usize> {
    let free = |i: usize| p.audio_tracks[i].events.iter().all(|e| e.end() <= start || e.start >= end);
    if let Some(i) = wanted.filter(|i| *i < p.audio_tracks.len() && free(*i)) {
        return Some(i);
    }
    let effects = |i: usize| p.audio_tracks[i].events.iter().all(|e| e.group.is_none() && is_effect(p, rt, e.media));
    (0..p.audio_tracks.len()).find(|&i| effects(i) && free(i))
}

/// Places `media` so that it strikes at `at` (see [`track_for`] for the track). Returns the clip.
pub fn place(p: &mut Project, rt: &Runtime, media: Id, shape: Shape, at: Time, wanted: Option<usize>) -> Id {
    let (start, end, skipped) = shape.at(at);
    let track = track_for(p, rt, start, end, wanted).unwrap_or_else(|| {
        let same = p.audio_tracks.iter().filter(|t| t.name.starts_with(tr!("Sound effects"))).count();
        let name = if same == 0 { tr!("Sound effects").to_owned() } else { format!("{} {}", tr!("Sound effects"), same + 1) };
        p.add_audio_track(&name);
        p.audio_tracks.len() - 1
    });
    let id = p.new_id();
    let mut e = AudioEvent::new(id, media, start, end - start);
    e.take_offset = skipped;
    // An effect played faster is higher, like the thing that makes it.
    e.pitch = Pitch::Tape;
    if is_ambience(p, media) {
        let fade = AMBIENCE_FADE.min(e.length.scale(0.25));
        (e.fade_in, e.fade_out) = (Fade { length: fade, ..Default::default() }, Fade { length: fade, ..Default::default() });
    }
    p.audio_tracks[track].add(e);
    id
}

fn is_ambience(p: &Project, media: Id) -> bool {
    matches!(p.media_item(media).map(|m| &m.source), Some(MediaSource::AudioGenerator { generator }) if generator.plugin == "rveg.gen.ambience")
}

/// The sound of `media` changed from `old` to `new`: the clips that played it whole play it whole
/// again, and strike at the same time as before.
pub fn refit(p: &mut Project, media: Id, old: Shape, new: Shape) {
    for t in &mut p.audio_tracks {
        for e in t.events.iter_mut().filter(|e| e.media == media) {
            refit_clip(e, old, new);
        }
        t.sort();
    }
}

fn refit_clip(e: &mut AudioEvent, old: Shape, new: Shape) {
    let tolerance = Time::from_seconds(0.002);
    let (from, to) = (e.take_offset, e.source_time(e.length));
    // Whole, or missing only what would come before the start of the project.
    let whole = (from <= tolerance || e.start == Time::ZERO) && (to - old.length).max(old.length - to) <= tolerance;
    if e.velocity.is_some() {
        return;
    }
    if !whole || e.group.is_some() {
        // A part of it: it stays where it is, within the new sound.
        let left = (new.length - e.take_offset).scale(1.0 / e.playback_rate);
        if left > Time::ZERO {
            e.length = e.length.min(left);
        }
        return;
    }
    let at = e.start + (old.moment - from).scale(1.0 / e.playback_rate);
    let start = at - new.moment.scale(1.0 / e.playback_rate);
    let skipped = (Time::ZERO - start).max(Time::ZERO);
    e.start = start.max(Time::ZERO);
    e.take_offset = skipped.scale(e.playback_rate);
    e.length = (new.length - e.take_offset).scale(1.0 / e.playback_rate);
    let most = e.length.scale(0.5);
    e.fade_in.length = e.fade_in.length.min(most);
    e.fade_out.length = e.fade_out.length.min(most);
}

/// Gives another sound to the clip `id`, which goes on striking at the same time.
pub fn replace(p: &mut Project, id: Id, media: Id, old: Shape, new: Shape) {
    for t in &mut p.audio_tracks {
        if let Some(e) = t.events.iter_mut().find(|e| e.id == id) {
            refit_clip(e, old, new);
            e.media = media;
        }
        t.sort();
    }
}

/// The media of the project that is `source`, or a new one.
pub fn media_for(p: &mut Project, name: &str, source: &MediaSource) -> Id {
    match p.media.iter().find(|m| m.source == *source) {
        Some(m) => m.id,
        None => p.add_media(name, source.clone()),
    }
}

/// A media of its own for the clip `id`, when others play the same one: what is changed in its
/// sound then changes only it. Returns the media it plays.
pub fn make_own(p: &mut Project, id: Id) -> Option<Id> {
    let media = crate::edit::audio_event(p, id)?.media;
    if uses(p, media) > 1 {
        let copy = p.media_item(media)?.clone();
        let own = p.add_media(&copy.name, copy.source);
        crate::edit::audio_event_mut(p, id)?.media = own;
        return Some(own);
    }
    Some(media)
}

/// How many clips play this media.
pub fn uses(p: &Project, media: Id) -> usize {
    p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media).count() + p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProjectSettings;
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn sound(p: &mut Project, name: &str) -> Id {
        let sound = rveg_audio::sounds::library().into_iter().find(|s| s.name == name).unwrap();
        media_for(p, name, &MediaSource::AudioGenerator { generator: sound.generator })
    }

    fn shape(rt: &Runtime, media: Id) -> Shape {
        Shape::of(rt.audio(media).unwrap().as_ref()).unwrap()
    }

    #[test]
    fn a_sound_strikes_on_the_cut_on_a_free_track() {
        let mut p = Project::new(ProjectSettings::default());
        let song = p.add_media("Song", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.demo_song", values([("length", 30.0.into())])) });
        let music = p.new_id();
        p.add_audio_track("Music").add(AudioEvent::new(music, song, s(0.0), s(30.0)));
        let whoosh = sound(&mut p, "Deep whoosh");
        assert_eq!(sound(&mut p, "Deep whoosh"), whoosh, "the same sound is not added twice");
        let rt = Runtime::for_project(&p);
        assert!(is_effect(&p, &rt, whoosh) && !is_effect(&p, &rt, song));
        let shape = shape(&rt, whoosh);
        assert!(shape.moment > s(0.3));

        // Aimed at the music's track: nothing is mixed into the music, a track is made.
        let a = place(&mut p, &rt, whoosh, shape, s(5.0), Some(0));
        assert_eq!((p.audio_tracks.len(), p.audio_tracks[0].events.len()), (2, 1));
        let e = p.audio_tracks[1].events[0].clone();
        assert_eq!((e.id, e.start + shape.moment, e.length), (a, s(5.0), shape.length));
        assert_eq!(strike(&e, shape.moment), Some(shape.moment));
        // The next one goes on the same track, unless it would overlap.
        place(&mut p, &rt, whoosh, shape, s(8.0), None);
        assert_eq!((p.audio_tracks.len(), p.audio_tracks[1].events.len()), (2, 2));
        place(&mut p, &rt, whoosh, shape, s(8.2), Some(1));
        assert_eq!((p.audio_tracks.len(), p.audio_tracks[2].events.len()), (3, 1));
        assert_ne!(p.audio_tracks[1].name, p.audio_tracks[2].name);
        // At the very beginning: its head is left out, it still strikes on time.
        place(&mut p, &rt, whoosh, shape, s(0.1), None);
        let e = &p.audio_tracks[1].events[0];
        assert_eq!((e.start, e.take_offset), (Time::ZERO, shape.moment - s(0.1)));
        assert_eq!(strike(e, shape.moment), Some(s(0.1)));
        assert_eq!(e.source_time(e.length), shape.length);
    }

    #[test]
    fn a_changed_sound_still_strikes_at_the_same_time() {
        let mut p = Project::new(ProjectSettings::default());
        let whoosh = sound(&mut p, "Deep whoosh");
        let impact = sound(&mut p, "Cinematic impact");
        let rt = Runtime::for_project(&p);
        let (old, hit) = (shape(&rt, whoosh), shape(&rt, impact));
        let a = place(&mut p, &rt, whoosh, old, s(5.0), None);
        let b = place(&mut p, &rt, whoosh, old, s(9.0), None);
        // `b` only plays its first half second.
        crate::edit::audio_event_mut(&mut p, b).unwrap().length = s(0.5);
        let start_b = crate::edit::audio_event(&p, b).unwrap().start;
        let new = Shape { length: s(3.0), moment: s(1.3) };
        refit(&mut p, whoosh, old, new);
        let e = crate::edit::audio_event(&p, a).unwrap();
        assert_eq!((e.start, e.length), (s(3.7), s(3.0)));
        let e = crate::edit::audio_event(&p, b).unwrap();
        assert_eq!((e.start, e.length), (start_b, s(0.5)));
        // Another sound in its place: it starts where the first one struck.
        replace(&mut p, a, impact, new, hit);
        let e = crate::edit::audio_event(&p, a).unwrap();
        assert_eq!((e.media, e.start, e.length), (impact, s(5.0), hit.length));
        // Longer than what comes before it: cut at the project's start, and back.
        let c = place(&mut p, &rt, impact, hit, s(1.0), None);
        replace(&mut p, c, whoosh, hit, new);
        let e = crate::edit::audio_event(&p, c).unwrap();
        assert_eq!((e.start, strike(e, new.moment)), (Time::ZERO, Some(s(1.0))));
        replace(&mut p, c, impact, new, hit);
        assert_eq!(crate::edit::audio_event(&p, c).map(|e| (e.start, e.length)), Some((s(1.0), hit.length)));
    }

    #[test]
    fn a_strike_follows_the_speed_of_the_clip() {
        let mut e = AudioEvent::new(Id(1), Id(2), s(5.0), s(4.0));
        assert_eq!(strike(&e, s(1.0)), Some(s(1.0)));
        e.velocity = Some(rveg_core::Envelope::constant(0.5));
        let at = strike(&e, s(1.0)).unwrap();
        assert!((at.seconds() - 2.0).abs() < 1e-6);
        assert_eq!(strike(&e, s(3.0)), None, "never reached");
    }

    #[test]
    fn a_clip_can_have_its_own_sound() {
        let mut p = Project::new(ProjectSettings::default());
        let rain = sound(&mut p, "Rain");
        let rt = Runtime::for_project(&p);
        let shape = shape(&rt, rain);
        assert_eq!((shape.length, shape.moment), (s(20.0), Time::ZERO));
        let a = place(&mut p, &rt, rain, shape, s(0.0), None);
        assert!(p.audio_tracks[0].events[0].fade_in.length > Time::ZERO, "an ambience fades in");
        assert_eq!(make_own(&mut p, a), Some(rain), "alone: nothing to copy");
        let b = place(&mut p, &rt, rain, shape, s(30.0), None);
        let own = make_own(&mut p, b).unwrap();
        assert!(own != rain && uses(&p, rain) == 1 && uses(&p, own) == 1);
    }
}
