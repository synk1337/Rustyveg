//! Recordings of the same moment, put side by side by what they heard ([`rveg_audio::align`]): the
//! cameras of a concert, a camera and a recorder, a game and the webcam beside it.
//!
//! 1. [`Clips::of`] looks at the clips: what plays together moves together, and what is not at its own
//!    speed is left alone.
//! 2. [`listen`] compares them two by two, then links them from the surest pair to the least sure one.
//!    A camera that heard nothing of the first one may have heard the second one. It can take a while
//!    and does not touch the project.
//! 3. [`Clips::align`] moves them, in the project as it is by then.
//!
//! What has nothing in common with the others stays where it is: a clip in the wrong place would be
//! worse than one that was not moved.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rveg_audio::AudioSource;
use rveg_audio::align::{Match, Print, compare};
use rveg_core::{Time, tr};

use crate::beats::on_frame;
use crate::edit::{self, Kind};
use crate::model::{AudioEvent, AudioTrack, Id, Project, VideoEvent, VideoTrack};
use crate::runtime::Runtime;
use crate::timelines;

/// Two clocks further apart than this over a clip (seconds) are heard, and seen: its speed is set
/// right.
const APART: f64 = 0.010;
/// Two places of the same recording this close (seconds) are the same one.
const SAME: f64 = 0.2;
/// The most sounds of a recording that are compared.
const SOUNDS: usize = 3;

/// Something recorded: its sounds, and the part of it that counts.
#[derive(Clone, Debug)]
pub struct Recording {
    pub media: Id,
    pub sounds: Vec<Arc<dyn AudioSource>>,
    pub part: (Time, Time),
}

impl Recording {
    /// All of a media; `None`: it has no sound.
    pub fn of(rt: &Runtime, media: Id) -> Option<Recording> {
        let placed: Vec<_> = rt.placed_sounds(media).into_iter().filter_map(|k| rt.sound(media, k)).take(SOUNDS).collect();
        let sounds = if placed.is_empty() { rt.audio(media).into_iter().collect() } else { placed };
        (!sounds.is_empty()).then(|| Recording { media, sounds, part: (Time::ZERO, rt.duration(media).unwrap_or(Time::MAX)) })
    }
}

/// From a moment in one time to the same one in another: `at + rate × t` (seconds).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Clock {
    pub at: f64,
    pub rate: f64,
}

impl Clock {
    pub const SAME: Clock = Clock { at: 0.0, rate: 1.0 };

    pub fn of(self, t: f64) -> f64 {
        self.at + self.rate * t
    }

    /// `self`, then `next`.
    pub fn then(self, next: Clock) -> Clock {
        Clock { at: next.of(self.at), rate: self.rate * next.rate }
    }

    pub fn back(self) -> Clock {
        Clock { at: -self.at / self.rate, rate: 1.0 / self.rate }
    }
}

impl From<Match> for Clock {
    fn from(m: Match) -> Clock {
        Clock { at: m.shift, rate: 1.0 + m.drift }
    }
}

/// Recordings of the same moment: their numbers, and from the time of the first one to theirs. The
/// first one is the reference.
pub type Moment = Vec<(usize, Clock)>;

