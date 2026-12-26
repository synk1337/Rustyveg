//! What is taken from a media before it goes on the timeline: all of it, or the piece chosen
//! between an in and an out point, with its picture, its sound or both.
//!
//! The in and out points of a media belong to the view ([`crate::document::View::marks`]): they
//! are found again on reopening, without a step of the history for each of them. The pieces kept
//! aside ([`crate::model::Part`]) belong to the project.

use std::collections::{HashMap, HashSet};

use rveg_core::{FrameRate, Time};

use crate::edit::{self, DEFAULT_STILL_LENGTH, Footprint, Ripple};
use crate::model::{Id, Part, Project};
use crate::runtime::Runtime;

/// What to place of a media.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub media: Id,
    /// From its in point to its out point, in the media's time (`None`: all of it).
    pub range: Option<(Time, Time)>,
    pub video: bool,
    pub audio: bool,
}

impl Piece {
    pub fn whole(media: Id) -> Piece {
        Piece::of(media, None)
    }

    pub fn of(media: Id, range: Option<(Time, Time)>) -> Piece {
        Piece { media, range, video: true, audio: true }
    }
}

/// The whole frames of `rate` that `t` holds, at least one.
fn whole_frames(t: Time, rate: FrameRate, round: impl Fn(f64) -> f64) -> Time {
    rate.time_of_frame((round(t.seconds() * rate.fps()) as i64).max(1))
}

/// `range` kept within a media of this length, `None` if nothing is left of it (or if the media
/// has no length: a still image, a generator).
pub fn within(range: (Time, Time), length: Option<Time>) -> Option<(Time, Time)> {
    let (a, b) = (range.0.max(Time::ZERO), range.1.min(length?));
    (b > a).then_some((a, b))
}

/// Where `piece` starts in its media, and the room it takes on the timeline. With a picture, it
/// lasts a whole number of the project's frames: pieces placed one after another neither overlap
/// nor leave a gap.
pub fn footprint(p: &Project, rt: &Runtime, piece: &Piece) -> (Time, Footprint) {
    let all = edit::footprint(rt, piece.media);
    let any = !all.sounds.is_empty();
    let (mut video, mut audio) = (all.video && piece.video, any && piece.audio);
    if !video && !audio {
        // Only its picture is wanted, but it has none (or the reverse): what there is.
        (video, audio) = (all.video, any);
    }
    let rate = p.settings.frame_rate;
    let length = rt.duration(piece.media);
    let (start, length) = match (length, piece.range.and_then(|r| within(r, length))) {
        (None, _) => (Time::ZERO, DEFAULT_STILL_LENGTH),
        (Some(d), None) if video => (Time::ZERO, whole_frames(d, rate, |n| (n + 1e-6).floor())),
        (Some(d), None) => (Time::ZERO, d),
        (Some(d), Some((a, b))) if video => {
            let rounded = whole_frames(b - a, rate, f64::round);
            // Not past the end of the media: its beginning would show.
            (a, if a + rounded > d { whole_frames(d - a, rate, |n| (n + 1e-6).floor()) } else { rounded })
        }
        (Some(_), Some((a, b))) => (a, b - a),
    };
    (start, Footprint { video, sounds: if audio { all.sounds } else { Vec::new() }, length })
}

/// Places `piece` on the timeline at `at` (see [`edit::place_media`]). Returns the clips created.
pub fn place(p: &mut Project, rt: &Runtime, piece: &Piece, at: Time, video_track: usize, audio_track: usize) -> Vec<Id> {
    insert(p, rt, piece, at, (video_track, audio_track), Ripple::Off).0
}

/// [`place`], what follows making room for it according to `ripple`. Returns the clips created
/// and their length.
pub fn insert(p: &mut Project, rt: &Runtime, piece: &Piece, at: Time, tracks: (usize, usize), ripple: Ripple) -> (Vec<Id>, Time) {
    let (offset, footprint) = footprint(p, rt, piece);
    (edit::place_events(p, rt, piece.media, offset, &footprint, at, tracks, ripple), footprint.length)
}

/// How many times each media is on the timeline: a clip and its sound count for one.
pub fn uses(p: &Project) -> HashMap<Id, usize> {
    let mut seen = HashSet::new();
    let mut uses = HashMap::new();
    let video = p.each_timeline().flat_map(|t| t.video).flat_map(|t| &t.events).map(|e| (e.media, e.group));
    let events = video.chain(p.each_timeline().flat_map(|t| t.audio).flat_map(|t| &t.events).map(|e| (e.media, e.group)));
    for (media, group) in events {
        if group.is_none_or(|g| seen.insert((media, g))) {
            *uses.entry(media).or_insert(0) += 1;
        }
    }
    uses
}

