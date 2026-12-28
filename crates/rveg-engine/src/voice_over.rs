//! A voice recorded while the montage plays, once it is in a file: where it goes.
//!
//! What was said lands where it was said, and never on top of something else:
//!
//! - on the track that was chosen if nothing is there, otherwise on another track of voices, otherwise on a new
//!   one;
//! - said again from the start of what was recorded there before, it is another take of the same clip
//!   ([`crate::takes`]); said again from the middle of it, what comes before stays as it was;
//! - over a region that loops, each turn is a take.
//!
//! The file holds a little more than the clip shows, the countdown before it and a moment after: a word that
//! started too early is found again by pulling the edge.

use rveg_core::{Curve, Time, tr};

use crate::edit;
use crate::model::{AudioEvent, AudioTrack, Fade, Id, Project};
use crate::pieces::Piece;
use crate::runtime::Runtime;
use crate::takes;

/// One time through what was recorded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    /// On the timeline.
    pub from: Time,
    pub to: Time,
    /// Where `from` is in the file.
    pub at: Time,
}

/// Where a recording goes, chosen before it starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// The track that was asked for. `None`: a new one.
    chosen: Option<Id>,
    /// Where it goes, as long as nothing comes in its way. `None`: on a new track.
    pub track: Option<Id>,
    /// The clip that is said again.
    pub again: Option<Id>,
}

/// Where it went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Landed {
    pub clip: Id,
    pub track: usize,
    /// A take of a clip that was there.
    pub take: bool,
}

/// A clip that starts this long after the recording, in seconds, is said again with it.
const SOON: f64 = 2.0;
/// The ends of a clip are cut in the noise of a room: without this, one would hear a click.
const SOFT: f64 = 0.01;

fn is_voice(p: &Project, e: &AudioEvent) -> bool {
    p.media_item(e.media).is_some_and(|m| m.recorded)
}

fn track_of(p: &Project, id: Id) -> Option<usize> {
    p.audio_tracks.iter().position(|t| t.id == id)
}

/// The track that only has voices recorded here: the last one, if there are several.
pub fn own_track(p: &Project) -> Option<Id> {
    p.audio_tracks.iter().rev().find(|t| !t.events.is_empty() && t.events.iter().all(|e| is_voice(p, e))).map(|t| t.id)
}

/// What a recording from `from` on the track `track` would be.
pub fn aim(p: &Project, track: Option<Id>, from: Time) -> Target {
    let track = track.and_then(|id| track_of(p, id));
    let near = p.settings.frame_rate.frame_duration();
    let again = track.and_then(|i| {
        let mut there = p.audio_tracks[i].events.iter().filter(|e| e.end() > from + near && e.start < from + Time::from_seconds(SOON));
        there.find(|e| is_voice(p, e) && e.at_clock_speed() && edit::with_group(p, e.id).len() == 1)
    });
    let free = track.and_then(|i| if again.is_some() { Some(i) } else { room(p, i, from, from + near) });
    Target { chosen: track.map(|i| p.audio_tracks[i].id), track: free.map(|i| p.audio_tracks[i].id), again: again.map(|e| e.id) }
}

/// Track `chosen` if nothing is on it between `from` and `to`, otherwise one that has only voices.
fn room(p: &Project, chosen: usize, from: Time, to: Time) -> Option<usize> {
    let voices = |t: &AudioTrack| !t.events.is_empty() && t.events.iter().all(|e| is_voice(p, e));
    let free = |i: usize| is_free(&p.audio_tracks[i], from, to, None);
    Some(chosen).filter(|i| free(*i)).or_else(|| (0..p.audio_tracks.len()).find(|i| voices(&p.audio_tracks[*i]) && free(*i)))
}