/// Finds which of `recordings` heard the same moment, and how they go together. `first`: the one to
/// take as a reference, otherwise the longest of each moment. Those that go with no other are in none.
/// `each`: how far it is (0..1), and whether to go on; `None`: stopped.
pub fn listen(recordings: &[Recording], first: Option<usize>, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Vec<Moment>> {
    // Each sound is listened to once, however many clips play it.
    let mut wanted: Vec<(Id, usize, &Arc<dyn AudioSource>)> = Vec::new();
    for r in recordings {
        for (k, s) in r.sounds.iter().enumerate() {
            if wanted.iter().all(|w| (w.0, w.1) != (r.media, k)) {
                wanted.push((r.media, k, s));
            }
        }
    }
    let length = |s: &Arc<dyn AudioSource>| s.duration().unwrap_or(Time::ZERO).seconds() as f32;
    let whole: f32 = wanted.iter().map(|w| length(w.2)).sum::<f32>().max(0.001);
    let mut prints: HashMap<(Id, usize), Print> = HashMap::new();
    let mut before = 0.0;
    for (media, k, s) in &wanted {
        let long = length(s);
        prints.insert((*media, *k), Print::of(&***s, &|x| each(0.4 * (before + x * long) / whole))?);
        before += long;
    }
    // The best of what two recordings share.
    let against = |a: &Recording, b: &Recording, of: (f32, f32), all: bool| -> Option<Option<Match>> {
        let mut best: Option<Match> = None;
        let count = (a.sounds.len() * b.sounds.len()) as f32;
        for (i, x) in a.sounds.iter().enumerate() {
            for (j, y) in b.sounds.iter().enumerate() {
                let done = (i * b.sounds.len() + j) as f32;
                let (p, q) = (&prints[&(a.media, i)], &prints[&(b.media, j)]);
                let (of_a, of_b) = if all { ((Time::ZERO, p.length()), (Time::ZERO, q.length())) } else { (a.part, b.part) };
                let found = compare((&**x, p), of_a, (&**y, q), of_b, &|x| each(of.0 + of.1 * (done + x) / count));
                if !each(of.0 + of.1 * (done + 1.0) / count) {
                    return None;
                }
                best = best.into_iter().chain(found).max_by(|a, b| a.score.total_cmp(&b.score));
            }
        }
        Some(best)
    };

    let n = recordings.len();
    let pairs: Vec<(usize, usize)> = (0..n).flat_map(|i| (i + 1..n).map(move |j| (i, j))).filter(|(i, j)| recordings[*i].media != recordings[*j].media).collect();
    let mut links: Vec<(usize, usize, Match)> = Vec::new();
    for (k, (i, j)) in pairs.iter().enumerate() {
        let of = (0.4 + 0.45 * k as f32 / pairs.len() as f32, 0.45 / pairs.len() as f32);
        links.extend(against(&recordings[*i], &recordings[*j], of, false)?.map(|m| (*i, *j, m)));
    }
    // The same song on two evenings: a part that goes better with another part of that recording, and
    // the other way round, is not linked to this one.
    let better = |i: usize, j: usize, score: f32| links.iter().any(|l| l.2.score > score && ((l.0 == i && recordings[l.1].media == recordings[j].media) || (l.1 == i && recordings[l.0].media == recordings[j].media)));
    let mut sure: Vec<(usize, usize, Match)> = links.iter().copied().filter(|(i, j, m)| !(better(*i, *j, m.score) && better(*j, *i, m.score))).collect();
    sure.sort_by(|a, b| b.2.score.total_cmp(&a.2.score));

    let mut moments: Vec<Moment> = (0..n).map(|i| vec![(i, Clock::SAME)]).collect();
    for (i, j, m) in sure {
        join(&mut moments, i, j, m.into());
    }
    // Several takes of the same song: where they were in their recording says nothing any more.
    let takes = |moments: &[Moment], media: Id| {
        moments.iter().any(|m| {
            let of: Vec<Clock> = m.iter().filter(|(i, _)| recordings[*i].media == media).map(|(_, c)| *c).collect();
            of.iter().any(|c| (c.at - of[0].at).abs() > SAME)
        })
    };
    // Parts of the same recording: as far apart as when it was made, when one of them is known.
    let same = |moments: &mut Vec<Moment>| {
        for i in 0..n {
            for j in i + 1..n {
                let media = recordings[i].media;
                let known = |i: usize| moments.iter().any(|m| m.len() > 1 && m.iter().any(|x| x.0 == i));
                if recordings[j].media == media && (known(i) || known(j)) && !takes(moments, media) {
                    join(moments, i, j, Clock::SAME);
                }
            }
        }
    };
    same(&mut moments);
    // Those left alone may have shared something out of what is played of them.
    let cut = |r: &Recording| r.sounds.iter().any(|s| length(s) as f64 > (r.part.1.min(Time::from_seconds(1e6)) - r.part.0).seconds() + 1.0);
    let mut tried: HashSet<(Id, Id)> = HashSet::new();
    let mut whole: Vec<(usize, usize, Match)> = Vec::new();
    let alone: Vec<usize> = moments.iter().filter(|m| m.len() == 1).map(|m| m[0].0).collect();
    for (k, i) in alone.iter().enumerate() {
        for j in (0..n).filter(|j| recordings[*j].media != recordings[*i].media) {
            let (a, b) = (&recordings[*i], &recordings[j]);
            if (cut(a) || cut(b)) && tried.insert((a.media.min(b.media), a.media.max(b.media))) {
                whole.extend(against(a, b, (0.85 + 0.15 * k as f32 / alone.len() as f32, 0.0), true)?.map(|m| (*i, j, m)));
            }
        }
    }
    whole.sort_by(|a, b| b.2.score.total_cmp(&a.2.score));
    for (i, j, m) in whole {
        if !takes(&moments, recordings[i].media) && !takes(&moments, recordings[j].media) {
            join(&mut moments, i, j, m.into());
        }
    }
    same(&mut moments);

    moments.retain(|m| m.len() > 1);
    let long = |i: usize| recordings[i].part.1.min(Time::from_seconds(1e6)) - recordings[i].part.0;
    for m in &mut moments {
        let first = first.filter(|f| m.iter().any(|x| x.0 == *f)).or_else(|| m.iter().map(|x| x.0).max_by_key(|i| (long(*i), std::cmp::Reverse(*i))));
        let from = m.iter().find(|x| Some(x.0) == first).map_or(Clock::SAME, |x| x.1.back());
        m.iter_mut().for_each(|x| x.1 = from.then(x.1));
        m.sort_by_key(|x| (Some(x.0) != first, x.0));
    }
    Some(moments)
}

/// `i` and `j` are of the same moment: so are those already with them. `clock`: from the time of `i`
/// to that of `j`.
fn join(moments: &mut Vec<Moment>, i: usize, j: usize, clock: Clock) {
    let find = |x: usize| moments.iter().enumerate().find_map(|(k, m)| m.iter().find(|y| y.0 == x).map(|y| (k, y.1)));
    let (Some((a, to_i)), Some((b, to_j))) = (find(i), find(j)) else { return };
    if a == b {
        return;
    }
    let between = to_i.then(clock).then(to_j.back());
    let other = std::mem::take(&mut moments[b]);
    moments[a].extend(other.into_iter().map(|(k, c)| (k, between.then(c))));
    moments.remove(b);
}

/// Clips to align, each with those of its group.
#[derive(Clone, Debug, Default)]
pub struct Clips {
    /// One clip of each, the one that is listened to.
    ids: Vec<Id>,
    pub recordings: Vec<Recording>,
    /// The number of the one that stays where it is.
    pub first: Option<usize>,
    /// Those whose speed was changed: they are left alone.
    pub other_speed: Vec<Id>,
}

/// What became of the clips.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Aligned {
    /// Those in time with each other, the ones that stayed in place included.
    pub together: Vec<Id>,
    /// How many of them were not already.
    pub moved: usize,
    /// How many had their speed set right, to follow another clock.
    pub clocks: usize,
    /// Those with nothing in common with the others.
    pub alone: Vec<Id>,
    /// Those that would be before the start of the timeline.
    pub early: Vec<Id>,
}

/// What is common to the events of both kinds.
#[derive(Copy, Clone)]
struct Played {
    media: Id,
    start: Time,
    length: Time,
    offset: Time,
    rate: f64,
    /// At its own speed, but for the clock.
    steady: bool,
}

fn played(p: &Project, id: Id) -> Option<Played> {
    let of_video = |e: &VideoEvent| Played { media: e.media, start: e.start, length: e.length, offset: e.take_offset, rate: e.playback_rate, steady: e.at_clock_speed() };
    let of_audio = |e: &AudioEvent| Played { media: e.media, start: e.start, length: e.length, offset: e.take_offset, rate: e.playback_rate, steady: e.at_clock_speed() };
    edit::video_event(p, id).map(of_video).or_else(|| edit::audio_event(p, id).map(of_audio))
}

