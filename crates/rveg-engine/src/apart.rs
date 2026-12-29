//! The sound of a recording taken apart by the AI engine: the voice, the music and the sound effects of a
//! video, or the voice and the instruments of a song.
//!
//! Its parts are written once, in a file beside the recording, and become other sounds of the same media, after
//! those it has ([`Apart::first`]). A clip then plays them as it plays the tracks of a recording that keeps the
//! game and the microphone apart: they are cut, moved and slowed down together, and the sound they come from is
//! one choice away ([`play`]). Together they give that sound back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rveg_audio::source::Stretch;
use rveg_audio::voice::VoiceCleanup;
use rveg_audio::{Aside, AudioSource, gain_to_db};
use rveg_core::i18n::{n_, tr};
use rveg_core::{Time, tr};
use rveg_media::Sound;
use serde::{Deserialize, Serialize};

use crate::edit;
use crate::model::{AudioEvent, Fade, Id, MediaItem, MediaSource, Project};
use crate::runtime::Runtime;
use crate::streams::{self, Stream};

/// What was heard in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Someone speaks, with music and sound effects.
    Video,
    /// Someone sings, with instruments.
    Song,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Voice,
    Music,
    Effects,
    /// All that is not the voice of a song: the three below.
    Instruments,
    Drums,
    Bass,
    Others,
}

impl Part {
    pub fn label(self) -> &'static str {
        tr(match self {
            Part::Voice => n_("Voice"),
            Part::Music => n_("Music"),
            Part::Effects => n_("Sound effects"),
            Part::Instruments => n_("Instruments"),
            Part::Drums => n_("Drums"),
            Part::Bass => n_("Bass"),
            Part::Others => n_("Other instruments"),
        })
    }
}

impl Kind {
    /// The tracks of its file, in order.
    pub fn parts(self) -> &'static [Part] {
        match self {
            Kind::Video => &[Part::Voice, Part::Music, Part::Effects],
            Kind::Song => &[Part::Voice, Part::Instruments, Part::Drums, Part::Bass, Part::Others],
        }
    }
}

/// How a clip plays a sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Split {
    /// As it was recorded.
    Whole,
    /// The voice, the music and the sound effects.
    Video,
    /// The voice and the instruments.
    Song,
    /// The voice, the drums, the bass and the rest.
    Band,
}

impl Split {
    pub const ALL: [Split; 4] = [Split::Whole, Split::Video, Split::Song, Split::Band];

    /// What has to be taken apart for it.
    pub fn kind(self) -> Option<Kind> {
        match self {
            Split::Whole => None,
            Split::Video => Some(Kind::Video),
            Split::Song | Split::Band => Some(Kind::Song),
        }
    }

    pub fn parts(self) -> &'static [Part] {
        match self {
            Split::Whole => &[],
            Split::Video => &[Part::Voice, Part::Music, Part::Effects],
            Split::Song => &[Part::Voice, Part::Instruments],
            Split::Band => &[Part::Voice, Part::Drums, Part::Bass, Part::Others],
        }
    }
}

/// One of the sounds of a media, taken apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Apart {
    /// The number of that sound.
    #[serde(default)]
    pub of: usize,
    /// The number of the first of its parts among the sounds of the media; the others follow.
    pub first: usize,
    pub kind: Kind,
    /// The file of its parts, a track for each.
    pub path: PathBuf,
    /// What of the media it holds; `None`: all of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<(Time, Time)>,
    /// How much louder it was than its file, which has a loudest sample.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub gain: f32,
    /// The parts in which nothing is heard.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub silent: Vec<Part>,
}

fn one() -> f32 {
    1.0
}

fn is_one(v: &f32) -> bool {
    *v == 1.0
}

impl Apart {
    /// The number of `part` among the sounds of the media.
    pub fn stream(&self, part: Part) -> Option<usize> {
        self.kind.parts().iter().position(|p| *p == part).map(|k| self.first + k)
    }

    /// The part that is the sound number `stream` of the media.
    pub fn part(&self, stream: usize) -> Option<Part> {
        self.kind.parts().get(stream.checked_sub(self.first)?).copied()
    }

    /// Whether it holds this passage of the media.
    pub fn covers(&self, (from, to): (Time, Time)) -> bool {
        let near = Time::from_millis(1);
        self.span.is_none_or(|(a, b)| from + near >= a && to <= b + near)
    }
}

impl MediaItem {
    /// Which part of one of its sounds the sound number `stream` is.
    pub fn part_of(&self, stream: usize) -> Option<(&Apart, Part)> {
        self.apart.iter().find_map(|a| Some((a, a.part(stream)?)))
    }