/// What the timeline plays of a media: (clip, from, to), in the media's time, from its beginning.
/// A clip and its sound count for one.
pub fn used_parts(p: &Project, media: Id) -> Vec<(Id, Time, Time)> {
    let mut parts: Vec<(Id, Time, Time)> = Vec::new();
    let mut groups = HashSet::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media) {
        // A velocity envelope may go back: its lowest and highest points.
        let times = (0..=16).map(|k| e.source_seconds(e.length.scale(f64::from(k) / 16.0)));
        let (a, b) = times.fold((f64::MAX, f64::MIN), |(a, b), t| (a.min(t), b.max(t)));
        groups.extend(e.group);
        parts.push((e.id, Time::from_seconds(a), Time::from_seconds(b)));
    }
    for e in p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media && !e.group.is_some_and(|g| groups.contains(&g))) {
        let (a, b) = e.played();
        parts.push((e.id, a, b));
    }
    parts.sort_by_key(|(id, a, _)| (*a, *id));
    parts
}

/// Keeps the piece `range` of a media aside, under `name`. The pieces of a media stay in the
/// order of their in points.
pub fn keep(p: &mut Project, media: Id, range: (Time, Time), name: &str) -> Option<Id> {
    if range.1 <= range.0 {
        return None;
    }
    let id = p.new_id();
    let m = p.media.iter_mut().find(|m| m.id == media)?;
    m.parts.push(Part { id, name: name.to_owned(), start: range.0, end: range.1 });
    m.parts.sort_by_key(|part| (part.start, part.end, part.id));
    Some(id)
}

/// The piece `id`, with the media it comes from.
pub fn part(p: &Project, id: Id) -> Option<(Id, &Part)> {
    p.media.iter().find_map(|m| m.parts.iter().find(|part| part.id == id).map(|part| (m.id, part)))
}

pub fn part_mut(p: &mut Project, id: Id) -> Option<&mut Part> {
    p.media.iter_mut().flat_map(|m| &mut m.parts).find(|part| part.id == id)
}

