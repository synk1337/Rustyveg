//! What clips go by when they are moved, trimmed or cut: a picture goes from frame to frame, as nothing
//! can be seen between two of them; a sound alone goes anywhere, to the sample. The sounds grouped with
//! a picture go with it, and when what follows a sound goes along (ripple editing) and has pictures,
//! they stay on frames too.

use rveg_core::{FrameRate, Time};

use crate::edit::{Ripple, video_event, with_group};
use crate::model::{Id, Project, ProjectSettings};

/// The shortest a sound gets by its edges; a picture lasts a frame at least.
const SHORTEST_SOUND: Time = Time::from_millis(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// A picture is concerned: what is at this time now lands on a frame.
    Frames(Time),
    /// Only sound: from sample to sample.
    Free,
}

/// The first picture among these clips and their groups.
pub fn picture_among(p: &Project, ids: &[Id]) -> Option<Id> {
    ids.iter().flat_map(|id| with_group(p, *id)).find(|id| video_event(p, *id).is_some())
}

/// Whether pictures move with what comes after a sound (`mode`): those that start at `from` or later.
fn pictures_after(p: &Project, mode: Ripple, from: Time) -> bool {
    mode == Ripple::All && p.video_tracks.iter().flat_map(|t| &t.events).any(|e| e.start >= from)
}

impl Pace {
    /// To move the clips `ids` by one of them, `held`. When rippling, what follows goes along.
    pub fn moving(p: &Project, ids: &[Id], held: Id, mode: Ripple) -> Pace {
        let start = |id: Id| crate::edit::span(p, id).map(|s| s.0);
        let own = if video_event(p, held).is_some() { Some(held) } else { picture_among(p, &[held]) };
        if let Some(lead) = own.or_else(|| picture_among(p, ids)).and_then(start) {
            return Pace::Frames(lead);
        }
        let first = ids.iter().flat_map(|id| with_group(p, *id)).filter_map(start).min().unwrap_or(Time::ZERO);
        if pictures_after(p, mode, first) { Pace::Frames(Time::ZERO) } else { Pace::Free }
    }

    /// To move an edge of the clips `ids`, or a cut in them, which is at `at`. When rippling, what comes
    /// after `from` goes along.
    pub fn edge(p: &Project, ids: &[Id], at: Time, mode: Ripple, from: Time) -> Pace {
        if picture_among(p, ids).is_some() {
            Pace::Frames(at)
        } else if pictures_after(p, mode, from) {
            Pace::Frames(Time::ZERO)
        } else {
            Pace::Free
        }
    }

    /// To put something new, or to cut, at a place of its own: `sound`, when it has no picture. When
    /// rippling, what comes after makes room.
    pub fn placing(p: &Project, sound: bool, mode: Ripple, at: Time) -> Pace {
        // The picture there is cut in two, and its second half moves.
        let cut = mode == Ripple::All && p.video_tracks.iter().flat_map(|t| &t.events).any(|e| e.end() > at);
        if sound && !cut { Pace::Free } else { Pace::Frames(Time::ZERO) }
    }

    pub fn is_free(self) -> bool {
        self == Pace::Free
    }

    /// Where what is at `from` lands when it is asked to go to `to`. `exact`: that is the place of
    /// something else (a cut, a beat, a marker), that a sound joins exactly.
    pub fn land(self, s: &ProjectSettings, from: Time, to: Time, exact: bool) -> Time {
        match self {
            Pace::Frames(lead) => from + crate::beats::on_frame(lead + (to - from), s.frame_rate) - lead,
            Pace::Free if exact => to,
            // Whole samples: a sound cut in two there goes on as if it had not been.
            Pace::Free => sample(s, to),
        }
    }

    /// The step of a key that asks for `d` (one frame, one pixel…): never nothing.
    pub fn step(self, s: &ProjectSettings, d: Time) -> Time {
        let way = if d < Time::ZERO { -1.0 } else { 1.0 };
        match self {
            Pace::Frames(_) => {
                let frame = s.frame_rate.frame_duration();
                frame.scale((d.seconds().abs() / frame.seconds()).round().max(1.0) * way)
            }
            Pace::Free => Time::from_samples(((d.seconds().abs() * s.sample_rate as f64).round() as i64).max(1), s.sample_rate).scale(way),
        }
    }

    /// The shortest clip an edge leaves.
    pub fn least(self, s: &ProjectSettings) -> Time {
        let frame = s.frame_rate.frame_duration();
        if self.is_free() { SHORTEST_SOUND.min(frame) } else { frame }
    }
}

/// The nearest sample.
pub(crate) fn sample(s: &ProjectSettings, t: Time) -> Time {
    Time::from_samples((t + Time::from_samples(1, s.sample_rate).scale(0.5)).to_samples(s.sample_rate), s.sample_rate)
}