impl Clips {
    /// The clips `ids` that have a sound; `first`: the one that stays where it is.
    pub fn of(p: &Project, rt: &Runtime, ids: &[Id], first: Option<Id>) -> Clips {
        let mut clips = Clips::default();
        let mut seen: HashSet<Id> = HashSet::new();
        for id in ids {
            let group = edit::with_group(p, *id);
            if !group.iter().all(|m| seen.insert(*m)) {
                continue;
            }
            let sounds: Vec<&AudioEvent> = group.iter().filter_map(|m| edit::audio_event(p, *m)).filter(|e| rt.sound(e.media, e.stream).is_some()).collect();
            // The longest sound; without one, the picture whose sound was taken away.
            let (main, heard) = match sounds.iter().max_by_key(|e| (e.length, std::cmp::Reverse(e.id))) {
                Some(e) => {
                    let mut streams: Vec<usize> = sounds.iter().filter(|s| (s.media, s.start, s.take_offset) == (e.media, e.start, e.take_offset)).map(|s| s.stream).collect();
                    streams.sort_unstable();
                    streams.dedup();
                    (e.id, streams.into_iter().filter_map(|k| rt.sound(e.media, k)).take(SOUNDS).collect())
                }
                None => {
                    let silent = group.iter().filter_map(|m| edit::video_event(p, *m)).filter(|e| rt.has_audio(e.media)).max_by_key(|e| e.length);
                    let Some(e) = silent else { continue };
                    (e.id, Recording::of(rt, e.media).map(|r| r.sounds).unwrap_or_default())
                }
            };
            let Some(e) = played(p, main) else { continue };
            if !e.steady {
                clips.other_speed.push(main);
                continue;
            }
            if first.is_some_and(|f| group.contains(&f)) {
                clips.first = Some(clips.ids.len());
            }
            clips.ids.push(main);
            clips.recordings.push(Recording { media: e.media, sounds: heard, part: (e.offset, e.offset + e.length.scale(e.rate)) });
        }
        clips
    }

    /// Whether there is something to compare.
    pub fn can(&self) -> bool {
        self.recordings.iter().any(|r| r.media != self.recordings[0].media)
    }

    /// Puts the clips where [`listen`] found them. Those trimmed or moved since are where they should
    /// be too; those deleted are forgotten.
    pub fn align(&self, p: &mut Project, rt: &Runtime, moments: &[Moment]) -> Aligned {
        let mut done = Aligned::default();
        let crossed = crossings(p);
        let here = |p: &Project, i: usize| self.ids.get(i).copied().filter(|id| edit::span(p, *id).is_some());
        let mut settled: HashSet<Id> = HashSet::new();
        let mut moves: Vec<(Id, Vec<Id>)> = Vec::new();
        for moment in moments {
            let mut there = moment.iter().filter_map(|(i, c)| Some((here(p, *i)?, *c)));
            let Some((first, of_first)) = there.next() else { continue };
            let Some(e) = played(p, first) else { continue };
            // From the timeline to the reference, then to each of them.
            let to_first = Clock { at: e.offset.seconds() - e.rate * e.start.seconds(), rate: e.rate }.then(of_first.back());
            let there: Vec<(Id, Clock)> = there.map(|(id, c)| (id, to_first.then(c))).collect();
            if there.is_empty() {
                continue;
            }
            let mut group: Vec<(Id, Time)> = Vec::new();
            for (id, clock) in there {
                if set_clock(p, id, clock.rate) {
                    done.clocks += 1;
                }
                let Some(e) = played(p, id) else { continue };
                // Exact in its middle: what is left of the difference of the clocks is the same at
                // both ends.
                let half = e.length.seconds() / 2.0;
                let middle = (e.offset.seconds() + e.rate * half - clock.at) / clock.rate;
                group.push((id, Time::from_seconds(middle - half) - e.start));
            }
            // Before the start of the timeline: everything makes room, if there is nothing else there;
            // otherwise what goes past is cut.
            let earliest = |p: &Project, id: Id, dt: Time| edit::with_group(p, id).into_iter().filter_map(|m| edit::span(p, m)).map(|s| s.0 + dt).min().unwrap_or(Time::ZERO);
            let before = group.iter().map(|(id, dt)| earliest(p, *id, *dt)).min().unwrap_or(Time::ZERO);
            let ours: HashSet<Id> = group.iter().map(|g| g.0).chain([first]).flat_map(|id| edit::with_group(p, id)).collect();
            if before < Time::ZERO && events(p).all(|id| ours.contains(&id)) {
                let rate = p.settings.frame_rate;
                let room = rate.time_of_frame(rate.frame_at(Time::ZERO - before) + 1);
                edit::move_by(p, &[first], room);
                group.iter_mut().for_each(|g| g.1 += room);
            }
            done.together.push(first);
            settled.extend(edit::with_group(p, first));
            for (id, dt) in group {
                let Some((start, end, _)) = edit::span(p, id) else { continue };
                if end + dt < p.settings.frame_rate.frame_duration().scale(2.0) {
                    done.early.push(id);
                    continue;
                }
                done.together.push(id);
                if put(p, rt, id, dt) || edit::span(p, id).is_some_and(|s| (s.0 - start).seconds().abs() > 1e-6) {
                    done.moved += 1;
                }
                moves.push((id, edit::with_group(p, id)));
            }
        }
        let known: HashSet<usize> = moments.iter().flatten().map(|m| m.0).collect();
        done.alone = (0..self.ids.len()).filter(|i| !known.contains(i)).filter_map(|i| here(p, i)).collect();
        // Those that now play at the same time go on tracks of their own.
        let moving: HashSet<Id> = moves.iter().flat_map(|m| m.1.iter().copied()).collect();
        settled.extend(events(p).filter(|id| !moving.contains(id)));
        moves.sort_by_key(|(id, _)| edit::span(p, *id).map(|s| s.0));
        for (_, members) in moves {
            for id in &members {
                make_room(p, *id, &members, &settled, &crossed);
            }
            settled.extend(members);
        }
        done
    }
}

/// What a multicam timeline was made of.
#[derive(Clone, Debug, PartialEq)]
pub struct Multicam {
    /// Its media.
    pub timeline: Id,
    /// The media in time with others.
    pub together: Vec<Id>,
    /// Those with nothing in common with the others, or without a sound: at the end.
    pub alone: Vec<Id>,
    pub clocks: usize,
}

/// Room between what was not recorded at the same time (seconds).
const BETWEEN: f64 = 2.0;