/// Removes the pieces `ids`; the clips made from them stay on the timeline.
pub fn remove(p: &mut Project, ids: &[Id]) {
    for m in &mut p.media {
        m.parts.retain(|part| !ids.contains(&part.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Document, View, from_json_with_view, to_json, to_json_with_view};
    use crate::model::{MediaSource, ProjectSettings};
    use crate::streams::Stream;
    use rveg_core::params::values;
    use rveg_core::{Envelope, PluginRef};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A sound of 4.01 s and a still image.
    fn project() -> (Project, Runtime, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, frame_rate: FrameRate::FPS_25, ..Default::default() });
        let clip = rveg_audio::source::sfx::impact(48_000, 4.01, 3);
        let path = std::env::temp_dir().join(format!("rustyveg-pieces-{}-{:?}.wav", std::process::id(), std::thread::current().id()));
        std::fs::write(&path, rveg_audio::wav::encode_wav16(&clip.data, clip.sample_rate)).unwrap();
        let sound = p.add_media("Sound", MediaSource::File { path: path.clone() });
        let still = p.add_media("Red", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([])), width: 64, height: 36 });
        let rt = Runtime::for_project(&p);
        std::fs::remove_file(path).unwrap();
        (p, rt, sound, still)
    }

    #[test]
    fn a_piece_is_placed_from_its_in_point() {
        let (mut p, rt, sound, still) = project();
        let piece = Piece::of(sound, Some((s(1.0), s(2.5))));
        let ids = place(&mut p, &rt, &piece, s(10.0), 0, 0);
        assert_eq!(ids.len(), 1);
        let e = edit::audio_event(&p, ids[0]).unwrap();
        assert_eq!((e.start, e.length, e.take_offset), (s(10.0), s(1.5), s(1.0)));
        // Past the end of the media: only what exists; nothing of it: the whole media.
        assert_eq!(footprint(&p, &rt, &Piece::of(sound, Some((s(3.0), s(9.0))))).1.length, rt.duration(sound).unwrap() - s(3.0));
        assert_eq!(footprint(&p, &rt, &Piece::of(sound, Some((s(7.0), s(9.0))))), footprint(&p, &rt, &Piece::whole(sound)));
        // Only its picture, but it has none: its sound all the same.
        assert!(footprint(&p, &rt, &Piece { audio: false, ..piece }).1.sounds == [Stream::default()]);
        // A still image has no in and out points.
        assert_eq!(footprint(&p, &rt, &Piece::of(still, Some((s(1.0), s(2.0))))), (Time::ZERO, Footprint { video: true, sounds: Vec::new(), length: DEFAULT_STILL_LENGTH }));
    }

    #[test]
    fn a_picture_lasts_whole_frames() {
        let rate = FrameRate::FPS_25;
        assert_eq!(whole_frames(s(4.01), rate, |n| (n + 1e-6).floor()), s(4.0));
        assert_eq!(whole_frames(s(4.0), rate, |n| (n + 1e-6).floor()), s(4.0));
        assert_eq!(whole_frames(s(0.001), rate, f64::round), s(0.04));
    }

    #[test]
    fn uses_are_counted_once_with_their_sound() {
        let (mut p, rt, sound, still) = project();
        assert!(uses(&p).is_empty() && used_parts(&p, sound).is_empty());
        place(&mut p, &rt, &Piece::of(sound, Some((s(2.0), s(3.0)))), s(0.0), 0, 0);
        let first = place(&mut p, &rt, &Piece::of(sound, Some((s(0.5), s(1.0)))), s(5.0), 0, 0)[0];
        assert_eq!((uses(&p)[&sound], uses(&p).get(&still)), (2, None));
        assert_eq!(used_parts(&p, sound).iter().map(|(_, a, b)| (*a, *b)).collect::<Vec<_>>(), [(s(0.5), s(1.0)), (s(2.0), s(3.0))]);
        assert_eq!(used_parts(&p, sound)[0].0, first);
        // A picture and its sound are one clip; its envelope goes back.
        let group = Some(p.new_id());
        let id = place(&mut p, &rt, &Piece::whole(still), s(0.0), 0, 0)[0];
        let (e, g) = (edit::video_event_mut(&mut p, id).unwrap(), group);
        (e.group, e.media, e.take_offset, e.length, e.velocity) = (g, sound, s(3.0), s(2.0), Some(Envelope::constant(-1.0)));
        edit::audio_event_mut(&mut p, first).unwrap().group = group;
        assert_eq!(uses(&p)[&sound], 2);
        let used = used_parts(&p, sound);
        assert_eq!(used.len(), 2);
        assert!((used[0].1 - s(1.0)).seconds().abs() < 1e-3 && (used[0].2 - s(3.0)).seconds().abs() < 1e-3, "{used:?}");
    }

    #[test]
    fn parts_are_kept_in_order_and_saved() {
        let (mut p, _, sound, _) = project();
        let bare = to_json(&p);
        assert!(!bare.contains("parts"), "nothing more in the file of a project without parts");
        let b = keep(&mut p, sound, (s(2.0), s(3.0)), "B").unwrap();
        let a = keep(&mut p, sound, (s(1.0), s(1.5)), "A").unwrap();
        assert!(keep(&mut p, sound, (s(1.0), s(1.0)), "empty").is_none());
        assert_eq!(p.media_item(sound).unwrap().parts.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!(part(&p, b).map(|(m, x)| (m, x.start, x.end)), Some((sound, s(2.0), s(3.0))));
        part_mut(&mut p, a).unwrap().end = s(1.75);
        // The in and out points go with the view, not with the history.
        let view = View { marks: [(sound, (s(0.5), s(2.0)))].into(), ..Default::default() };
        let (back, back_view) = from_json_with_view(&to_json_with_view(&p, &view)).unwrap();
        assert_eq!((back, &back_view), (p.clone(), &view));
        let bad = View { marks: [(sound, (s(2.0), s(0.5)))].into(), ..Default::default() };
        assert!(from_json_with_view(&to_json_with_view(&p, &bad)).unwrap().1.marks.is_empty());
        let mut d = Document::new(p.clone());
        d.view = view;
        assert!(d.is_dirty() && d.history.is_empty());
        remove(&mut p, &[a]);
        assert_eq!(p.media_item(sound).unwrap().parts.len(), 1);
        // An identifier is never given twice, even by a file whose counter is late.
        p.next_id = 1;
        let mut back = from_json_with_view(&to_json(&p)).unwrap().0;
        assert!(back.new_id() > b);
    }
}