/// `dt`, or the next whole number of frames: room for a sound, or the gap it leaves, as pictures may move.
/// It never makes what moves overlap what stays.
pub(crate) fn up(rate: FrameRate, dt: Time) -> Time {
    let n = rate.frame_at(dt);
    let on = rate.time_of_frame(n);
    if on < dt { rate.time_of_frame(n + 1) } else { on }
}

/// Less than what was asked for, as something is in the way: `dt`, or a little less so that what is at
/// `from` still lands on a frame.
pub(crate) fn short_of(rate: FrameRate, from: Time, dt: Time) -> Time {
    let back = |t: Time| rate.time_of_frame(rate.frame_at(t));
    if dt < Time::ZERO { (up(rate, from + dt) - from).min(Time::ZERO) } else { (back(from + dt) - from).max(Time::ZERO) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{self, tests as clips};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Two pictures that touch at 4 s, a sound grouped with the first one, and two sounds alone that
    /// touch at 2.01 s.
    fn montage() -> (Project, crate::Runtime, [Id; 5]) {
        let (mut p, rt, clock, tone) = clips::project();
        let a = edit::place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        edit::video_event_mut(&mut p, a).unwrap().length = s(8.0);
        let b = edit::split(&mut p, a, s(4.0))[0];
        let with = edit::place_media(&mut p, &rt, tone, s(0.0), 0, 0)[0];
        edit::audio_event_mut(&mut p, with).unwrap().length = s(4.0);
        let group = p.new_id();
        edit::video_event_mut(&mut p, a).unwrap().group = Some(group);
        edit::audio_event_mut(&mut p, with).unwrap().group = Some(group);
        let one = edit::place_media(&mut p, &rt, tone, s(1.0), 0, 1)[0];
        edit::audio_event_mut(&mut p, one).unwrap().length = s(2.0);
        let two = edit::split(&mut p, one, s(2.01))[0];
        (p, rt, [a, b, with, one, two])
    }

    #[test]
    fn a_sound_alone_goes_anywhere_and_a_picture_on_frames() {
        let (p, _, [a, b, with, one, two]) = montage();
        let set = &p.settings;
        let (off, frame) = (Ripple::Off, set.frame_rate.frame_duration());
        let free = Pace::moving(&p, &[one], one, off);
        assert_eq!((free, Pace::moving(&p, &[a], a, off)), (Pace::Free, Pace::Frames(Time::ZERO)));
        // To the sample, and exactly on what it is asked to join.
        let t = free.land(set, s(1.0), s(1.23456789), false);
        assert!((t - s(1.23456789)).0.abs() <= Time::from_samples(1, set.sample_rate).0 / 2 + 1);
        assert_eq!(Time::from_samples(t.to_samples(set.sample_rate), set.sample_rate), t);
        assert_eq!(free.land(set, s(1.0), s(1.23456789), true), s(1.23456789));
        assert_eq!(Pace::moving(&p, &[a], a, off).land(set, s(0.0), s(1.23456789), true), set.frame_rate.time_of_frame(37));
        // With a picture, in its group or among those chosen, the picture decides.
        assert_eq!(Pace::moving(&p, &[with], with, off), Pace::Frames(Time::ZERO));
        assert_eq!(Pace::moving(&p, &[one, b], one, off), Pace::Frames(s(4.0)));
        // Keys: a frame at least for a picture, a sample at least for a sound.
        assert_eq!((Pace::Frames(s(0.0)).step(set, s(-0.001)), free.step(set, s(-0.001))), (Time::ZERO - frame, s(-0.001)));
        assert_eq!(free.step(set, s(1e-9)), Time::from_samples(1, set.sample_rate));
        // The edges too; and a picture that follows keeps its frames, not one that stays.
        assert_eq!(Pace::edge(&p, &[two], s(3.0), off, s(3.0)), Pace::Free);
        assert_eq!(Pace::edge(&p, &[two], s(3.0), Ripple::Tracks, s(3.0)), Pace::Free);
        assert_eq!(Pace::edge(&p, &[two], s(3.0), Ripple::All, s(3.0)), Pace::Frames(Time::ZERO));
        assert_eq!(Pace::edge(&p, &[two], s(3.0), Ripple::All, s(8.0)), Pace::Free);
        assert_eq!(Pace::edge(&p, &[with], s(4.0), off, s(4.0)), Pace::Frames(s(4.0)));
    }

    #[test]
    fn a_sound_off_the_frames_takes_its_picture_from_frame_to_frame() {
        let (mut p, _, [a, _, with, ..]) = montage();
        // Late by a third of a frame, on purpose.
        edit::audio_event_mut(&mut p, with).unwrap().start = s(0.011);
        let pace = Pace::moving(&p, &[with], with, Ripple::Off);
        for by in [0.004, 0.02, 0.5, 1.017] {
            let to = pace.land(&p.settings, s(0.011), s(0.011 + by), false);
            let mut moved = p.clone();
            edit::move_by(&mut moved, &[with], to - s(0.011));
            let picture = edit::video_event(&moved, a).unwrap().start;
            assert_eq!(crate::beats::on_frame(picture, p.settings.frame_rate), picture, "moved by {by}");
            assert_eq!(edit::audio_event(&moved, with).unwrap().start - picture, s(0.011), "still as late");
        }
    }

    /// Whatever is done to a sound alone, wherever its edges are, the pictures stay on frames.
    #[test]
    fn pictures_that_follow_a_sound_stay_on_frames() {
        let (p, rt, [_, _, _, one, two]) = montage();
        let rate = p.settings.frame_rate;
        let least = Pace::Free.least(&p.settings);
        type Edit<'a> = (&'a str, Box<dyn Fn(&mut Project, Ripple) + 'a>);
        let edits: Vec<Edit> = vec![
            ("delete", Box::new(|p, m| edit::delete_ripple(p, &[one], m))),
            ("delete both", Box::new(|p, m| edit::delete_ripple(p, &[one, two], m))),
            ("shorter", Box::new(|p, m| edit::trim_end_ripple(p, one, s(1.777), least, false, m))),
            ("longer", Box::new(|p, m| edit::trim_end_ripple(p, two, s(3.333), least, false, m))),
            ("start", Box::new(|p, m| edit::trim_start_ripple(p, one, s(1.123), least, m))),
            ("slower", Box::new(|p, m| edit::trim_end_ripple(p, one, s(2.5012), least, true, m))),
            ("cut away", Box::new(|p, m| _ = edit::cut_away(p, &[one], s(1.5011), true, least, m))),
            ("split trim", Box::new(|p, m| edit::split_trim(p, one, s(1.2003), s(1.6007), least, m))),
            ("later", Box::new(|p, m| edit::move_ripple(p, &[one], s(0.4321), m))),
            ("earlier", Box::new(|p, m| edit::move_ripple(p, &[one], s(-0.4321), m))),
            ("placed", Box::new(|p, m| {
                let media = edit::audio_event(p, one).unwrap().media;
                let id = p.new_id();
                p.audio_tracks[1].add(crate::model::AudioEvent::new(id, media, s(4.0), s(0.1234)));
                edit::insert_ripple(p, &[id], s(4.0), m);
            })),
            ("shuffled", Box::new(|p, _| _ = edit::shuffle(p, &[two], two, s(0.9)))),
        ];
        for mode in [Ripple::Off, Ripple::Tracks, Ripple::All] {
            for (name, edit) in &edits {
                let mut q = p.clone();
                edit(&mut q, mode);
                for e in q.video_tracks.iter().flat_map(|t| &t.events) {
                    assert_eq!(crate::beats::on_frame(e.start, rate), e.start, "{name}, {mode:?}: a picture at {}", e.start);
                }
                assert!(q.validate().is_ok(), "{name}, {mode:?}");
                // What follows never comes over what stays.
                for t in q.audio_tracks.iter().filter(|_| mode.is_on()) {
                    assert!(t.events.windows(2).all(|w| w[0].end() <= w[1].start), "{name}, {mode:?}");
                }
            }
        }
        drop(rt);
    }

    /// A long session at random, each edit at its pace: no picture ever leaves the frames.
    #[test]
    fn pictures_stay_on_frames_all_along() {
        let mut sounds_between = 0;
        for seed in 1..=300u64 {
            let (mut p, rt, _) = montage();
            let rate = p.settings.frame_rate;
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut dice = move || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 11) as f64 / (1u64 << 53) as f64
            };
            for step in 0..60 {
                let clips: Vec<Id> = p.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id))).collect();
                let Some(&id) = clips.get((dice() * clips.len() as f64) as usize) else { break };
                let (a, b, _) = edit::span(&p, id).unwrap();
                let mode = [Ripple::Off, Ripple::Tracks, Ripple::All][(dice() * 3.0) as usize];
                let (set, by) = (p.settings.clone(), s(dice() * 1.6 - 0.8));
                let edge = |at: Time, mode: Ripple| (Pace::edge(&p, &[id], at, mode, b).land(&set, at, at + by, false).max(Time::ZERO), Pace::edge(&p, &[id], at, mode, b).least(&set));
                let what = (dice() * 15.0) as usize;
                match what {
                    0 | 1 => {
                        let to = Pace::moving(&p, &[id], id, mode).land(&set, a, a + by, false);
                        edit::move_ripple(&mut p, &[id], to - a, mode);
                    }
                    2 => {
                        let (t, least) = edge(a, mode);
                        edit::trim_start_ripple(&mut p, id, t, least, mode);
                    }
                    3 | 4 => {
                        let (t, least) = edge(b, mode);
                        // Not a picture: the fastest it can go says where it ends.
                        let stretch = what == 4 && picture_among(&p, &[id]).is_none();
                        edit::trim_end_ripple(&mut p, id, t, least, stretch, mode);
                    }
                    5 | 6 => {
                        let t = Pace::edge(&p, &[id], Time::ZERO, Ripple::Off, a).land(&set, Time::ZERO, a + (b - a).scale(dice()), false);
                        edit::split(&mut p, id, t);
                    }
                    7 => edit::delete_ripple(&mut p, &[id], mode),
                    13 | 14 => {
                        // Pasted elsewhere, or once more after itself, with what follows making room.
                        let from = with_group(&p, id);
                        let first = from.iter().filter_map(|id| edit::span(&p, *id)).map(|s| s.0).min().unwrap();
                        let end = from.iter().filter_map(|id| edit::span(&p, *id)).map(|s| s.1).max().unwrap();
                        let pace = Pace::moving(&p, &[id], id, Ripple::Off);
                        let mut shift = if what == 13 { pace.land(&set, a, a + s(dice() * 3.0), false) - a } else { end - first };
                        if what == 14 && !pace.is_free() {
                            shift = up(rate, shift);
                        }
                        let mut created = Vec::new();
                        let group = p.new_id();
                        for id in from.clone() {
                            created.push(p.new_id());
                            let new = *created.last().unwrap();
                            if let Some((t, mut e)) = p.video_tracks.iter().enumerate().find_map(|(i, t)| Some((i, t.events.iter().find(|e| e.id == id)?.clone()))) {
                                (e.id, e.start, e.group) = (new, e.start + shift, Some(group));
                                p.video_tracks[t].add(e);
                            } else if let Some((t, mut e)) = p.audio_tracks.iter().enumerate().find_map(|(i, t)| Some((i, t.events.iter().find(|e| e.id == id)?.clone()))) {
                                (e.id, e.start, e.group) = (new, e.start + shift, Some(group));
                                p.audio_tracks[t].add(e);
                            }
                        }
                        let mode = if mode.is_on() { mode } else { Ripple::Tracks };
                        edit::insert_ripple(&mut p, &created, first + shift, mode);
                    }
                    11 | 12 => {
                        // What is under the cursor, or one clip.
                        let ids = if what == 11 { vec![id] } else { clips.clone() };
                        let pace = Pace::edge(&p, &ids, Time::ZERO, mode, a);
                        let t = pace.land(&set, Time::ZERO, a + (b - a).scale(dice()), false);
                        edit::cut_away(&mut p, &ids, t, dice() < 0.5, pace.least(&set), mode);
                    }
                    8 => {
                        let (pace, least) = (Pace::edge(&p, &[id], Time::ZERO, Ripple::Off, b), edge(b, Ripple::Off).1);
                        edit::slide(&mut p, &rt, id, pace.land(&set, a, a + by, false) - a, least);
                    }
                    9 => {
                        let mut sides = vec![id];
                        sides.extend(edit::neighbor(&p, id, false));
                        let pace = Pace::edge(&p, &sides, b, Ripple::Off, b);
                        edit::roll(&mut p, id, false, pace.land(&set, b, b + by, false) - b, pace.least(&set));
                    }
                    _ => _ = edit::shuffle(&mut p, &[id], id, (a + by.scale(4.0)).max(Time::ZERO)),
                }
                for e in p.video_tracks.iter().flat_map(|t| &t.events) {
                    assert_eq!(crate::beats::on_frame(e.start, rate), e.start, "seed {seed}, step {step}: edit {what} ({mode:?}), a picture starts at {}", e.start);
                    assert_eq!(crate::beats::on_frame(e.end(), rate), e.end(), "seed {seed}, step {step}: edit {what} ({mode:?}), a picture ends at {}", e.end());
                }
                assert!(p.validate().is_ok(), "seed {seed}, step {step}: edit {what}");
                sounds_between += p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| crate::beats::on_frame(e.start, rate) != e.start).count();
            }
        }
        assert!(sounds_between > 1000, "sounds did go between the frames");
    }

    /// A sound cut anywhere is heard as if it had not been.
    #[test]
    fn a_sound_cut_between_two_frames_goes_on() {
        let (mut p, rt, [_, _, _, one, two]) = montage();
        edit::delete(&mut p, &[two]);
        let whole = crate::render_audio::render_audio(&p, &rt, Time::ZERO, s(3.0));
        // Each cut before the last one: always in the first part.
        for want in [1.65432, 1.2345678, 1.00037] {
            let at = Pace::Free.land(&p.settings, Time::ZERO, s(want), false);
            assert_eq!(edit::split(&mut p, one, at).len(), 1);
        }
        assert_eq!(crate::render_audio::render_audio(&p, &rt, Time::ZERO, s(3.0)), whole);
    }
}