/// A new timeline with everything `media` recorded, each camera on its own track: in time with the
/// others as [`listen`] found them (`moments`, for `recordings`), then what goes with nothing. Heard:
/// what was recorded without a picture, otherwise the first camera; the other sounds are there, muted.
/// `None`: there is nothing that lasts among them.
pub fn multicam(p: &mut Project, rt: &Runtime, media: &[Id], recordings: &[Recording], moments: &[Moment], name: &str) -> Option<Multicam> {
    let lasting: Vec<(Id, Time)> = media.iter().filter_map(|id| Some((*id, rt.duration(*id)?))).filter(|m| p.can_place(m.0)).collect();
    if lasting.is_empty() {
        return None;
    }
    let timeline = timelines::add(p, name);
    let open = p.open_timeline?;
    p.go_to(timeline);
    (p.video_tracks, p.audio_tracks) = Default::default();
    // Each on tracks of its own, to begin with.
    let mut clips = Clips { recordings: recordings.to_vec(), ..Clips::default() };
    let mut main: HashMap<Id, Id> = HashMap::new();
    for (id, length) in &lasting {
        let footprint = edit::footprint(rt, *id);
        let group = (usize::from(footprint.video) + footprint.sounds.len() > 1).then(|| p.new_id());
        if footprint.video {
            let mut e = VideoEvent::new(p.new_id(), *id, Time::ZERO, *length);
            (e.group, e.loop_media) = (group, !p.is_timeline(*id));
            main.insert(*id, e.id);
            let track = p.new_id();
            p.video_tracks.push(VideoTrack { events: vec![e], ..VideoTrack::new(track, "") });
        }
        for sound in &footprint.sounds {
            let mut e = AudioEvent::new(p.new_id(), *id, Time::ZERO, *length);
            (e.group, e.stream) = (group, sound.index);
            main.insert(*id, e.id);
            let track = p.new_id();
            p.audio_tracks.push(AudioTrack { events: vec![e], ..AudioTrack::new(track, &sound.name) });
        }
    }
    clips.ids = recordings.iter().map(|r| main.get(&r.media).copied().unwrap_or(Id(0))).collect();
    // One moment after another, then those that go with none.
    let (mut at, mut together, mut clocks) = (Time::ZERO, Vec::new(), 0);
    let far = Time::from_seconds(1e6);
    let after = |p: &mut Project, ids: &[Id], at: Time| {
        let start = ids.iter().filter_map(|id| edit::span(p, *id)).map(|s| s.0).min().unwrap_or(Time::ZERO);
        edit::move_by(p, ids, at - start);
        let end = ids.iter().filter_map(|id| edit::span(p, *id)).map(|s| s.1).max().unwrap_or(at);
        let rate = p.settings.frame_rate;
        rate.time_of_frame(rate.frame_at(end + Time::from_seconds(BETWEEN)))
    };
    for moment in moments {
        // Far from the start, so that nothing is cut.
        if let Some(first) = moment.first().and_then(|m| clips.ids.get(m.0)) {
            edit::move_by(p, &[*first], far);
        }
        let done = clips.align(p, rt, std::slice::from_ref(moment));
        clocks += done.clocks;
        at = after(p, &done.together, at);
        together.extend(done.together);
    }
    let of = |ids: &[Id], p: &Project| -> Vec<Id> { ids.iter().filter_map(|id| played(p, *id)).map(|e| e.media).collect() };
    let together = of(&together, p);
    let alone: Vec<Id> = lasting.iter().map(|m| m.0).filter(|m| !together.contains(m)).collect();
    for m in &alone {
        at = after(p, &[main[m]], at);
    }
    by_camera(p, rt, &lasting.iter().map(|m| m.0).collect::<Vec<_>>());
    p.go_to(open);
    Some(Multicam { timeline, together, alone, clocks })
}

/// The files of one camera go on the same tracks, those of the first media above; what is heard is
/// chosen.
fn by_camera(p: &mut Project, rt: &Runtime, media: &[Id]) {
    struct Camera {
        /// What the names of its files have in common, and the size of its picture.
        like: (String, Option<(u32, u32)>, Vec<String>),
        name: String,
        busy: Vec<(Time, Time)>,
        video: Vec<VideoEvent>,
        sounds: Vec<Vec<AudioEvent>>,
    }
    let mut video: Vec<VideoEvent> = std::mem::take(&mut p.video_tracks).into_iter().flat_map(|t| t.events).collect();
    let mut audio: Vec<AudioEvent> = std::mem::take(&mut p.audio_tracks).into_iter().flat_map(|t| t.events).collect();
    let mut cameras: Vec<Camera> = Vec::new();
    for id in media {
        let (pictures, others): (Vec<VideoEvent>, Vec<VideoEvent>) = video.into_iter().partition(|e| e.media == *id);
        let (sounds, silent): (Vec<AudioEvent>, Vec<AudioEvent>) = audio.into_iter().partition(|e| e.media == *id);
        (video, audio) = (others, silent);
        let file = p.media_item(*id).map_or("", |m| m.name.as_str());
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let names = sounds.iter().map(|e| rt.sounds(e.media).get(e.stream).map_or(String::new(), |s| s.name.clone())).collect();
        let like = (file.chars().filter(|c| !c.is_ascii_digit()).collect(), rt.video_format(*id).map(|f| (f.0, f.1)), names);
        let Some((start, end)) = pictures.iter().map(|e| (e.start, e.end())).chain(sounds.iter().map(|e| (e.start, e.end()))).next() else { continue };
        // The next file of a camera is another number, and starts when the one before it is over.
        let numbered = stem.chars().any(|c| c.is_ascii_digit());
        let same = |c: &&mut Camera| numbered && c.like == like && c.busy.iter().all(|b| b.1.min(end) <= b.0.max(start));
        match cameras.iter_mut().find(same) {
            Some(c) => {
                c.busy.push((start, end));
                c.video.extend(pictures);
                c.sounds.iter_mut().zip(sounds).for_each(|(t, e)| t.push(e));
            }
            None => cameras.push(Camera { like, name: stem.to_owned(), busy: vec![(start, end)], video: pictures, sounds: sounds.into_iter().map(|e| vec![e]).collect() }),
        }
    }
    let recorder = cameras.iter().any(|c| c.video.is_empty());
    let first = cameras.iter().position(|c| !c.sounds.is_empty());
    for (k, mut c) in cameras.into_iter().enumerate() {
        let heard = if recorder { c.video.is_empty() } else { Some(k) == first };
        if !c.video.is_empty() {
            c.video.sort_by_key(|e| e.start);
            let track = p.new_id();
            p.video_tracks.push(VideoTrack { events: c.video, ..VideoTrack::new(track, &c.name) });
        }
        for (i, mut events) in c.sounds.into_iter().enumerate() {
            events.sort_by_key(|e| e.start);
            let name = if c.like.2[i].is_empty() { c.name.clone() } else { format!("{} · {}", c.name, c.like.2[i]) };
            let track = p.new_id();
            p.audio_tracks.push(AudioTrack { events, muted: !heard, ..AudioTrack::new(track, &name) });
        }
    }
    if p.video_tracks.is_empty() {
        p.add_video_track(&tr!("Video {n}", n = 1));
    }
    if p.audio_tracks.is_empty() {
        p.add_audio_track(&tr!("Audio {n}", n = 1));
    }
}