/// The project as it is heard meanwhile: without what is being said again.
pub fn meanwhile(p: &Project, again: Id, from: Time, until: Option<Time>) -> Project {
    let mut p = p.clone();
    let Some((start, end, _)) = edit::span(&p, again) else { return p };
    let after = until.filter(|u| *u < end && *u > start).and_then(|u| edit::split(&mut p, again, u).first().copied());
    if from <= start {
        edit::delete(&mut p, &[again]);
    } else {
        edit::trim_end(&mut p, again, from.min(end), Time(1));
    }
    debug_assert!(after.is_none_or(|id| edit::span(&p, id).is_some()));
    p
}

fn is_free(t: &AudioTrack, from: Time, to: Time, but: Option<Id>) -> bool {
    t.events.iter().all(|e| Some(e.id) == but || e.end() <= from || e.start >= to)
}

/// The recording `media`, once open, goes on the timeline. `turns`: in order, each a time through it; `until`: the
/// end of the region it was recorded over; `speed`: seconds of the file for one of the timeline, for two clocks
/// never agree. `None`: nothing was recorded.
pub fn land(p: &mut Project, rt: &Runtime, media: Id, turns: &[Turn], target: Target, until: Option<Time>, speed: f64) -> Option<Landed> {
    let turns: Vec<Turn> = turns.iter().copied().filter(|t| t.to > t.from).collect();
    let most = turns.iter().map(|t| t.to - t.from).max()?;
    // A turn that was stopped halfway is there, but does not play.
    let best = turns.iter().rposition(|t| t.to - t.from >= most.scale(0.9))?;
    if let Some(landed) = target.again.and_then(|id| over(p, rt, media, &turns, best, id, until)) {
        return Some(landed);
    }
    let (from, to) = (turns[0].from, turns.iter().map(|t| t.to).max()?);
    let track = lane(p, target.chosen, from, to);
    let id = p.new_id();
    let fade = Fade::new(Time::from_seconds(SOFT).min(most.scale(0.25)), Curve::Linear);
    let speed = if (speed - 1.0).abs() < crate::model::CLOCK { speed } else { 1.0 };
    let clip = AudioEvent { take_offset: turns[0].at, playback_rate: speed, ..AudioEvent::new(id, media, from, to - from) };
    p.audio_tracks[track].add(clip.with_fades(fade, fade));
    let mut all = Vec::new();
    for (i, turn) in turns.iter().enumerate().skip(1) {
        all.extend(add(p, rt, id, media, turn, Some(i + 1)));
    }
    if let Some(first) = takes::list(p, id).first().map(|t| t.id) {
        let name = name_of(p, media, Some(1));
        takes::rename(p, id, first, &name);
        all.insert(0, first);
        all.get(best).iter().for_each(|t| drop(takes::play(p, rt, id, **t)));
    }
    Some(Landed { clip: id, track, take: false })
}

/// The name of a take: that of its file says it all, unless there are several in it.
fn name_of(p: &Project, media: Id, number: Option<usize>) -> String {
    let name = p.media_item(media).map_or("", |m| m.name.as_str());
    number.map_or(String::new(), |n| format!("{} · {n}", name.rsplit_once('.').map_or(name, |n| n.0)))
}

/// A turn becomes a take of the clip `id`.
fn add(p: &mut Project, rt: &Runtime, id: Id, media: Id, turn: &Turn, number: Option<usize>) -> Option<Id> {
    let start = edit::span(p, id)?.0;
    let at = turn.at + (start - turn.from);
    let name = name_of(p, media, number);
    takes::add(p, rt, id, &Piece::of(media, Some((at, at + (turn.to - turn.from)))), &name).ok()
}