    /// The sound recorded that the sound number `stream` comes from: itself, unless it is a part.
    pub fn recorded(&self, stream: usize) -> usize {
        self.part_of(stream).map_or(stream, |(a, _)| a.of)
    }

    /// Its sound number `of` taken apart in this way.
    pub fn taken_apart(&self, of: usize, kind: Kind) -> Option<&Apart> {
        self.apart.iter().find(|a| (a.of, a.kind) == (of, kind))
    }
}

/// The number of a sound that no media has: silence.
pub const NO_SOUND: usize = 65_535;

/// Adds a sound taken apart to a media whose file has `own` sounds, or puts it in the place of the same one, made
/// before. What it says of its numbers does not count. Returns the number of its first part.
pub fn add(p: &mut Project, media: Id, own: usize, mut apart: Apart) -> Option<usize> {
    let m = p.media.iter_mut().find(|m| m.id == media)?;
    if let Some(old) = m.apart.iter_mut().find(|a| (a.of, a.kind) == (apart.of, apart.kind)) {
        apart.first = old.first;
        let first = apart.first;
        *old = apart;
        return Some(first);
    }
    let first = m.apart.iter().map(|a| a.first + a.kind.parts().len()).max().unwrap_or(own).max(own);
    apart.first = first;
    m.apart.push(apart);
    // A number past the last sound was that of a silence: it stays one.
    p.each_timeline_mut(|p| {
        for e in p.audio_tracks.iter_mut().flat_map(|t| &mut t.events) {
            if e.media == media && e.stream >= first {
                e.stream = NO_SOUND;
            }
            for t in e.takes.iter_mut().flat_map(|t| &mut t.all).filter(|t| t.media == media && t.stream >= first) {
                t.stream = NO_SOUND;
            }
        }
    });
    Some(first)
}

/// The sounds recorded that the clip `id` plays, whole or in parts, with the clips that play them.
pub fn recorded(p: &Project, id: Id) -> Vec<(usize, Vec<Id>)> {
    let mut found: Vec<(usize, Vec<Id>)> = Vec::new();
    for (stream, sound) in streams::of_clip(p, id) {
        let Some(m) = edit::audio_event(p, sound).and_then(|e| p.media_item(e.media)) else { continue };
        let of = m.recorded(stream);
        match found.iter_mut().find(|f| f.0 == of) {
            Some(f) => f.1.push(sound),
            None => found.push((of, vec![sound])),
        }
    }
    found.sort();
    found
}

/// How the clip `id` plays the sound number `of` of its media; `None`: some of its parts only, or not at all.
pub fn split_of(p: &Project, id: Id, of: usize) -> Option<Split> {
    let sounds = recorded(p, id).into_iter().find(|f| f.0 == of)?.1;
    let media = p.media_item(edit::audio_event(p, *sounds.first()?)?.media)?;
    let mut plays: Vec<usize> = sounds.iter().filter_map(|s| edit::audio_event(p, *s)).map(|e| e.stream).collect();
    plays.sort_unstable();
    plays.dedup();
    if plays == [of] {
        return Some(Split::Whole);
    }
    Split::ALL.into_iter().skip(1).find(|s| s.kind().and_then(|k| media.taken_apart(of, k)).is_some_and(|a| heard(a, *s) == plays))
}

/// The numbers of the sounds that make `split`, without those in which nothing is heard, unless that is all.
fn heard(a: &Apart, split: Split) -> Vec<usize> {
    let of = |parts: &mut dyn Iterator<Item = &Part>| parts.filter_map(|p| a.stream(*p)).collect::<Vec<_>>();
    let some = of(&mut split.parts().iter().filter(|p| !a.silent.contains(p)));
    if some.is_empty() { of(&mut split.parts().iter().take(1)) } else { some }
}