/// Every clip of the timeline that is open.
fn events(p: &Project) -> impl Iterator<Item = Id> + '_ {
    let video = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id);
    video.chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| e.id))
}

/// The clip `id` and those of its group play at `rate`, if that makes a difference over it. Returns
/// whether their speed changed.
fn set_clock(p: &mut Project, id: Id, rate: f64) -> bool {
    let Some(e) = played(p, id) else { return false };
    let rate = if ((rate - 1.0) * e.length.seconds()).abs() > APART { rate } else { 1.0 };
    if (e.rate - rate).abs() * e.length.seconds() < APART / 10.0 {
        return false;
    }
    edit::stretch(p, id, false, e.start + e.length.scale(e.rate / rate), Time::from_seconds(0.001));
    for m in edit::with_group(p, id) {
        if played(p, m).is_some_and(|x| (x.rate - rate).abs() < 1e-6) {
            // What the rounding of the lengths left.
            if let Some(v) = edit::video_event_mut(p, m) {
                v.playback_rate = rate;
            } else if let Some(a) = edit::audio_event_mut(p, m) {
                a.playback_rate = rate;
            }
        }
    }
    true
}

/// Moves the clip `id` and its group by `dt`, to a fraction of a frame: what they play is exactly in
/// time, and their edges are on frames, like every cut. Returns whether anything changed.
fn put(p: &mut Project, rt: &Runtime, id: Id, dt: Time) -> bool {
    let rate = p.settings.frame_rate;
    let frame = rate.frame_duration();
    let members = edit::with_group(p, id);
    let was: Vec<Option<(Time, Time, Option<Id>)>> = members.iter().map(|m| edit::span(p, *m)).collect();
    let media = played(p, id).map(|e| e.media);
    for m in &members {
        let Some(e) = played(p, *m) else { continue };
        let (start, end) = (e.start + dt, e.start + dt + e.length);
        let moved = |p: &mut Project, start: Time| {
            if let Some(v) = edit::video_event_mut(p, *m) {
                v.start = start;
            } else if let Some(a) = edit::audio_event_mut(p, *m) {
                a.start = start;
            }
        };
        if Some(e.media) != media || !e.steady || e.length < frame.scale(3.0) {
            // A title that goes with them, or something at a speed of its own.
            moved(p, on_frame(start, rate).max(Time::ZERO));
            continue;
        }
        moved(p, start);
        // Out to the nearest frame if the media goes that far, otherwise in to the next one.
        let mut from = on_frame(start, rate).max(Time::ZERO);
        if e.offset + (from - start).scale(e.rate) < Time::ZERO {
            from += frame;
        }
        let mut to = on_frame(end, rate);
        if rt.duration(e.media).is_some_and(|d| to > end && e.offset + (to - start).scale(e.rate) > d) {
            to = rate.time_of_frame(rate.frame_at(end));
        }
        edit::trim_start_one(p, *m, from, frame);
        edit::trim_end_one(p, *m, to, frame);
    }
    edit::resort(p);
    members.iter().zip(was).any(|(m, was)| edit::span(p, *m) != was)
}

/// How long the clips of each track overlap: they are crossfades.
fn crossings(p: &Project) -> HashMap<(Id, Id), Time> {
    let video = p.video_tracks.iter().map(|t| t.events.iter().map(|e| (e.id, e.start, e.end())).collect::<Vec<_>>());
    let audio = p.audio_tracks.iter().map(|t| t.events.iter().map(|e| (e.id, e.start, e.end())).collect::<Vec<_>>());
    let mut found = HashMap::new();
    for spans in video.chain(audio) {
        for (i, a) in spans.iter().enumerate() {
            for b in spans[i + 1..].iter().take_while(|b| b.1 < a.2) {
                found.insert((a.0.min(b.0), a.0.max(b.0)), a.2.min(b.2) - b.1);
            }
        }
    }
    found
}