/// What was said again is another take of the clip `id`. `None`: there is no room for it.
fn over(p: &mut Project, rt: &Runtime, media: Id, turns: &[Turn], best: usize, id: Id, until: Option<Time>) -> Option<Landed> {
    let (start, end, _) = edit::span(p, id)?;
    let track = edit::locate(p, id)?.track;
    let (from, last) = (turns[0].from, turns.iter().map(|t| t.to).max()?);
    let near = p.settings.frame_rate.frame_duration();
    let lane = &p.audio_tracks[track];
    if end <= from || (from < start && !is_free(lane, from, start, Some(id))) || (last > end && !is_free(lane, end, last, Some(id))) {
        return None;
    }
    // A media that cannot be a take is told before anything is changed.
    let mut tried = p.clone();
    add(&mut tried, rt, id, media, &turns[0], None)?;
    let mut id = id;
    if from > start + near {
        // Said again from the middle: what comes before stays.
        id = edit::split(p, id, from).first().copied()?;
    } else if from < start - near {
        edit::trim_start(p, id, from, near);
    }
    if let Some(until) = until.filter(|u| *u + near < end) {
        edit::split(p, id, until);
    }
    if edit::span(p, id)?.1 < last {
        edit::trim_end(p, id, last, near);
    }
    let several = turns.len() > 1;
    let all: Vec<Option<Id>> = turns.iter().enumerate().map(|(i, t)| add(p, rt, id, media, t, several.then_some(i + 1))).collect();
    let take = all.get(best).copied().flatten()?;
    takes::play(p, rt, id, take);
    Some(Landed { clip: id, track, take: true })
}