/// The clip `id` plays the sound number `of` of its media as `split` says. The first part takes its place on its
/// track, the others go with those of the same name, or on tracks below. All sound as it did: its level, its fades
/// and its effects are theirs. The voice alone keeps what makes a voice clearer. Returns whether anything changed.
pub fn play(p: &mut Project, rt: &Runtime, id: Id, of: usize, split: Split) -> bool {
    let Some(sounds) = recorded(p, id).into_iter().find(|f| f.0 == of).map(|f| f.1) else { return false };
    let Some(media) = sounds.first().and_then(|s| edit::audio_event(p, *s)).and_then(|e| p.media_item(e.media)) else { return false };
    let wanted = match split.kind() {
        None => vec![of],
        Some(kind) => match media.taken_apart(of, kind) {
            Some(a) => heard(a, split),
            None => return false,
        },
    };
    let names: Vec<Stream> = wanted.iter().map(|w| Stream { index: *w, name: streams::name_of(p, rt, media.id, *w) }).collect();
    let plays = |p: &Project, id: Id| edit::audio_event(p, id).map(|e| e.stream);
    let mut there: Vec<(usize, Id)> = sounds.iter().filter_map(|s| Some((plays(p, *s)?, *s))).collect();
    there.sort_unstable();
    if there.iter().map(|t| t.0).eq(wanted.iter().copied()) {
        return false;
    }
    // Its place, and all that is done to it.
    let Some(main) = there.first().map(|t| t.1) else { return false };
    let gone: Vec<Id> = there.iter().skip(1).map(|t| t.1).collect();
    edit::delete(p, &gone);
    let Some(e) = edit::audio_event_mut(p, main) else { return false };
    e.stream = wanted[0];
    if wanted.len() > 1 && e.group.is_none() {
        let group = Some(p.new_id());
        if let Some(e) = edit::audio_event_mut(p, main) {
            e.group = group;
        }
    }
    let Some((e, (fade_in, fade_out))) = edit::audio_event(p, main).cloned().map(|e| (e, fades(p, main))) else { return false };
    let mut taken: Vec<usize> = edit::locate(p, main).map(|l| l.track).into_iter().collect();
    for sound in &names[1..] {
        let mut new = AudioEvent { id: p.new_id(), stream: sound.index, fade_in, fade_out, ..e.clone() };
        new.fx.retain(|fx| fx.plugin != VoiceCleanup::INFO.id);
        // Another take has no such part: that of the first clip is enough.
        for t in new.takes.iter_mut().flat_map(|t| { let playing = t.playing; t.all.iter_mut().filter(move |t| t.id != playing) }) {
            t.stream = NO_SOUND;
        }
        streams::add_beside(p, rt, sound, new, &mut taken);
    }
    true
}

/// The fades of a clip alone on its track: those it has, or the crossfades with its neighbors where it is.
fn fades(p: &Project, id: Id) -> (Fade, Fade) {
    let Some((track, at)) = edit::locate(p, id).map(|l| (&p.audio_tracks[l.track], l.index)) else { return Default::default() };
    let e = &track.events[at];
    let before = track.events[..at].iter().rfind(|b| !b.off).filter(|b| b.end() > e.start);
    let after = track.events[at + 1..].iter().find(|a| !a.off).filter(|a| a.start < e.end());
    (
        before.map_or(e.fade_in, |b| Fade { length: b.end().min(e.end()) - e.start, curve: e.transition_curve }),
        after.map_or(e.fade_out, |a| Fade { length: e.end() - a.start, curve: a.transition_curve.reciprocal() }),
    )
}

/// The clips `ids` play what was recorded again, for those that play parts of it: before their media is another
/// one.
pub fn put_back(p: &mut Project, rt: &Runtime, ids: &[Id]) {
    for id in ids {
        for (of, _) in recorded(p, *id) {
            play(p, rt, *id, of, Split::Whole);
        }
    }
}

/// The recording of a media is not the same any more: its parts are those of another one, its clips play what is
/// recorded now.
pub fn forget(p: &mut Project, rt: &Runtime, media: Id) {
    if p.media_item(media).is_none_or(|m| m.apart.is_empty()) {
        return;
    }
    p.each_timeline_mut(|p| {
        let clips: Vec<Id> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media).map(|e| e.id).collect();
        put_back(p, rt, &clips);
    });
    p.media.iter_mut().filter(|m| m.id == media).for_each(|m| m.apart.clear());
}

/// The project for a program that does not know that a sound can be taken apart: each part is the sound of a media of
/// its own, the file it is in. With them, the media they were taken from. `None`: there is nothing apart in it.
pub(crate) fn as_files(p: &Project) -> Option<(Project, HashMap<Id, Id>)> {
    let apart: Vec<(Id, Apart)> = p.media.iter().flat_map(|m| m.apart.iter().map(|a| (m.id, a.clone()))).collect();
    if apart.is_empty() {
        return None;
    }
    let mut p = p.clone();
    let mut of = HashMap::new();
    let files: Vec<(Id, Apart, Id)> = apart.into_iter().map(|(media, a)| {
        let name = a.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let file = p.add_media(&name, MediaSource::File { path: a.path.clone() });
        of.insert(file, media);
        (media, a, file)
    }).collect();
    p.each_timeline_mut(|p| {
        for e in p.audio_tracks.iter_mut().flat_map(|t| &mut t.events) {
            let Some((_, a, file)) = files.iter().find(|(media, a, _)| *media == e.media && a.part(e.stream).is_some()) else { continue };
            (e.media, e.stream) = (*file, e.stream - a.first);
            e.set_offset(e.take_offset - a.span.map_or(Time::ZERO, |s| s.0));
            let louder = gain_to_db(a.gain);
            e.gain_db += louder;
            e.volume.iter_mut().for_each(|v| v.each_value(|v| *v += louder));
        }
    });
    Some((p, of))
}