/// The clip `id` goes to another track if it plays over one of `settled` there, but for a crossfade
/// that was already in `crossed`: the first one below with room, otherwise a new one. `ours`: those of
/// its group.
fn make_room(p: &mut Project, id: Id, ours: &[Id], settled: &HashSet<Id>, crossed: &HashMap<(Id, Id), Time>) {
    let (Some(loc), Some((start, end, _))) = (edit::locate(p, id), edit::span(p, id)) else { return };
    let spans = |p: &Project, track: usize| -> Vec<(Id, Time, Time)> {
        match loc.kind {
            Kind::Video => p.video_tracks[track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
            Kind::Audio => p.audio_tracks[track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
        }
    };
    let over = |e: &(Id, Time, Time)| e.2.min(end) > e.1.max(start) && (settled.contains(&e.0) || ours.contains(&e.0)) && e.0 != id;
    let frame = p.settings.frame_rate.frame_duration();
    let fades = |e: &(Id, Time, Time)| crossed.get(&(e.0.min(id), e.0.max(id))).is_some_and(|long| e.2.min(end) - e.1.max(start) <= *long + frame);
    if !spans(p, loc.track).iter().any(|e| over(e) && !fades(e) && !ours.contains(&e.0)) {
        return;
    }
    let count = if loc.kind == Kind::Video { p.video_tracks.len() } else { p.audio_tracks.len() };
    let to = (loc.track + 1..count).find(|t| !spans(p, *t).iter().any(over)).unwrap_or_else(|| {
        let new = p.new_id();
        match loc.kind {
            Kind::Video => p.video_tracks.insert(loc.track + 1, VideoTrack::new(new, &tr!("Video {n}", n = count + 1))),
            Kind::Audio => p.audio_tracks.insert(loc.track + 1, AudioTrack { bus: p.audio_tracks[loc.track].bus, ..AudioTrack::new(new, &tr!("Audio {n}", n = count + 1)) }),
        }
        loc.track + 1
    });
    edit::move_to_track(p, id, to);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaSource, ProjectSettings};
    use crate::pieces::{self, Piece};
    use rveg_audio::AudioBuffer;
    use rveg_audio::source::Clip;
    use rveg_core::PluginRef;
    use rveg_media::Sound;

    const SR: u32 = 48_000;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn dice(seed: u32) -> impl FnMut() -> f32 {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as f32 / u32::MAX as f32
        }
    }

    /// What there is to hear: sounds of all kinds, one after another. The clock runs `ppm` millionths
    /// too fast.
    fn scene(seconds: f64, seed: u32, ppm: f64) -> Vec<f32> {
        let mut next = dice(seed);
        let mut out = vec![0.0f32; (seconds * f64::from(SR)) as usize];
        let mut at = 0.05;
        while at < seconds {
            let (long, loud, color) = (0.04 + 0.2 * next(), 0.05 + 0.25 * next(), 0.2 + 0.75 * next());
            let from = (at * f64::from(SR) * (1.0 + ppm * 1e-6)).round() as usize;
            let mut low = 0.0;
            for (i, o) in out.iter_mut().skip(from).take((long * SR as f32) as usize).enumerate() {
                let t = i as f32 / SR as f32;
                low += (next() - 0.5 - low) * color;
                *o += loud * low * (t / 0.004).min(1.0) * ((long - t) / 0.03).clamp(0.0, 1.0);
            }
            at += f64::from(long * 0.6 + 0.15 * next());
        }
        out
    }

    /// What a microphone made of the part of a scene.
    fn heard(scene: &[f32], from: f64, to: f64, seed: u32) -> Vec<f32> {
        let mut next = dice(seed + 1000);
        let at = |t: f64| ((t * f64::from(SR)) as usize).min(scene.len());
        let late = 300 + (next() * 2000.0) as usize;
        let gain = 0.3 + next();
        (at(from)..at(to)).map(|i| gain * (scene[i] + 0.4 * scene[i.saturating_sub(late)]) + 0.004 * (next() - 0.5)).collect()
    }

    struct Set {
        p: Project,
        rt: Runtime,
    }

    impl Set {
        fn new() -> Set {
            let p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
            let rt = Runtime::for_project(&p);
            Set { p, rt }
        }

        /// A camera, or a recorder.
        fn media(&mut self, name: &str, picture: bool, sounds: Vec<Vec<f32>>) -> Id {
            let source = if picture {
                MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 }
            } else {
                MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) }
            };
            let id = self.p.add_media(name, source);
            self.rt.sync(&self.p);
            let sound = |samples: Vec<f32>| Sound::alone(Arc::new(Clip { sample_rate: SR, data: AudioBuffer::from_channels(vec![samples]) }));
            self.rt.set_sounds(id, sounds.into_iter().map(sound).collect());
            id
        }

        fn place(&mut self, media: Id, part: Option<(f64, f64)>, at: f64, tracks: (usize, usize)) -> Id {
            let piece = Piece { range: part.map(|(a, b)| (s(a), s(b))), ..Piece::whole(media) };
            pieces::place(&mut self.p, &self.rt, &piece, s(at), tracks.0, tracks.1)[0]
        }

        fn align(&mut self, ids: &[Id], first: Option<Id>) -> Aligned {
            let clips = Clips::of(&self.p, &self.rt, ids, first);
            let found = listen(&clips.recordings, clips.first, &|_| true).unwrap();
            let done = clips.align(&mut self.p, &self.rt, &found);
            assert_eq!(self.p.validate(), Ok(()));
            done
        }

        /// Where the moment `of` of its media is on the timeline (seconds).
        fn when(&self, id: Id, of: f64) -> f64 {
            let e = played(&self.p, id).unwrap();
            e.start.seconds() + (of - e.offset.seconds()) / e.rate
        }

        fn frames(&self, id: Id) {
            let (start, end, _) = edit::span(&self.p, id).unwrap();
            let rate = self.p.settings.frame_rate;
            assert_eq!((on_frame(start, rate), on_frame(end, rate)), (start, end), "edges on frames");
        }
    }

    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 0.0006, "{a:.5} instead of {b:.5}");
    }

    #[test]
    fn cameras_and_a_recorder() {
        let show = scene(60.0, 1, 0.0);
        let mut t = Set::new();
        // The recorder ran all along; the cameras see a part of it, and never the same one.
        let recorder = t.media("recorder.wav", false, vec![heard(&show, 0.0, 60.0, 1)]);
        let one = t.media("one.mp4", true, vec![heard(&show, 5.013, 25.0, 2)]);
        let two = t.media("two.mp4", true, vec![heard(&show, 30.027, 58.0, 3)]);
        let a = t.place(recorder, None, 4.0, (0, 0));
        let b = t.place(one, None, 0.0, (0, 1));
        let c = t.place(two, None, 25.0, (0, 1));
        let done = t.align(&[a, b, c], Some(b));
        assert_eq!((done.moved, done.together.len(), done.alone.len(), done.clocks), (2, 3, 0, 0));
        // The one clicked stays; what would start before the timeline makes everything move, since
        // there is nothing else.
        near(t.when(b, 0.0) - t.when(a, 0.0), 5.013);
        near(t.when(c, 0.0) - t.when(a, 0.0), 30.027);
        for id in [a, b, c] {
            t.frames(id);
            assert!(edit::span(&t.p, id).unwrap().0 >= Time::ZERO);
        }
        assert!(edit::span(&t.p, a).unwrap().0 < s(0.1));
        // The picture and the sound of each are still together, and nothing changes the second time.
        for id in edit::with_group(&t.p, c) {
            near(t.when(id, 3.0) - t.when(a, 3.0), 30.027);
        }
        let before = t.p.clone();
        assert_eq!(t.align(&[a, b, c], Some(b)).moved, 0);
        assert_eq!(edit::span(&t.p, c), edit::span(&before, c));
        assert_eq!((t.p.video_tracks.len(), t.p.audio_tracks.len()), (before.video_tracks.len(), before.audio_tracks.len()));
    }

    #[test]
    fn what_is_cut_and_what_is_beside_it() {
        let show = scene(50.0, 2, 0.0);
        let mut t = Set::new();
        let one = t.media("one.mp4", true, vec![heard(&show, 0.0, 40.0, 4)]);
        let two = t.media("two.mp4", true, vec![heard(&show, 2.4, 50.0, 5)]);
        // Two pieces of the second camera: the first one shares nothing with what is played of the
        // other, but its recording does.
        let a = t.place(one, Some((10.0, 30.0)), 20.0, (0, 0));
        let b = t.place(two, Some((1.0, 5.0)), 60.0, (1, 1));
        let c = t.place(two, Some((14.0, 20.0)), 70.0, (1, 1));
        let title = t.place(one, Some((0.0, 4.0)), 100.0, (0, 0));
        let done = t.align(&[a, b, c], Some(a));
        assert_eq!((done.moved, done.together.len()), (2, 3));
        near(t.when(b, 3.0), t.when(a, 5.4));
        near(t.when(c, 16.0), t.when(a, 18.4));
        assert_eq!(edit::span(&t.p, a).unwrap().0, s(20.0), "it is the one that stays");
        assert_eq!(edit::span(&t.p, title).unwrap().0, s(100.0));
        for id in [a, b, c] {
            t.frames(id);
        }
    }

    #[test]
    fn takes_of_a_song() {
        let song = scene(30.0, 3, 0.0);
        let mut t = Set::new();
        let record = t.media("song.wav", false, vec![song.clone()]);
        // The camera kept running: the song was played three times.
        let mut film = heard(&scene(4.0, 40, 0.0), 0.0, 4.0, 6);
        let mut starts = Vec::new();
        for k in 0..3u32 {
            starts.push(film.len() as f64 / f64::from(SR));
            film.extend(heard(&song, 0.0, 30.0, 10 + k));
            film.extend(heard(&scene(5.0, 50 + k, 0.0), 0.0, 5.0, 20 + k));
        }
        let camera = t.media("camera.mp4", true, vec![film]);
        let a = t.place(record, None, 2.0, (0, 0));
        let takes: Vec<Id> = starts.iter().enumerate().map(|(k, at)| t.place(camera, Some((at + 3.0, at + 25.0 - k as f64)), 40.0 + 30.0 * k as f64, (0, 1))).collect();
        let done = t.align(&[vec![a], takes.clone()].concat(), Some(a));
        assert_eq!((done.moved, done.alone.len()), (3, 0));
        for (id, at) in takes.iter().zip(&starts) {
            near(t.when(*id, at + 10.0), 12.0);
        }
        // Each on a track of its own.
        let mut tracks: Vec<usize> = takes.iter().map(|id| edit::locate(&t.p, *id).unwrap().track).collect();
        tracks.sort_unstable();
        assert_eq!(tracks, [0, 1, 2]);
        assert_eq!(t.p.audio_tracks.iter().filter(|x| x.events.len() == 1).count(), 4);
    }

    #[test]
    fn another_clock() {
        let mut t = Set::new();
        let one = t.media("one.mp4", true, vec![heard(&scene(200.0, 4, 0.0), 0.0, 200.0, 7)]);
        let two = t.media("two.mp4", true, vec![heard(&scene(200.0, 4, 120.0), 20.0, 200.0, 8)]);
        let a = t.place(one, None, 0.0, (0, 0));
        let b = t.place(two, None, 0.0, (1, 1));
        let done = t.align(&[a, b], Some(a));
        assert_eq!((done.moved, done.clocks), (1, 1));
        let e = played(&t.p, b).unwrap();
        assert!((e.rate - 1.00012).abs() < 2e-6, "{}", e.rate);
        for x in [30.0, 110.0, 190.0] {
            near(t.when(b, x * 1.00012 - 20.0), x);
        }
        for id in edit::with_group(&t.p, b) {
            assert_eq!(played(&t.p, id).unwrap().rate, e.rate);
        }
        assert_eq!(t.align(&[a, b], Some(a)).clocks, 0);
        // The other way round: the second one is the reference.
        assert_eq!(t.align(&[a, b], Some(b)).clocks, 0, "it keeps its speed");
        near(t.when(a, 110.0), t.when(b, 110.0 * 1.00012 - 20.0));
    }

    #[test]
    fn nothing_in_common_stays() {
        let show = scene(20.0, 5, 0.0);
        let mut t = Set::new();
        let one = t.media("one.mp4", true, vec![heard(&show, 0.0, 20.0, 1)]);
        let two = t.media("two.mp4", true, vec![heard(&show, 6.0, 20.0, 2)]);
        let other = t.media("other.mp4", true, vec![scene(20.0, 6, 0.0)]);
        // The game, then the voice: only the voice is in the other recording.
        let game = t.media("game.mkv", true, vec![scene(20.0, 7, 0.0), heard(&show, 1.5, 20.0, 3)]);
        let (a, b, c) = (t.place(one, None, 1.0, (0, 0)), t.place(two, None, 30.0, (0, 0)), t.place(other, None, 50.0, (0, 0)));
        let (d, fast) = (t.place(game, None, 80.0, (0, 0)), t.place(two, None, 120.0, (0, 0)));
        for id in edit::with_group(&t.p, fast) {
            edit::video_event_mut(&mut t.p, id).into_iter().for_each(|e| e.playback_rate = 1.5);
            edit::audio_event_mut(&mut t.p, id).into_iter().for_each(|e| e.playback_rate = 1.5);
        }
        let clips = Clips::of(&t.p, &t.rt, &[a, b, c, d, fast], None);
        assert!(clips.can());
        assert_eq!((clips.recordings.len(), clips.recordings[3].sounds.len(), clips.other_speed.len()), (4, 2, 1));
        let before = t.p.clone();
        let done = t.align(&[a, b, c, d, fast], None);
        assert_eq!((done.moved, done.together.len()), (2, 3));
        assert_eq!(done.alone.iter().map(|id| played(&t.p, *id).unwrap().media).collect::<Vec<_>>(), [other]);
        near(t.when(b, 0.0), 7.0);
        near(t.when(d, 0.0), 2.5);
        assert_eq!((edit::span(&t.p, c), edit::span(&t.p, fast)), (edit::span(&before, c), edit::span(&before, fast)));
        // Alone, or twice the same recording: nothing to compare.
        assert!(!Clips::of(&t.p, &t.rt, &[a], None).can());
        assert!(!Clips::of(&t.p, &t.rt, &[b, fast], None).can());
        assert_eq!(listen(&clips.recordings, None, &|x| x < 0.6), None);
    }

    #[test]
    fn before_the_start() {
        let show = scene(30.0, 8, 0.0);
        let mut t = Set::new();
        let one = t.media("one.mp4", true, vec![heard(&show, 10.0, 30.0, 1)]);
        let two = t.media("two.mp4", true, vec![heard(&show, 0.0, 25.0, 2)]);
        let early = t.media("early.mp4", true, vec![heard(&show, 0.0, 7.5, 3)]);
        let music = t.media("music.wav", false, vec![scene(10.0, 9, 0.0)]);
        let (a, b) = (t.place(one, None, 2.0, (0, 0)), t.place(two, None, 40.0, (1, 1)));
        let (c, beside) = (t.place(early, None, 80.0, (1, 1)), t.place(music, None, 1.0, (0, 2)));
        let done = t.align(&[a, b, c], Some(a));
        // The music is not among them: nothing moves away from it. What does not fit is cut.
        assert_eq!((edit::span(&t.p, a).unwrap().0, edit::span(&t.p, beside).unwrap().0), (s(2.0), s(1.0)));
        assert_eq!(edit::span(&t.p, b).unwrap().0, Time::ZERO);
        near(t.when(b, 15.0), 7.0);
        assert_eq!((done.early.clone(), done.moved), (vec![edit::with_group(&t.p, c)[1]], 1));
        assert_eq!(edit::span(&t.p, c).unwrap().0, s(80.0));
    }

    #[test]
    fn a_timeline_of_all_the_cameras() {
        let show = scene(60.0, 11, 0.0);
        let mut t = Set::new();
        let one = t.media("C0001.MP4", true, vec![heard(&show, 2.0, 22.0, 1)]);
        let next = t.media("C0002.MP4", true, vec![heard(&show, 24.0, 50.0, 2)]);
        let wide = t.media("wide.mov", true, vec![heard(&show, 0.5, 55.0, 3)]);
        let recorder = t.media("ZOOM0007.WAV", false, vec![heard(&show, 1.013, 48.0, 4)]);
        let other = t.media("holiday.mp4", true, vec![scene(12.0, 12, 0.0)]);
        // Already on the timeline that is open, which does not change.
        let kept = t.place(one, None, 3.0, (0, 0));
        let before = t.p.clone();
        let media = [one, next, wide, recorder, other];
        let recordings: Vec<Recording> = media.iter().filter_map(|m| Recording::of(&t.rt, *m)).collect();
        let first = recordings.iter().position(|r| r.media == recorder);
        let moments = listen(&recordings, first, &|_| true).unwrap();
        assert_eq!(moments.len(), 1);
        let made = multicam(&mut t.p, &t.rt, &media, &recordings, &moments, "Multicam 1").unwrap();
        assert_eq!((made.together.len(), made.alone.clone(), made.clocks), (4, vec![other], 0));
        assert_eq!(t.p.validate(), Ok(()));
        assert_eq!((&t.p.video_tracks, &t.p.audio_tracks), (&before.video_tracks, &before.audio_tracks));
        assert!(edit::span(&t.p, kept).is_some());
        t.p.go_to(made.timeline);
        let names = |t: &Set| (t.p.video_tracks.iter().map(|x| x.name.clone()).collect::<Vec<_>>(), t.p.audio_tracks.iter().map(|x| (x.name.clone(), x.muted)).collect::<Vec<_>>());
        assert_eq!(names(&t).0, ["C0001", "wide", "holiday"]);
        let sounds = [("C0001", true), ("wide", true), ("ZOOM0007", false), ("holiday", true)];
        assert_eq!(names(&t).1, sounds.map(|(n, m)| (n.to_owned(), m)));
        let clip = |t: &Set, m: Id| t.p.audio_tracks.iter().flat_map(|x| &x.events).find(|e| e.media == m).unwrap().id;
        let wide_at = t.when(clip(&t, wide), 0.0);
        assert!((-0.034..0.034).contains(&wide_at), "the first one starts the timeline: {wide_at}");
        for (m, from) in [(one, 2.0), (next, 24.0), (recorder, 1.013)] {
            near(t.when(clip(&t, m), 0.0) - wide_at, from - 0.5);
            if m != recorder {
                t.frames(clip(&t, m));
            }
        }
        let end = t.p.audio_tracks[1].events[0].end();
        assert!((edit::span(&t.p, clip(&t, other)).unwrap().0 - end - s(BETWEEN)).seconds().abs() < 0.05);
        assert_eq!(edit::with_group(&t.p, clip(&t, next)).len(), 2);
        // Without a recorder: the first camera is heard. Pictures only: nothing to do.
        t.p.go_to(t.p.timelines[0].media);
        let made = multicam(&mut t.p, &t.rt, &[wide, one], &recordings, &[], "Multicam 2").unwrap();
        assert_eq!((made.together.len(), made.alone.len()), (0, 2));
        t.p.go_to(made.timeline);
        assert_eq!(names(&t).1, [("wide".to_owned(), false), ("C0001".to_owned(), true)]);
        assert_eq!(multicam(&mut t.p, &t.rt, &[], &[], &[], "Multicam 3"), None);
    }

    #[test]
    fn clocks_follow_each_other() {
        let (a, b) = (Clock { at: 3.0, rate: 1.001 }, Clock { at: -7.0, rate: 0.999 });
        assert!((a.then(b).of(12.0) - b.of(a.of(12.0))).abs() < 1e-12);
        assert!((a.then(a.back()).of(5.0) - 5.0).abs() < 1e-12);
    }
}