/// A track with nothing between `from` and `to`: the one chosen, another one that has only voices, or a new one
/// under the one chosen.
fn lane(p: &mut Project, chosen: Option<Id>, from: Time, to: Time) -> usize {
    let chosen = chosen.and_then(|id| track_of(p, id));
    if let Some(i) = chosen.and_then(|i| room(p, i, from, to)) {
        return i;
    }
    let taken = |name: &str| p.audio_tracks.iter().any(|t| t.name == name);
    let first = tr!("Voice").to_owned();
    let name = if taken(&first) { (2..).map(|n| tr!("Voice {n}", n = n)).find(|n| !taken(n)).unwrap_or(first) } else { first };
    let id = p.new_id();
    let folder = chosen.and_then(|i| p.audio_tracks[i].folder);
    let at = chosen.map_or(p.audio_tracks.len(), |i| i + 1);
    p.audio_tracks.insert(at, AudioTrack { folder, ..AudioTrack::new(id, &name) });
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AudioEvent;
    use crate::slots::tests::{Bench, s};

    fn voice(b: &mut Bench, name: &str, lasts: f64) -> Id {
        let id = b.film(name, (0, 0), lasts, &["Voice"]);
        b.p.media.iter_mut().find(|m| m.id == id).unwrap().recorded = true;
        id
    }

    /// Recorded from `from` to `to`, after a countdown of 3 s.
    fn turn(from: f64, to: f64) -> Turn {
        Turn { from: s(from), to: s(to), at: s(3.0) }
    }

    fn record(b: &mut Bench, name: &str, track: Option<Id>, turns: &[Turn], until: Option<f64>) -> Landed {
        let media = voice(b, name, 60.0);
        let target = aim(&b.p, track, turns[0].from);
        land(&mut b.p, &b.rt, media, turns, target, until.map(s), 1.0).unwrap()
    }

    /// The clips of a track: start, end, the name of the media they play, and from where.
    fn lane_of(b: &Bench, track: usize) -> Vec<(f64, f64, String, f64)> {
        let round = |t: Time| (t.seconds() * 1000.0).round() / 1000.0;
        b.p.audio_tracks[track].events.iter().map(|e| (round(e.start), round(e.end()), b.p.media_item(e.media).unwrap().name.clone(), round(e.take_offset))).collect()
    }

    #[test]
    fn a_voice_lands_where_it_was_said() {
        let mut b = Bench::new();
        let one = record(&mut b, "one.wav", None, &[turn(4.0, 9.5)], None);
        assert_eq!((one.track, one.take, b.p.audio_tracks[0].name.as_str()), (0, false, "Voice"));
        assert_eq!(lane_of(&b, 0), [(4.0, 9.5, "one.wav".into(), 3.0)]);
        let e = edit::audio_event(&b.p, one.clip).unwrap();
        assert!(e.at_own_speed() && e.takes.is_none() && e.fade_in.length == s(0.01));
        // The next sentence, on the track of the voices.
        assert_eq!(own_track(&b.p), Some(b.p.audio_tracks[0].id));
        let voices = own_track(&b.p);
        assert!(!record(&mut b, "two.wav", voices, &[turn(9.5, 12.0)], None).take);
        assert_eq!(lane_of(&b, 0).len(), 2);
        // Two clocks that do not agree.
        let media = voice(&mut b, "long.wav", 60.0);
        let landed = land(&mut b.p, &b.rt, media, &[turn(20.0, 50.0)], Target { chosen: voices, ..Target::default() }, None, 1.0001).unwrap();
        let e = edit::audio_event(&b.p, landed.clip).unwrap();
        assert!(e.at_clock_speed() && (e.playback_rate - 1.0001).abs() < 1e-9);
        assert_eq!(land(&mut b.p, &b.rt, media, &[turn(1.0, 1.0)], Target::default(), None, 1.0), None);
        assert_eq!(b.p.validate(), Ok(()));
    }

    #[test]
    fn nothing_is_covered() {
        let mut b = Bench::new();
        let song = b.film("song.mp3", (0, 0), 60.0, &["Song"]);
        let music = b.p.add_audio_track("Music").id;
        let id = b.p.new_id();
        b.p.audio_tracks[0].add(AudioEvent::new(id, song, s(0.0), s(30.0)));
        b.p.add_audio_track("Effects");
        // On the track of the music: under it, on its own.
        let one = record(&mut b, "one.wav", Some(music), &[turn(5.0, 8.0)], None);
        assert_eq!((one.track, one.take), (1, false));
        assert_eq!(b.p.audio_tracks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Music", "Voice", "Effects"]);
        // Then on the one that has the voices.
        assert_eq!(record(&mut b, "two.wav", Some(music), &[turn(10.0, 12.0)], None).track, 1);
        // Where the music has ended, it is on the track that was chosen.
        assert_eq!(record(&mut b, "three.wav", Some(music), &[turn(31.0, 33.0)], None).track, 0);
        // Across a voice that starts later: beside it.
        let voices = b.p.audio_tracks[1].id;
        let four = record(&mut b, "four.wav", Some(voices), &[turn(8.5, 11.0)], None);
        assert_eq!((four.take, lane_of(&b, 1).len()), (true, 2), "it starts soon enough to be the same sentence");
        let five = record(&mut b, "five.wav", Some(voices), &[turn(1.0, 7.0)], None);
        assert_eq!((five.take, five.track, b.p.audio_tracks[2].name.as_str()), (false, 2, "Voice 2"));
        // A new track, because it was asked for.
        assert_eq!(record(&mut b, "six.wav", None, &[turn(40.0, 41.0)], None).track, 4);
        assert_eq!(b.p.validate(), Ok(()));
    }

    #[test]
    fn said_again_it_is_another_take() {
        let mut b = Bench::new();
        let one = record(&mut b, "one.wav", None, &[turn(4.0, 9.0)], None);
        let voices = own_track(&b.p);
        // Longer: the clip follows.
        let two = record(&mut b, "two.wav", voices, &[turn(4.0, 10.0)], None);
        assert_eq!((two.clip, two.take), (one.clip, true));
        assert_eq!(lane_of(&b, 0), [(4.0, 10.0, "two.wav".into(), 3.0)]);
        assert_eq!(takes::list(&b.p, one.clip).iter().map(|t| (t.name.as_str(), t.playing)).collect::<Vec<_>>(), [("one.wav", false), ("two.wav", true)]);
        // Half a second before it, and shorter: the other takes are where they were.
        let three = record(&mut b, "three.wav", voices, &[turn(3.5, 8.0)], None);
        assert_eq!((three.clip, lane_of(&b, 0)), (one.clip, vec![(3.5, 10.0, "three.wav".into(), 3.0)]));
        let first = takes::list(&b.p, one.clip)[0].id;
        takes::play(&mut b.p, &b.rt, one.clip, first);
        assert_eq!(lane_of(&b, 0), [(3.5, 10.0, "one.wav".into(), 2.5)]);
        // From the middle: what comes before stays.
        let four = record(&mut b, "four.wav", voices, &[turn(7.0, 11.0)], None);
        assert!(four.take && four.clip != one.clip);
        assert_eq!(lane_of(&b, 0), [(3.5, 7.0, "one.wav".into(), 2.5), (7.0, 11.0, "four.wav".into(), 3.0)]);
        // Over a region in it: what comes after stays too.
        record(&mut b, "five.wav", voices, &[turn(8.0, 9.0)], Some(9.0));
        assert_eq!(lane_of(&b, 0)[1..], [(7.0, 8.0, "four.wav".into(), 3.0), (8.0, 9.0, "five.wav".into(), 3.0), (9.0, 11.0, "four.wav".into(), 5.0)]);
        assert_eq!(b.p.validate(), Ok(()));
    }

    #[test]
    fn each_turn_of_a_loop_is_a_take() {
        let mut b = Bench::new();
        let turns = [turn(2.0, 6.0), Turn { at: s(7.2), ..turn(2.0, 6.0) }, Turn { at: s(11.4), ..turn(2.0, 3.0) }];
        let done = record(&mut b, "Voice 1.wav", None, &turns, Some(6.0));
        assert_eq!(takes::list(&b.p, done.clip).iter().map(|t| (t.name.as_str(), t.from.seconds(), t.playing)).collect::<Vec<_>>(), [("Voice 1 · 1", 3.0, false), ("Voice 1 · 2", 7.2, true), ("Voice 1 · 3", 11.4, false)], "the last one that is whole plays");
        assert_eq!(lane_of(&b, 0), [(2.0, 6.0, "Voice 1.wav".into(), 7.2)]);
        // Again over it: all of them are there.
        let voices = own_track(&b.p);
        record(&mut b, "Voice 2.wav", voices, &turns[..2], Some(6.0));
        assert_eq!(takes::list(&b.p, done.clip).len(), 5);
        assert_eq!(lane_of(&b, 0), [(2.0, 6.0, "Voice 2.wav".into(), 7.2)]);
    }

    #[test]
    fn what_is_said_again_is_not_heard_meanwhile() {
        let mut b = Bench::new();
        let one = record(&mut b, "one.wav", None, &[turn(4.0, 9.0)], None);
        let voices = own_track(&b.p);
        let heard = |from: f64, until: Option<f64>| {
            let again = aim(&b.p, voices, s(from)).again?;
            assert_eq!(again, one.clip);
            let p = meanwhile(&b.p, again, s(from), until.map(s));
            Some(p.audio_tracks[0].events.iter().map(|e| (e.start.seconds(), e.end().seconds())).collect::<Vec<_>>())
        };
        assert_eq!(heard(4.0, None), Some(vec![]));
        assert_eq!(heard(2.5, None), Some(vec![]));
        assert_eq!(heard(6.0, None), Some(vec![(4.0, 6.0)]));
        assert_eq!(heard(6.0, Some(7.0)), Some(vec![(4.0, 6.0), (7.0, 9.0)]));
        assert_eq!(heard(1.0, None), None, "far before it");
        assert_eq!(heard(9.0, None), None, "right after it");
        // The sound of a video is not a voice that is said again.
        b.p.media[0].recorded = false;
        let target = aim(&b.p, voices, s(4.0));
        assert_eq!((target.track, target.again), (None, None), "it is not covered either: another track");
        assert_eq!(aim(&b.p, voices, s(9.0)).track, voices);
    }
}