/// The parts of `a`, read from the file `path`: sounds of a media that lasts `length`. Silent, and why, if they
/// cannot be read: their numbers stay.
pub(crate) fn open(a: &Apart, path: &Path, sample_rate: u32, channels: usize, length: Option<Time>) -> (Vec<Sound>, Option<String>) {
    let parts = a.kind.parts();
    let read = if path.is_file() { rveg_media::open(path, sample_rate, channels, rveg_core::FrameRate::FPS_30) } else { Err(tr!("file not found").into()) };
    let read = read.and_then(|f| if f.sounds.len() == parts.len() { Ok(f.sounds) } else { Err(tr!("unknown error").into()) });
    let problem = read.as_ref().err().map(|e| tr!("the separated sounds cannot be read: {error} ({file})", error = e, file = path.display()));
    let found = read.unwrap_or_default();
    let at = a.span.map_or(Time::ZERO, |s| s.0).to_samples(sample_rate);
    let sounds = parts.iter().enumerate().map(|(i, part)| {
        let source = found.get(i).map(|s| s.audio.clone());
        let aside = if source.is_none() || a.silent.contains(part) { Aside::Silent } else { Aside::Part(a.of) };
        let audio: Arc<dyn AudioSource> = match source {
            Some(whole) if at == 0 && a.gain == 1.0 && a.span.is_none() => whole,
            source => Arc::new(Stretch { sample_rate, channels: source.as_ref().map_or(1, |s| s.channels()), source, at, gain: a.gain, length }),
        };
        Sound { audio, name: part.label().to_owned(), aside: Some(aside) }
    });
    (sounds.collect(), problem)
}

/// A sound in which nothing is heard.
pub(crate) fn silence(sample_rate: u32) -> Arc<dyn AudioSource> {
    Arc::new(Stretch { source: None, sample_rate, channels: 1, at: 0, gain: 1.0, length: None })
}

/// The name of the file of the parts of a recording: `match.mp4` → `match (voice, music, effects).mka`. `sound`:
/// the name of that one, when it has several.
pub fn file_name(recording: &Path, sound: &str, kind: Kind) -> String {
    let stem = recording.file_stem().map_or_else(|| "sound".into(), |s| s.to_string_lossy());
    let of = if sound.is_empty() { String::new() } else { format!(" - {sound}") };
    let what = match kind {
        Kind::Video => tr!("voice, music, effects"),
        Kind::Song => tr!("voice, instruments"),
    };
    crate::template::clean(&format!("{stem}{of} ({what}).mka"))
}

/// Beyond, only what is used of a recording is taken apart.
const LONG: f64 = 600.0;
/// What is taken on each side of it: the clip can be lengthened a little.
const AROUND: Time = Time::from_millis(30_000);

/// What to take apart of a recording that lasts `length`, for `used` of it; `None`: all of it.
pub fn span_for(length: Time, used: &[(Time, Time)]) -> Option<(Time, Time)> {
    if length.seconds() <= LONG || used.is_empty() {
        return None;
    }
    let (a, b) = used.iter().fold((Time::MAX, Time::ZERO), |(a, b), (c, d)| (a.min(*c), b.max(*d)));
    let (a, b) = ((a - AROUND).max(Time::ZERO), (b + AROUND).min(length));
    (b > a && (b - a).seconds() < 0.9 * length.seconds()).then_some((a, b))
}

/// The passages of the sound number `of` of `media` that the clips of the project play in parts, or that `more` will.
pub fn used(p: &Project, media: Id, of: usize, more: &[Id]) -> Vec<(Time, Time)> {
    let Some(m) = p.media_item(media) else { return Vec::new() };
    let is = |e: &&AudioEvent| e.media == media && m.recorded(e.stream) == of && (e.stream != of || more.contains(&e.id));
    p.each_timeline().flat_map(|t| t.audio.iter().flat_map(|t| &t.events).filter(is).map(AudioEvent::played).collect::<Vec<_>>()).collect()
}

/// The sounds taken apart that clips of this timeline play without having them: their file is gone, or the clips play
/// more than what was taken, lengthened since, or moved elsewhere in a long recording.
pub fn lacking(p: &Project, rt: &Runtime) -> Vec<(Id, usize, Kind)> {
    let mut found = Vec::new();
    for e in p.audio_tracks.iter().flat_map(|t| &t.events) {
        let Some((a, _)) = p.media_item(e.media).and_then(|m| m.part_of(e.stream)) else { continue };
        let Some(length) = rt.sound(e.media, a.of).and_then(|s| s.duration()).filter(|_| !rt.is_opening(e.media)) else { continue };
        let (from, to) = e.played();
        let what = (e.media, a.of, a.kind);
        let has_it = !rt.lacks_apart(e.media, a.first) && a.covers((from.max(Time::ZERO).min(length), to.min(length)));
        if !has_it && !found.contains(&what) {
            found.push(what);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::folder;
    use crate::render_audio::AudioRenderer;
    use crate::slots::tests::Bench;
    use crate::slots::{self, Choice};
    use crate::{Document, takes};
    use rveg_audio::AudioBuffer;
    use rveg_core::{Curve, PluginRef};

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    fn apart(of: usize, kind: Kind) -> Apart {
        Apart { of, first: 0, kind, path: format!("Z:/nowhere/{of} {kind:?}.mka").into(), span: None, gain: 1.0, silent: Vec::new() }
    }

    /// The tracks, each with (start, sound number) of its clips.
    fn tracks(p: &Project) -> Vec<(&str, Vec<(f64, usize)>)> {
        p.audio_tracks.iter().map(|t| (t.name.as_str(), t.events.iter().map(|e| (e.start.seconds(), e.stream)).collect())).collect()
    }

    #[test]
    fn a_clip_plays_its_parts_then_its_sound_again() {
        let mut b = Bench::new();
        let film = b.film("match.mp4", (1920, 1080), 60.0, &[""]);
        let (one, two) = (b.clip(0, film, 0.0, 4.0, 10.0), b.clip(0, film, 3.0, 4.0, 30.0));
        let (first, second) = (b.with_sound(one, 0), b.with_sound(two, 0));
        let song = b.film("song.mp3", (2, 2), 60.0, &[""]);
        let id = b.p.new_id();
        b.p.add_audio_track("Audio 2").add(AudioEvent::new(id, song, Time::ZERO, s(20.0)));
        let e = edit::audio_event_mut(&mut b.p, first).unwrap();
        (e.gain_db, e.fade_in) = (-3.0, Fade { length: s(0.5), curve: Curve::Linear });
        e.fx = vec![PluginRef::with_defaults(&VoiceCleanup::INFO), PluginRef::new("rveg.afx.delay", Default::default())];
        let before = b.p.clone();
        assert!(!play(&mut b.p, &b.rt, one, 0, Split::Video), "nothing is apart yet");
        assert_eq!((split_of(&b.p, one, 0), add(&mut b.p, film, 1, apart(0, Kind::Video))), (Some(Split::Whole), Some(1)));

        // From the picture or from the sound: the voice in its place, the others on tracks of their own.
        for clip in [one, second] {
            assert!(play(&mut b.p, &b.rt, clip, 0, Split::Video) && !play(&mut b.p, &b.rt, clip, 0, Split::Video));
        }
        assert_eq!(tracks(&b.p), [("A", vec![(0.0, 1), (3.0, 1)]), ("Audio 2", vec![(0.0, 0)]), ("Music", vec![(0.0, 2), (3.0, 2)]), ("Sound effects", vec![(0.0, 3), (3.0, 3)])]);
        assert_eq!((split_of(&b.p, one, 0), edit::with_group(&b.p, two).len()), (Some(Split::Video), 4));
        let (voice, music) = (&b.p.audio_tracks[0].events[0], &b.p.audio_tracks[2].events[0]);
        assert_eq!((voice.id, voice.fx.len(), music.fx.len(), music.gain_db, music.take_offset, music.fade_in), (first, 2, 1, -3.0, s(10.0), voice.fade_in));
        // Over the start of the next one: it fades as the voice does, even if that one stays whole.
        assert_eq!((voice.fade_out.length, music.fade_out.length), (Time::ZERO, s(1.0)));

        // Its instruments: the tracks of the other parts serve again, or not.
        assert_eq!(add(&mut b.p, film, 1, Apart { silent: vec![Part::Bass], ..apart(0, Kind::Song) }), Some(4));
        assert!(play(&mut b.p, &b.rt, one, 0, Split::Band));
        assert_eq!((split_of(&b.p, one, 0), recorded(&b.p, one)[0].1.len()), (Some(Split::Band), 3), "no bass is heard");
        assert_eq!(tracks(&b.p)[0].1, [(0.0, 4), (3.0, 1)]);
        assert_eq!(tracks(&b.p)[4..], [("Drums", vec![(0.0, 6)]), ("Other instruments", vec![(0.0, 8)])]);

        // Made again: the same numbers.
        assert_eq!(add(&mut b.p, film, 1, Apart { gain: 1.5, ..apart(0, Kind::Video) }), Some(1));
        assert_eq!((b.p.media[0].apart.len(), b.p.media[0].apart[0].gain), (2, 1.5));
        // Back to what it was.
        assert!(play(&mut b.p, &b.rt, first, 0, Split::Whole) && play(&mut b.p, &b.rt, two, 0, Split::Whole));
        assert_eq!((&b.p.audio_tracks[0], &b.p.audio_tracks[1]), (&before.audio_tracks[0], &before.audio_tracks[1]));
        assert!(b.p.audio_tracks[2..].iter().all(|t| t.events.is_empty()));
        // Its project is for the editors that know of it.
        let version = |p: &Project| serde_json::from_str::<serde_json::Value>(&crate::document::to_json(p)).unwrap()["version"].clone();
        assert_eq!(version(&b.p), 5);
        assert_eq!(version(&before), 1);
    }

    #[test]
    fn only_one_sound_of_a_recording_that_has_several_is_taken_apart() {
        let mut b = Bench::new();
        let film = b.film("obs.mkv", (1920, 1080), 60.0, &["Game", "Mic"]);
        let clips = crate::pieces::place(&mut b.p, &b.rt, &crate::pieces::Piece::whole(film), Time::ZERO, 0, 0);
        add(&mut b.p, film, 2, Apart { silent: vec![Part::Voice], ..apart(0, Kind::Video) });
        assert_eq!(recorded(&b.p, clips[0]).iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1]);
        assert!(play(&mut b.p, &b.rt, clips[0], 0, Split::Video));
        // Nobody speaks in the game: no empty track for that.
        assert_eq!(tracks(&b.p), [("Game", vec![(0.0, 3)]), ("Mic", vec![(0.0, 1)]), ("Sound effects", vec![(0.0, 4)])]);
        assert_eq!((split_of(&b.p, clips[0], 0), split_of(&b.p, clips[0], 1), split_of(&b.p, clips[0], 7)), (Some(Split::Video), Some(Split::Whole), None));
        // One of the parts deleted by hand: neither whole nor in parts.
        let effects = b.p.audio_tracks[2].events[0].id;
        edit::delete(&mut b.p, &[effects]);
        assert_eq!(split_of(&b.p, clips[0], 0), None);
        assert!(play(&mut b.p, &b.rt, clips[0], 0, Split::Whole) && tracks(&b.p)[0].1 == [(0.0, 0)]);
    }

    #[test]
    fn a_silence_stays_one_when_a_media_has_more_sounds() {
        let mut b = Bench::new();
        let (film, other) = (b.film("two.mkv", (64, 36), 60.0, &["Game", "Mic"]), b.film("one.mp4", (64, 36), 60.0, &[""]));
        let clips = crate::pieces::place(&mut b.p, &b.rt, &crate::pieces::Piece::whole(film), Time::ZERO, 0, 0);
        let take = takes::add(&mut b.p, &b.rt, clips[0], &crate::pieces::Piece::whole(other), "").unwrap();
        // As it was written before: the number after the last sound.
        for t in b.p.audio_tracks[1].events[0].takes.iter_mut().flat_map(|t| &mut t.all).filter(|t| t.media == other) {
            assert_eq!(t.stream, NO_SOUND);
            t.stream = 1;
        }
        add(&mut b.p, other, 1, apart(0, Kind::Video));
        takes::play(&mut b.p, &b.rt, clips[0], take);
        assert_eq!(b.p.audio_tracks.iter().map(|t| t.events[0].stream).collect::<Vec<_>>(), [0, NO_SOUND]);
        // In parts, then another take: it is heard once.
        play(&mut b.p, &b.rt, clips[0], 0, Split::Video);
        let first = takes::list(&b.p, clips[0])[0].id;
        takes::play(&mut b.p, &b.rt, clips[0], first);
        assert_eq!(b.p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.stream == 0).count(), 1);
    }

    #[test]
    fn another_media_takes_the_place_of_a_clip_in_parts() {
        let mut b = Bench::new();
        let (film, other) = (b.film("a.mp4", (1920, 1080), 60.0, &[""]), b.film("b.mp4", (1920, 1080), 60.0, &[""]));
        let clip = b.clip(0, film, 0.0, 4.0, 10.0);
        b.with_sound(clip, 0);
        add(&mut b.p, film, 1, apart(0, Kind::Video));
        play(&mut b.p, &b.rt, clip, 0, Split::Video);
        // Another passage of the same one stays in parts.
        slots::fill(&mut b.p, &b.rt, &[clip], &Choice { best: Some(s(40.0)), ..Choice::whole(film) }).unwrap();
        assert_eq!(recorded(&b.p, clip)[0].1.len(), 3);
        slots::fill(&mut b.p, &b.rt, &[clip], &Choice::whole(other)).unwrap();
        let sounds: Vec<(Id, usize)> = b.p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.media, e.stream)).collect();
        assert_eq!(sounds, [(other, 0)]);
        // The recording itself is another one: its clips play it whole.
        let again = b.clip(0, film, 10.0, 4.0, 10.0);
        b.with_sound(again, 0);
        play(&mut b.p, &b.rt, again, 0, Split::Video);
        forget(&mut b.p, &b.rt, film);
        assert!(b.p.media[0].apart.is_empty() && streams::of_clip(&b.p, again).len() == 1 && streams::of_clip(&b.p, again)[0].0 == 0);
    }

    #[test]
    fn a_long_recording_is_taken_apart_where_it_is_used() {
        assert_eq!(span_for(s(600.0), &[(s(5.0), s(9.0))]), None);
        assert_eq!(span_for(s(3600.0), &[(s(1000.0), s(1010.0)), (s(20.0), s(40.0))]), Some((Time::ZERO, s(1040.0))));
        assert_eq!(span_for(s(700.0), &[(s(5.0), s(699.0))]), None, "nearly all of it");
        let mut b = Bench::new();
        let film = b.film("stream.mp4", (64, 36), 3600.0, &[""]);
        let (one, two) = (b.clip(0, film, 0.0, 4.0, 100.0), b.clip(0, film, 10.0, 4.0, 2000.0));
        let (first, second) = (b.with_sound(one, 0), b.with_sound(two, 0));
        assert_eq!(used(&b.p, film, 0, &[second]), [(s(2000.0), s(2004.0))]);
        let a = Apart { span: Some((s(1970.0), s(2034.0))), ..apart(0, Kind::Video) };
        assert!(a.covers((s(2000.0), s(2004.0))) && !a.covers((s(2000.0), s(2040.0))));
        add(&mut b.p, film, 1, a);
        play(&mut b.p, &b.rt, second, 0, Split::Video);
        // Moved elsewhere in it, it needs more.
        assert!(lacking(&b.p, &b.rt).is_empty());
        edit::audio_event_mut(&mut b.p, second).unwrap().take_offset = s(500.0);
        assert_eq!(lacking(&b.p, &b.rt), [(film, 0, Kind::Video)]);
        edit::audio_event_mut(&mut b.p, second).unwrap().take_offset = s(2000.0);
        // What will be needed for both.
        let mut all = used(&b.p, film, 0, &[first]);
        all.dedup();
        assert_eq!(all, [(s(100.0), s(104.0)), (s(2000.0), s(2004.0))]);
    }

    /// A recording, one of its passages taken apart at twice its level: three steady parts that add up.
    fn on_disk(name: &str) -> Option<(PathBuf, Project, Id, Id)> {
        rveg_media::tools()?;
        let dir = folder(name);
        let steady = |v: f32, len: usize| {
            let mut b = AudioBuffer::new(1, len);
            b.channel_mut(0).fill(v);
            b
        };
        std::fs::write(dir.join("match.wav"), rveg_audio::wav::encode_wav16(&steady(0.5, 48_000 * 4), 48_000)).unwrap();
        let path = dir.join("match (voice, music, effects).mka");
        let mut file = rveg_media::tracks::Tracks::create(&path, 48_000, 1, &["Voice", "Music", "Sound effects"]).unwrap();
        file.write(&[0.1, 0.05, 0.1].map(|v| steady(v, 48_000 * 2))).unwrap();
        file.finish().unwrap();
        let mut p = Project::default();
        let media = p.add_media("match.wav", MediaSource::File { path: dir.join("match.wav") });
        add(&mut p, media, 1, Apart { path, span: Some((s(1.0), s(3.0))), gain: 2.0, ..apart(0, Kind::Video) });
        let clip = p.new_id();
        p.add_audio_track("A").add(AudioEvent::new(clip, media, Time::ZERO, s(4.0)));
        Some((dir, p, media, clip))
    }

    fn heard_at(p: &Project, rt: &Runtime, at: f64) -> f32 {
        let mut out = AudioBuffer::new(2, 256);
        AudioRenderer::new().render(p, rt, (at * 48_000.0) as i64, &mut out);
        out.channel(0)[100]
    }

    #[test]
    fn the_parts_are_read_from_their_file() {
        let Some((dir, mut p, media, clip)) = on_disk("apart-read") else { return };
        let mut rt = Runtime::for_project(&p);
        assert_eq!((rt.own_sounds(media), rt.sounds(media).len(), rt.placed_sounds(media), rt.error(media)), (1, 4, vec![0], None));
        assert_eq!(rt.sounds(media)[2].name, "Music");
        assert_eq!(rt.sounds(media)[2].aside, Some(Aside::Part(0)));
        assert!((heard_at(&p, &rt, 2.0) - 0.5).abs() < 1e-3);
        play(&mut p, &rt, clip, 0, Split::Video);
        // At their place, at their level, and silent around.
        for (at, level) in [(0.5, 0.0), (1.2, 0.5), (2.8, 0.5), (3.5, 0.0)] {
            assert!((heard_at(&p, &rt, at) - level).abs() < 1e-3, "{at}: {}", heard_at(&p, &rt, at));
        }
        // The recording is not opened again for another sound of it.
        let own = rt.sound(media, 0).unwrap();
        p.media[0].apart[0].gain = 1.0;
        assert!(rt.sync(&p) && Arc::ptr_eq(&own, &rt.sound(media, 0).unwrap()));
        assert!((heard_at(&p, &rt, 2.0) - 0.25).abs() < 1e-3);
        // Their file is gone: silence, and it is said; then it is back.
        let (path, away) = (p.media[0].apart[0].path.clone(), dir.join("away.mka"));
        std::fs::rename(&path, &away).unwrap();
        rt.forget_apart(media);
        assert!(rt.sync(&p) && rt.lacks_apart(media, 1) && !rt.is_offline(media));
        assert!(rt.error(media).is_some_and(|e| e.contains("voice, music, effects")));
        assert_eq!((rt.sounds(media).len(), heard_at(&p, &rt, 2.0)), (4, 0.0));
        assert_eq!(lacking(&p, &rt), [(media, 0, Kind::Video)]);
        std::fs::rename(&away, &path).unwrap();
        rt.forget_apart(media);
        assert!(rt.sync(&p) && !rt.lacks_apart(media, 1) && !rt.sync(&p));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn their_file_goes_with_the_project() {
        let Some((dir, mut p, media, clip)) = on_disk("apart-goes") else { return };
        let rt = Runtime::for_project(&p);
        play(&mut p, &rt, clip, 0, Split::Video);
        // Gathered in a folder.
        let found = crate::gather::look(&p, &rt);
        let to = dir.join("Gathered");
        let made = crate::gather::gather(&p, &Default::default(), &rt, &found, &Default::default(), &to, &Default::default()).unwrap();
        assert_eq!((made.files, found.missing.len()), (2, 0));
        let gathered = Document::open(&made.project).unwrap().project;
        let there = |p: &Project| p.media[0].files().map(|f| f.to_string_lossy().replace('\\', "/")).collect::<Vec<_>>();
        assert_eq!(there(&gathered), ["Media/match.wav", "Media/match (voice, music, effects).mka"]);
        // An export does not go over it.
        let own = p.media[0].apart[0].path.clone();
        assert!(crate::export::is_a_source(&p, &rt, &own));

        // In a template, as the music of the montage.
        let made = crate::template::make(&p, &rt, &Default::default());
        assert_eq!(made.files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>(), ["files/1-match.wav", "files/2-match (voice, music, effects).mka"]);
        assert_eq!(tracks(&made.project).len(), 3);
        // Without its file, the montage plays what was recorded.
        std::fs::remove_file(&own).unwrap();
        let made = crate::template::make(&p, &rt, &Default::default());
        assert_eq!((made.files.len(), made.project.media[0].apart.len(), tracks(&made.project)[0].1.clone()), (1, 0, vec![(0.0, 0)]));
        assert!(p.media_item(media).is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn other_programs_get_a_file_for_each_part() {
        let Some((dir, mut p, media, clip)) = on_disk("apart-xml") else { return };
        let rt = Runtime::for_project(&p);
        assert!(play(&mut p, &rt, clip, 0, Split::Video));
        let e = edit::audio_event_mut(&mut p, clip).unwrap();
        (e.start, e.length, e.take_offset) = (s(1.0), s(1.0), s(1.5));
        let (files, of) = as_files(&p).unwrap();
        let e = edit::audio_event(&files, clip).unwrap();
        assert_eq!((of[&e.media], e.stream, e.take_offset), (media, 0, s(0.5)));
        assert!((e.gain_db - 6.02).abs() < 0.01);
        let to = dir.join("edit.xml");
        let written = crate::exchange::sent(&p, &to).unwrap();
        assert_eq!(written.left.missing, 0, "{:?}", written.left);
        let text = std::fs::read_to_string(&to).unwrap();
        assert!(text.contains("effects%29.mka") || text.contains("effects).mka"), "{text}");
        std::fs::remove_dir_all(dir).ok();
    }
}
